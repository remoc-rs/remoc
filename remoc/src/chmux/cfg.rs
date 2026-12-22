//! Channel multiplexer configuration.

use std::{
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

use super::{
    credit::ITEM_CREDITS,
    msg::MAX_MSG_LENGTH,
    sizer::{BufferSizer, DynamicBuffer},
};

/// Behavior when ports are exhausted and a connect is requested.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum OnPortsExhausted {
    /// Immediately fail connect request.
    Fail,
    /// Wait for a port to become available indefinitely.
    Wait,
    /// Wait for a port to become available for the specified duration, then fail.
    Timeout(Duration),
}

/// Credit accounting with a legacy remote endpoint that does not support item credits.
///
/// Remoc counts each item received on a port, such as a chunk of data, with its size plus a
/// fixed overhead, so that the [port receive buffer](Cfg::port_receive_buffer) and the
/// [shared receive buffer](Cfg::shared_receive_buffer) bound the memory the received items
/// take. Remote endpoints of Remoc versions before 0.20.11 do not support this.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[non_exhaustive]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum LegacyCreditAccounting {
    /// Refuse the connection with a protocol error.
    ///
    /// This is recommended if you only connect to peers running Remoc 0.20.11 or later.
    Refuse,
    /// Accept the connection and count received items with their size only.
    ///
    /// This allows legacy endpoints to use less accurate memory accounting.
    #[default]
    Relaxed,
}

/// Capabilities announced to the remote endpoint during the handshake.
///
/// This is only intended for testing Remoc itself.
#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct Capabilities {
    /// Announce support for global credits.
    pub global_credits: bool,
    /// Announce support for sending received reports.
    pub received_report: bool,
    /// Announce support for port side specification.
    pub port_side: bool,
    /// Announce support for pre-connecting ports.
    pub pre_connect: bool,
    /// Announce support for variable integer encoding.
    pub varint: bool,
    /// Announce that transported types use the compact serialized format.
    pub compact_transported: bool,
    /// Announce support for port ids.
    pub port_id: bool,
    /// Announced Postbag data format version.
    #[cfg(feature = "serde")]
    pub postbag_version: postbag::cfg::Version,
    /// Announce that Postbag can skip serializing fields.
    pub postbag_allow_skip: bool,
    /// Announce support for item credits.
    pub item_credits: bool,
    #[doc(hidden)]
    pub _non_exhaustive: (),
}

impl Default for Capabilities {
    /// All capabilities are announced.
    fn default() -> Self {
        Self {
            global_credits: true,
            received_report: true,
            port_side: true,
            pre_connect: true,
            varint: true,
            compact_transported: true,
            port_id: true,
            #[cfg(feature = "serde")]
            postbag_version: postbag::cfg::Version::default(),
            #[cfg(feature = "serde")]
            postbag_allow_skip: postbag::cfg::Full::new().allow_skip(),
            #[cfg(not(feature = "serde"))]
            postbag_allow_skip: true,
            item_credits: true,
            _non_exhaustive: (),
        }
    }
}

