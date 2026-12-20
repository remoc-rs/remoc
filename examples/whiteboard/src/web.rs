//! Connects browsers using iroh and exports the whiteboard to JavaScript.
//!
//! iroh establishes a connection to the owner of a public key. Every browser creates an
//! endpoint with its own key, and the link for joining contains the key of the browser
//! serving the whiteboard. A web page cannot accept connections from the network. For this
//! reason the browsers stay connected to a relay server, which forwards the data between
//! them. The data is encrypted from browser to browser, so the relay server cannot read it.
//!
//! Outside of web browsers iroh also establishes direct connections.
//!
//! What we get from iroh is a stream of bytes. It is passed to [`remoc::Connect::io`], and
//! from there on we only deal with the objects and channels from `lib.rs`.

use iroh::{
    Endpoint, EndpointAddr, RelayMode, RelayUrl,
    endpoint::{Connection, presets},
};
use remoc::{codec, prelude::*};
use std::{fmt, sync::Arc, time::Duration};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{BoardClient, BoardObj, BoardServerShared, Event, JoinError, Line, MAX_DURATION, Point, Session};

/// Identifies the protocol of this example to iroh.
///
/// Only connections that specify the same identifier are accepted.
const ALPN: &[u8] = b"remoc-example/whiteboard/1";

// The user interface, implemented in JavaScript. See `www/whiteboard.js`.
#[wasm_bindgen]
extern "C" {
    pub type Ui;

    #[wasm_bindgen(method)]
    fn line(this: &Ui, color: u8, x0: f32, y0: f32, x1: f32, y1: f32);
    #[wasm_bindgen(method)]
    fn clear(this: &Ui);
    #[wasm_bindgen(method)]
    fn cursor(this: &Ui, color: u8, x: Option<f32>, y: Option<f32>);
    #[wasm_bindgen(method)]
    fn waved(this: &Ui, color: u8);
    #[wasm_bindgen(method)]
    fn call(this: &Ui, received: bool, call: &str);
    #[wasm_bindgen(method)]
    fn expired(this: &Ui);
    #[wasm_bindgen(method)]
    fn disconnected(this: &Ui);
}

/// A whiteboard shown in this browser.
#[wasm_bindgen]
pub struct Whiteboard {
    endpoint: Endpoint,
    session: Session,
    address: String,
}

#[wasm_bindgen]
impl Whiteboard {
    /// Starts a new whiteboard, which is served by this browser.
    ///
    /// The public relay servers of iroh are used unless `relay` is specified.
    pub async fn host(ui: Ui, relay: Option<String>) -> Result<Whiteboard, JsValue> {
        let endpoint = bind(relay).await?;

        // Wait until other browsers can connect to us through the relay server.
        endpoint.online().await;

        // The address consists of our public key and the relay server we are connected to.
        // It is all that others need to know.
        let addr = endpoint.addr();
        let relay = addr.relay_urls().next().ok_or("no relay server is available")?;
        let address = format!("{}@{relay}", endpoint.id());

        let (events, events_rx) = unbounded_channel();

        // The whiteboard lives in this browser. Serve it to everyone who connects to us.
        let board = Arc::new(BoardObj::new(events.clone()));
        spawn_local(accept(endpoint.clone(), board.clone()));
        spawn_local(limit_duration(endpoint.clone(), board.clone()));

        // Join our own board, in the same way as everyone else. A client also works without
        // a connection, so no special code is needed for the local user.
        let client = serve(board);
        Self::join_board(endpoint, client, address, ui, events, events_rx).await
    }

    /// Joins the whiteboard with the specified address.
    pub async fn join(ui: Ui, address: String, relay: Option<String>) -> Result<Whiteboard, JsValue> {
        let (id, relay_url) = address.split_once('@').ok_or("the link is incomplete")?;
        let addr = EndpointAddr::new(id.parse().map_err(js_error)?)
            .with_relay_url(relay_url.parse::<RelayUrl>().map_err(js_error)?);

        let endpoint = bind(relay).await?;

        // iroh verifies that we are really connected to the owner of the public key.
        // Then we open a stream, which is all that Remoc needs.
        let connection = endpoint.connect(addr, ALPN).await.map_err(js_error)?;
        let (iroh_tx, iroh_rx) = connection.open_bi().await.map_err(js_error)?;

        // Run Remoc over the stream and receive the client for the board of the other browser.
        // From now on we can call the board as if it were a local object.
        let client: BoardClient =
            remoc::Connect::io(remoc::Cfg::default(), iroh_rx, iroh_tx).consume().await.map_err(js_error)?;

        let (events, events_rx) = unbounded_channel();
        Self::join_board(endpoint, client, address, ui, events, events_rx).await
    }

    async fn join_board(
        endpoint: Endpoint, client: BoardClient, address: String, ui: Ui, events: UnboundedSender<Event>,
        events_rx: UnboundedReceiver<Event>,
    ) -> Result<Whiteboard, JsValue> {
        let session = Session::join(client, events).await.map_err(|err| match err {
            JoinError::Full => JsValue::from("this whiteboard is full"),
            JoinError::Call(err) => js_error(err),
        })?;
        spawn_local(show(ui, events_rx));
        Ok(Self { endpoint, session, address })
    }

