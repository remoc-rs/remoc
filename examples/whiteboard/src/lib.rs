//! A whiteboard that is served by one browser and shared with others.
//!
//! The whiteboard has no server. The browser tab that starts it keeps its state, and other
//! browsers connect to this tab. Two libraries make this possible:
//!
//! * **iroh** connects the browsers. Each of them is identified by a public key, which is
//!   part of the link used for joining. This happens in `web.rs`.
//! * **Remoc** lets the browsers call each other and exchange channels over this
//!   connection. This happens here.
//!
//! This file contains the interface of the whiteboard and its implementation. It does not
//! know how the browsers are connected, so it works over any other transport as well. The
//! test uses a connection in memory for example.
//!
//! The interesting part is joining the whiteboard, see [`Board::join`]. A single call
//! exchanges everything the participant and the board need for working together:
//! two channels, two collections that are kept up to date and a client for calling back.

use remoc::{
    prelude::*,
    robs::{
        hash_map::{HashMapEvent, HashMapSubscription, ObservableHashMap},
        vec::{ObservableVec, VecEvent, VecSubscription},
    },
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::mpsc::UnboundedSender;

#[cfg(target_family = "wasm")]
mod web;

/// Maximum number of participants. Each of them has its own color.
pub const MAX_PARTICIPANTS: u8 = 8;

/// Time after which the board is closed.
///
/// The browsers use relay servers that are shared with others, so a forgotten browser tab
/// should not keep its connection forever.
pub const MAX_DURATION: Duration = Duration::from_secs(60 * 60);

/// Maximum number of lines on the board.
const MAX_LINES: usize = 50_000;

/// Number of changes a participant may lag behind before it is disconnected.
///
/// This limits the memory required for a participant with a slow connection.
const MAX_LAG: usize = 4096;

// The following types are exchanged between the browsers. Remoc uses Serde, so deriving
// `Serialize` and `Deserialize` is all that is necessary for sending them.

/// A position on the board, with both coordinates between zero and one.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    /// Checks data received from others, since anyone having the link can connect.
    fn is_valid(&self) -> bool {
        (0. ..=1.).contains(&self.x) && (0. ..=1.).contains(&self.y)
    }
}

/// A line drawn by the participant with the specified color.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Line {
    pub color: u8,
    pub from: Point,
    pub to: Point,
}

/// What a participant hands over when joining.
///
/// Remoc allows for channels and clients inside your own types. They are connected to
/// their counterpart when the value arrives at the other browser.
#[derive(Debug, Serialize, Deserialize)]
pub struct Participant {
    /// The current position of its cursor.
    ///
    /// A watch channel always provides the latest value. If the connection is slow,
    /// outdated positions are skipped instead of being queued.
    pub cursor: rch::watch::Receiver<Option<Point>>,
    /// Lets the board call the participant.
    ///
    /// The client is generated from the [`Page`] trait. The call uses the connection that
    /// was established by the participant.
    pub page: PageClient,
}

/// What a participant gets back.
#[derive(Debug, Serialize, Deserialize)]
pub struct Joined {
    /// The color assigned to the participant.
    pub color: u8,
    /// Draws a line between two points.
    ///
    /// In contrast to the cursor no line may be lost, so this is an mpsc channel. It
    /// delivers all values in order and makes the sender wait if the receiver is too slow.
    pub pen: rch::mpsc::Sender<(Point, Point)>,
    /// All existing lines, followed by each new one.
    ///
    /// This is a subscription to an observable vector. Remoc first transfers its contents
    /// and then every change. Thus, someone joining late sees the same board as everyone
    /// else, and we do not need to write any code for synchronization.
    pub lines: VecSubscription<Line>,
    /// The cursor of every participant.
    ///
    /// This works the same for a hash map. A removed entry means that the cursor is gone.
    pub cursors: HashMapSubscription<u8, Point>,
}

/// Joining the board failed.
///
/// Methods can use their own error types. A remote call can also fail because the connection
/// was lost, so the error must be convertible from [`rtc::CallError`].
#[derive(Debug, Serialize, Deserialize)]
pub enum JoinError {
    /// There are too many participants.
    Full,
    /// The remote call failed.
    Call(rtc::CallError),
}

impl From<rtc::CallError> for JoinError {
    fn from(err: rtc::CallError) -> Self {
        Self::Call(err)
    }
}

/// The whiteboard, provided by the browser that started it.
///
/// The attribute makes this trait callable from other browsers. It generates `BoardClient`,
/// which has the same methods and can be sent to them, and `BoardServerShared`, which
/// executes their calls on our object. No separate description of the protocol is needed.
#[rtc::remote]
pub trait Board {
    /// Joins the board.
    ///
    /// The channels that are exchanged here remain usable after this call has returned.
    async fn join(&self, participant: Participant) -> Result<Joined, JoinError>;