/// Channel multiplexer configuration.
///
/// In most cases the default configuration ([Cfg::default]) is recommended, since it
/// provides a good balance between throughput, memory usage and latency.
///
/// In case of unsatisfactory performance (low throughput) your first step should be
/// to increase the [receive buffer size](Self::shared_receive_buffer).
#[derive(custom_debug::Debug, Clone)]
pub struct Cfg {
    /// Time after which the connection is closed when no data is received.
    ///
    /// Pings are send automatically when this is enabled and no data is transmitted.
    /// It also limits the duration of the initial handshake.
    ///
    /// By default this is 150 seconds, which is above the failure detection time of
    /// most transports; lower it to detect an unresponsive remote endpoint sooner.
    pub connection_timeout: Option<Duration>,
    /// Interval for flushing transport sink when more data is available to send.
    ///
    /// The transport sink is always flushed once there is no data readily available
    /// for sending.
    /// By default this is disabled (`None`).
    pub flush_interval: Option<Duration>,
    /// Buffer size for read and writes when [connecting over an IO transport](crate::Connect::io).
    ///
    /// By default this is 64 kB.
    pub io_buffer_size: usize,
    /// Enable variable integer encoding of message frame length.
    ///
    /// If set to `Some(_)`, we advertise to the remote endpoint that we support
    /// variable integer encoding of the message frame length. If the remote endpoint
    /// also supports that, `true` is written in the AtomicBool, which indicates
    /// to the message frame encoder/decoder that it should switch to variable
    /// integer encoding.
    ///
    /// This is automatically enabled by [`Connect::io`](crate::Connect::io).
    /// You just need to modify this setting when using a custom message frame that
    /// needs to switch between fixed and variable length encoding after the initial
    /// handshake.
    pub io_frame_len_varint: Option<Arc<AtomicBool>>,
    /// Ask the remote endpoint to acknowledge our part of the initial handshake.
    ///
    /// Enable this when the transport may still contain messages of a previous connection,
    /// for example when reconnecting over a transport that is reused after a connection
    /// failed. Transports that never contain messages of a previous connection, such as
    /// a new TCP connection, do not need it.
    ///
    /// The remote endpoint must be running Remoc 0.20.11 or later, but does not need to
    /// enable this option itself.
    ///
    /// By default this is disabled.
    pub acknowledged_handshake: bool,
    /// Credit accounting with a remote endpoint that does not support item credits.
    ///
    /// By default the connection is accepted ([LegacyCreditAccounting::Relaxed]).
    pub legacy_credit_accounting: LegacyCreditAccounting,
    /// Maximum number of open ports.
    ///
    /// Together with the buffer sizes this bounds the memory the remote endpoint can make
    /// this endpoint hold: at most `max_ports` times
    /// [port_receive_buffer](Self::port_receive_buffer), plus the largest size the
    /// [shared receive buffer](Self::shared_receive_buffer) may grow to.
    /// This includes the memory received items take besides their payload.
    /// Note that a port opened by the remote endpoint only counts
    /// once your code accepts it, so how close you come to this bound is up to your
    /// application; the exception is [connect_queue](Self::connect_queue).
    ///
    /// This must not exceed 2^30 = 1_073_741_824.
    /// By default this is 8192.
    pub max_ports: u32,
    /// Default behavior when ports are exhausted and a connect is requested.
    ///
    /// By default this is wait with a timeout of 60 seconds.
    pub ports_exhausted: OnPortsExhausted,
    /// Maximum size of received data per message in bytes.
    ///
    /// [Receiver::recv_chunk](super::Receiver::recv_chunk) is not affected by this limit.
    ///
    /// [Remote channels](crate::rch) will spawn a serialization and deserialization thread
    /// to transmit and receive data in chunks if this limit is reached.
    /// Thus, this does not limit the maximum serialized data size for remote channels
    /// but will incur a small performance cost for inter-thread communication when exceeded.
    ///
    /// This can be configured on a per-receiver basis.
    /// By default this is 512 kB.
    pub max_data_size: usize,
    /// Maximum port requests received per message.
    ///
    /// For [remote channels](crate::rch) this configures how many more ports than expected
    /// (from the data type) can be received per message.
    /// This is useful for compatibility when the receiver has an older version of a struct
    /// type with less fields containing ports.
    ///
    /// This can be configured on a per-receiver basis.
    /// By default this is 128.
    pub max_received_ports: usize,
    /// Size of a chunk of data in bytes.
    ///
    /// By default this is 32 kB.
    /// This must be at least 4 bytes.
    /// This must not exceed 2^32 - 16 = 4294967279.
    pub chunk_size: u32,
    /// Size of receive buffer of each port in bytes.
    ///
    /// This controls the maximum amout of in-flight data per port, that is data on the transport
    /// plus received but yet unprocessed data.
    /// It is thus the amount of data a sender can transmit before back pressure from a receiver
    /// that does not consume it reaches the sender.
    ///
    /// Each received item counts with its size plus a fixed overhead.
    ///
    /// By default this is 128 kB.
    /// This must be at least 132 bytes and values below it are raised automatically.
    pub port_receive_buffer: u32,
    /// Receive buffer level at which to throttle a port in bytes.
    ///
    /// A port that reaches this level is asked to stop drawing on the
    /// [shared receive buffer](Self::shared_receive_buffer), so that a receiver which does not
    /// keep up cannot occupy it at the expense of the other ports. It keeps its own
    /// [port receive buffer](Self::port_receive_buffer) and thus continues to make progress.
    ///
    /// By default this is 1 MB.
    pub port_receive_throttle: u32,
    /// Sizer for global receive buffer shared by all ports in bytes.
    ///
    /// Use a larger receive buffer if the throughput (bytes per second) is significantly
    /// lower than you would expect from your underlying transport connection.
    ///
    /// By default this is [dynamically adjusted](DynamicBuffer) with a minimum size
    /// of 64 kB and a maximum size of 128 MB.
    pub shared_receive_buffer: Box<dyn BufferSizer>,
    /// Length of global send queue.
    /// Each element holds a chunk.
    ///
    /// This limits the number of chunks sendable by using
    /// [Sender::try_send](super::Sender::try_send).
    /// It will not affect [remote channels](crate::rch).
    ///
    /// By default this is 32.
    /// This must not be zero.
    pub shared_send_queue: usize,
    /// Length of transport send queue.
    /// Each element holds a chunk.
    ///
    /// Raising this may improve performance but might incur a slight increase in latency.
    /// For minimum latency this should be set to 1.
    ///
    /// By default this is 32.
    /// This must not be zero.
    pub transport_send_queue: usize,
    /// Length of transport receive queue.
    /// Each element holds a chunk.
    ///
    /// Raising this may improve performance but might incur a slight increase in latency.
    /// For minimum latency this should be set to 1.
    ///
    /// By default this is 64.
    /// This must not be zero.
    pub transport_receive_queue: usize,
    /// Maximum number of outstanding connection requests made via
    /// [Client::connect](super::Client::connect) and pre-connected ports.
    ///
    /// Ports sent over an existing port without pre-connecting are not counted;
    /// they are limited by the flow control of that port instead.
    ///
    /// A pre-connected port allows its remote endpoint to start sending data before the
    /// local listener accepts the connection request. Therefore, this is the one port limit
    /// that does not depend on the application: the remote endpoint can make this endpoint hold
    /// `connect_queue` times
    /// [port_receive_buffer](Self::port_receive_buffer) bytes for ports that have not been
    /// accepted yet.
    ///
    /// By default this is 128.
    /// This must not be zero.
    pub connect_queue: u16,
    /// Number of additional parallel transfer channels for the [mpsc channel](crate::rch::mpsc).
    ///
    /// Items are distributed over the channels in round-robin fashion, so that they can be
    /// serialized and deserialized concurrently. This pays off when serialization, rather
    /// than the link, limits throughput; otherwise it only spends additional CPU time.
    ///
    /// A value of 1 is not recommended, since it performs worse than using no additional
    /// channel at all. Recommended value is between 2 and 4 to saturate a 100 MB/s link.
    ///
    /// This can be overridden individually per channel using
    /// [`Sender::set_parallel`](crate::rch::mpsc::Sender::set_parallel)
    /// and
    /// [`Receiver::set_parallel`](crate::rch::mpsc::Receiver::set_parallel).
    ///
    /// By default this is 0, i.e. a channel transfers its items over a single channel.
    pub mpsc_parallel: usize,
    /// Capabilities announced to the remote endpoint.
    ///
    /// This is only intended for testing Remoc itself.
    #[doc(hidden)]
    #[debug(skip)]
    pub capabilities: Capabilities,
    #[doc(hidden)]
    #[debug(skip)]
    pub _non_exhaustive: (),
}

