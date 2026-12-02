use futures::{Future, future::FusedFuture, ready};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::DeserializeOwned};
use std::{
    convert::TryFrom,
    error::Error,
    fmt,
    pin::Pin,
    task::{Context, Poll},
};

use super::super::{DEFAULT_MAX_ITEM_SIZE, base, mpsc};
use crate::{RemoteSend, chmux, codec};

/// An error returned while receiving from a one-shot channel.
#[derive(Clone, Debug)]
pub enum RecvError {
    /// The sender was dropped without sending a value.
    Closed,
    /// Receiving or decoding the value failed; see [`base::RecvError`].
    Receive(base::RecvError),
    /// Opening a channel contained in the value failed; see [`chmux::ConnectError`].
    Connect(chmux::ConnectError),
    /// Preparing a channel contained in the value failed; see [`chmux::ListenerError`].
    Listen(chmux::ListenerError),
    /// A failure was reported by an endpoint forwarding this channel.
    ///
    /// The nested error is [`None`] when that endpoint reported a newer error
    /// variant that this version of Remoc does not recognize.
    Remote(Option<Box<RecvError>>),
}

crate::versioned::compact::impl_enum! {
    RecvError,
    recover = RecvError::Remote(None),
    variants {
        Closed => "_0",
        Receive(err: base::RecvError) => "_1",
        Connect(err: chmux::ConnectError) => "_2",
        Listen(err: chmux::ListenerError) => "_3",
        Remote(err: Option<Box<RecvError>>) => "_50",
    }
}

impl fmt::Display for RecvError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Closed => write!(f, "channel is closed"),
            Self::Receive(err) => write!(f, "receive error: {err}"),
            Self::Connect(err) => write!(f, "connect error: {err}"),
            Self::Listen(err) => write!(f, "listen error: {err}"),
            Self::Remote(Some(err)) => write!(f, "remote {err}"),
            Self::Remote(None) => write!(f, "unknown remote error"),
        }
    }
}

impl From<mpsc::RecvError> for RecvError {
    fn from(err: mpsc::RecvError) -> Self {
        match err {
            mpsc::RecvError::Receive(err) => Self::Receive(err),
            mpsc::RecvError::Connect(err) => Self::Connect(err),
            mpsc::RecvError::Listen(err) => Self::Listen(err),
            mpsc::RecvError::Remote(err) => Self::Remote(err.map(|err| Box::new(Self::from(*err)))),
        }
    }
}

impl TryFrom<TryRecvError> for RecvError {
    type Error = TryRecvError;

    fn try_from(err: TryRecvError) -> Result<Self, Self::Error> {
        match err {
            TryRecvError::Empty => Err(TryRecvError::Empty),
            TryRecvError::Closed => Ok(Self::Closed),
            TryRecvError::Receive(err) => Ok(Self::Receive(err)),
            TryRecvError::Connect(err) => Ok(Self::Connect(err)),
            TryRecvError::Listen(err) => Ok(Self::Listen(err)),
            TryRecvError::Remote(err) => Ok(Self::Remote(err)),
        }
    }
}

impl Error for RecvError {}

impl RecvError {
    /// Returns whether the connection was rejected or failed.
    pub fn is_disconnected(&self) -> bool {
        match self {
            Self::Receive(err) => err.is_disconnected(),
            Self::Closed | Self::Connect(_) | Self::Listen(_) => true,
            Self::Remote(Some(err)) => err.is_disconnected(),
            Self::Remote(None) => false,
        }
    }
}

/// An error returned by [`Receiver::try_recv`].
#[derive(Clone, Debug)]
pub enum TryRecvError {
    /// No value has been received yet.
    Empty,
    /// The sender was dropped without sending a value.
    Closed,
    /// Receiving or decoding the value failed; see [`base::RecvError`].
    Receive(base::RecvError),
    /// Opening a channel contained in the value failed; see [`chmux::ConnectError`].
    Connect(chmux::ConnectError),
    /// Preparing a channel contained in the value failed; see [`chmux::ListenerError`].
    Listen(chmux::ListenerError),
    /// A failure was reported by an endpoint forwarding this channel.
    ///
    /// The nested error is [`None`] when that endpoint reported a newer error
    /// variant that this version of Remoc does not recognize.
    Remote(Option<Box<RecvError>>),
}

crate::versioned::compact::impl_enum! {
    TryRecvError,
    recover = TryRecvError::Remote(None),
    variants {
        Empty => "_0",
        Closed => "_1",
        Receive(err: base::RecvError) => "_2",
        Connect(err: chmux::ConnectError) => "_3",
        Listen(err: chmux::ListenerError) => "_4",
        Remote(err: Option<Box<RecvError>>) => "_50",
    }
}