    /// Waves at all participants.
    async fn wave(&self, color: u8) -> Result<(), rtc::CallError>;

    /// Removes all lines.
    async fn clear(&self) -> Result<(), rtc::CallError>;
}

/// The page of a participant, which is called by the board.
///
/// This is the opposite direction. The browser that has connected to the board provides
/// this object, and the board calls it.
#[rtc::remote]
pub trait Page {
    /// Someone waved.
    async fn waved(&self, color: u8) -> Result<(), rtc::CallError>;

    /// The board is being closed, since it has reached its maximum duration.
    async fn expired(&self) -> Result<(), rtc::CallError>;
}

/// Something that should be shown to the user.
///
/// These events stay within the browser. They are passed to the user interface, which is
/// written in JavaScript.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Line(Line),
    Clear,
    Cursor {
        color: u8,
        position: Option<Point>,
    },
    Waved {
        color: u8,
    },
    /// A remote call was received or made. This is only used for showing them on the page.
    Call {
        received: bool,
        call: String,
    },
    Expired,
    Disconnected,
}

/// The whiteboard. It exists only in the browser that has started it.
pub struct BoardObj {
    state: Arc<Mutex<State>>,
    events: UnboundedSender<Event>,
}

/// The state of the whiteboard.
#[derive(Default)]
struct State {
    // The observable collections are used like those from the standard library.
    // In addition they inform all subscribers, here the participants, about each change.
    lines: ObservableVec<Line>,
    cursors: ObservableHashMap<u8, Point>,
    // Used for calling the participants.
    pages: BTreeMap<u8, PageClient>,
}

impl BoardObj {
    /// Creates an empty whiteboard.
    pub fn new(events: UnboundedSender<Event>) -> Self {
        Self { state: Default::default(), events }
    }

    /// Tells all participants that the board is being closed.
    pub fn expire(&self) {
        let pages = std::mem::take(&mut self.state.lock().unwrap().pages);
        for page in pages.into_values() {
            self.call(false, "page.expired()");
            wokio::spawn(async move { page.expired().await });
        }
    }

    /// Shows a remote call on the page.
    fn call(&self, received: bool, call: impl Into<String>) {
        let _ = self.events.send(Event::Call { received, call: call.into() });
    }
}

// The implementation of the trait is ordinary Rust code. It is the same for calls from
// other browsers and for calls from our own.
impl Board for BoardObj {
    async fn join(&self, participant: Participant) -> Result<Joined, JoinError> {
        self.call(true, "board.join()");
        let Participant { mut cursor, page } = participant;

        // We keep the receiver and give the sender to the participant. Creating a channel is
        // cheap, since it does not require a connection of its own.
        let (pen, mut pen_rx) = rch::mpsc::channel::<(Point, Point), _>();

        let joined = {
            let mut state = self.state.lock().unwrap();
            let color = (0..MAX_PARTICIPANTS).find(|c| !state.pages.contains_key(c)).ok_or(JoinError::Full)?;
            state.pages.insert(color, page);

            // Everything in here is sent to the participant as the result of its call.
            Joined {
                color,
                pen,
                lines: state.lines.subscribe_incremental(MAX_LAG),
                cursors: state.cursors.subscribe_incremental(MAX_LAG),
            }
        };

        // Receive from the channels of the participant until it disconnects.
        //
        // Wokio provides the API of Tokio within a web browser.
        let state = self.state.clone();
        let color = joined.color;
        wokio::spawn(async move {
            loop {
                tokio::select! {
                    line = pen_rx.recv() => {
                        let Ok(Some((from, to))) = line else { break };
                        let mut state = state.lock().unwrap();
                        if from.is_valid() && to.is_valid() && state.lines.len() < MAX_LINES {
                            // This also sends the line to all participants.
                            state.lines.push(Line { color, from, to });
                        }
                    }
                    changed = cursor.changed() => {
                        if changed.is_err() { break }
                        let Ok(position) = cursor.borrow_and_update().map(|position| *position) else { break };
                        let mut state = state.lock().unwrap();
                        match position.filter(Point::is_valid) {
                            Some(position) => { state.cursors.insert(color, position); }
                            None => { state.cursors.remove(&color); }
                        }
                    }
                }
            }

            // The channels fail when the connection is lost, so a participant that closes its
            // browser is cleaned up here as well.
            let mut state = state.lock().unwrap();
            state.cursors.remove(&color);
            state.pages.remove(&color);
        });

        Ok(joined)
    }

