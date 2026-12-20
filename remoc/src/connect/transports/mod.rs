//! Transport examples.
//!
//! Remoc implements no transport itself; it runs over any byte stream, i.e. any
//! [AsyncRead] and [AsyncWrite] pair passed to [Connect::io], or any [Sink] and
//! [Stream] of [Bytes](bytes::Bytes) passed to [Connect::framed].
//! Consequently Remoc has no dependency on any particular networking crate and
//! never constrains which version of one you use.
//!
//! This module collects worked examples for common transports.
//!
//! For local connections, use [Unix domain sockets](unix) or, on Windows,
//! [named pipes](named_pipe).
//! Any other [AsyncRead] and [AsyncWrite] pair, such as a
//! [serial link](https://docs.rs/tokio-serial) or a
//! [Bluetooth L2CAP stream](https://docs.rs/bluer), follows the same pattern as [TCP](tcp).
//!
//! For local processes, the guide to
//! [Rust IPC over Unix sockets and child-process pipes](https://remoc.rs/ipc.html)
//! explains how to use these transports for daemon clients and parent-child RPC.
//!
//! To connect two peers that are both behind NAT, see [iroh], which dials the other
//! endpoint by its public key.
//!
//! If the underlying network is unreliable, see [aggligator], which keeps a Remoc
//! connection alive across link failures.
//!
//! # Nagle's algorithm
//!
//! Remoc itself sends data without waiting for acknowledgments, so streaming data
//! through channels is unaffected by the latency of the link.
//! Request-response patterns of the application, such as awaiting a remote call
//! before making the next one, are sensitive to it though.
//! With Nagle's algorithm, which is enabled by default on TCP sockets, a small
//! packet is held back while a previous one is still unacknowledged, and the peer
//! delays its acknowledgment by up to 40 ms when it has nothing to send itself.
//! Each round trip of such a pattern can then cost tens of milliseconds, even on
//! a local network.
//!
//! Thus the examples disable it by enabling `TCP_NODELAY` on every TCP socket
//! underlying a Remoc connection, whether it is used directly or through TLS or
//! WebSocket. Aggligator does so on its own.
//!
//! # Placeholder types
//!
//! Each example exchanges these two placeholder types over the initial
//! [base channel](crate::rch::base). Replace them with your own:
//!
//! ```
//! # use remoc::prelude::*;
//! /// The initial request; replace this with your own type.
//! #[derive(Debug, serde::Serialize, serde::Deserialize)]
//! pub struct MyInitialReq {}
//!
//! /// The initial response; replace this with your own type.
//! #[derive(Debug, serde::Serialize, serde::Deserialize)]
//! pub struct MyInitialRsp {}
//! ```
//!
//! The two directions of a base channel carry independent types, so the client
//! sends `MyInitialReq` and receives `MyInitialRsp`, while the server does the
//! reverse.
//! Everything else, i.e. further [channels](crate::rch), [RTC](crate::rtc) clients
//! and [remote objects](crate::robj), is sent over the connection afterwards,
//! so the initial types are often just a handshake.
//!
//! # A single initial value
//!
//! To transfer a single value while connecting instead, leave the transport
//! adaptation of an example unchanged and replace its final
//! `Connect::io(...).await?` with [`.provide(value).await?`](crate::ConnectExt::provide)
//! or [`.consume().await?`](crate::ConnectExt::consume).
//! This is the usual way to hand an [RTC](crate::rtc) client to the other endpoint.
//!
//! [AsyncRead]: tokio::io::AsyncRead
//! [AsyncWrite]: tokio::io::AsyncWrite
//! [Sink]: futures::Sink
//! [Stream]: futures::Stream
//! [Connect::io]: super::Connect::io
//! [Connect::framed]: super::Connect::framed

// The snippet files in this directory are not modules of Remoc.
// They are embedded into the documentation below and compiled by examples/transports.

