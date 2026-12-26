//! Lazy transmission of binary data.
//!
//! This allows an endpoint to optionally request the transmission of binary data.
//! For example, a client may only be interested sometimes in some data or it
//! wants to know the size of the data before receiving it.
//! By wrapping the binary data in a [LazyBlob], the client can query its size by
//! [LazyBlob::len] and request transfer by calling [LazyBlob::get].
//!
//! When sent over a remote channel, transmission is performed over a [chmux] binary
//! channel without the overhead of a [codec], and takes place in chunks so that other
//! channels are not blocked when transferring a large amount of binary data.
//! When used locally (without sending over a remote channel), no copying occurs and
//! the data is transferred directly.
//!
//! A [LazyBlob] can be forwarded over multiple remote endpoints.
//! The size of the binary data is limited by [usize::MAX].
//!
//! # Security
//!
//! When dealing with untrusted clients, always check the size of the binary data using
//! [LazyBlob::len] before requesting it with [LazyBlob::get] to avoid denial of service
//! attacks by memory exhaustion.
//! The declared length originates from the remote peer and should be validated against
//! an application-specific maximum before fetching the data.
//!
//! # Example
//!
//! In the following example the client sends a message to the server.
//! The value of the field `binary` is not initially transmitted, only its length.
//! The server checks the length and then retrieves the binary data.
//!
//! ```
//! use remoc::prelude::*;
//! use remoc::robj::lazy_blob::LazyBlob;
//!
//! #[derive(Debug, serde::Serialize, serde::Deserialize)]
//! struct Msg {
//!     data: u32,
//!     binary: LazyBlob,
//! }
//!
//! // This would be run on the client.
//! async fn client(mut tx: rch::base::Sender<Msg>) {
//!     let binary = vec![64; 1_000_000];
//!     let msg = Msg { data: 123, binary: LazyBlob::new(binary.into()) };
//!     tx.send(msg).await.unwrap();
//! }
//!
//! // This would be run on the server.
//! async fn server(mut rx: rch::base::Receiver<Msg>) {
//!     let msg = rx.recv().await.unwrap().unwrap();
//!     assert_eq!(msg.data, 123);
//!     assert_eq!(msg.binary.len().unwrap(), 1_000_000);
//!
//!     let binary = msg.binary.get().await.unwrap();
//!     assert_eq!(Vec::from(binary), vec![64; 1_000_000]);
//! }
//! # tokio_test::block_on(remoc::doctest::client_server(client, server));
//! ```
//!

use bytes::Bytes;
use futures::{
    FutureExt, future,
    future::{BoxFuture, MaybeDone},
};
use serde::{Deserialize, Serialize};
use std::{
    convert::TryFrom,
    fmt,
    marker::PhantomData,
    pin::Pin,
    sync::{Arc, LazyLock},
};
use tokio::sync::Mutex;
use tracing::Instrument;

use crate::{
    chmux::{self, DataBuf},
    codec,
    rch::{ConnectError, mpsc},
};

mod fw_bin;

/// The size of the binary data exceeds [usize::MAX] on this platform.
#[derive(Debug, Clone)]
pub struct UsizeExceeded(pub u64);

impl fmt::Display for UsizeExceeded {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "binary data ({} bytes) exceeds maximum array size", self.0)
    }
}

impl std::error::Error for UsizeExceeded {}

/// An error occurred fetching the binary data from the remote endpoint.
#[derive(Debug, Clone)]
pub enum FetchError {
    /// The provider has been dropped.
    Dropped,
    /// The size of the binary data exceeds [usize::MAX] on this platform.
    Size(UsizeExceeded),
    /// Receiving the binary data from the remote endpoint failed.
    Receive(chmux::RecvError),
    /// Opening the channel used to transfer the data failed; see [`ConnectError`].
    Connect(ConnectError),
}

impl From<UsizeExceeded> for FetchError {
    fn from(err: UsizeExceeded) -> Self {
        Self::Size(err)
    }
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Dropped => write!(f, "provider was dropped"),
            Self::Size(err) => write!(f, "{err}"),
            Self::Receive(err) => write!(f, "receive error: {}", err),
            Self::Connect(err) => write!(f, "connect error: {}", err),
        }
    }
}

