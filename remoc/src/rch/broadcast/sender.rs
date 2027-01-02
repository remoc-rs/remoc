use futures::{FutureExt, StreamExt, stream::FuturesUnordered};
use std::{
    convert::{TryFrom, TryInto},
    error::Error,
    fmt,
    future::Future,
    mem,
    pin::{Pin, pin},
    sync::{Arc, Mutex, Weak},
    task::{Context, Poll, ready},
};

use super::{
    super::{SendErrorExt, Sending as BaseSending, SendingError, base, mpsc},
    BroadcastMsg, Receiver,
};
use crate::{RemoteSend, chmux, codec};

/// An error occurred during sending over a broadcast channel.
#[derive(Clone, custom_debug::Debug)]
pub enum SendError<T> {
    /// All receivers have been dropped.
    Closed(#[debug(skip)] T),
    /// Encoding or transferring a value failed; see [`base::SendErrorKind`].
    Send(base::SendErrorKind),
    /// Opening a channel contained in a value failed; see [`chmux::ConnectError`].
    Connect(chmux::ConnectError),
    /// Listening to a received channel failed.
    Listen(chmux::ListenerError),
    /// An endpoint forwarding this channel could not complete the transfer.
    Forward,
}

crate::versioned::compact::impl_enum! {
    SendError<T>,
    variants {
        Closed(item: T) => "_0",
        Send(err: base::SendErrorKind) => "_1",
        Connect(err: chmux::ConnectError) => "_2",
        Listen(err: chmux::ListenerError) => "_3",
        Forward => "_4",
    }
    where T: RemoteSend
}

impl<T> fmt::Display for SendError<T> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Closed(_) => write!(f, "no subscribers"),
            Self::Send(err) => write!(f, "send error: {err}"),
            Self::Connect(err) => write!(f, "connect error: {err}"),
            Self::Listen(err) => write!(f, "listen error: {err}"),
            Self::Forward => write!(f, "forwarding error"),
        }
    }
}

impl<T> Error for SendError<T> where T: fmt::Debug {}

impl<T, R> TryFrom<mpsc::TrySendError<T>> for SendError<R> {
    type Error = mpsc::TrySendError<T>;

    fn try_from(err: mpsc::TrySendError<T>) -> Result<Self, Self::Error> {
        match err {
            mpsc::TrySendError::Send(err) => Ok(Self::Send(err)),
            mpsc::TrySendError::Connect(err) => Ok(Self::Connect(err)),
            mpsc::TrySendError::Listen(err) => Ok(Self::Listen(err)),
            mpsc::TrySendError::Forward => Ok(Self::Forward),
            other => Err(other),
        }
    }
}

impl<T> SendError<T> {
    /// True, if the remote endpoint closed the channel.
    pub fn is_closed(&self) -> bool {
        matches!(self, Self::Closed(_))
    }

    /// True, if the remote endpoint closed the channel, was dropped or the connection failed.
    pub fn is_disconnected(&self) -> bool {
        match self {
            Self::Send(err) => err.is_disconnected(),
            Self::Closed(_) | Self::Connect(_) | Self::Listen(_) | Self::Forward => true,
        }
    }

    /// Whether the error is caused by the item to be sent.
    pub fn is_item_specific(&self) -> bool {
        matches!(self, Self::Send(err) if err.is_item_specific())
    }

    /// Returns the error without the contained item.
    pub fn without_item(self) -> SendError<()> {
        match self {
            Self::Closed(_) => SendError::Closed(()),
            Self::Send(err) => SendError::Send(err),
            Self::Connect(err) => SendError::Connect(err),
            Self::Listen(err) => SendError::Listen(err),
            Self::Forward => SendError::Forward,
        }
    }
}

impl<T> SendErrorExt for SendError<T> {
    fn is_closed(&self) -> bool {
        self.is_closed()
    }

    fn is_disconnected(&self) -> bool {
        self.is_disconnected()
    }

    fn is_item_specific(&self) -> bool {
        self.is_item_specific()
    }
}

/// Sending-half of the broadcast channel.
///
/// Cannot be sent over a remote channel.
/// Use [feeder](Self::feeder) to obtain an mpsc sender that feeds this
/// broadcast sender and can be sent over a remote channel.
#[derive(Clone)]
pub struct Sender<T, Codec = codec::Default> {
    inner: Arc<Mutex<SenderInner<T, Codec>>>,
}

