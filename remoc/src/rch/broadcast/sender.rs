use futures::{FutureExt, StreamExt, stream::FuturesUnordered};
use std::{
    convert::TryFrom,
    error::Error,
    fmt,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, Weak},
    task::{Context, Poll, ready},
};

use super::{
    super::{SendErrorExt, Sending as BaseSending, SendingError, base, mpsc},
    BroadcastMsg, Receiver,
    queue::Subscriber,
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
    subs: Vec<Subscriber<T, Codec>>,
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
        let inner = SenderInner { subs: Vec::new() };
        Self { inner: Arc::new(Mutex::new(inner)) }
    }

    /// Attempts to send a value to all active receivers.
    ///
    /// No [back pressure](crate::rch#flow-control-and-back-pressure) is provided;
    /// a receiver that does not keep up loses values.
    ///
    /// `Ok` means that the value was queued for sending; the returned handle
    /// reports whether it was sent.
    pub fn send(&self, value: T) -> Result<Broadcasting<T>, SendError<T>> {
        // Drop evicted values after releasing the lock. Their destructors may call back into the sender.
        let mut evicted = Vec::new();
        let mut inner = self.inner.lock().unwrap();
        let mut last_err = None;
        let mut broadcasted = Vec::with_capacity(inner.subs.len());
        inner.subs.retain(|sub| match sub.send(value.clone(), &mut evicted) {
            Ok(sent) => {
                broadcasted.push(Sending(sent));
                true
            }
            Err(mpsc::TrySendError::Closed(_)) => false,
            Err(err) => {
                last_err = Some(err);
                false
            }
        });
        drop(inner);

        // Return detailed error if last subscriber was disconnected because of error.
        if !broadcasted.is_empty() {
            Ok(Broadcasting(broadcasted))
        } else if let Some(err) = last_err {
            Err(SendError::try_from(err).expect("full queues evict the oldest value"))
        } else {
            Err(SendError::Closed(value))
        }
    }

    /// Creates a new receiver that will receive values sent after this call to subscribe.
    ///
    /// The receiver starts empty; previously broadcast values are not replayed.
    /// `send_buffer` is that receiver's own retention window before it starts
    /// reporting lagged messages.
    pub fn subscribe<const RECEIVE_BUFFER: usize>(
        &self, send_buffer: usize,
    ) -> Receiver<T, Codec, RECEIVE_BUFFER> {
        self.subscribe_with_max_item_size(send_buffer)
    }

    /// Creates a new receiver with a custom maximum item size.
    ///
    /// As with [`subscribe`](Self::subscribe), the receiver sees only future
    /// broadcasts. Receiving an item larger than `MAX_ITEM_SIZE` fails on that
    /// receiver even if the broadcast itself was accepted.
    pub fn subscribe_with_max_item_size<const RECEIVE_BUFFER: usize, const MAX_ITEM_SIZE: usize>(
        &self, send_buffer: usize,
    ) -> Receiver<T, Codec, RECEIVE_BUFFER, MAX_ITEM_SIZE> {
        let (sub, rx) = Subscriber::new(send_buffer);
        let mut inner = self.inner.lock().unwrap();
        // Reclaim inactive subscriptions before growing an idle channel's list.
        if inner.subs.len() == inner.subs.capacity() {
            inner.subs.retain(|sub| !sub.is_closed());
        }
        inner.subs.push(sub);
        Receiver::new(rx)
    }

    /// Creates an mpsc sender that feeds values to this broadcast sender.
    ///
    /// The mpsc sender can be sent over a remote channel.
    /// All feeders are disconnected once all receivers are disconnected.
    pub fn feeder<const SEND_BUFFER: usize>(&self) -> mpsc::Sender<T, Codec, SEND_BUFFER> {
        let (tx, rx) = mpsc::channel();
        let tx = tx.set_buffer();
        let mut rx = rx.set_buffer::<1>();
        let this = self.clone();

        wokio::spawn(async move {
            let feed = async {
                while let Ok(Some(value)) = rx.recv().await {
                    if this.send(value).is_err() {
                        break;
                    }
                }
            };
            tokio::select! {
                biased;
                () = this.closed() => (),
                () = feed => (),
            }
        });

        tx
    }

    /// Returns the number of active receivers.
    pub fn receiver_count(&self) -> usize {
        self.inner.lock().unwrap().subs.iter().filter(|sub| !sub.is_closed()).count()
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
            // Observation (including by an idle feeder) must leave pending
            // transport errors available to the next send.
            let mut closed: FuturesUnordered<_> = self
                .inner
                .lock()
                .unwrap()
                .subs
                .iter()
                .filter(|sub| !sub.is_closed())
                .map(|sub| {
                    let tx = sub.tx.clone();
                    async move { tx.closed().await }
                })
                .collect();

            // Recheck the full list after a closure, including any new subscribers.
            if closed.next().await.is_none() {
                return;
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