    /// The address others need for joining.
    #[wasm_bindgen(getter)]
    pub fn address(&self) -> String {
        self.address.clone()
    }

    /// The color assigned to this browser.
    #[wasm_bindgen(getter)]
    pub fn color(&self) -> u8 {
        self.session.color()
    }

    /// Draws a line.
    pub async fn draw(&self, x0: f32, y0: f32, x1: f32, y1: f32) {
        self.session.draw(Point { x: x0, y: y0 }, Point { x: x1, y: y1 }).await;
    }

    /// Moves the cursor.
    #[wasm_bindgen(js_name = moveCursor)]
    pub fn move_cursor(&self, x: f32, y: f32) {
        self.session.move_cursor(Some(Point { x, y }));
    }

    /// Hides the cursor.
    #[wasm_bindgen(js_name = hideCursor)]
    pub fn hide_cursor(&self) {
        self.session.move_cursor(None);
    }

    /// Waves at everyone.
    pub async fn wave(&self) -> Result<(), JsValue> {
        self.session.wave().await.map_err(js_error)
    }

    /// Removes all lines.
    pub async fn clear(&self) -> Result<(), JsValue> {
        self.session.clear().await.map_err(js_error)
    }

    /// Closes all connections.
    pub async fn close(&self) {
        self.endpoint.close().await;
    }
}

/// Renders the text as a QR code and returns it as the path of an SVG image.
///
/// The first element is the size of the image and the second element is the path.
#[wasm_bindgen(js_name = qrCode)]
pub fn qr_code(text: &str) -> Result<js_sys::Array, JsValue> {
    let code = qrcodegen::QrCode::encode_text(text, qrcodegen::QrCodeEcc::Low).map_err(js_error)?;
    let mut path = String::new();
    for y in 0..code.size() {
        for x in 0..code.size() {
            if code.get_module(x, y) {
                path.push_str(&format!("M{x} {y}h1v1h-1z"));
            }
        }
    }
    Ok([JsValue::from(code.size()), JsValue::from(path)].into_iter().collect())
}

/// Creates the iroh endpoint of this browser.
///
/// A new key is generated each time, so a link becomes invalid when the page is closed.
async fn bind(relay: Option<String>) -> Result<Endpoint, JsValue> {
    let builder = match relay {
        Some(relay) => {
            let relay = relay.parse::<RelayUrl>().map_err(js_error)?;
            Endpoint::builder(presets::Minimal).relay_mode(RelayMode::custom([relay]))
        }
        // Use the relay servers operated by the developers of iroh.
        None => Endpoint::builder(presets::N0),
    };
    builder.alpns(vec![ALPN.to_vec()]).bind().await.map_err(js_error)
}

/// Accepts connections from other browsers.
async fn accept(endpoint: Endpoint, board: Arc<BoardObj>) {
    while let Some(incoming) = endpoint.accept().await {
        // Each browser has its own connection, but all of them share the same board.
        let board = board.clone();
        spawn_local(async move {
            let Ok(connection) = incoming.await else { return };
            let _ = serve_connection(connection, board).await;
        });
    }
}

/// Closes the board and all connections after the maximum duration.
async fn limit_duration(endpoint: Endpoint, board: Arc<BoardObj>) {
    wokio::time::sleep(MAX_DURATION).await;
    board.expire();

    // Give the participants some time to receive the call.
    wokio::time::sleep(Duration::from_secs(2)).await;
    endpoint.close().await;
}

/// Provides the board to the browser that has connected to us.
async fn serve_connection(connection: Connection, board: Arc<BoardObj>) -> Result<(), JsValue> {
    let (iroh_tx, iroh_rx) = connection.accept_bi().await.map_err(js_error)?;

    // Run Remoc over the stream and send a client for our board to the other browser.
    // Everything else happens when it uses this client to join.
    let client = serve(board);
    remoc::Connect::io(remoc::Cfg::default(), iroh_rx, iroh_tx).provide(client).await.map_err(js_error)?;

    // Keep the connection until it is closed by the other browser.
    connection.closed().await;
    Ok(())
}

/// Serves the board and returns a client for it.
///
/// The client can be used in this browser or be sent to another one. In both cases its calls
/// are executed by the server, which runs here.
fn serve(board: Arc<BoardObj>) -> BoardClient {
    // Current limitations of the Rust compiler require that we explicitly specify the codec.
    let (server, client) = BoardServerShared::<_, codec::Default>::new(board);
    spawn_local(async move {
        let _ = server.serve().await;
    });
    client
}

/// Forwards events to the user interface.
async fn show(ui: Ui, mut events: UnboundedReceiver<Event>) {
    while let Some(event) = events.recv().await {
        match event {
            Event::Line(Line { color, from, to }) => ui.line(color, from.x, from.y, to.x, to.y),
            Event::Clear => ui.clear(),
            Event::Cursor { color, position } => ui.cursor(color, position.map(|p| p.x), position.map(|p| p.y)),
            Event::Waved { color } => ui.waved(color),
            Event::Call { received, call } => ui.call(received, &call),
            Event::Expired => ui.expired(),
            Event::Disconnected => ui.disconnected(),
        }
    }
}

fn js_error(error: impl fmt::Display) -> JsValue {
    js_sys::Error::new(&error.to_string()).into()
}