impl fmt::Display for TryRecvError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "channel is empty"),
            Self::Closed => write!(f, "channel is closed"),
            Self::Receive(err) => write!(f, "receive error: {err}"),
            Self::Connect(err) => write!(f, "connect error: {err}"),
            Self::Listen(err) => write!(f, "listen error: {err}"),
            Self::Remote(Some(err)) => write!(f, "remote {err}"),
            Self::Remote(None) => write!(f, "unknown remote error"),
        }
    }
}

impl From<mpsc::TryRecvError> for TryRecvError {
    fn from(err: mpsc::TryRecvError) -> Self {
        match err {
            mpsc::TryRecvError::Empty => Self::Empty,
            mpsc::TryRecvError::Closed => Self::Closed,
            mpsc::TryRecvError::Receive(err) => Self::Receive(err),
            mpsc::TryRecvError::Connect(err) => Self::Connect(err),
            mpsc::TryRecvError::Listen(err) => Self::Listen(err),
            mpsc::TryRecvError::Remote(err) => Self::Remote(err.map(|err| Box::new(RecvError::from(*err)))),
        }
    }
}

impl From<RecvError> for TryRecvError {
    fn from(err: RecvError) -> Self {
        match err {
            RecvError::Closed => Self::Closed,
            RecvError::Receive(err) => Self::Receive(err),
            RecvError::Connect(err) => Self::Connect(err),
            RecvError::Listen(err) => Self::Listen(err),
            RecvError::Remote(err) => Self::Remote(err),
        }
    }
}

impl Error for TryRecvError {}

/// The receiving half of a one-shot channel.
///
/// Await this future to receive the value. Dropping it prevents the sender from
/// successfully transferring a value.
///
/// Once the receiver has yielded a result, [`is_terminated`](Self::is_terminated)
/// returns `true` and polling it again yields [`RecvError::Closed`].
pub struct Receiver<T, Codec = codec::Default, const MAX_ITEM_SIZE: usize = DEFAULT_MAX_ITEM_SIZE> {
    inner: mpsc::Receiver<T, Codec, 1, MAX_ITEM_SIZE>,
    terminated: bool,
}

/// Oneshot receiver in transport.
///
/// This is a newtype around the mpsc receiver, which is serialized by reference
/// and deserialized by value.
#[derive(Serialize, Deserialize)]
#[serde(rename = "Receiver")]
struct TransportedReceiver<R>(R);

impl<T, Codec, const MAX_ITEM_SIZE: usize> Serialize for Receiver<T, Codec, MAX_ITEM_SIZE>
where
    T: RemoteSend,
    Codec: codec::Codec,
{
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        TransportedReceiver(&self.inner).serialize(serializer)
    }
}

impl<'de, T, Codec, const MAX_ITEM_SIZE: usize> Deserialize<'de> for Receiver<T, Codec, MAX_ITEM_SIZE>
where
    T: RemoteSend,
    Codec: codec::Codec,
{
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let TransportedReceiver(inner) = TransportedReceiver::deserialize(deserializer)?;
        Ok(Self::new(inner))
    }
}

impl<T, Codec, const MAX_ITEM_SIZE: usize> fmt::Debug for Receiver<T, Codec, MAX_ITEM_SIZE> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("Receiver").finish()
    }
}

impl<T, Codec> Receiver<T, Codec>
where
    T: RemoteSend,
    Codec: codec::Codec,
{
    /// Creates a receiver that forwards the value from the given local oneshot receiver.
    ///
    /// The returned receiver may be sent to remote endpoints via channels.
    ///
    /// Any send errors that occur during forwarding are silently dropped;
    /// use [`forward`](super::forward) if you need to observe them.
    pub fn forwarded(local_rx: tokio::sync::oneshot::Receiver<T>) -> Self {
        let (_fwd, rx) = super::forward(local_rx);
        rx
    }
}

impl<T, Codec, const MAX_ITEM_SIZE: usize> Receiver<T, Codec, MAX_ITEM_SIZE> {
    pub(crate) fn new(inner: mpsc::Receiver<T, Codec, 1, MAX_ITEM_SIZE>) -> Self {
        Self { inner, terminated: false }
    }

    /// Creates a new receiver that has no sender.
    ///
    /// Use this to pass a receiver to a function or remote method when you have
    /// no value to send.
    ///
    /// Awaiting the receiver fails with [`RecvError::Closed`] and
    /// [`try_recv`](Self::try_recv) fails with [`TryRecvError::Closed`].
    ///
    /// If this receiver is sent to a remote endpoint, the remote receiver has no
    /// sender either.
    pub fn new_closed() -> Self {
        Self::new(mpsc::Receiver::new_closed())
    }

