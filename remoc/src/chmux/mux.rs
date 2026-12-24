use bytes::Bytes;
use futures::{
    Future, FutureExt, future, pin_mut,
    sink::{Sink, SinkExt},
    stream::{Stream, StreamExt},
};
use std::{
    collections::{BTreeSet, HashMap, VecDeque, hash_map::Entry},
    convert::TryFrom,
    error::Error,
    fmt,
    marker::PhantomData,
    mem::{self, size_of},
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    sync::{
        mpsc::{self, Permit},
        oneshot, watch,
    },
    try_join,
};
use tokio_util::sync::ReusableBoxFuture;

use super::{
    AnyStorage, Cfg, ChMuxError, LegacyCreditAccounting, PROTOCOL_VERSION,
    client::{Client, ClientReq, ConnectRsp, PreConnectState},
    credit::{
        CreditPool, CreditProvider, CreditUser, GlobalCreditMonitor, ITEM_CREDITS, MixedCreditUser,
        PortCreditMonitor, ReceiverAlive, UsedGlobalCredit, credit_send_pair, port_credit_monitor,
    },
    listener::{Listener, PreConnected, RemoteConnectMsg, Request},
    msg::{DataCredits, ExchangedCfg, GlobalCredits, MultiplexMsg, PortDataItem},
    port_allocator::{
        AllocatedLocalPort, AllocatedSidePort, ConnectReqCredit, PortAllocator, PortReq, PortReqOpts,
        RemotePortRequests, ReservedPort, SidePort,
    },
    receiver::{PortReceiveMsg, ReceivedData, ReceivedPortRequests, Receiver},
    sender::Sender,
    sizer::{BufferSizer, DummySizer, GlobalCreditsReport},
};
use wokio::time::{sleep, timeout};

/// Multiplexer protocol error.
fn protocol_err<SinkError, StreamError>(msg: impl AsRef<str>) -> super::ChMuxError<SinkError, StreamError> {
    super::ChMuxError::Protocol(msg.as_ref().to_string())
}

/// Returns an already released drop barrier for a [ChMux::create_port].
fn no_drop_barrier() -> oneshot::Receiver<()> {
    oneshot::channel().1
}

/// Port state.
#[derive(Debug)]
enum PortState {
    /// OpenPort request has been initiated locally and is waiting for reply
    /// from remote endpoint.
    Connecting {
        /// Allocated local port number.
        port: AllocatedLocalPort,
        /// Channel for providing the response to the local requester.
        response_tx: oneshot::Sender<ConnectRsp>,
    },
    /// Port is connected.
    Connected {
        /// Allocated local or remote port number.
        _port: AllocatedSidePort,
        /// Remote port.
        remote_port: SidePort,
        /// Credit provider for sending.
        /// Initially present, None when Hangup message has been received.
        sender_credit_provider: CreditProvider,
        /// Receive queue.
        receiver_tx_data: Option<mpsc::UnboundedSender<PortReceiveMsg>>,
        /// Channel-specific credit monitor for received data.
        receiver_credit_monitor: PortCreditMonitor,
        /// Local receiver has been closed and ReceiveClose message has been sent to remote endpoint.
        receiver_closed: bool,
        /// Local receiver has been dropped and ReceiveFinish message has been sent to remote endpoint,
        /// thus no more port credits can be returned.
        receiver_dropped: bool,
        /// Sender has been dropped and SendFinish message has been sent to remote endpoint,
        /// thus no more data can be sent from this port to the remote endpoint.
        sender_dropped: bool,
        /// Remote receiver has been closed, thus no more data should be sent to remote port.
        remote_receiver_closed: Arc<AtomicBool>,
        /// Notification senders for when remote receiver has been closed.
        remote_receiver_closed_notify: Arc<std::sync::Mutex<Option<Vec<oneshot::Sender<()>>>>>,
        /// Remote receiver has been dropped, thus no more sent data will be processed and
        /// no port credits will be returned.
        remote_receiver_dropped: bool,
        /// Queue for delivering processed reports from remote endpoint.
        report_processed: VecDeque<oneshot::Sender<()>>,
        /// Accept/reject response for pre-connected ports.
        pre_connected_tx: Option<watch::Sender<PreConnectState>>,
        /// Credit for pre-connecting port, that is held until a accept/reject response
        /// has been received.
        pre_connect_credit: Option<ConnectReqCredit>,
        /// The port is pre-connected and its request has not been passed to the transport yet.
        ///
        /// Until then high priority messages would overtake the request and reach the
        /// remote endpoint before it knows the port.
        pre_connect_unsent: bool,
    },
}

/// Event from a port to the multiplexer event loop.
#[derive(custom_debug::Debug)]
pub(super) enum PortEvt {
    /// Connection has been accepted.
    Accepted {
        /// Allocated local port.
        local_port: AllocatedSidePort,
        /// Remote port.
        remote_port: u32,
        /// Reply with port sender and receiver.
        port_tx: oneshot::Sender<(Sender, Receiver)>,
    },
    /// Pre-connected connection has been accepted.
    AcceptedAfterPreConnect {
        /// Remote port.
        remote_port: u32,
        /// Reserved port for pre-connect pool.
        reserved_port: ReservedPort,
        /// Notified when the acceptance has been enqueued for sending.
        sent_tx: oneshot::Sender<()>,
    },
    /// Connection was rejected.
    Rejected {
        /// Remote port.
        remote_port: u32,
        /// True if rejection due to no ports available.
        no_ports: bool,
        /// Reserved port for pre-connect pool, if this was a pre-connected request.
        reserved_port: Option<ReservedPort>,
        /// Notified when the rejection has been enqueued for sending.
        sent_tx: oneshot::Sender<()>,
    },
    /// Tentatively accepted connection was confirmed.
    ///
    /// This sends no message, but must be processed after the tentative acceptance.
    ConfirmedAfterAccept {
        /// Remote port.
        remote_port: u32,
        /// Notified when processed, i.e. after the tentative acceptance has been
        /// enqueued for sending.
        sent_tx: oneshot::Sender<()>,
    },
    /// Tentatively accepted connection was rejected afterwards.
    RejectedAfterAccept {
        /// Remote port.
        remote_port: u32,
        /// True if rejection due to no ports available.
        no_ports: bool,
        /// Notified when the rejection has been enqueued for sending.
        sent_tx: oneshot::Sender<()>,
    },
    /// Send message with content.
    SendData {
        /// Remote port that will receive data.
        remote_port: SidePort,
        /// Data to send.
        #[debug(with = crate::util::dbg_bytes)]
        data: Bytes,
        /// First chunk of data.
        first: bool,
        /// Last chunk of data.
        last: bool,
        /// Credits used for data.
        credits: DataCredits,
    },
    /// Send ports.
    SendPorts {
        /// Remote port that will receive ports.
        remote_port: SidePort,
        /// First chunk of ports.
        first: bool,
        /// Last chunk of ports.
        last: bool,
        /// Ports to send, together with response channel.
        ports: Vec<(PortReq, oneshot::Sender<ConnectRsp>)>,
    },
    /// Flush send queue.
    Flush {
        /// Notification of flush completion.
        flushed_tx: oneshot::Sender<()>,
    },
    /// Request report when data has been processed up to this message.
    RequestReceivedReport {
        /// Local port that requests the report.
        local_port: SidePort,
        /// Reply when report has been received.
        processed_tx: oneshot::Sender<()>,
    },
    /// Report that data was processed up to this message.
    ReceivedReport {
        /// Remote port that will receive the report.
        remote_port: SidePort,
        /// The report is only sent while the receiver is alive.
        alive: ReceiverAlive,
    },
    /// Change whether global credit usage is allowed.
    ChangeGlobalCreditUsage {
        /// Remote port.
        remote_port: SidePort,
        /// Whether global credit usage is allowed.
        allow: bool,
        /// The change is only sent while the receiver is alive.
        alive: ReceiverAlive,
    },
    /// Return port-specific flow control credits.
    ReturnCredits {
        /// Remote port that will receive credits.
        remote_port: SidePort,
        /// Number of credits in bytes.
        credits: u32,
        /// The credits are only returned while the receiver is alive.
        alive: ReceiverAlive,
    },
    /// Sender has been dropped.
    SenderDropped {
        /// Local port.
        local_port: SidePort,
    },
    /// Receiver has been closed, i.e. remote endpoint should stop sending messages on this channel.
    ReceiverClosed {
        /// Local port.
        local_port: SidePort,
    },
    /// Receiver has been dropped.
    ReceiverDropped {
        /// Local port.
        local_port: SidePort,
    },
}

