//! Reconnecting over a transport that still contains messages of a previous connection.

use bytes::Bytes;
use futures::{SinkExt, StreamExt, future::try_join, stream};
use std::{
    io,
    sync::{Arc, Mutex},
    time::Duration,
};

#[cfg(all(target_family = "wasm", feature = "js"))]
use wasm_bindgen_test::wasm_bindgen_test;

use super::{cfg, panic_with_mux_result};
use remoc::chmux;

/// Runs a connection from B to A in which B requests a port, and returns the frames B sent.
async fn previous_connection(b_cfg: chmux::Cfg) -> Vec<Bytes> {
    let recorded = Arc::new(Mutex::new(Vec::new()));

    let (b_tx, mut b_out) = futures::channel::mpsc::channel::<Bytes>(16);
    let (a_tx, b_rx) = futures::channel::mpsc::channel::<Bytes>(16);
    let (mut fwd_tx, a_rx) = futures::channel::mpsc::channel::<Bytes>(16);
    let rec = recorded.clone();
    wokio::spawn(async move {
        while let Some(frame) = b_out.next().await {
            rec.lock().unwrap().push(frame.clone());
            if fwd_tx.send(frame).await.is_err() {
                break;
            }
        }
    });

    let ((a_mux, _a_client, mut a_server), (b_mux, b_client, _b_server)) = try_join(
        chmux::ChMux::new(cfg(), a_tx, a_rx.map(Ok::<_, io::Error>)),
        chmux::ChMux::new(b_cfg, b_tx, b_rx.map(Ok::<_, io::Error>)),
    )
    .await
    .unwrap();
    let a_mux = wokio::spawn(a_mux.run());
    let b_mux = wokio::spawn(b_mux.run());

    let (b_port, a_port) =
        tokio::join!(b_client.connect_port(), async { a_server.accept().await.unwrap().unwrap() });
    let (mut b_tx, _b_rx) = b_port.unwrap();
    let (_a_tx, mut a_rx) = a_port;
    b_tx.send(Bytes::from_static(b"old")).await.unwrap();
    assert_eq!(Vec::from(a_rx.recv().await.unwrap().unwrap()), b"old");

    // The connection breaks: the frames B sent stay in the transport.
    a_mux.abort();
    b_mux.abort();
    recorded.lock().unwrap().clone()
}

/// With the acknowledged handshake, A is established on the handshake of the new connection
/// although the transport to it still contains the complete handshake, a port request and data
/// of the previous connection, and A never sees that request.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn acknowledged_handshake_ignores_previous_connection() {
    crate::init();

    let ack_cfg = chmux::Cfg { acknowledged_handshake: true, ..cfg() };
    let stale = previous_connection(ack_cfg.clone()).await;

    // The new connection: what B sends to A follows the frames of the previous connection.
    let (b_tx, b_out) = futures::channel::mpsc::channel::<Bytes>(16);
    let (a_tx, b_rx) = futures::channel::mpsc::channel::<Bytes>(16);
    let a_rx = stream::iter(stale).chain(b_out).map(Ok::<_, io::Error>);

    let ((a_mux, _a_client, mut a_server), (b_mux, b_client, _b_server)) = try_join(
        chmux::ChMux::new(ack_cfg.clone(), a_tx, a_rx),
        chmux::ChMux::new(ack_cfg.clone(), b_tx, b_rx.map(Ok::<_, io::Error>)),
    )
    .await
    .unwrap();
    let a_mux = wokio::spawn(a_mux.run());
    wokio::spawn(async move {
        let _ = b_mux.run().await;
    });

    // The first request A receives is the one of the new connection.
    let (b_port, a_port) = tokio::join!(b_client.connect_port(), a_server.accept());
    let (mut b_tx, _b_rx) = b_port.unwrap();
    let (_a_tx, mut a_rx) = match a_port {
        Ok(Some(port)) => port,
        other => panic_with_mux_result(format!("accepting failed: {other:?}"), a_mux).await,
    };
    b_tx.send(Bytes::from_static(b"new")).await.unwrap();
    match a_rx.recv().await {
        Ok(Some(data)) => assert_eq!(Vec::from(data), b"new"),
        other => panic_with_mux_result(format!("receiving failed: {other:?}"), a_mux).await,
    }

    // No request of the previous connection follows.
    assert!(wokio::time::timeout(Duration::from_millis(200), a_server.accept()).await.is_err());
}

/// An endpoint that does not ask for an acknowledgement still acknowledges, so that the other
/// endpoint can ask for it.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn acknowledged_handshake_with_plain_endpoint() {
    crate::init();

    let ack_cfg = chmux::Cfg { acknowledged_handshake: true, ..cfg() };
    let stale = previous_connection(cfg()).await;

    let (b_tx, b_out) = futures::channel::mpsc::channel::<Bytes>(16);
    let (a_tx, b_rx) = futures::channel::mpsc::channel::<Bytes>(16);
    let a_rx = stream::iter(stale).chain(b_out).map(Ok::<_, io::Error>);

    let ((a_mux, _a_client, mut a_server), (b_mux, b_client, _b_server)) = try_join(
        chmux::ChMux::new(ack_cfg, a_tx, a_rx),
        chmux::ChMux::new(cfg(), b_tx, b_rx.map(Ok::<_, io::Error>)),
    )
    .await
    .unwrap();
    let a_mux = wokio::spawn(a_mux.run());
    wokio::spawn(async move {
        let _ = b_mux.run().await;
    });

    let (b_port, a_port) = tokio::join!(b_client.connect_port(), a_server.accept());
    let (mut b_tx, _b_rx) = b_port.unwrap();
    let (_a_tx, mut a_rx) = match a_port {
        Ok(Some(port)) => port,
        other => panic_with_mux_result(format!("accepting failed: {other:?}"), a_mux).await,
    };
    b_tx.send(Bytes::from_static(b"new")).await.unwrap();
    match a_rx.recv().await {
        Ok(Some(data)) => assert_eq!(Vec::from(data), b"new"),
        other => panic_with_mux_result(format!("receiving failed: {other:?}"), a_mux).await,
    }
    assert!(wokio::time::timeout(Duration::from_millis(200), a_server.accept()).await.is_err());
}

/// Without the acknowledged handshake, A is established on the handshake of the previous
/// connection and processes its messages until the `Reset` of the new connection makes it fail.
/// Whether the request of the previous connection reaches the application depends on timing.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn plain_handshake_uses_previous_connection() {
    crate::init();

    let stale = previous_connection(cfg()).await;

    let (b_tx, b_out) = futures::channel::mpsc::channel::<Bytes>(16);
    let (a_tx, b_rx) = futures::channel::mpsc::channel::<Bytes>(16);
    let a_rx = stream::iter(stale).chain(b_out).map(Ok::<_, io::Error>);

    let ((a_mux, _a_client, _a_server), (b_mux, _b_client, _b_server)) = try_join(
        chmux::ChMux::new(cfg(), a_tx, a_rx),
        chmux::ChMux::new(cfg(), b_tx, b_rx.map(Ok::<_, io::Error>)),
    )
    .await
    .unwrap();
    let a_mux = wokio::spawn(a_mux.run());
    wokio::spawn(async move {
        let _ = b_mux.run().await;
    });

    // The `Reset` of the new connection makes A fail.
    match wokio::time::timeout(Duration::from_secs(5), a_mux).await {
        Ok(Ok(Err(chmux::ChMuxError::Reset))) => (),
        other => panic!("multiplexer did not fail with Reset: {other:?}"),
    }
}