impl Default for Cfg {
    /// The default configuration provides a balance between throughput,
    /// memory usage and latency.
    fn default() -> Self {
        Self {
            connection_timeout: Some(Duration::from_secs(150)),
            flush_interval: None,
            io_frame_len_varint: None,
            acknowledged_handshake: false,
            legacy_credit_accounting: LegacyCreditAccounting::default(),
            io_buffer_size: 65_536,
            max_ports: 8192,
            ports_exhausted: OnPortsExhausted::Timeout(Duration::from_secs(60)),
            max_data_size: 524_288,
            max_received_ports: 128,
            chunk_size: 32_768,
            port_receive_buffer: 131_072,
            port_receive_throttle: 1_048_576,
            shared_receive_buffer: DynamicBuffer::new(65_536, 134_217_728),
            shared_send_queue: 32,
            transport_send_queue: 32,
            transport_receive_queue: 64,
            connect_queue: 128,
            mpsc_parallel: 0,
            capabilities: Capabilities::default(),
            _non_exhaustive: (),
        }
    }
}

impl Cfg {
    /// Checks the configuration and applies legacy modifications.
    ///
    /// # Panics
    /// Panics if the configuration is invalid.
    pub(crate) fn check(&mut self) {
        if self.max_ports > 2u32.pow(30) {
            panic!("maximum ports must not exceed 2^30");
        }

        if self.chunk_size < 4 {
            panic!("chunk size must be at least 4");
        }

        // A port request costs 4 credits plus the item credits.
        self.port_receive_buffer = self.port_receive_buffer.max(size_of::<u32>() as u32 + ITEM_CREDITS);

        if self.shared_send_queue == 0 {
            panic!("shared send queue length must not be zero");
        }

        if self.transport_send_queue == 0 {
            panic!("transport send queue length must not be zero");
        }

        if self.transport_receive_queue == 0 {
            panic!("transport receive queue length must not be zero");
        }

        if self.connect_queue == 0 {
            panic!("connect queue length must not be zero");
        }
    }

    /// Returns the maximum size of a frame that can be received by a
    /// channel multiplexer using this configuration.
    ///
    /// # Panics
    /// Panics if the configuration is invalid.
    pub fn max_frame_length(&self) -> u32 {
        (MAX_MSG_LENGTH as u32).checked_add(self.chunk_size).expect("maximum frame size exceeds u32::MAX")
    }
}