// Global event.
#[derive(Debug)]
enum GlobalEvt {
    /// Connect request from local client.
    ConnectReq(ClientReq),
    /// All local clients have been dropped.
    AllClientsDropped,
    /// Local listener has been dropped.
    ListenerDropped,
    /// Event from an open port.
    Port(PortEvt),
    /// Return global flow control credits.
    ReturnGlobalCredits(GlobalCredits),
    /// Send global credits report.
    GlobalCreditsReport(GlobalCreditsReport),
    /// Send Goodbye message.
    SendGoodbye,
}

/// Message with optionally associated data.
#[derive(custom_debug::Debug)]
struct TransportMsg {
    /// Message.
    msg: MultiplexMsg,
    /// Data chunk, if message is data message.
    #[debug(with = crate::util::dbg_option_bytes)]
    data: Option<Bytes>,
}

impl TransportMsg {
    /// Message only.
    fn new(msg: MultiplexMsg) -> Self {
        assert!(!matches!(&msg, &MultiplexMsg::Data { .. }), "MultiplexMsg::Data with missing data");
        Self { msg, data: None }
    }

    /// Message with data.
    fn with_data(msg: MultiplexMsg, data: Bytes) -> Self {
        assert!(matches!(&msg, &MultiplexMsg::Data { .. }), "MultiplexMsg with unexpected data");
        Self { msg, data: Some(data) }
    }
}

/// Event reported to the multiplexer event loop once a message has been passed to the transport.
///
/// From then on no other message can overtake that message.
#[derive(Debug)]
enum SentEvt {
    /// The request of a pre-connected port has been sent.
    PreConnect {
        /// Local port.
        local_port: SidePort,
    },
}

/// Request to message sender.
#[derive(Debug)]
enum SendReq {
    /// Send message.
    Feed {
        /// Message.
        msg: TransportMsg,
        /// Events to report once the message has been passed to the transport.
        sent_evts: Vec<SentEvt>,
    },
    /// Flush send queue.
    Flush(Option<oneshot::Sender<()>>),
}

impl SendReq {
    /// Send message.
    fn feed(msg: TransportMsg) -> Self {
        Self::Feed { msg, sent_evts: Vec::new() }
    }
}

/// Channel multiplexer.
#[must_use = "You must call run() on the ChMux object for the connection to work."]
pub struct ChMux<TransportSink, TransportStream> {
    /// Our configuration.
    local_cfg: Arc<Cfg>,
    /// Remote configuration.
    remote_cfg: Arc<ExchangedCfg>,
    /// Remote protocol version.
    remote_protocol_version: u8,
    /// Channel for connection requests from local client.
    connect_rx: Option<mpsc::UnboundedReceiver<ClientReq>>,
    /// Channels for connection requests from remote endpoint with wait set and not set.
    listen_tx: Option<(mpsc::Sender<RemoteConnectMsg>, mpsc::Sender<RemoteConnectMsg>)>,
    /// Port allocator.
    port_allocator: PortAllocator,
    /// Open ports, either opened locally or by remote endpoint.
    ports: HashMap<SidePort, PortState>,
    /// Outstanding requests by the remote endpoint for connecting ports.
    remote_port_requests: RemotePortRequests,
    /// Sender from channels to event loop.
    channel_tx: mpsc::Sender<PortEvt>,
    /// Channel receiver of event loop.
    channel_rx: Option<mpsc::Receiver<PortEvt>>,
    /// High-priority sender from channels to event loop.
    high_priority_channel_tx: mpsc::Sender<PortEvt>,
    /// High-priority channel receiver of event loop.
    high_priority_channel_rx: Option<mpsc::Receiver<PortEvt>>,
    /// Force termination request.
    terminate_rx: Option<mpsc::UnboundedReceiver<()>>,
    /// All user clients have been dropped.
    all_clients_dropped: bool,
    /// Remote client has been dropped.
    remote_client_dropped: bool,
    /// Remote listener has been dropped.
    remote_listener_dropped: Arc<AtomicBool>,
    /// Goodbye message has been sent.
    goodbye_sent: bool,
    /// Goodbye message has been received.
    goodbye_received: bool,
    /// Transport sender.
    transport_sink: Option<TransportSink>,
    /// Transport receiver.
    transport_stream: Option<TransportStream>,
    /// Storage.
    storage: AnyStorage,
    /// Global send credit provider.
    send_credit_provider: Option<CreditProvider>,
    /// Global send credit user.
    send_credit_user: Arc<Option<CreditUser>>,
    /// Global send credit report queued for sending.
    send_credit_report: Option<GlobalCreditsReport>,
    /// Sizer that manages receive buffer size.
    receive_buffer_sizer: Box<dyn BufferSizer>,
    /// Global receive credit monitor.
    receive_credit_monitor: Arc<GlobalCreditMonitor>,
    /// Last received global send credit report from remote endpoint.
    remote_credits_report: GlobalCreditsReport,
    /// Ports that may need to tell the remote endpoint to stop using global credits.
    outstanding_inhibit_global_credit_usage_ports: BTreeSet<SidePort>,
    /// Port pool for handling pre-connected open port requests.
    pre_connect_port_pool: VecDeque<ReservedPort>,
    /// Credits each item sent to the remote endpoint costs in addition to its size,
    /// 0 if item credits are not in effect.
    send_item_credits: u32,
    /// Credits each item received from the remote endpoint costs in addition to its size,
    /// 0 if item credits are not in effect.
    receive_item_credits: u32,
}

impl<TransportSink, TransportStream> fmt::Debug for ChMux<TransportSink, TransportStream> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("ChMux")
            .field("local_cfg", &*self.local_cfg)
            .field("remote_cfg", &self.remote_cfg)
            .field("local_protocol_version", &PROTOCOL_VERSION)
            .field("remote_protocol_version", &self.remote_protocol_version)
            .finish()
    }
}

impl<TransportSink, TransportSinkError, TransportStream, TransportStreamError>
    ChMux<TransportSink, TransportStream>