/// Aggregated and resilient links, using [Aggligator](https://docs.rs/aggligator).
///
/// Aggligator combines multiple links, for example over several network interfaces,
/// into a single connection with their combined bandwidth.
/// Individual links may fail and be reconnected while the connection itself stays
/// alive, so a Remoc connection running over it survives network outages without
/// losing any of its channels or remote objects.
///
/// The aggregated connection preserves message boundaries and thus is split into a
/// [Sink](futures::Sink) and a [Stream](futures::Stream) of [Bytes](bytes::Bytes) and
/// passed to [Connect::framed](super::Connect::framed).
/// Besides TCP, [transports](https://crates.io/keywords/aggligator-transport) for
/// TLS, WebSocket, SOCKS5, USB and Bluetooth are available.
///
/// Take care that [Cfg::connection_timeout](crate::Cfg::connection_timeout), 150 seconds
/// by default, exceeds the time Aggligator keeps a connection without a working link,
/// 120 seconds by default, otherwise Remoc closes the connection during an outage that
/// Aggligator would have recovered from.
#[doc = "```ignore"]
#[doc = include_str!("aggligator.rs")]
#[doc = "```"]
pub mod aggligator {}

/// TCP.
///
/// A [TcpStream](https://docs.rs/tokio/1/tokio/net/struct.TcpStream.html) is split into
/// its reading and writing half and handed to [Connect::io](super::Connect::io).
#[doc = "```ignore"]
#[doc = include_str!("tcp.rs")]
#[doc = "```"]
pub mod tcp {}

/// TLS, using [tokio-rustls](https://docs.rs/tokio-rustls).
///
/// A TLS stream is an [AsyncRead](tokio::io::AsyncRead) and
/// [AsyncWrite](tokio::io::AsyncWrite), so it is split and handed to
/// [Connect::io](super::Connect::io) unchanged.
///
/// # Client
#[doc = "```ignore"]
#[doc = include_str!("tls_client.rs")]
#[doc = "```"]
///
/// # Server
#[doc = "```ignore"]
#[doc = include_str!("tls_server.rs")]
#[doc = "```"]
pub mod tls {}

/// QUIC, using [quinn](https://docs.rs/quinn).
///
/// The two halves of a QUIC stream implement [AsyncRead](tokio::io::AsyncRead) and
/// [AsyncWrite](tokio::io::AsyncWrite) and hence can be handed to
/// [Connect::io](super::Connect::io) unchanged.
/// TLS is part of QUIC, thus the server needs a certificate and key as for [TLS](tls).
///
/// # Client
#[doc = "```ignore"]
#[doc = include_str!("quic_client.rs")]
#[doc = "```"]
///
/// # Server
#[doc = "```ignore"]
#[doc = include_str!("quic_server.rs")]
#[doc = "```"]
pub mod quic {}

/// Peer-to-peer connections, using [iroh](https://docs.rs/iroh).
///
/// With iroh an endpoint is identified by its public key, and that is all you need to
/// connect to it. Neither a fixed IP address nor an open port nor a certificate is required.
/// iroh attempts to establish a direct connection between both peers, even if they are
/// behind NAT, and falls back to a relay server if this is not possible.
/// The connection is encrypted between the peers in both cases.
///
/// A connection of iroh is a QUIC connection. Thus, as for [QUIC](quic), the two halves of
/// a stream are handed to [Connect::io](super::Connect::io) unchanged.
/// Client and server only differ in who establishes the connection. Afterwards, both can
/// provide [remote objects](crate::rtc) to each other and call them.
///
/// Anyone who knows the public key of the server can connect to it. The server can obtain
/// the verified public key of the client from the connection, as shown below, and use it to
/// decide whether to accept the client.
///
/// The examples use the address lookup and the public relay servers provided by the
/// developers of iroh. The public relay servers are intended for development and testing,
/// so you should configure your own for production use.
///
/// # Client
///
/// Take care to keep the iroh endpoint, since dropping it aborts all of its connections.
#[doc = "```ignore"]
#[doc = include_str!("iroh_client.rs")]
#[doc = "```"]
///
/// # Server
#[doc = "```ignore"]
#[doc = include_str!("iroh_server.rs")]
#[doc = "```"]
///
/// # Web browser
///
/// iroh can also be used within a web browser, so that two browsers can be connected to each
/// other. All connections go through a relay server in this case.
///
/// For that, disable the default features of iroh and enable its `tls-ring` feature.
/// Furthermore, enable the `js` feature of Remoc and spawn the connection
/// using [wasm_bindgen_futures::spawn_local](https://docs.rs/wasm-bindgen-futures/latest/wasm_bindgen_futures/fn.spawn_local.html)
/// instead of `tokio::spawn`.
pub mod iroh {}

