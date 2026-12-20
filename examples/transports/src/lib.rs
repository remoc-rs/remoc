//! Compile-checks the transport snippets embedded into the Remoc documentation.
//!
//! The snippets live inside `remoc/src/` so that `include_str!` keeps working in
//! the published crate; they are pulled in here by path.
//!
//! The placeholder types the snippets exchange over the initial base channel are
//! defined here, standing in for the types a real application would use.

/// The initial request; replace this with your own type.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct MyInitialReq {}

/// The initial response; replace this with your own type.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct MyInitialRsp {}

#[path = "../../../remoc/src/connect/transports/aggligator.rs"]
pub mod aggligator;

#[path = "../../../remoc/src/connect/transports/iroh_client.rs"]
pub mod iroh_client;

#[path = "../../../remoc/src/connect/transports/iroh_server.rs"]
pub mod iroh_server;

#[cfg(windows)]
#[path = "../../../remoc/src/connect/transports/named_pipe.rs"]
pub mod named_pipe;

#[path = "../../../remoc/src/connect/transports/process.rs"]
pub mod process;

#[path = "../../../remoc/src/connect/transports/quic_client.rs"]
pub mod quic_client;

#[path = "../../../remoc/src/connect/transports/quic_server.rs"]
pub mod quic_server;

#[path = "../../../remoc/src/connect/transports/tcp.rs"]
pub mod tcp;

#[path = "../../../remoc/src/connect/transports/tls_client.rs"]
pub mod tls_client;

#[path = "../../../remoc/src/connect/transports/tls_server.rs"]
pub mod tls_server;

#[cfg(unix)]
#[path = "../../../remoc/src/connect/transports/unix.rs"]
pub mod unix;

#[path = "../../../remoc/src/connect/transports/websocket_axum.rs"]
pub mod websocket_axum;

#[path = "../../../remoc/src/connect/transports/websocket_client.rs"]
pub mod websocket_client;