impl std::error::Error for FetchError {}

/// Holds the data for a [LazyBlob].
///
/// Dropping the provider will stop making the data available for remote fetching.
pub struct Provider {
    keep_tx: Option<tokio::sync::oneshot::Sender<()>>,
}

impl fmt::Debug for Provider {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("Provider").finish()
    }
}

impl Provider {
    /// Keeps the provider alive until it is not required anymore.
    ///
    /// This consumes the provider. The data remains available until every
    /// associated [`LazyBlob`] has fetched it or been dropped.
    pub fn keep(mut self) {
        let _ = self.keep_tx.take().unwrap().send(());
    }

    /// Waits until the provider can be safely dropped.
    ///
    /// This is the case when all associated [LazyBlob]s requested
    /// and received the data or have been dropped.
    pub async fn done(&mut self) {
        self.keep_tx.as_mut().unwrap().closed().await
    }
}

impl Drop for Provider {
    fn drop(&mut self) {
        // empty
    }
}

type RequestSender<Codec> = mpsc::Sender<fw_bin::Sender, Codec, 1>;

/// All local clones share a single request channel until the data arrives.
#[derive(Clone)]
enum Source {
    // Apply the wire codec when taking a sender out of the shared state.
    Provider(RequestSender<()>),
    Cached(Arc<DataBuf>),
}

#[derive(Clone)]
struct Request<Codec> {
    source: Arc<std::sync::Mutex<Source>>,
    _codec: PhantomData<Codec>,
}

impl<Codec: codec::Codec> Request<Codec> {
    fn new(tx: RequestSender<Codec>) -> Self {
        Self { source: Arc::new(std::sync::Mutex::new(Source::Provider(tx.set_codec()))), _codec: PhantomData }
    }

    fn sender(&self) -> RequestSender<Codec> {
        let source = self.source.lock().unwrap().clone();
        match source {
            Source::Provider(tx) => tx.set_codec(),
            // Forwarding a fetched blob no longer depends on the original provider.
            Source::Cached(data) => {
                let (tx, provider) = LazyBlob::<Codec>::provide(move || Arc::unwrap_or_clone(data).into());
                provider.keep();
                tx
            }
        }
    }
}

impl<Codec: codec::Codec> Serialize for Request<Codec> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.sender().serialize(serializer)
    }
}

impl<'de, Codec: codec::Codec> Deserialize<'de> for Request<Codec> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        RequestSender::deserialize(deserializer).map(Self::new)
    }
}

type FetchTask = Pin<Box<MaybeDone<BoxFuture<'static, Result<Arc<DataBuf>, FetchError>>>>>;

/// Lazily transferred binary data. 🐡💤
///
/// Allows efficient transmission of large binary data on-demand.
///
/// See [module-level documentation](self) for details.
#[derive(Clone)]
pub struct LazyBlob<Codec = codec::Default> {
    req_tx: Request<Codec>,
    len: u64,
    fetch_task: Arc<Mutex<Option<FetchTask>>>,
}

impl<Codec> fmt::Debug for LazyBlob<Codec> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("LazyBlob").field("len", &self.len).finish()
    }
}

crate::versioned::compact::impl_struct! {
    LazyBlob<Codec>,
    fields {
        req_tx: Request<Codec> => "_0",
        len: u64 => "_1",
    }
    default { fetch_task }
    where Codec: codec::Codec
}