/// WebSocket, using [tokio-tungstenite](https://docs.rs/tokio-tungstenite),
/// [axum](https://docs.rs/axum) or [websocket-web](https://docs.rs/websocket-web).
///
/// A WebSocket is message-oriented rather than byte-oriented, so it is used with
/// [Connect::framed](super::Connect::framed) and each chmux packet is carried as one
/// binary message.
/// The adaptation must use [futures::future::ready] rather than an `async` block,
/// because [Connect::framed](super::Connect::framed) requires an [Unpin] transport.
///
/// # Client
#[doc = "```ignore"]
#[doc = include_str!("websocket_client.rs")]
#[doc = "```"]
///
/// # Web client
///
/// Within a web browser the WebSocket of the browser itself is used, via
/// [websocket-web](https://docs.rs/websocket-web).
/// The connection is spawned onto the browser's event loop
/// using [wasm_bindgen_futures::spawn_local](https://docs.rs/wasm-bindgen-futures/latest/wasm_bindgen_futures/fn.spawn_local.html).
#[doc = "```ignore"]
#[doc = include_str!("websocket_web.rs")]
#[doc = "```"]
///
/// # Server
#[doc = "```ignore"]
#[doc = include_str!("websocket_axum.rs")]
#[doc = "```"]
pub mod websocket {}

/// Pipes to a child process.
///
/// This runs Remoc between a parent and a child process over the child's standard
/// input and output, without involving the network stack at all.
#[doc = "```ignore"]
#[doc = include_str!("process.rs")]
#[doc = "```"]
pub mod process {}

/// Unix domain sockets, using [Tokio](https://docs.rs/tokio/latest/tokio/net/struct.UnixStream.html).
///
/// A [UnixStream](https://docs.rs/tokio/latest/tokio/net/struct.UnixStream.html) is
/// split into its reading and writing half and handed to
/// [Connect::io](super::Connect::io), exactly like a TCP socket.
///
/// The socket is a file that remains when the server exits, and binding to an
/// existing file fails. Thus the server removes a socket file that no server is
/// listening on, but refuses to start if another server still accepts connections.
///
/// The server restricts the socket to the current user. Since this happens after
/// binding, place the socket in a directory that only the current user can access,
/// such as `$XDG_RUNTIME_DIR`, if other users must never be able to connect.
#[doc = "```ignore"]
#[doc = include_str!("unix.rs")]
#[doc = "```"]
pub mod unix {}

/// Windows named pipes, using [Tokio](https://docs.rs/tokio/latest/tokio/net/windows/named_pipe/index.html).
///
/// Use a local pipe name such as `r"\\.\pipe\remoc-example"`. Both ends are split
/// into reading and writing halves and passed to [Connect::io](super::Connect::io).
///
/// The server checks that no pipe instance already exists when it starts.
/// It creates a new listening instance before handling each
/// connected client. The client retries when all instances are busy; other open
/// errors, such as a missing server, are returned to the caller.
///
/// Tokio's default settings use byte mode and reject remote clients.
#[doc = "```ignore"]
#[doc = include_str!("named_pipe.rs")]
#[doc = "```"]
pub mod named_pipe {}