struct SenderInner<T, Codec> {
    subs: Vec<mpsc::Sender<BroadcastMsg<T>, Codec, 1>>,
    ready_tx: tokio::sync::mpsc::UnboundedSender<mpsc::Sender<BroadcastMsg<T>, Codec, 1>>,
    ready_rx: tokio::sync::mpsc::UnboundedReceiver<mpsc::Sender<BroadcastMsg<T>, Codec, 1>>,
    not_ready: usize,
    /// Notified when a subscriber has become ready again.
    ready_notify: Arc<tokio::sync::Notify>,
}

impl<T, Codec> SenderInner<T, Codec> {
    /// Moves subscribers that have become ready again into the subscriber list.
    fn fetch_ready(&mut self) {
        while let Ok(sub) = self.ready_rx.try_recv() {
            self.subs.push(sub);
            self.not_ready -= 1;
        }
    }
}

impl<T, Codec> fmt::Debug for Sender<T, Codec> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("Sender").finish()
    }
}

impl<T, Codec> Default for Sender<T, Codec>
where
    T: RemoteSend + Clone,
    Codec: codec::Codec,
{
    fn default() -> Self {
        Self::new()
    }
}

impl<T, Codec> Sender<T, Codec>
where
    T: RemoteSend + Clone,
    Codec: codec::Codec,
{
    /// Creates the sending-half of the broadcast channel.
    pub fn new() -> Self {
        let (ready_tx, ready_rx) = tokio::sync::mpsc::unbounded_channel();
        let inner = SenderInner {
            subs: Vec::new(),
            ready_tx,
            ready_rx,
            not_ready: 0,
            ready_notify: Arc::new(tokio::sync::Notify::new()),
        };
        Self { inner: Arc::new(Mutex::new(inner)) }
    }

    /// Attempts to send a value to all active receivers.
    ///
    /// No [back pressure](crate::rch#flow-control-and-back-pressure) is provided;
    /// this value is lost for receivers that are currently [lagging](super#lagging).
    ///
    /// `Ok` means that the value was queued for sending; the returned handle
    /// reports whether it was sent.
    pub fn send(&self, value: T) -> Result<Broadcasting<T>, SendError<T>> {
        let mut inner = self.inner.lock().unwrap();

        // Fetch subscribers that have become ready again.
        inner.fetch_ready();

        let mut keep = Vec::new();
        let mut last_err = None;

        // Broadcast value to all subscribers that are ready.
        let subs = mem::take(&mut inner.subs);
        let mut broadcasted = Vec::with_capacity(subs.len());
        for sub in subs {
            match sub.try_send(BroadcastMsg::Value(value.clone())) {
                Ok(sent) => {
                    broadcasted.push(Sending(sent));
                    keep.push(sub);
                }
                Err(mpsc::TrySendError::Full(BroadcastMsg::Value(_))) => {
                    // Spawn task that waits for subscriber to become ready again,
                    // then add it back to subscriber list.
                    let ready_tx = inner.ready_tx.clone();
                    let ready_notify = inner.ready_notify.clone();
                    wokio::spawn(async move {
                        let _ = sub.send(BroadcastMsg::Lagged).await;
                        // Make sure subscriber has space for next message.
                        let _permit = sub.reserve().await;
                        let _ = ready_tx.send(sub);
                        ready_notify.notify_waiters();
                    });
                    inner.not_ready += 1;
                }
                Err(mpsc::TrySendError::Closed(_)) => (),
                Err(err) => last_err = Some(err),
            }
        }
        inner.subs = keep;

        // Return detailed error if last subscriber was disconnected because of error.
        if !(inner.subs.is_empty() && inner.not_ready == 0) {
            Ok(Broadcasting(broadcasted))
        } else {
            match last_err {
                Some(err) => match err.try_into() {
                    Ok(err) => Err(err),
                    Err(_) => unreachable!("error must be convertible"),
                },
                None => Err(SendError::Closed(value)),
            }
        }
    }

    /// Creates a new receiver that will receive values sent after this call to subscribe.
    ///
    /// The receiver starts empty; previously broadcast values are not replayed.
    /// `send_buffer` is the number of values buffered for that receiver before it
    /// starts [lagging](super#lagging).
    pub fn subscribe<const RECEIVE_BUFFER: usize>(
        &self, send_buffer: usize,
    ) -> Receiver<T, Codec, RECEIVE_BUFFER> {
        let mut inner = self.inner.lock().unwrap();

        let (tx, rx) = mpsc::with_local_buffer(send_buffer);
        let tx = tx.set_buffer();
        let rx = rx.set_buffer();
        inner.subs.push(tx);
        Receiver::new(rx)
    }

    /// Creates a new receiver with a custom maximum item size.
    ///
    /// As with [`subscribe`](Self::subscribe), the receiver sees only future
    /// broadcasts. Receiving an item larger than `MAX_ITEM_SIZE` fails on that
    /// receiver even if the broadcast itself was accepted.
    pub fn subscribe_with_max_item_size<const RECEIVE_BUFFER: usize, const MAX_ITEM_SIZE: usize>(
        &self, send_buffer: usize,
    ) -> Receiver<T, Codec, RECEIVE_BUFFER, MAX_ITEM_SIZE> {
        let mut inner = self.inner.lock().unwrap();

        let (tx, rx) = mpsc::with_local_buffer(send_buffer);
        let mut tx = tx.set_buffer();
        tx.set_max_item_size(MAX_ITEM_SIZE);
        let rx = rx.set_buffer().set_max_item_size();
        inner.subs.push(tx);
        Receiver::new(rx)
    }

    /// Creates an mpsc sender that feeds values to this broadcast sender.
    ///
    /// The mpsc sender can be sent over a remote channel.
    ///
    /// The feeder is closed as soon as there are no receivers. Therefore,
    /// [subscribe](Self::subscribe) at least one receiver before calling this.
    pub fn feeder<const SEND_BUFFER: usize>(&self) -> mpsc::Sender<T, Codec, SEND_BUFFER> {
        let (tx, rx) = mpsc::channel();
        let tx = tx.set_buffer();
        let mut rx = rx.set_buffer::<1>();
        let this = self.clone();

        wokio::spawn(async move {
            let mut closed = pin!(this.closed());
            loop {
                tokio::select! {
                    biased;
                    () = &mut closed => break,
                    res = rx.recv() => {
                        let Ok(Some(value)) = res else { break };
                        if this.send(value).is_err() {
                            break;
                        }
                    }
                }
            }
        });

        tx
    }

    /// Returns the number of active receivers.
    pub fn receiver_count(&self) -> usize {
        let mut inner = self.inner.lock().unwrap();

        inner.fetch_ready();
        inner.subs.iter().filter(|sub| !sub.is_closed()).count() + inner.not_ready
    }

    /// Completes when all receivers have been dropped or closed.
    ///
    /// Use this to stop producing values once nobody is listening.
    /// Receivers subscribed while waiting are taken into account.
    ///
    /// # Cancel safety
    ///
    /// This method is cancel safe.
    pub async fn closed(&self) {
        loop {
            let (subs, ready) = {
                let mut inner = self.inner.lock().unwrap();

                // Register for notification before fetching ready subscribers,
                // so that a subscriber becoming ready afterwards is not missed.
                let ready = inner.ready_notify.clone().notified_owned();
                inner.fetch_ready();

                let subs: Vec<_> = inner.subs.iter().filter(|sub| !sub.is_closed()).cloned().collect();

                if subs.is_empty() && inner.not_ready == 0 {
                    return;
                }

                (subs, ready)
            };

            // Wait until a subscriber closes or a lagging subscriber becomes ready,
            // then check again.
            let mut closed: FuturesUnordered<_> = subs.iter().map(|sub| sub.closed()).collect();
            tokio::select! {
                Some(()) = closed.next() => (),
                () = ready => (),
            }
        }
    }

    /// Converts the Sender to a [WeakSender].
    ///
    /// If all [Sender]s were dropped and only [WeakSender] instances remain, the channel is closed.    
    pub fn downgrade(&self) -> WeakSender<T, Codec> {
        WeakSender { inner: Arc::downgrade(&self.inner) }
    }

    /// Returns the number of [Sender] handles.
    pub fn strong_count(&self) -> usize {
        Arc::strong_count(&self.inner)
    }

    /// Returns the number of [WeakSender] handles.
    pub fn weak_count(&self) -> usize {
        Arc::weak_count(&self.inner)
    }
}