where
    TransportSink: Sink<Bytes, Error = TransportSinkError> + Unpin,
    TransportSinkError: Error + Send + Sync + 'static,
    TransportStream: Stream<Item = Result<Bytes, TransportStreamError>> + Unpin,
    TransportStreamError: Error + Send + Sync + 'static,
{
    /// Creates a new multiplexer.
    ///
    /// After creation use the `run` method of the multiplexer to launch the dispatch task.
    ///
    /// # Panics
    /// Panics if specified configuration does not obey limits documented in [Cfg].
    #[tracing::instrument(level = "trace", skip_all, fields(cfg))]
    pub async fn new(
        mut cfg: Cfg, mut transport_sink: TransportSink, mut transport_stream: TransportStream,
    ) -> Result<(Self, Client, Listener), ChMuxError<TransportSinkError, TransportStreamError>> {
        // Check configuration.
        cfg.check();

        // Obtain shared receive buffer handle.
        let dummy_sizer = DummySizer::new(&cfg.shared_receive_buffer);
        let mut receive_buffer_sizer = mem::replace(&mut cfg.shared_receive_buffer, dummy_sizer);
        let receive_credit_monitor = GlobalCreditMonitor::new(receive_buffer_sizer.initial());
        let initial_global_credits = receive_credit_monitor.total();
        let remote_credits_report = GlobalCreditsReport::initial(initial_global_credits);

        // Say hello to remote endpoint and exchange configurations.
        let exchanged_cfg = ExchangedCfg::new(&cfg, initial_global_credits);
        let fut = Self::exchange_hello(
            exchanged_cfg,
            cfg.acknowledged_handshake,
            &mut transport_sink,
            &mut transport_stream,
        );
        let (remote_protocol_version, remote_cfg) = match cfg.connection_timeout {
            Some(dur) => timeout(dur, fut).await.map_err(|_| ChMuxError::Timeout)??,
            None => fut.await?,
        };

        // Item credits are in effect if both endpoints support them.
        let (send_item_credits, receive_item_credits) = match remote_cfg.item_credits {
            Some(remote) if cfg.capabilities.item_credits => (remote.get(), ITEM_CREDITS),
            _ if cfg.legacy_credit_accounting == LegacyCreditAccounting::Refuse => {
                return Err(ChMuxError::Protocol("remote endpoint does not support item credits".to_string()));
            }
            _ => (0, 0),
        };

        // Enable variable integer encoding of message length if supported.
        if let Some(io_frame_len_varint) = &cfg.io_frame_len_varint {
            io_frame_len_varint.store(remote_cfg.frame_len_varint, Ordering::Relaxed);
        }

        // Setup global credits.
        let (send_credit_provider, send_credit_user) =
            remote_cfg.global_credits.map(|initial| credit_send_pair(CreditPool::Global, initial)).unzip();

        // Setup port allocator.
        let port_allocator = PortAllocator::new(
            cfg.max_ports + u32::from(cfg.connect_queue),
            remote_cfg.connect_queue,
            remote_cfg.port_side,
            remote_cfg.pre_connect,
            cfg.ports_exhausted,
        );
        let pre_connect_port_pool =
            (0..cfg.connect_queue).map(|_| port_allocator.try_reserve().unwrap()).collect();

        // Create channels.
        let (channel_tx, channel_rx) = mpsc::channel(cfg.shared_send_queue);
        let (high_priority_channel_tx, high_priority_channel_rx) = mpsc::channel(cfg.shared_send_queue);
        let (listen_wait_tx, listen_wait_rx) = mpsc::channel(usize::from(cfg.connect_queue) + 1);
        let (listen_no_wait_tx, listen_no_wait_rx) = mpsc::channel(usize::from(cfg.connect_queue) + 1);
        let (connect_tx, connect_rx) = mpsc::unbounded_channel();
        let (terminate_tx, terminate_rx) = mpsc::unbounded_channel();

        // Create user objects.
        let cfg = Arc::new(cfg);
        let remote_cfg = Arc::new(remote_cfg);
        let remote_listener_dropped = Arc::new(AtomicBool::new(false));
        let storage = AnyStorage::new(cfg.clone(), remote_cfg.clone());
        let multiplexer = ChMux {
            remote_protocol_version,
            local_cfg: cfg.clone(),
            remote_cfg: remote_cfg.clone(),
            connect_rx: Some(connect_rx),
            listen_tx: Some((listen_wait_tx, listen_no_wait_tx)),
            port_allocator: port_allocator.clone(),
            ports: HashMap::new(),
            remote_port_requests: RemotePortRequests::default(),
            channel_tx,
            channel_rx: Some(channel_rx),
            high_priority_channel_tx,
            high_priority_channel_rx: Some(high_priority_channel_rx),
            terminate_rx: Some(terminate_rx),
            remote_client_dropped: false,
            remote_listener_dropped: remote_listener_dropped.clone(),
            all_clients_dropped: false,
            goodbye_sent: false,
            goodbye_received: false,
            transport_sink: Some(transport_sink),
            transport_stream: Some(transport_stream),
            storage: storage.clone(),
            send_credit_provider,
            send_credit_user: Arc::new(send_credit_user),
            send_credit_report: None,
            receive_buffer_sizer,
            receive_credit_monitor,
            remote_credits_report,
            outstanding_inhibit_global_credit_usage_ports: BTreeSet::new(),
            pre_connect_port_pool,
            send_item_credits,
            receive_item_credits,
        };

        let client = Client::new(
            connect_tx,
            port_allocator.clone(),
            remote_listener_dropped,
            terminate_tx.clone(),
            storage.clone(),
        );

        let listener = Listener::new(listen_wait_rx, listen_no_wait_rx, port_allocator, terminate_tx, storage);

        Ok((multiplexer, client, listener))
    }

    /// Feed transport message to sink and log it.
    #[tracing::instrument(level = "trace", skip_all, fields(?msg))]
    async fn feed_msg(
        msg: TransportMsg, sink: &mut TransportSink, varint: bool,
    ) -> Result<(), ChMuxError<TransportSinkError, TransportStreamError>> {
        sink.feed(msg.msg.to_vec(varint).into()).await.map_err(ChMuxError::SinkError)?;

        if let Some(data) = msg.data {
            sink.feed(data).await.map_err(ChMuxError::SinkError)?;
        }

        Ok(())
    }

    /// Flush sink and log it.
    #[tracing::instrument(level = "trace", skip_all)]
    async fn flush(sink: &mut TransportSink) -> Result<(), ChMuxError<TransportSinkError, TransportStreamError>> {
        sink.flush().await.map_err(ChMuxError::SinkError)
    }

    /// Receive message and log it.
    #[tracing::instrument(level = "trace", skip_all, fields(msg, data))]
    async fn recv_msg(
        stream: &mut TransportStream, varint: bool,
    ) -> Result<TransportMsg, ChMuxError<TransportSinkError, TransportStreamError>> {
        let msg_data = match stream.next().await {
            Some(Ok(msg_data)) => msg_data,
            Some(Err(err)) => return Err(ChMuxError::StreamError(err)),
            None => return Err(ChMuxError::StreamClosed),
        };

        let msg = MultiplexMsg::from_slice(&msg_data, varint)?;

        let data = if let MultiplexMsg::Data { .. } = &msg {
            match stream.next().await {
                Some(Ok(data)) => Some(data),
                Some(Err(err)) => return Err(ChMuxError::StreamError(err)),
                None => return Err(ChMuxError::StreamClosed),
            }
        } else {
            None
        };

        tracing::Span::current().record("msg", tracing::field::debug(&msg));
        if let Some(data) = &data {
            tracing::Span::current().record("data", tracing::field::debug(&data));
        }

        Ok(TransportMsg { msg, data })
    }

    /// Exchange Hello message with remote endpoint.
    #[tracing::instrument(level = "trace", skip_all)]
    async fn exchange_hello(
        mut exchanged_cfg: ExchangedCfg, acknowledged: bool, sink: &mut TransportSink,
        stream: &mut TransportStream,
    ) -> Result<(u8, ExchangedCfg), ChMuxError<TransportSinkError, TransportStreamError>> {
        // Nonce of this connection attempt; zero means no acknowledgement is requested.
        let nonce = if acknowledged {
            loop {
                let nonce = uuid::Uuid::new_v4().as_u64_pair().0;
                if nonce != 0 {
                    break nonce;
                }
            }
        } else {
            0
        };
        exchanged_cfg.nonce = nonce;

        // Acknowledgements to send.
        let (ack_tx, mut ack_rx) = mpsc::channel::<u64>(1);

        // Say hello to remote endpoint and send our configuration, then acknowledge
        // the received Hello messages.
        let send_task = async {
            Self::feed_msg(TransportMsg::new(MultiplexMsg::Reset), sink, false).await?;
            Self::flush(sink).await?;
            Self::feed_msg(
                TransportMsg::new(MultiplexMsg::Hello { version: PROTOCOL_VERSION, cfg: exchanged_cfg }),
                sink,
                false,
            )
            .await?;
            Self::flush(sink).await?;

            while let Some(remote_nonce) = ack_rx.recv().await {
                Self::feed_msg(TransportMsg::new(MultiplexMsg::HelloAck { nonce: remote_nonce }), sink, false)
                    .await?;
                Self::flush(sink).await?;
            }
            Ok(())
        };

        // Receive hello and configuration from remote endpoint.
        let recv_task = async move {
            let mut candidate = None;
            loop {
                match Self::recv_msg(stream, false).await {
                    Ok(TransportMsg { msg: MultiplexMsg::Hello { version, cfg }, .. }) => {
                        if cfg.nonce != 0 {
                            let _ = ack_tx.send(cfg.nonce).await;
                        }
                        if nonce == 0 {
                            break Ok((version, cfg));
                        }
                        candidate = Some((version, cfg));
                    }
                    Ok(TransportMsg { msg: MultiplexMsg::Reset, .. }) => candidate = None,
                    Ok(TransportMsg { msg: MultiplexMsg::HelloAck { nonce: acked }, .. })
                        if nonce != 0 && acked == nonce =>
                    {
                        if let Some(candidate) = candidate.take() {
                            break Ok(candidate);
                        }
                    }
                    Ok(_) => (),
                    Err(ChMuxError::Protocol(_)) => (),
                    Err(err) => break Err(err),
                }
            }
        };

        Ok(try_join!(send_task, recv_task)?.1)
    }

    /// Returns true, when multiplexer task should terminate because no more
    /// requests are possible.
    fn should_terminate(&self) -> bool {
        let mut terminate = true;

        // Ensures that all ports are closed on both sides.
        terminate &= self.ports.is_empty();
        // Ensures that local clients are all dropped or remote listener is dropped.
        terminate &= self.all_clients_dropped || self.remote_listener_dropped.load(Ordering::Relaxed);
        // Ensures that local listener or all remote clients are dropped.
        terminate &= self.listen_tx.is_none() || self.remote_client_dropped;
        // No remote port requests are outstanding.
        terminate &= self.remote_port_requests.is_empty();
        // If goodbye has been sent, we request connection termination,
        // possibly even with still connected ports.
        terminate |= self.goodbye_sent;
        // If goodbye has been received, remote endpoint requests connection termination,
        // possibly even with still connected ports.
        terminate |= self.goodbye_received;

        if terminate {
            tracing::trace!("should terminate");
        }

        terminate
    }

    /// Create port in port registry and return associated sender and receiver.
    ///
    /// The drop of the sender is reported only after `drop_barrier_rx` has been released.
    #[tracing::instrument(level = "trace", skip(self))]
    fn create_port(
        &mut self, local_port: AllocatedSidePort, remote_port: SidePort,
        pre_connect_credit: Option<ConnectReqCredit>, drop_barrier_rx: oneshot::Receiver<()>,
    ) -> (Sender, Receiver) {
        let local_port_num = local_port.side_port();

        let sender_tx = self.channel_tx.clone();
        let (sender_credit_provider, sender_credit_user) =
            credit_send_pair(CreditPool::Port, self.remote_cfg.port_receive_buffer);

        let receiver_tx = self.channel_tx.clone();
        let high_priority_receiver_tx = self.high_priority_channel_tx.clone();
        let (receiver_tx_data, receiver_rx_data) = mpsc::unbounded_channel();
        let (receiver_credit_monitor, receiver_credit_returner) = port_credit_monitor(
            self.local_cfg.port_receive_buffer,
            self.local_cfg.port_receive_throttle,
            self.receive_item_credits,
        );
        let (pre_connected_tx, pre_connected_rx) =
            pre_connect_credit.as_ref().map(|_| watch::channel(PreConnectState::PreConnected)).unzip();
        let pre_connect_unsent = pre_connect_credit.is_some();

        let hangup_notify = Arc::new(std::sync::Mutex::new(Some(Vec::new())));
        let hangup_recved = Arc::new(AtomicBool::new(false));

        if let Some(PortState::Connected { remote_port, .. }) = self.ports.insert(
            local_port_num,
            PortState::Connected {
                _port: local_port,
                remote_port,
                sender_credit_provider,
                receiver_tx_data: Some(receiver_tx_data),
                receiver_credit_monitor,
                remote_receiver_closed_notify: hangup_notify.clone(),
                remote_receiver_closed: hangup_recved.clone(),
                receiver_closed: false,
                receiver_dropped: false,
                sender_dropped: false,
                remote_receiver_dropped: false,
                report_processed: VecDeque::new(),
                pre_connected_tx,
                pre_connect_credit,
                pre_connect_unsent,
            },
        ) {
            panic!(
                "create_port called for local port {local_port_num} already connected to remote port {remote_port}"
            );
        }

        let sender = Sender::new(
            local_port_num,
            remote_port,
            self.remote_cfg.chunk_size as usize,
            self.local_cfg.max_data_size,
            self.send_item_credits,
            sender_tx,
            MixedCreditUser::new(sender_credit_user, self.send_credit_user.clone()),
            Arc::downgrade(&hangup_recved),
            Arc::downgrade(&hangup_notify),
            self.port_allocator.clone(),
            self.storage.clone(),
            self.remote_cfg.received_report,
            pre_connected_rx.clone(),
            drop_barrier_rx,
        );

        let receiver = Receiver::new(
            local_port_num,
            remote_port,
            self.local_cfg.max_data_size,
            self.local_cfg.max_received_ports,
            receiver_tx,
            high_priority_receiver_tx,
            receiver_rx_data,
            receiver_credit_returner,
            self.port_allocator.clone(),
            self.storage.clone(),
            pre_connected_rx,
        );

        (sender, receiver)
    }

    /// Releases a port if no more local requests to it are possible
    /// and no more messages from the remote endpoint can reference it.
    fn maybe_free_port(&mut self, local_port: SidePort) {
        let mut free = true;

        if let Some(PortState::Connected {
            receiver_tx_data,
            receiver_dropped,
            sender_dropped,
            remote_receiver_dropped,
            ..
        }) = self.ports.get(&local_port)
        {
            // Ensures that local sender is dropped and thus no more
            // Data and SendFinish messages can be sent for port.
            free &= *sender_dropped;
            // Ensures that local receiver is dropped and thus no more
            // PortCredits, ReceiveClose and ReceiveFinish messages can be sent for port.
            free &= *receiver_dropped;
            // Ensures that remote sender has been dropped and thus no more
            // Data and SendFinish messages can be received for port.
            free &= receiver_tx_data.is_none();
            // Ensures that remote receiver is dropped and thus no more
            // PortCredits, ReceiveClose and ReceiveFinish messages can be received for port.
            free &= *remote_receiver_dropped;
        } else {
            panic!("maybe_free_port called for port {} not in connected state.", local_port);
        }

        if free {
            tracing::trace!(%local_port, "freed port");
            self.ports.remove(&local_port);
            self.outstanding_inhibit_global_credit_usage_ports.remove(&local_port);
        }
    }

    /// Sends data over the transport sink.
    ///
    /// Automatically sends pings if no data is to be transmitted.
    async fn send_task(
        mut sink: &mut TransportSink, ping_interval: Option<Duration>, flush_interval: Option<Duration>,
        mut rx: mpsc::Receiver<SendReq>, mut high_priority_rx: mpsc::Receiver<SendReq>,
        sent_evt_tx: mpsc::UnboundedSender<SentEvt>, varint: bool,
    ) -> Result<(), ChMuxError<TransportSinkError, TransportStreamError>> {
        async fn sleep_opt(duration: Option<Duration>) {
            match duration {
                Some(duration) => sleep(duration).await,
                None => future::pending().await,
            }
        }

        let mut next_ping = ReusableBoxFuture::new(sleep_opt(ping_interval));
        let mut next_flush = ReusableBoxFuture::new(sleep_opt(None));
        let mut need_flush = false;

        loop {
            SinkReady::new(&mut sink).await.map_err(ChMuxError::SinkError)?;

            let req_opt = tokio::select! {
                biased;

                () = &mut next_flush => {
                    next_flush.set(sleep_opt(None));
                    Some(SendReq::Flush(None))
                }

                msg_opt = high_priority_rx.recv() => msg_opt,
                msg_opt = rx.recv() => msg_opt,

                () = &mut next_ping => {
                    Self::feed_msg(TransportMsg::new(MultiplexMsg::Ping), sink, varint).await?;
                    next_ping.set(sleep_opt(ping_interval));
                    need_flush = true;
                    continue;
                }

                () = future::ready(()), if need_flush => Some(SendReq::Flush(None)),
            };

            match req_opt {
                Some(SendReq::Feed {
                    msg: goodbye_msg @ TransportMsg { msg: MultiplexMsg::Goodbye, .. },
                    ..
                }) => {
                    Self::feed_msg(goodbye_msg, sink, varint).await?;
                    break;
                }
                Some(SendReq::Feed { msg, sent_evts }) => {
                    Self::feed_msg(msg, sink, varint).await?;
                    for evt in sent_evts {
                        let _ = sent_evt_tx.send(evt);
                    }
                    next_ping.set(sleep_opt(ping_interval));
                    if !need_flush {
                        need_flush = true;
                        next_flush.set(sleep_opt(flush_interval));
                    }
                }
                Some(SendReq::Flush(opt_flushed_tx)) => {
                    if opt_flushed_tx.as_ref().is_none_or(|flushed_tx| !flushed_tx.is_closed()) && need_flush {
                        Self::flush(sink).await?;
                        need_flush = false;
                        next_flush.set(sleep_opt(None));
                    }
                    if let Some(flushed_tx) = opt_flushed_tx {
                        let _ = flushed_tx.send(());
                    }
                }
                None => break,
            }
        }

        // Flushing may fail after Goodbye message has been sent, because the remote
        // endpoint may immediately close the connection.
        let _ = Self::flush(sink).await;

        Ok(())
    }

    /// Receives data over the transport sink.
    ///
    /// Watches the connection timeout.
    async fn recv_task(
        stream: &mut TransportStream, connection_timeout: Option<Duration>, tx: mpsc::Sender<TransportMsg>,
        varint: bool,
    ) -> Result<(), ChMuxError<TransportSinkError, TransportStreamError>> {
        async fn get_connection_timeout(connection_timeout: Option<Duration>) {
            match connection_timeout {
                Some(timeout) => sleep(timeout).await,
                None => future::pending().await,
            }
        }

        let mut next_timeout = ReusableBoxFuture::new(get_connection_timeout(connection_timeout));

        while let Ok(tx_permit) = tx.reserve().await {
            tokio::select! {
                biased;

                msg = Self::recv_msg(stream, varint) => {
                    let msg = msg?;
                    let is_goodbye = matches!(&msg, TransportMsg {msg: MultiplexMsg::Goodbye, ..});
                    tx_permit.send(msg);
                    if is_goodbye {
                        break;
                    }

                    next_timeout.set(get_connection_timeout(connection_timeout));
                },

                () = &mut next_timeout => return Err(ChMuxError::Timeout),
            }
        }

        Ok(())
    }

    /// Runs the multiplexer dispatcher.
    ///
    /// The dispatcher terminates when the client, server and all channels have been dropped or
    /// the transport is closed.
    #[tracing::instrument(name = "remoc::chmux", level = "debug", skip_all, ret)]
    pub async fn run(mut self) -> Result<(), ChMuxError<TransportSinkError, TransportStreamError>> {
        tracing::debug!(
            cfg =? self.local_cfg,
            remote_cfg =? self.remote_cfg,
            remote_protocol_version = self.remote_protocol_version,
            "connected"
        );

        let mut transport_sink = self.transport_sink.take().unwrap();
        let mut transport_stream = self.transport_stream.take().unwrap();

        let varint = self.local_cfg.capabilities.varint && self.remote_cfg.varint;

        // Create send over transport task.
        let (send_tx, send_rx) = mpsc::channel(self.local_cfg.transport_send_queue);
        let (high_priority_send_tx, high_priority_send_rx) = mpsc::channel(8);
        let (sent_evt_tx, mut sent_evt_rx) = mpsc::unbounded_channel();
        let send_task = Self::send_task(
            &mut transport_sink,
            self.remote_cfg.connection_timeout.map(|d| d / 2),
            self.local_cfg.flush_interval,
            send_rx,
            high_priority_send_rx,
            sent_evt_tx,
            varint,
        )
        .fuse();
        pin_mut!(send_task);

        // Create receive over transport task.
        let (recv_tx, mut recv_rx) = mpsc::channel(self.local_cfg.transport_receive_queue);
        let recv_task =
            Self::recv_task(&mut transport_stream, self.local_cfg.connection_timeout, recv_tx, varint).fuse();
        pin_mut!(recv_task);

        // Setup channels.
        let mut channel_rx = self.channel_rx.take().unwrap();
        let mut high_priority_channel_rx = self.high_priority_channel_rx.take().unwrap();
        let mut connect_rx = self.connect_rx.take().unwrap();
        let mut terminate_rx = self.terminate_rx.take().unwrap();
        let mut send_task_ended = false;

        while !(self.goodbye_sent && self.goodbye_received && send_task_ended) {
            let should_terminate = self.should_terminate();

            let next_high_priority_event = async {
                let Ok(permit) = high_priority_send_tx.reserve().await else { return None };

                loop {
                    // Send inhibit global credit usage request for ports that requested it.
                    while let Some(port) = self.outstanding_inhibit_global_credit_usage_ports.pop_first() {
                        // No messages about received data may follow ReceiveFinish.
                        if let Some(PortState::Connected {
                            remote_port,
                            receiver_credit_monitor,
                            receiver_dropped: false,
                            ..
                        }) = self.ports.get(&port)
                            && receiver_credit_monitor.inhibit_global_credit_usage()
                        {
                            return Some((
                                permit,
                                GlobalEvt::Port(PortEvt::ChangeGlobalCreditUsage {
                                    remote_port: *remote_port,
                                    allow: false,
                                    alive: receiver_credit_monitor.receiver_alive(),
                                }),
                            ));
                        }
                    }

                    // Send global credits report.
                    if let Some(report) = self.send_credit_report.take() {
                        return Some((permit, GlobalEvt::GlobalCreditsReport(report)));
                    }

                    // Manage receive credits.
                    if let Some(credits) = self
                        .receive_credit_monitor
                        .return_to_remote(&mut *self.receive_buffer_sizer, &self.remote_credits_report)
                    {
                        return Some((permit, GlobalEvt::ReturnGlobalCredits(credits)));
                    }

                    tokio::select! {
                        biased;

                        // High priority request from port.
                        Some(msg) = high_priority_channel_rx.recv() => {
                            return Some((permit, GlobalEvt::Port(msg)));
                        }

                        // Check for global flow credits to return.
                        () = self.receive_credit_monitor.wait_for_returnable() => continue,
                    }
                }
            };

            let next_event = async {
                let Ok(permit) = send_tx.reserve().await else { return None };

                let server_dropped = async {
                    match &self.listen_tx {
                        Some((listen_wait_tx, _)) => listen_wait_tx.closed().await,
                        None => future::pending().await,
                    }
                };

                // Select local request for processing.
                tokio::select! {
                    biased;

                    // Server dropped.
                    () = server_dropped => {
                        // listen_no_wait_tx is closed simultaneously.
                        Some((permit, GlobalEvt::ListenerDropped))
                    }

                    // Connection request from client.
                    connect_req_opt = connect_rx.recv(), if !self.all_clients_dropped => {
                        match connect_req_opt {
                            Some(connect_req) => Some((permit, GlobalEvt::ConnectReq(connect_req))),
                            None => Some((permit, GlobalEvt::AllClientsDropped)),
                        }
                    }

                    // Request from port.
                    Some(msg) = channel_rx.recv() => {
                        Some((permit, GlobalEvt::Port(msg)))
                    }

                    // Local request to terminate forcibly.
                    Some(()) = terminate_rx.recv(), if !self.goodbye_sent => {
                        Some((permit, GlobalEvt::SendGoodbye))
                    }

                    // Send Goodbye message and terminate.
                    () = future::ready(()), if should_terminate && !self.goodbye_sent => {
                        Some((permit, GlobalEvt::SendGoodbye))
                    }
                }
            };

            tokio::select! {
                biased;

                // Send task ended.
                res = &mut send_task => {
                    match res {
                        Ok(()) => send_task_ended = true,
                        Err(err) => return Err(err),
                    }
                }

                // Receive task failed.
                Err(err) = &mut recv_task => return Err(err),

                // Message has been passed to the transport.
                //
                // This must be handled before received messages, so that the response to a message
                // is never handled before the event.
                Some(evt) = sent_evt_rx.recv() => self.handle_sent_evt(evt),

                // High priority local event occurred that requires sending a message.
                Some((permit, event)) = next_high_priority_event => self.handle_event(permit, event).await?,

                // Received message from remote endpoint.
                Some(msg) = recv_rx.recv() => self.handle_received_msg(msg).await?,

                // Local event occurred that requires sending a message.
                Some((permit, event)) = next_event => self.handle_event(permit, event).await?,
            }
        }

        Ok(())
    }

    /// Handles that a message has been passed to the transport.
    fn handle_sent_evt(&mut self, evt: SentEvt) {
        match evt {
            SentEvt::PreConnect { local_port } => {
                if let Some(PortState::Connected { pre_connect_unsent, .. }) = self.ports.get_mut(&local_port) {
                    *pre_connect_unsent = false;

                    // Global credit usage may have been inhibited in the meantime.
                    self.outstanding_inhibit_global_credit_usage_ports.insert(local_port);
                }
            }
        }
    }

    /// Handle local event that results in sending a message to the remote endpoint.
    #[tracing::instrument(level = "trace", skip_all, fields(event=?event))]
    async fn handle_event(
        &mut self, permit: Permit<'_, SendReq>, event: GlobalEvt,
    ) -> Result<(), ChMuxError<TransportSinkError, TransportStreamError>> {
        let send_msg_with_evts = |permit: Permit<'_, SendReq>, msg: MultiplexMsg, sent_evts: Vec<SentEvt>| {
            tracing::trace!(op = "send", msg =? msg);
            permit.send(SendReq::Feed { msg: TransportMsg::new(msg), sent_evts })
        };
        let send_msg =
            |permit: Permit<'_, SendReq>, msg: MultiplexMsg| send_msg_with_evts(permit, msg, Vec::new());

        match event {
            // Process local connect request.
            GlobalEvt::ConnectReq(ClientReq { port_req, sent_tx, response_tx }) => {
                if !self.remote_listener_dropped.load(Ordering::Relaxed) {
                    let PortReq { port, opts: PortReqOpts { id, pre_connect_credit, wait } } = port_req;
                    let port_num = *port;

                    let mut sent_evts = Vec::new();
                    let pre_connect = match pre_connect_credit {
                        Some(pre_connect_credit) => {
                            let local_port = AllocatedSidePort::Local(port);
                            let remote_port = local_port.side_port();
                            sent_evts.push(SentEvt::PreConnect { local_port: local_port.side_port() });
                            let (sender, receiver) = self.create_port(
                                local_port,
                                remote_port,
                                Some(pre_connect_credit),
                                no_drop_barrier(),
                            );
                            let _ = response_tx.send(ConnectRsp::Accepted(sender, receiver));
                            true
                        }
                        None => {
                            let state = PortState::Connecting { port, response_tx };
                            if self.ports.insert(SidePort::Local(port_num), state).is_some() {
                                panic!("ConnectRequest for already used local port {port_num}");
                            }
                            false
                        }
                    };

                    let id = self.remote_cfg.port_id.then_some(id);
                    send_msg_with_evts(
                        permit,
                        MultiplexMsg::OpenPort { client_port: port_num, wait, id, pre_connect },
                        sent_evts,
                    );
                    let _ = sent_tx.send(());
                } else {
                    let _ = response_tx.send(ConnectRsp::Rejected { no_ports: false });
                }
            }

            // Remote connect request was accepted by local listener.
            GlobalEvt::Port(PortEvt::Accepted { local_port, remote_port, port_tx }) => {
                if !self.remote_port_requests.remove(remote_port) {
                    panic!("Accepted non-outstanding remote port {remote_port} request");
                }
                send_msg(
                    permit,
                    MultiplexMsg::PortOpened { client_port: remote_port, server_port: local_port.side_port() },
                );
                let (sender, receiver) =
                    self.create_port(local_port, SidePort::Remote(remote_port), None, no_drop_barrier());
                let _ = port_tx.send((sender, receiver));
            }

            // Pre-connected remote connect request was accepted by local listener.
            GlobalEvt::Port(PortEvt::AcceptedAfterPreConnect { remote_port, reserved_port, sent_tx }) => {
                if !self.remote_port_requests.remove(remote_port) {
                    panic!("Accepted non-outstanding pre-connected remote port {remote_port} request");
                }
                self.pre_connect_port_pool.push_back(reserved_port);
                send_msg(
                    permit,
                    MultiplexMsg::PortOpened {
                        client_port: remote_port,
                        server_port: SidePort::Remote(remote_port),
                    },
                );
                let _ = sent_tx.send(());
            }

            // Remote connect request was rejected by local listener.
            GlobalEvt::Port(PortEvt::Rejected { remote_port, no_ports, reserved_port, sent_tx }) => {
                if !self.remote_port_requests.remove(remote_port) {
                    panic!("Rejected non-outstanding remote port {remote_port} request");
                }
                if let Some(reserved_port) = reserved_port {
                    self.pre_connect_port_pool.push_back(reserved_port);
                }
                send_msg(permit, MultiplexMsg::Rejected { client_port: remote_port, no_ports });
                let _ = sent_tx.send(());
            }

            // Tentatively accepted remote connect request was confirmed by local listener.
            GlobalEvt::Port(PortEvt::ConfirmedAfterAccept { remote_port, sent_tx }) => {
                tracing::trace!(remote_port, "tentatively accepted port confirmed");
                let _ = sent_tx.send(());
            }

            // Tentatively accepted remote connect request was rejected afterwards by local listener.
            //
            // The port request is not outstanding anymore and the pre-connect port pool has already
            // been replenished when the request was tentatively accepted.
            GlobalEvt::Port(PortEvt::RejectedAfterAccept { remote_port, no_ports, sent_tx }) => {
                send_msg(permit, MultiplexMsg::Rejected { client_port: remote_port, no_ports });
                let _ = sent_tx.send(());
            }

            // Send data from port.
            GlobalEvt::Port(PortEvt::SendData { remote_port, data, first, last, credits }) => {
                let msg = MultiplexMsg::Data { port: remote_port, first, last, credits };
                tracing::trace!(op = "send", msg =? msg);
                permit.send(SendReq::feed(TransportMsg::with_data(msg, data)));
            }

            // Send ports from port.
            GlobalEvt::Port(PortEvt::SendPorts { remote_port, ports, first, last }) => {
                let mut wait = false;
                let mut sent_evts = Vec::new();
                let ports = ports
                    .into_iter()
                    .map(|(port_req, response_tx)| {
                        let mut port_data_item = PortDataItem::from(&port_req);
                        if !self.remote_cfg.port_id {
                            port_data_item.id = port_data_item.port;
                        }

                        wait |= port_req.opts.wait;

                        match port_req.opts.pre_connect_credit {
                            Some(pre_connect_credit) => {
                                let local_port = AllocatedSidePort::Local(port_req.port);
                                let remote_port = local_port.side_port();
                                sent_evts.push(SentEvt::PreConnect { local_port: local_port.side_port() });
                                let (sender, receiver) = self.create_port(
                                    local_port,
                                    remote_port,
                                    Some(pre_connect_credit),
                                    no_drop_barrier(),
                                );
                                let _ = response_tx.send(ConnectRsp::Accepted(sender, receiver));
                            }
                            None => {
                                let port_num = *port_req.port;
                                let state = PortState::Connecting { port: port_req.port, response_tx };
                                if self.ports.insert(SidePort::Local(port_num), state).is_some() {
                                    panic!("SendPorts with already used local port {port_num}");
                                }
                            }
                        }

                        port_data_item
                    })
                    .collect();
                send_msg_with_evts(
                    permit,
                    MultiplexMsg::PortData { port: remote_port, first, last, wait, ports },
                    sent_evts,
                );
            }

            // Flush send queue.
            GlobalEvt::Port(PortEvt::Flush { flushed_tx }) => {
                tracing::trace!(op = "flush");
                permit.send(SendReq::Flush(Some(flushed_tx)));
            }

            // Request report from remote endpoint when it processes message up to this point.
            GlobalEvt::Port(PortEvt::RequestReceivedReport { local_port, processed_tx }) => {
                let Some(PortState::Connected { remote_port, report_processed, .. }) =
                    self.ports.get_mut(&local_port)
                else {
                    panic!("RequestReceivedReport for {local_port} in invalid state")
                };
                report_processed.push_back(processed_tx);
                send_msg(permit, MultiplexMsg::RequestReceivedReport { port: *remote_port });
            }

            // Report that messages have been processed.
            GlobalEvt::Port(PortEvt::ReceivedReport { remote_port, alive }) => {
                if alive.is_alive() {
                    send_msg(permit, MultiplexMsg::ReceivedReport { port: remote_port });
                }
            }

            // Return port credits to remote endpoint.
            GlobalEvt::Port(PortEvt::ReturnCredits { remote_port, credits, alive }) => {
                if alive.is_alive() {
                    send_msg(permit, MultiplexMsg::PortCredits { port: remote_port, credits });
                }
            }

            // Tell remote endpoint to start or stop using global credits on a port.
            //
            // This message has high priority and could overtake the request that opens the port.
            // Thus, for a pre-connected port it is held back until the request has been passed to the transport.
            GlobalEvt::Port(PortEvt::ChangeGlobalCreditUsage { remote_port, allow, alive }) => {
                let unsent = matches!(
                    self.ports.get(&remote_port),
                    Some(PortState::Connected { pre_connect_unsent: true, .. })
                );
                if alive.is_alive() && !unsent {
                    let msg = if allow {
                        MultiplexMsg::AllowGlobalCreditUsageByPort { port: remote_port }
                    } else {
                        MultiplexMsg::InhibitGlobalCreditUsageByPort { port: remote_port }
                    };
                    send_msg(permit, msg);
                }
            }

            // Local port sender has been dropped.
            GlobalEvt::Port(PortEvt::SenderDropped { local_port }) => {
                let Some(PortState::Connected { remote_port, sender_dropped, .. }) =
                    self.ports.get_mut(&local_port)
                else {
                    panic!("PortEvt SenderDropped for port {local_port} in invalid state");
                };
                if *sender_dropped {
                    panic!("PortEvt SenderDropped more than once for port {}", local_port);
                }
                *sender_dropped = true;
                send_msg(permit, MultiplexMsg::SendFinish { port: *remote_port });
                self.maybe_free_port(local_port);
            }

            // Local port receiver has been closed.
            GlobalEvt::Port(PortEvt::ReceiverClosed { local_port }) => {
                let Some(PortState::Connected { remote_port, receiver_closed, receiver_dropped, .. }) =
                    self.ports.get_mut(&local_port)
                else {
                    panic!("PortEvt ReceiverClosed for non-connected port {local_port}");
                };
                if *receiver_closed || *receiver_dropped {
                    panic!("PortEvt ReceiverClosed or ReceiverDropped more than once for port {local_port}");
                }
                *receiver_closed = true;
                send_msg(permit, MultiplexMsg::ReceiveClose { port: *remote_port });
            }

            // Local port receiver has been dropped.
            // No port credits can be returned afterwards.
            GlobalEvt::Port(PortEvt::ReceiverDropped { local_port }) => {
                let Some(PortState::Connected { remote_port, receiver_dropped, .. }) =
                    self.ports.get_mut(&local_port)
                else {
                    panic!("PortEvt ReceiverDropped for port {local_port} in invalid state.");
                };
                if *receiver_dropped {
                    panic!("PortEvt ReceiverDropped more than once for port {local_port}");
                }
                *receiver_dropped = true;
                send_msg(permit, MultiplexMsg::ReceiveFinish { port: *remote_port });
                self.maybe_free_port(local_port);
            }

            // Process that all clients has been dropped.
            GlobalEvt::AllClientsDropped => {
                self.all_clients_dropped = true;
                send_msg(permit, MultiplexMsg::ClientFinish);
            }

            // Process that server has been dropped.
            GlobalEvt::ListenerDropped => {
                self.listen_tx = None;
                send_msg(permit, MultiplexMsg::ListenerFinish);
            }

            // Send global credits to remote endpoint.
            GlobalEvt::ReturnGlobalCredits(credits) => {
                send_msg(permit, MultiplexMsg::GlobalCredits(credits));
            }

            // Send global credits report.
            GlobalEvt::GlobalCreditsReport(report) => {
                send_msg(permit, MultiplexMsg::GlobalCreditsReport(report));
            }

            // Send Goodbye message.
            GlobalEvt::SendGoodbye => {
                self.goodbye_sent = true;
                send_msg(permit, MultiplexMsg::Goodbye);
            }
        }
        Ok(())
    }

    /// Handle message received from remote endpoint.
    #[tracing::instrument(level = "trace", skip_all, fields(msg =? received_msg))]
    async fn handle_received_msg(
        &mut self, received_msg: TransportMsg,
    ) -> Result<(), ChMuxError<TransportSinkError, TransportStreamError>> {
        let TransportMsg { msg, data } = received_msg;

        match msg {
            // Connection reset by remote endpoint.
            MultiplexMsg::Reset => {
                return Err(ChMuxError::Reset);
            }

            // Hello message only allowed when establishing connection.
            MultiplexMsg::Hello { .. } => {
                return Err(protocol_err(
                    "received Hello message for already established multiplexer connection",
                ));
            }

            // Acknowledgements of the handshake are ignored on an established connection.
            MultiplexMsg::HelloAck { .. } => (),

            //  Nothing to do for ping message.
            MultiplexMsg::Ping => (),

            // Open port request from remote endpoint.
            MultiplexMsg::OpenPort { client_port, wait, id, pre_connect } => {
                if !self.remote_port_requests.add_connect(client_port) {
                    return Err(protocol_err(format!(
                        "remote endpoint sent OpenPort request for same remote port {client_port} twice"
                    )));
                }
                if self.remote_port_requests.credited() > self.local_cfg.connect_queue as usize {
                    return Err(protocol_err("remote endpoint sent too many OpenPort requests"));
                }

                let pre_connected = if pre_connect {
                    let Some(reserved) = self.pre_connect_port_pool.pop_front() else {
                        return Err(protocol_err(
                            "remote endpoint sent too many pre-connected OpenPort requests",
                        ));
                    };
                    let Ok(local_port) = reserved.into_remote(client_port) else {
                        return Err(protocol_err(format!(
                            "remote endpoint sent OpenPort request for already allocated remote port {client_port}"
                        )));
                    };

                    let (decision_sent_tx, drop_barrier_rx) = oneshot::channel();
                    let (sender, receiver) =
                        self.create_port(local_port.into(), SidePort::Remote(client_port), None, drop_barrier_rx);
                    Some(PreConnected { sender, receiver, decision_sent_tx })
                } else {
                    None
                };

                let req = RemoteConnectMsg::Request(Request::new(
                    client_port,
                    id.unwrap_or(client_port),
                    wait,
                    self.port_allocator.clone(),
                    self.high_priority_channel_tx.clone(),
                    pre_connected,
                ));

                if let Some((listen_wait_tx, listen_no_wait_tx)) = &self.listen_tx {
                    let res = if wait { listen_wait_tx.try_send(req) } else { listen_no_wait_tx.try_send(req) };
                    if let Err(mpsc::error::TrySendError::Full(_)) = res {
                        return Err(protocol_err("remote endpoint sent too many OpenPort requests"));
                    }
                }
            }

            // Port opened response from remote endpoint.
            MultiplexMsg::PortOpened { client_port, mut server_port } => {
                server_port.flip();
                let Entry::Occupied(mut entry) = self.ports.entry(SidePort::Local(client_port)) else {
                    return Err(protocol_err(format!(
                        "received PortOpened message for unknown port {client_port}"
                    )));
                };
                match entry.get_mut() {
                    PortState::Connecting { .. } => {
                        let PortState::Connecting { port, response_tx } = entry.remove() else { unreachable!() };
                        let (sender, receiver) = self.create_port(
                            AllocatedSidePort::Local(port),
                            server_port,
                            None,
                            no_drop_barrier(),
                        );
                        let _ = response_tx.send(ConnectRsp::Accepted(sender, receiver));
                    }
                    PortState::Connected {
                        pre_connected_tx: Some(pre_connected_tx), pre_connect_credit, ..
                    } if !pre_connected_tx.borrow().is_decided() => {
                        pre_connected_tx.send_replace(PreConnectState::Accepted);
                        *pre_connect_credit = None;
                    }
                    _ => {
                        return Err(protocol_err(format!(
                            "received PortOpened message for port {client_port} not awaiting it"
                        )));
                    }
                }
            }

            // Port open rejected response from remote endpoint.
            //
            // For a pre-connected port this may also arrive after the port has been accepted,
            // when the remote endpoint had accepted it only tentatively.
            MultiplexMsg::Rejected { client_port, no_ports } => {
                let Entry::Occupied(mut entry) = self.ports.entry(SidePort::Local(client_port)) else {
                    return Err(protocol_err(format!(
                        "received Rejected message for unknown port {client_port}"
                    )));
                };
                match entry.get_mut() {
                    PortState::Connecting { .. } => {
                        let PortState::Connecting { response_tx, .. } = entry.remove() else { unreachable!() };
                        let _ = response_tx.send(ConnectRsp::Rejected { no_ports });
                    }
                    PortState::Connected {
                        pre_connected_tx: Some(pre_connected_tx), pre_connect_credit, ..
                    } if !pre_connected_tx.borrow().is_rejected() => {
                        pre_connected_tx.send_replace(PreConnectState::Rejected { no_ports });
                        *pre_connect_credit = None;
                    }
                    _ => {
                        return Err(protocol_err(format!(
                            "received Rejected message for port {client_port} not awaiting it"
                        )));
                    }
                }
            }

            // Data from remote endpoint.
            MultiplexMsg::Data { mut port, first, last, credits } => {
                port.flip();
                let Some(PortState::Connected {
                    receiver_tx_data: Some(receiver_tx_data),
                    receiver_credit_monitor,
                    ..
                }) = self.ports.get_mut(&port)
                else {
                    return Err(protocol_err(format!(
                        "received data for non-connected or finished local port {port}"
                    )));
                };

                let data = data.unwrap();
                let Ok(size) = u32::try_from(data.len()) else {
                    return Err(protocol_err(format!("received data exceeds maximum size on port {port}")));
                };
                if size > self.local_cfg.chunk_size {
                    return Err(protocol_err(format!(
                        "received data exceeds maximum chunk size {} on port {port}",
                        self.local_cfg.chunk_size
                    )));
                };

                // Determine split between port and global credits.
                let total = size.max(1).saturating_add(self.receive_item_credits);
                let (global_credit, port_credit) = match credits {
                    DataCredits::PortOnly => {
                        (UsedGlobalCredit::default(), receiver_credit_monitor.use_credits(total, 0)?)
                    }
                    DataCredits::GlobalOnly => (
                        self.receive_credit_monitor.use_credits(total)?,
                        receiver_credit_monitor.use_credits(0, total)?,
                    ),
                    DataCredits::GlobalAndPort(global) => (
                        self.receive_credit_monitor.use_credits(global)?,
                        receiver_credit_monitor.use_credits(total.saturating_sub(global), global)?,
                    ),
                };

                // Update remote credits report.
                self.remote_credits_report.consume(global_credit.credits());

                // Check if global credit usage should be inhibited on port.
                if receiver_credit_monitor.inhibiting_global_credit_usage() {
                    self.outstanding_inhibit_global_credit_usage_ports.insert(port);
                }

                let _ = receiver_tx_data.send(PortReceiveMsg::Data(ReceivedData {
                    buf: data,
                    first,
                    last,
                    port_credit,
                    global_credit,
                }));
            }

            // Ports from remote endpoint.
            MultiplexMsg::PortData { mut port, first, last, wait, ports } => {
                port.flip();
                let Some(PortState::Connected {
                    receiver_tx_data: Some(receiver_tx_data),
                    receiver_credit_monitor,
                    ..
                }) = self.ports.get_mut(&port)
                else {
                    return Err(protocol_err(format!(
                        "received port data for non-connected or finished local port {port}",
                    )));
                };
                let receiver_tx_data = receiver_tx_data.clone();

                if ports.is_empty() {
                    return Err(protocol_err(format!("received port data without ports on port {port}")));
                }

                let credit = match ports.len().checked_mul(size_of::<u32>()).and_then(|v| u32::try_from(v).ok()) {
                    Some(size) if size <= self.local_cfg.chunk_size => {
                        // Each port costs 4 credits plus the item credits.
                        let items = u32::try_from(ports.len()).unwrap_or(u32::MAX);
                        receiver_credit_monitor.use_credits(
                            size.saturating_add(items.saturating_mul(self.receive_item_credits)),
                            0,
                        )?
                    }
                    _ => {
                        return Err(protocol_err(format!(
                            "received ports exceeds maximum chunk size on port {port}",
                        )));
                    }
                };

                let requests = ports
                    .into_iter()
                    .map(|port| {
                        let added = if port.pre_connect {
                            self.remote_port_requests.add_pre_connect(port.port)
                        } else {
                            self.remote_port_requests.add_received(port.port)
                        };
                        if !added {
                            return Err(protocol_err(format!(
                                "remote endpoint sent PortData request for same remote port {} twice",
                                port.port
                            )));
                        }

                        let pre_connected = if port.pre_connect {
                            let Some(reserved) = self.pre_connect_port_pool.pop_front() else {
                                return Err(protocol_err(
                                    "remote endpoint sent too many pre-connected PortData requests",
                                ));
                            };
                            let Ok(local_port) = reserved.into_remote(port.port) else {
                                return Err(protocol_err(format!(
                                    "remote endpoint sent PortData request for already allocated remote port {}",
                                    port.port
                                )));
                            };

                            let (decision_sent_tx, drop_barrier_rx) = oneshot::channel();
                            let (sender, receiver) = self.create_port(
                                local_port.into(),
                                SidePort::Remote(port.port),
                                None,
                                drop_barrier_rx,
                            );
                            Some(PreConnected { sender, receiver, decision_sent_tx })
                        } else {
                            None
                        };

                        Ok(Request::new(
                            port.port,
                            port.id,
                            wait,
                            self.port_allocator.clone(),
                            self.high_priority_channel_tx.clone(),
                            pre_connected,
                        ))
                    })
                    .collect::<Result<_, ChMuxError<TransportSinkError, TransportStreamError>>>()?;

                let _ = receiver_tx_data.send(PortReceiveMsg::PortRequests(ReceivedPortRequests {
                    requests,
                    first,
                    last,
                    credit,
                }));
            }

            // Request to report when data up to this point has been processed.
            MultiplexMsg::RequestReceivedReport { mut port } => {
                port.flip();
                let Some(PortState::Connected {
                    receiver_tx_data: Some(receiver_tx_data),
                    receiver_credit_monitor,
                    ..
                }) = self.ports.get(&port)
                else {
                    return Err(protocol_err(format!(
                        "received processed report request for non-connected or finished local port {port}",
                    )));
                };
                let report = receiver_credit_monitor.use_report()?;
                let _ = receiver_tx_data.send(PortReceiveMsg::RequestReceivedReport(report));
            }

            // Remote reports that data has been processed.
            MultiplexMsg::ReceivedReport { mut port } => {
                port.flip();
                if let Some(PortState::Connected { report_processed, .. }) = self.ports.get_mut(&port)
                    && let Some(processed_tx) = report_processed.pop_front()
                {
                    let _ = processed_tx.send(());
                }
            }

            // Give flow credits to a port.
            MultiplexMsg::PortCredits { mut port, credits } => {
                port.flip();
                if let Some(PortState::Connected { sender_credit_provider, .. }) = self.ports.get_mut(&port) {
                    sender_credit_provider.provide(credits)?;
                }
            }

            // Inhibit usage of global credits by a port.
            MultiplexMsg::InhibitGlobalCreditUsageByPort { mut port } => {
                port.flip();
                if let Some(PortState::Connected { sender_credit_provider, .. }) = self.ports.get_mut(&port) {
                    tracing::trace!(%port, "global credit usage inhibited");
                    sender_credit_provider.set_use_global_credits(false);
                }
            }

            // Allow usage of global credits by a port.
            MultiplexMsg::AllowGlobalCreditUsageByPort { mut port } => {
                port.flip();
                if let Some(PortState::Connected { sender_credit_provider, .. }) = self.ports.get_mut(&port) {
                    tracing::trace!(%port, "global credit usage allowed");
                    sender_credit_provider.set_use_global_credits(true);
                }
            }

            // Remote endpoint indicates that it will send no more data for port.
            MultiplexMsg::SendFinish { mut port } => {
                port.flip();
                let Some(PortState::Connected { receiver_tx_data, .. }) = self.ports.get_mut(&port) else {
                    return Err(protocol_err(format!(
                        "received SendFinish message for local port {port} not in connected state",
                    )));
                };
                let Some(receiver_tx_data) = receiver_tx_data.take() else {
                    return Err(protocol_err(format!(
                        "received SendFinish message for local port {port} more than once",
                    )));
                };
                let _ = receiver_tx_data.send(PortReceiveMsg::Finished);
                self.maybe_free_port(port);
            }

            // Remote indicates that the receiver for a port has been closed and it wishes
            // to receive no more data on that port.
            MultiplexMsg::ReceiveClose { mut port } => {
                port.flip();
                let Some(PortState::Connected {
                    sender_credit_provider,
                    remote_receiver_closed_notify,
                    remote_receiver_closed,
                    ..
                }) = self.ports.get_mut(&port)
                else {
                    return Err(protocol_err(format!(
                        "received ReceiveClose message for port {port} not in connected state",
                    )));
                };

                if remote_receiver_closed.load(Ordering::Relaxed) {
                    return Err(protocol_err(format!(
                        "received more than one ReceiveClose message for port {port}",
                    )));
                }

                // Disable credits provider.
                sender_credit_provider.close(true);

                // Send hangup notifications.
                remote_receiver_closed.store(true, Ordering::Relaxed);
                let notifies = remote_receiver_closed_notify.lock().unwrap().take().unwrap();
                for tx in notifies {
                    let _ = tx.send(());
                }

                self.maybe_free_port(port);
            }

            // Remote hang up indicates that it will not process any more data on a port.
            MultiplexMsg::ReceiveFinish { mut port } => {
                port.flip();
                let Some(PortState::Connected {
                    sender_credit_provider,
                    remote_receiver_closed_notify,
                    remote_receiver_closed,
                    remote_receiver_dropped,
                    report_processed,
                    ..
                }) = self.ports.get_mut(&port)
                else {
                    return Err(protocol_err(format!(
                        "received ReceiveFinish message for port {port} not in connected state",
                    )));
                };

                if !remote_receiver_closed.load(Ordering::Relaxed) {
                    // Disable credits provider.
                    sender_credit_provider.close(false);

                    // Send hangup notifications.
                    remote_receiver_closed.store(true, Ordering::Relaxed);
                    let notifies = remote_receiver_closed_notify.lock().unwrap().take().unwrap();
                    for tx in notifies {
                        let _ = tx.send(());
                    }
                }

                for processed_tx in report_processed.drain(..) {
                    let _ = processed_tx.send(());
                }

                *remote_receiver_dropped = true;
                self.maybe_free_port(port);
            }

            // Remote provided us with global flow credits.
            MultiplexMsg::GlobalCredits(GlobalCredits { credits, seq }) => {
                let Some(send_credit_provider) = &mut self.send_credit_provider else {
                    return Err(protocol_err(
                        "received GlobalCredits message from peer without global credits support",
                    ));
                };
                send_credit_provider.provide(credits)?;

                // Schedule sending of credit status report.
                let mut new_report = send_credit_provider.take_status(seq);
                if let Some(prev_report) = &self.send_credit_report {
                    new_report.min = new_report.min.min(prev_report.min);
                }
                self.send_credit_report = Some(new_report);
            }

            // Remote provided its global credit status report.
            MultiplexMsg::GlobalCreditsReport(report) => {
                self.remote_credits_report = report;
            }

            // Remote endpoint will send no more connect requests.
            MultiplexMsg::ClientFinish if self.remote_client_dropped => (),
            MultiplexMsg::ClientFinish => {
                if let Some((listen_wait_tx, listen_no_wait_tx)) = &self.listen_tx {
                    // One additional slot is reserved in listen queue for sending the client
                    // dropped notification.
                    let mut failed = false;
                    if let Err(mpsc::error::TrySendError::Full(_)) =
                        listen_wait_tx.try_send(RemoteConnectMsg::ClientDropped)
                    {
                        failed = true;
                    }
                    if let Err(mpsc::error::TrySendError::Full(_)) =
                        listen_no_wait_tx.try_send(RemoteConnectMsg::ClientDropped)
                    {
                        failed = true;
                    }
                    if failed {
                        return Err(protocol_err(
                            "remote endpoint sent too many OpenPort or ClientFinish requests",
                        ));
                    }
                }

                self.remote_client_dropped = true;
            }

            // Remote endpoint will process no more connect requests.
            MultiplexMsg::ListenerFinish => {
                self.remote_listener_dropped.store(true, Ordering::Relaxed);
            }

            // Remote endpoint terminates connection.
            MultiplexMsg::Goodbye => {
                self.goodbye_received = true;
            }
        }

        Ok(())
    }
}

impl<TransportSink, TransportStream> Drop for ChMux<TransportSink, TransportStream> {
    fn drop(&mut self) {
        // Should be present to ensure correct drop order.
    }
}

/// A future that resolves when the sink is ready to receive a value.
struct SinkReady<S, Item> {
    sink: S,
    _item: PhantomData<Item>,
}

impl<S, Item> SinkReady<S, Item> {
    fn new(sink: S) -> Self {
        Self { sink, _item: PhantomData }
    }
}

impl<S, Item> Future for SinkReady<S, Item>
where
    S: Sink<Item> + Unpin,
    Item: Unpin,
{
    type Output = Result<(), S::Error>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context) -> Poll<Self::Output> {
        Pin::into_inner(self).sink.poll_ready_unpin(cx)
    }
}
