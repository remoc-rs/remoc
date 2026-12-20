use futures::{Future, FutureExt, ready};
use std::{
    clone::Clone,
    error::Error,
    fmt,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
};
use tokio::sync::{mpsc, oneshot};
use wokio::task::JoinHandle;

use super::{
    any_storage::AnyStorage,
    port_allocator::{ConnectReq, PortAllocator, PortReq, PortsExhausted},
    receiver::Receiver,
    sender::Sender,
};

/// An error returned when a multiplexed channel cannot be opened.
///
/// Most applications encounter this type through a higher-level channel error.
/// Port and pending-request limits are configured resource limits; rejection
/// indicates that the requested service was not accepted by the remote endpoint.
#[derive(Debug, Clone)]
pub enum ConnectError {
    /// No local port is currently available for the new channel.
    LocalPortsExhausted,
    /// The remote endpoint reported that no port is available.
    RemotePortsExhausted,
    /// The configured limit for pending connection requests was reached.
    TooManyPendingConnectReqs,
    /// The remote listener rejected the requested channel.
    Rejected,
    /// The underlying Remoc connection terminated.
    ChMux,
}

#[cfg(feature = "serde")]
crate::versioned::compact::impl_enum! {
    ConnectError,
    variants {
        LocalPortsExhausted => "_0",
        RemotePortsExhausted => "_1",
        TooManyPendingConnectReqs => "_2",
        Rejected => "_3",
        ChMux => "_4",
    }
}

impl fmt::Display for ConnectError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::LocalPortsExhausted => write!(f, "all local ports are in use"),
            Self::RemotePortsExhausted => write!(f, "all remote ports are in use"),
            Self::TooManyPendingConnectReqs => write!(f, "too many connection requests are pending"),
            Self::Rejected => write!(f, "connection has been rejected by server"),
            Self::ChMux => write!(f, "remoc connection terminated"),
        }
    }
}

impl Error for ConnectError {}

impl From<PortsExhausted> for ConnectError {
    fn from(_: PortsExhausted) -> Self {
        ConnectError::LocalPortsExhausted
    }
}

impl From<ConnectError> for std::io::Error {
    fn from(err: ConnectError) -> Self {
        use std::io::ErrorKind;
        match err {
            ConnectError::LocalPortsExhausted => Self::new(ErrorKind::AddrInUse, err),
            ConnectError::RemotePortsExhausted => Self::new(ErrorKind::AddrInUse, err),
            ConnectError::TooManyPendingConnectReqs => Self::new(ErrorKind::AddrInUse, err),
            ConnectError::Rejected => Self::new(ErrorKind::ConnectionRefused, err),
            ConnectError::ChMux => Self::new(ErrorKind::ConnectionReset, err),
        }
    }
}

/// Connection to remote service request to local multiplexer.
#[derive(Debug)]
pub(super) struct ClientReq {
    /// Port request.
    pub port_req: PortReq,
    /// Notification that request has been queued for sending.
    pub sent_tx: oneshot::Sender<()>,
    /// Response channel sender.
    pub response_tx: oneshot::Sender<ConnectRsp>,
}

/// Connection to remote service response from local multiplexer.
#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
pub(super) enum ConnectRsp {
    /// Connection accepted or pre-connected and channel opened.
    Accepted(Sender, Receiver),
    /// Connection was rejected.
    Rejected {
        /// Remote endpoint had not ports available.
        no_ports: bool,
    },
}

/// Pre-connection state.
#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
pub(super) enum PreConnectState {
    /// Port is pre-connected and no accept/reject response has yet been
    /// received from the remote endpoint.
    PreConnected,
    /// Connection accepted.
    Accepted,
    /// Connection was rejected.
    Rejected {
        /// Remote endpoint had not ports available.
        no_ports: bool,
    },
}

impl PreConnectState {
    /// Whether the accept/reject response has been received.
    pub fn is_decided(&self) -> bool {
        !matches!(self, Self::PreConnected)
    }

    /// Whether the connection has been rejected.
    pub fn is_rejected(&self) -> bool {
        matches!(self, Self::Rejected { .. })
    }
}

/// An outstanding connection request.
///
/// Await it to obtain the result of the connection request.
pub struct Connect {
    pub(crate) sent_rx: Option<oneshot::Receiver<()>>,
    pub(crate) response: JoinHandle<Result<(Sender, Receiver), ConnectError>>,
}

impl fmt::Debug for Connect {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("Connect").finish()
    }
}

impl Connect {
    /// Returns once the connect request has been sent.
    ///
    /// It is guaranteed that the connect request will be made available via
    /// the [Listener](super::Listener) at the remote endpoint before messages
    /// sent on any port after this function returns will arrive.
    ///
    /// This will also return when the multiplexer has been terminated.
    pub async fn sent(&mut self) {
        if let Some(sent_rx) = &mut self.sent_rx {
            let _ = sent_rx.await;
            self.sent_rx = None;
        }
    }
}