impl<T, Codec> Drop for Sender<T, Codec> {
    fn drop(&mut self) {
        // empty
    }
}

/// Handle to obtain the result of a queued send operation that is
/// part of a broadcast.
///
/// Await this handle to obtain the result of the sending operation.
/// This is optional and only necessary if you want to explicitly handle errors
/// that can occur during sending; for example serialization errors or exceedence
/// of maximum item size.
///
/// You *should not* delay sending other items by awaiting this handle.
/// This would massively impact the throughput of the channel.
///
/// Dropping the handle *does not* abort sending the value.
pub struct Sending<T>(BaseSending<BroadcastMsg<T>>);

impl<T> fmt::Debug for Sending<T> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_tuple("Sending").finish()
    }
}

impl<T> Sending<T> {
    fn map_result(res: Result<(), SendingError<BroadcastMsg<T>>>) -> Result<(), SendingError<T>> {
        res.map_err(|err| {
            err.map_item(|item| match item {
                BroadcastMsg::Value(value) => value,
                BroadcastMsg::Lagged => unreachable!("result of sending lagged is ignored"),
            })
        })
    }

    /// Tries to obtain the result of the sending operation.
    ///
    /// If the value is still queued for sending, `None` is returned. Once this
    /// yields `Some`, the stored result for this receiver has been consumed.
    pub fn try_result(&mut self) -> Option<Result<(), SendingError<T>>> {
        self.0.try_result().map(Self::map_result)
    }
}