    async fn wave(&self, color: u8) -> Result<(), rtc::CallError> {
        self.call(true, "board.wave()");

        // Call every participant over the connection it has opened to us.
        //
        // The clients can be cloned and used from multiple tasks. Calling each participant
        // from its own task ensures that a slow one does not delay the others.
        let pages: Vec<_> = self.state.lock().unwrap().pages.values().cloned().collect();
        for page in pages {
            self.call(false, "page.waved()");
            wokio::spawn(async move { page.waved(color).await });
        }

        Ok(())
    }

    async fn clear(&self) -> Result<(), rtc::CallError> {
        self.call(true, "board.clear()");

        // All participants are informed, since they have subscribed to the lines.
        self.state.lock().unwrap().lines.clear();
        Ok(())
    }
}

/// The page of a participant. It exists in every browser.
struct PageObj {
    events: UnboundedSender<Event>,
}

impl Page for PageObj {
    async fn waved(&self, color: u8) -> Result<(), rtc::CallError> {
        let _ = self.events.send(Event::Call { received: true, call: "page.waved()".to_string() });
        let _ = self.events.send(Event::Waved { color });
        Ok(())
    }

    async fn expired(&self) -> Result<(), rtc::CallError> {
        let _ = self.events.send(Event::Call { received: true, call: "page.expired()".to_string() });
        let _ = self.events.send(Event::Expired);
        Ok(())
    }
}

/// A whiteboard that has been joined.
///
/// The browser serving the whiteboard uses it in the same way as all others. Its calls and
/// channels are local in this case, which makes no difference for the code.
pub struct Session {
    board: BoardClient,
    color: u8,
    pen: rch::mpsc::Sender<(Point, Point)>,
    cursor: rch::watch::Sender<Option<Point>>,
    events: UnboundedSender<Event>,
}

impl Session {
    /// Joins a whiteboard.
    pub async fn join(board: BoardClient, events: UnboundedSender<Event>) -> Result<Self, JoinError> {
        // Create the object that the board should call. The server executes the calls made
        // using the client, which we pass to the board below.
        let (server, page) = PageServerShared::new(Arc::new(PageObj { events: events.clone() }));
        wokio::spawn(async move {
            let _ = server.serve().await;
        });

        // Keep the sender of the cursor position and pass the receiver to the board.
        let (cursor, cursor_rx) = rch::watch::channel(None);

        let _ = events.send(Event::Call { received: false, call: "board.join()".to_string() });

        // This single call connects us to the board.
        let Joined { color, pen, mut lines, mut cursors } =
            board.join(Participant { cursor: cursor_rx, page }).await?;

        // Forward all changes of the board to the user interface.
        //
        // At first we receive the existing lines and cursors. Since they are delivered in the
        // same way as later changes, there is no need to treat them differently.
        let tx = events.clone();
        wokio::spawn(async move {
            loop {
                let event = tokio::select! {
                    event = lines.recv() => match event {
                        Ok(Some(VecEvent::Push(line))) => Event::Line(line),
                        Ok(Some(VecEvent::Clear)) => Event::Clear,
                        Ok(Some(_)) => continue,
                        Ok(None) | Err(_) => break,
                    },
                    event = cursors.recv() => match event {
                        Ok(Some(HashMapEvent::Set(color, position))) =>
                            Event::Cursor { color, position: Some(position) },
                        Ok(Some(HashMapEvent::Remove(color))) => Event::Cursor { color, position: None },
                        Ok(Some(_)) => continue,
                        Ok(None) | Err(_) => break,
                    },
                };
                if tx.send(event).is_err() {
                    return;
                }
            }

            // Receiving has failed, so the browser serving the whiteboard is gone.
            let _ = tx.send(Event::Disconnected);
        });

        Ok(Self { board, color, pen, cursor, events })
    }

    /// The color assigned to this participant.
    pub fn color(&self) -> u8 {
        self.color
    }

    /// Draws a line.
    pub async fn draw(&self, from: Point, to: Point) {
        // This is not a remote call. Sending into a channel does not wait for a reply from the
        // board, so drawing remains smooth if the connection has a high latency.
        let _ = self.pen.send((from, to)).await;
    }

    /// Moves the cursor.
    pub fn move_cursor(&self, position: Option<Point>) {
        let _ = self.cursor.send(position);
    }

    /// Waves at everyone.
    pub async fn wave(&self) -> Result<(), rtc::CallError> {
        let _ = self.events.send(Event::Call { received: false, call: "board.wave()".to_string() });
        self.board.wave(self.color).await
    }

    /// Removes all lines.
    pub async fn clear(&self) -> Result<(), rtc::CallError> {
        let _ = self.events.send(Event::Call { received: false, call: "board.clear()".to_string() });
        self.board.clear().await
    }
}