impl Future for Connect {
    type Output = Result<(Sender, Receiver), ConnectError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context) -> Poll<Self::Output> {
        let result = ready!(Pin::into_inner(self).response.poll_unpin(cx));
        Poll::Ready(result.map_err(|_| ConnectError::ChMux)?)
    }
}

/// Multiplexer client.
///
/// Use to request a new port for sending and receiving.
/// This can be cloned to make simultaneous requests.
#[derive(Clone)]
pub struct Client {
    tx: mpsc::UnboundedSender<ClientReq>,
    port_allocator: PortAllocator,
    listener_dropped: Arc<AtomicBool>,
    terminate_tx: mpsc::UnboundedSender<()>,
    storage: AnyStorage,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("Client").field("port_allocator", &self.port_allocator).finish()
    }
}

impl Client {
    pub(super) fn new(
        tx: mpsc::UnboundedSender<ClientReq>, port_allocator: PortAllocator, listener_dropped: Arc<AtomicBool>,
        terminate_tx: mpsc::UnboundedSender<()>, storage: AnyStorage,
    ) -> Client {
        Client { tx, port_allocator, listener_dropped, terminate_tx, storage }
    }

    /// Returns the arbitrary data storage of the channel multiplexer.
    pub fn storage(&self) -> AnyStorage {
        self.storage.clone()
    }

    /// Obtains the port allocator.
    pub fn port_allocator(&self) -> PortAllocator {
        self.port_allocator.clone()
    }

    /// Allocates a port connection request.
    ///
    /// The returned [`ConnectReq`] reserves a local port number and can be
    /// configured before it is passed to [`connect`](Self::connect).
    /// This fails when all local port numbers are in use.
    pub fn connect_req(&self) -> Result<ConnectReq, PortsExhausted> {
        self.port_allocator.connect_req()
    }

    /// Connects the specified port connection request to the remote endpoint.
    ///
    /// This returns a [Connect] that must be awaited to obtain the result.
    pub fn connect(&self, connect_req: ConnectReq) -> Connect {
        let port_allocator = self.port_allocator.clone();
        let tx = self.tx.clone();
        let (sent_tx, sent_rx) = oneshot::channel();
        let listener_dropped = self.listener_dropped.clone();

        let response = wokio::spawn(async move {
            if listener_dropped.load(Ordering::Relaxed) {
                return Err(ConnectError::Rejected);
            }

            let port_req = connect_req.into_port_req().await?;

            // Obtain credit for connection request.
            // Not necessary when port will be pre-connected, because then request already
            // carries a connection request credit.
            let _connect_credit = if port_req.opts.pre_connect_credit.is_some() {
                None
            } else {
                Some(if port_req.opts.wait {
                    port_allocator
                        .connect_req_credit()
                        .await
                        .map_err(|_| ConnectError::TooManyPendingConnectReqs)?
                } else {
                    port_allocator.try_connect_req_credit().ok_or(ConnectError::TooManyPendingConnectReqs)?
                })
            };

            // Build and send request.
            let (response_tx, response_rx) = oneshot::channel();
            let req = ClientReq { port_req, sent_tx, response_tx };
            let _ = tx.send(req);

            // Process response.
            match response_rx.await {
                Ok(ConnectRsp::Accepted(sender, receiver)) => Ok((sender, receiver)),
                Ok(ConnectRsp::Rejected { no_ports }) => {
                    if no_ports {
                        Err(ConnectError::RemotePortsExhausted)
                    } else {
                        Err(ConnectError::Rejected)
                    }
                }
                Err(_) => {
                    if listener_dropped.load(Ordering::Relaxed) {
                        Err(ConnectError::Rejected)
                    } else {
                        Err(ConnectError::ChMux)
                    }
                }
            }
        });

        Connect { sent_rx: Some(sent_rx), response }
    }

    /// Connects to a newly allocated remote port from a newly allocated local port.
    ///
    /// This function waits until a local and remote port become available. When
    /// possible, it provisionally opens the port so data can be sent while the
    /// remote listener's acceptance is still pending; see
    /// [`ConnectReq::try_pre_connect`].
    pub async fn connect_port(&self) -> Result<(Sender, Receiver), ConnectError> {
        let req = self.connect_req().map_err(|_| ConnectError::LocalPortsExhausted)?;
        self.connect(req.try_pre_connect()).await
    }

    /// Terminates the multiplexer, forcibly closing all open ports.
    ///
    /// This also prevents new ports from being opened. Existing senders,
    /// receivers, and listeners subsequently observe termination.
    pub fn terminate(&self) {
        let _ = self.terminate_tx.send(());
    }
}