impl<T> Future for Sending<T> {
    type Output = Result<(), SendingError<T>>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context) -> Poll<Self::Output> {
        Poll::Ready(Self::map_result(ready!(self.0.poll_unpin(cx))))
    }
}

/// Handle to obtain the result of a queued broadcast operation.
///
/// You *should not* delay sending other items by awaiting this handle.
/// This would massively impact the throughput of the channel.
///
/// Dropping the handle *does not* abort the broadcast.
pub struct Broadcasting<T>(Vec<Sending<T>>);

impl<T> fmt::Debug for Broadcasting<T> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("Broadcasting").field("sendings", &self.0.len()).finish()
    }
}

impl<T> Broadcasting<T> {
    /// Returns the handles to the queued send operations that make
    /// up this broadcast operation.
    pub fn into_sendings(self) -> Vec<Sending<T>> {
        self.0
    }
}

/// A broadcast sender that does not prevent the channel from being closed.
///
/// If all [Sender] instances of a channel were dropped and only [WeakSender] instances remain,
/// the channel is closed.
//
/// In order to send messages, the [WeakSender] needs to be upgraded using [WeakSender::upgrade].
///
/// Cannot be sent over a remote channel.
#[derive(Clone)]
pub struct WeakSender<T, Codec = codec::Default> {
    inner: Weak<Mutex<SenderInner<T, Codec>>>,
}

impl<T, Codec> fmt::Debug for WeakSender<T, Codec> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("WeakSender").finish()
    }
}

impl<T, Codec> Default for WeakSender<T, Codec> {
    /// Creates a [WeakSender] that can never be converted to a [Sender].
    fn default() -> Self {
        Self { inner: Weak::new() }
    }
}

impl<T, Codec> WeakSender<T, Codec> {
    /// Tries to convert a WeakSender into a [Sender].
    ///
    /// This will return `Some` if there are other [Sender] instances alive and the channel wasn’t previously dropped.
    /// Otherwise `None` is returned.    
    pub fn upgrade(&self) -> Option<Sender<T, Codec>> {
        self.inner.upgrade().map(|inner| Sender { inner })
    }

    /// Returns the number of [Sender] handles.
    pub fn strong_count(&self) -> usize {
        self.inner.strong_count()
    }

    /// Returns the number of [WeakSender] handles.
    pub fn weak_count(&self) -> usize {
        self.inner.weak_count()
    }
}
