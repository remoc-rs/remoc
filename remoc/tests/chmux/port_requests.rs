//! Port requests sent over a port in a group spanning several messages.

use bytes::Bytes;
use futures::{SinkExt, StreamExt, future::try_join};
use std::{io, time::Duration};
use wokio::time::{sleep, timeout};

#[cfg(all(target_family = "wasm", feature = "js"))]
use wasm_bindgen_test::wasm_bindgen_test;

use super::{cfg, connected_with_cfg};
use remoc::chmux::{self, Received, RecvChunkError};

/// The requests of a group that the remote endpoint aborts by finishing the port are
/// rejected, while the receiver stays alive.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn finished_port_rejects_aborted_requests() {
    crate::init();

    // The client can use four port numbers.
    let a_cfg = chmux::Cfg { max_ports: 4, ports_exhausted: chmux::OnPortsExhausted::Fail, ..cfg() };
    // The port credits of the server allow one request per message.
    let b_cfg = chmux::Cfg { port_receive_buffer: 4, ..cfg() };
    let (a_client, mut b_server) = connected_with_cfg(a_cfg, b_cfg).await;
    let (mut a_tx, _a_rx) = a_client.connect_port().await.unwrap();
    let (_b_tx, mut b_rx) = b_server.accept().await.unwrap().unwrap();
    let (mut c_tx, _c_rx) = a_client.connect_port().await.unwrap();
    let _c = b_server.accept().await.unwrap().unwrap();

    // Send a group of two requests, which uses the remaining port numbers: its first
    // message carries one of them, then the sender waits for port credits, which the
    // server returns only when its application receives. Give up waiting, which frees
    // the port number of the request not sent, and finish the port, aborting the group.
    let reqs = (0..2).map(|_| a_tx.connect_req().unwrap()).collect();
    assert!(timeout(Duration::from_millis(200), a_tx.connect(reqs)).await.is_err());
    drop(a_tx);

    // The server receives the end of the port, but no requests.
    match timeout(Duration::from_secs(10), b_rx.recv_any()).await.unwrap() {
        Ok(None) => (),
        other => panic!("unexpected receive result: {other:?}"),
    }

    // The request sent is rejected, which frees its port number at the client, although
    // the server keeps its receiver: then two requests can be made again.
    let freed = timeout(Duration::from_secs(10), async {
        loop {
            let reqs = (0..2).map(|_| c_tx.connect_req().unwrap()).collect();
            match timeout(Duration::from_millis(200), c_tx.connect(reqs)).await {
                // The port numbers were allocated and the sender waits for port credits.
                Err(_) => break,
                Ok(res) => {
                    assert!(res.is_err(), "the requests were sent without port credits");
                    sleep(Duration::from_millis(10)).await;
                }
            }
        }
    })
    .await;
    assert!(freed.is_ok(), "the requests of the aborted group were not rejected");

    drop(b_rx);
}

/// A group of port requests that cancels a chunked reception is delivered by the next
/// call of `recv_any`.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn requests_cancelling_chunks_are_delivered() {
    crate::init();

    // Messages larger than eight bytes are delivered chunk by chunk.
    let b_cfg = chmux::Cfg { chunk_size: 16, max_data_size: 8, ..cfg() };
    let (a_client, mut b_server) = connected_with_cfg(cfg(), b_cfg).await;
    let (mut a_tx, _a_rx) = a_client.connect_port().await.unwrap();
    let (_b_tx, mut b_rx) = b_server.accept().await.unwrap().unwrap();

    // Start a chunked message and abandon it, then send a request.
    let mut chunks = a_tx.send_chunks();
    for _ in 0..2 {
        chunks = chunks.send(vec![1u8; 16].into()).await.unwrap();
    }
    drop(chunks);
    let req = a_tx.connect_req().unwrap();
    let connect = a_tx.connect(vec![req]).await.unwrap().remove(0);

    let received = timeout(Duration::from_secs(10), async {
        match b_rx.recv_any().await.unwrap() {
            Some(Received::Chunks) => (),
            other => panic!("unexpected receive result: {other:?}"),
        }
        loop {
            match b_rx.recv_chunk().await {
                Ok(Some(_)) => (),
                Ok(None) => panic!("an abandoned message was reported as complete"),
                Err(RecvChunkError::Cancelled) => break,
                Err(err) => panic!("receiving chunks failed: {err}"),
            }
        }
        b_rx.recv_any().await.unwrap()
    })
    .await
    .expect("the request was not delivered");

    match received {
        Some(Received::Requests(mut reqs)) => {
            assert_eq!(reqs.len(), 1);
            let _port = reqs.remove(0).accept().await.unwrap();
        }
        other => panic!("unexpected receive result: {other:?}"),
    }
    timeout(Duration::from_secs(10), connect).await.unwrap().unwrap();
}

/// A `PortData` message without ports is a protocol error, since it would cost no credits.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn empty_port_data_is_protocol_error() {
    crate::init();

    // Relay from B to A that injects an empty `PortData` message after the first `Data`
    // message of B, on the same port.
    let (b_tx, mut b_out) = futures::channel::mpsc::channel::<Bytes>(16);
    let (a_tx, b_rx) = futures::channel::mpsc::channel::<Bytes>(16);
    let (mut fwd_tx, a_rx) = futures::channel::mpsc::channel::<Bytes>(16);
    wokio::spawn(async move {
        let mut inject = None;
        let mut injected = false;
        while let Some(frame) = b_out.next().await {
            // The payload of a data message follows its header.
            let payload = inject.take();
            if !injected && payload.is_none() && frame.first() == Some(&0x07) {
                // Data header: type, port reference as varint, flags with the side flag 0x10.
                let port_len = frame[1..].iter().position(|b| b & 0x80 == 0).unwrap() + 1;
                let mut port_data = vec![0x08];
                port_data.extend_from_slice(&frame[1..1 + port_len]);
                // Same side flag, first and last chunk of a group.
                port_data.push((frame[1 + port_len] & 0x10) | 0x03);
                inject = Some(Bytes::from(port_data));
            }
            if fwd_tx.send(frame).await.is_err() {
                break;
            }
            if let Some(port_data) = payload {
                injected = true;
                if fwd_tx.send(port_data).await.is_err() {
                    break;
                }
            }
        }
    });

    let ((a_mux, _a_client, mut a_server), (b_mux, b_client, _b_server)) = try_join(
        chmux::ChMux::new(cfg(), a_tx, a_rx.map(Ok::<_, io::Error>)),
        chmux::ChMux::new(cfg(), b_tx, b_rx.map(Ok::<_, io::Error>)),
    )
    .await
    .unwrap();
    let a_mux = wokio::spawn(a_mux.run());
    wokio::spawn(async move {
        let _ = b_mux.run().await;
    });

    let (b_port, a_port) =
        tokio::join!(b_client.connect_port(), async { a_server.accept().await.unwrap().unwrap() });
    let (mut b_tx, _b_rx) = b_port.unwrap();
    let (_a_tx, _a_rx) = a_port;
    b_tx.send(Bytes::from_static(b"data")).await.unwrap();

    match timeout(Duration::from_secs(10), a_mux).await.expect("multiplexer still running").unwrap() {
        Err(chmux::ChMuxError::Protocol(err)) => {
            assert!(err.contains("without ports"), "unexpected error: {err}")
        }
        other => panic!("unexpected multiplexer result: {other:?}"),
    }
}