impl<Codec> LazyBlob<Codec>
where
    Codec: codec::Codec,
{
    /// Create a new LazyBlob with the specified data.
    ///
    /// The length of the data must not exceed [usize::MAX] on both the sender
    /// and receiver side.
    pub fn new(data: Bytes) -> Self {
        let (lazy_blob, provider) = Self::provided(data);
        provider.keep();
        lazy_blob
    }

    /// Create a new LazyBlob with the specified data and return it together with
    /// its provider.
    pub fn provided(data: Bytes) -> (Self, Provider) {
        let len = data.len() as _;
        let (req_tx, provider) = Self::provide(move || data);
        (Self { req_tx: Request::new(req_tx), len, fetch_task: Default::default() }, provider)
    }

    fn provide(data: impl FnOnce() -> Bytes + Send + 'static) -> (RequestSender<Codec>, Provider) {
        // Join cached chunks only if the next endpoint actually requests the data.
        let data = LazyLock::new(data);
        let (keep_tx, keep_rx) = tokio::sync::oneshot::channel();
        let (req_tx, req_rx) = mpsc::with_local_buffer(1);
        let req_tx = req_tx.set_buffer();
        let mut req_rx = req_rx.set_buffer::<1>();

        wokio::spawn(
            async move {
                let do_send = async move {
                    loop {
                        let fw_tx: fw_bin::Sender = match req_rx.recv().await {
                            Ok(Some(fw_tx)) => fw_tx,
                            Ok(None) => break,
                            Err(err) if err.is_disconnected() => break,
                            Err(_) => continue,
                        };

                        let data = data.clone();
                        wokio::spawn(
                            async move {
                                match fw_tx.into_inner() {
                                    Some(fw_bin::InnerSender::Local(tx)) => {
                                        let _ = tx.send(data);
                                    }
                                    Some(fw_bin::InnerSender::Remote(bin_tx)) => {
                                        let Ok(mut tx) = bin_tx.into_inner().await else { return };
                                        let _ = tx.send(data).await;
                                    }
                                    None => (),
                                }
                            }
                            .in_current_span(),
                        );
                    }
                };

                tokio::select! {
                    biased;
                    Err(_) = keep_rx => (),
                    () = do_send => (),
                }
            }
            .instrument(crate::util::task_span!(::tracing::Level::TRACE, "lazy_blob_provider")),
        );

        (req_tx, Provider { keep_tx: Some(keep_tx) })
    }

    /// Returns true if the binary data has zero length.
    pub fn is_empty(&self) -> bool {
        matches!(self.len(), Ok(0))
    }

    /// Returns the length of the binary data.
    ///
    /// This will not fetch the data.
    pub fn len(&self) -> Result<usize, UsizeExceeded> {
        usize::try_from(self.len).map_err(|_| UsizeExceeded(self.len))
    }

    /// Fetches and caches the binary data from the provider.
    async fn fetch(&self) -> Result<Arc<DataBuf>, FetchError> {
        let mut fetch_task = self.fetch_task.lock().await;

        if fetch_task.is_none() {
            let req_tx = self.req_tx.clone();
            let len = self.len()?;
            *fetch_task = Some(Box::pin(future::maybe_done(
                async move {
                    let (fw_tx, fw_rx) = fw_bin::channel();
                    let _ = req_tx.sender().send(fw_tx).await;
                    let data = match fw_rx.into_inner().await {
                        Some(fw_bin::InnerReceiver::Local(data)) => Ok(data.into()),
                        Some(fw_bin::InnerReceiver::Remote(bin_rx)) => {
                            let mut rx = bin_rx.into_inner().await.map_err(FetchError::Connect)?;
                            rx.set_max_data_size(len);
                            rx.recv().await.map_err(FetchError::Receive)?.ok_or(FetchError::Dropped)
                        }
                        None => Err(FetchError::Dropped),
                    }?;
                    // Release the upstream sender only once we have received the entire blob.
                    let data = Arc::new(data);
                    *req_tx.source.lock().unwrap() = Source::Cached(data.clone());
                    Ok(data)
                }
                .boxed(),
            )));
        }

        let task = fetch_task.as_mut().unwrap();
        task.as_mut().await;
        task.as_mut().output_mut().unwrap().clone()
    }

    /// Returns a shared reference to the binary data.
    ///
    /// The binary data is fetched when this function is first called and
    /// then cached locally.
    pub async fn get(&self) -> Result<DataBuf, FetchError> {
        Ok((*self.fetch().await?).clone())
    }

    /// Returns the binary data.
    ///
    /// The binary data is fetched when not already cached by a previous
    /// call to [get](Self::get).
    pub async fn into_inner(self) -> Result<DataBuf, FetchError> {
        let data = self.fetch().await?;
        drop(self);
        Ok(Arc::unwrap_or_clone(data))
    }
}

crate::util::explicit_auto_traits! {
    LazyBlob[Codec];
    Send: [Codec: Send];
    Sync: [Codec: Sync];
    fields: { req_tx, len, fetch_task }
}