    /// Returns whether this receiver has already yielded a result.
    ///
    /// This is the case after awaiting it completed or [`try_recv`](Self::try_recv)
    /// returned anything other than [`TryRecvError::Empty`].
    /// A terminated receiver yields [`RecvError::Closed`] when polled again.
    pub fn is_terminated(&self) -> bool {
        self.terminated
    }

    /// Returns whether no value is available for receiving.
    ///
    /// This is also `true` when the sender was dropped without sending a value
    /// and after the receiver has [terminated](Self::is_terminated).
    pub fn is_empty(&self) -> bool {
        self.terminated || self.inner.is_empty()
    }
}

impl<T, Codec, const MAX_ITEM_SIZE: usize> Default for Receiver<T, Codec, MAX_ITEM_SIZE> {
    /// Creates a new receiver that has no sender.
    ///
    /// See [`new_closed`](Self::new_closed) for details.
    fn default() -> Self {
        Self::new_closed()
    }
}

impl<T, Codec, const MAX_ITEM_SIZE: usize> Receiver<T, Codec, MAX_ITEM_SIZE>
where
    T: DeserializeOwned + Send + 'static,
    Codec: codec::Codec,
{
    /// Closes the channel without receiving a value.
    ///
    /// Any subsequent send fails. A value that has already been received can still
    /// be obtained with [`try_recv`](Self::try_recv) or by awaiting this receiver.
    pub fn close(&mut self) {
        self.inner.close()
    }

    /// Attempts to receive the value without waiting.
    ///
    /// Returns [`TryRecvError::Empty`] if the sender has not sent a value yet.
    /// Once this returns `Ok(_)`, the channel is consumed; if the sender closed or
    /// transfer failed before a value arrived, an error is returned instead.
    pub fn try_recv(&mut self) -> Result<T, TryRecvError> {
        if self.terminated {
            return Err(TryRecvError::Closed);
        }

        let res = self.inner.try_recv();
        if !matches!(res, Err(mpsc::TryRecvError::Empty)) {
            self.terminated = true;
        }
        Ok(res?)
    }

    /// Receives the value while blocking the current thread.
    ///
    /// # Panics
    ///
    /// Panics if called from an asynchronous execution context.
    pub fn blocking_recv(self) -> Result<T, RecvError> {
        wokio::task::block_on(self)
    }

    /// The maximum item size in bytes.
    pub fn max_item_size(&self) -> usize {
        self.inner.max_item_size()
    }

    /// Sets the maximum item size in bytes.
    pub fn set_max_item_size<const NEW_MAX_ITEM_SIZE: usize>(self) -> Receiver<T, Codec, NEW_MAX_ITEM_SIZE> {
        Receiver::new(self.inner.set_max_item_size())
    }

    /// The maximum item size of the remote sender.
    ///
    /// If this is larger than [max_item_size](Self::max_item_size) sending of oversized
    /// items will succeed but receiving will fail with a
    /// [MaxItemSizeExceeded error](base::RecvError::MaxItemSizeExceeded).
    pub fn remote_max_item_size(&self) -> Option<usize> {
        self.inner.remote_max_item_size()
    }
}

impl<T, Codec, const MAX_ITEM_SIZE: usize> Future for Receiver<T, Codec, MAX_ITEM_SIZE>
where
    T: DeserializeOwned + Send + 'static,
    Codec: codec::Codec,
{
    type Output = Result<T, RecvError>;

    /// Receives the value transmitted by the sender.
    fn poll(self: Pin<&mut Self>, cx: &mut Context) -> Poll<Self::Output> {
        let this = Pin::into_inner(self);
        if this.terminated {
            return Poll::Ready(Err(RecvError::Closed));
        }

        let res = ready!(this.inner.poll_recv(cx));
        this.terminated = true;
        match res {
            Ok(Some(v)) => Poll::Ready(Ok(v)),
            Ok(None) => Poll::Ready(Err(RecvError::Closed)),
            Err(err) => Poll::Ready(Err(err.into())),
        }
    }
}

impl<T, Codec, const MAX_ITEM_SIZE: usize> FusedFuture for Receiver<T, Codec, MAX_ITEM_SIZE>
where
    T: DeserializeOwned + Send + 'static,
    Codec: codec::Codec,
{
    fn is_terminated(&self) -> bool {
        self.terminated
    }
}

crate::util::explicit_auto_traits! {
    Receiver[T, Codec, MAX_ITEM_SIZE];
    Send: [T: Send, Codec: Send, const MAX_ITEM_SIZE: usize];
    Sync: [T: Send, Codec: Sync, const MAX_ITEM_SIZE: usize];
    fields: { inner, terminated }
}
