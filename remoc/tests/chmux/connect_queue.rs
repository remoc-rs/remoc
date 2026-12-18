//! Limit on outstanding connection requests.

use bytes::Bytes;
use futures::{SinkExt, StreamExt, future::try_join};
use std::{io, time::Duration};
use wokio::time::sleep;

#[cfg(all(target_family = "wasm", feature = "js"))]
use wasm_bindgen_test::wasm_bindgen_test;

use super::{cfg, panic_with_mux_result};
use crate::loop_transport;
use remoc::chmux;

/// Port requests sent over a port without pre-connecting hold no connection request
/// credit of the requester, yet the remote endpoint counts them as outstanding
/// connection requests. An `OpenPort` request made within the requester's credit
/// limit must still be accepted while such requests are pending.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn port_data_requests_do_not_exhaust_connect_queue() {
    crate::init();

    loop_transport!(0, a_tx, a_rx, b_tx, b_rx);
    let ((a_mux, a_client, _a_server), (b_mux, _b_client, mut b_server)) =
        try_join(chmux::ChMux::new(cfg(), a_tx, a_rx), chmux::ChMux::new(cfg(), b_tx, b_rx)).await.unwrap();
    wokio::spawn(async move {
        let _ = a_mux.run().await;
    });
    let b_mux = wokio::spawn(b_mux.run());

    // Open a port and accept it at the remote endpoint.
    let (a_port, b_port) =
        tokio::join!(a_client.connect_port(), async { b_server.accept().await.unwrap().unwrap() });
    let (mut a_tx, _a_rx) = a_port.unwrap();
    let (_b_tx, mut b_port_rx) = b_port;

    // Send as many port requests over the port as the connect queue holds, without
    // pre-connecting them.
    let queue = usize::from(cfg().connect_queue);
    let reqs = (0..queue).map(|_| a_tx.connect_req().unwrap()).collect();
    let _connects = a_tx.connect(reqs).await.unwrap();

    // Receive them at the remote endpoint, but neither accept nor reject them,
    // so that they stay outstanding.
    let _reqs = match b_port_rx.recv_any().await {
        Ok(Some(chmux::Received::Requests(reqs))) => {
            assert_eq!(reqs.len(), queue);
            reqs
        }
        other => panic_with_mux_result(format!("receiving port requests failed: {other:?}"), b_mux).await,
    };

    // A connection request within the credit limit of the requester must reach
    // the remote listener.
    let connect = a_client.connect(a_client.connect_req().unwrap());
    match b_server.accept().await {
        Ok(Some(_)) => (),
        other => panic_with_mux_result(format!("accepting connection request failed: {other:?}"), b_mux).await,
    }
    connect.await.unwrap();
}

/// A repeated `ClientFinish` is ignored: it must not fill the queues of the listener, which
/// would end the connection with a protocol error.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn repeated_client_finish_is_ignored() {
    crate::init();

    // Relay from B to A that repeats each `ClientFinish` message more often than the queues of
    // the listener of A have room for.
    let repeats = usize::from(cfg().connect_queue) + 4;
    let (b_tx, mut b_out) = futures::channel::mpsc::channel::<Bytes>(16);
    let (a_tx, b_rx) = futures::channel::mpsc::channel::<Bytes>(16);
    let (mut fwd_tx, a_rx) = futures::channel::mpsc::channel::<Bytes>(16);
    wokio::spawn(async move {
        while let Some(frame) = b_out.next().await {
            let n = if frame.as_ref() == [0x0d] { repeats } else { 1 };
            for _ in 0..n {
                if fwd_tx.send(frame.clone()).await.is_err() {
                    return;
                }
            }
        }
    });

    let ((a_mux, a_client, _a_server), (b_mux, b_client, mut b_server)) = try_join(
        chmux::ChMux::new(cfg(), a_tx, a_rx.map(Ok::<_, io::Error>)),
        chmux::ChMux::new(cfg(), b_tx, b_rx.map(Ok::<_, io::Error>)),
    )
    .await
    .unwrap();
    let a_mux = wokio::spawn(a_mux.run());
    wokio::spawn(async move {
        let _ = b_mux.run().await;
    });

    // B sends `ClientFinish` once its client is dropped; the listener of A accepts nothing, so
    // that its queues would fill up.
    drop(b_client);
    sleep(Duration::from_millis(500)).await;

    // A still runs: the answer to a port opened by A arrives after the repeated messages.
    let (a_port, b_port) =
        tokio::join!(a_client.connect_port(), async { b_server.accept().await.unwrap().unwrap() });
    match a_port {
        Ok(_) => drop(b_port),
        Err(err) => panic_with_mux_result(format!("connecting failed: {err:?}"), a_mux).await,
    }
}
