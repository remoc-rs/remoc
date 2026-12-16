//! Item credits: every item received on a port costs credits in addition to its size.

use bytes::Buf;
use futures::{
    StreamExt,
    future::{join, join_all},
};
use std::time::Duration;
use wokio::time::{sleep, timeout};

#[cfg(all(target_family = "wasm", feature = "js"))]
use wasm_bindgen_test::wasm_bindgen_test;

use super::{cfg, connected_with_cfg};
use crate::loop_transport;
use remoc::chmux::{self, Capabilities, ChMuxError, LegacyCreditAccounting, Received, TrySendError};

/// Credits each item costs in addition to its size.
const ITEM_CREDITS: u32 = 128;

/// Configuration of an endpoint that does not support item credits, like Remoc before 0.20.11.
fn legacy_cfg() -> chmux::Cfg {
    chmux::Cfg { capabilities: Capabilities { item_credits: false, ..Default::default() }, ..cfg() }
}

/// Connects two multiplexers and runs them, returning the result of the second one.
async fn connected_with_result(
    a_cfg: chmux::Cfg, b_cfg: chmux::Cfg,
) -> (chmux::Client, chmux::Listener, wokio::task::JoinHandle<Result<(), String>>) {
    loop_transport!(0, a_tx, a_rx, b_tx, b_rx);
    let (a, b) = join(chmux::ChMux::new(a_cfg, a_tx, a_rx), chmux::ChMux::new(b_cfg, b_tx, b_rx)).await;
    let (a_mux, a_client, _a_server) = a.unwrap();
    let (b_mux, _b_client, b_server) = b.unwrap();

    wokio::spawn(async move {
        let _ = a_mux.run().await;
    });
    let b_res = wokio::spawn(async move { b_mux.run().await.map_err(|err| err.to_string()) });

    (a_client, b_server, b_res)
}

/// Empty messages cost item credits, so that the port receive buffer bounds how many
/// a receiver that does not consume them holds.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn empty_messages_cost_item_credits() {
    crate::init();

    let b_cfg = chmux::Cfg { port_receive_buffer: 10 * (1 + ITEM_CREDITS), ..cfg() };
    let (a_client, mut b_server) = connected_with_cfg(cfg(), b_cfg).await;
    let (mut a_tx, _a_rx) = a_client.connect_port().await.unwrap();
    let (_b_tx, mut b_rx) = b_server.accept().await.unwrap().unwrap();
    a_tx.set_global_credits_allowed(false);

    let mut sent = 0;
    loop {
        match a_tx.try_send(&Vec::new().into()) {
            Ok(()) => sent += 1,
            Err(TrySendError::Full) => break,
            Err(err) => panic!("sending failed: {err}"),
        }
    }
    assert_eq!(sent, 10);

    for _ in 0..sent {
        let data = timeout(Duration::from_secs(10), b_rx.recv()).await.unwrap().unwrap().unwrap();
        assert!(!data.has_remaining());
    }
}

/// Requests for received reports cost port credits, so that a sender requesting many
/// of them waits for credits instead of making the receiver hold them all.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn received_reports_cost_item_credits() {
    crate::init();

    let b_cfg = chmux::Cfg { port_receive_buffer: 4 * ITEM_CREDITS, ..cfg() };
    let (a_client, mut b_server, b_res) = connected_with_result(cfg(), b_cfg).await;
    let (a_tx, _a_rx) = a_client.connect_port().await.unwrap();
    let (_b_tx, mut b_rx) = b_server.accept().await.unwrap().unwrap();

    // Request many reports while the receiver does not receive.
    let reports = join_all((0..1000).map(|_| a_tx.all_received()));
    let reports = wokio::spawn(reports);
    sleep(Duration::from_millis(200)).await;
    assert!(!reports.is_finished(), "reports were answered without receiving");

    // Receiving answers them all, a few at a time as port credits allow.
    let receiving = wokio::spawn(async move {
        let _ = b_rx.recv().await;
    });
    timeout(Duration::from_secs(10), reports).await.expect("reports were not answered").unwrap();
    receiving.abort();
    assert!(!b_res.is_finished(), "receiving multiplexer terminated");
}

/// Without item credits, a port holds at most 256 requests for received reports.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn legacy_received_reports_limited() {
    crate::init();

    let (a_client, mut b_server, b_res) = connected_with_result(legacy_cfg(), cfg()).await;
    let (a_tx, _a_rx) = a_client.connect_port().await.unwrap();
    let (_b_tx, _b_rx) = b_server.accept().await.unwrap().unwrap();

    // 256 unanswered requests are accepted.
    let reports: Vec<_> = (0..256).map(|_| wokio::spawn(a_tx.all_received())).collect();
    sleep(Duration::from_millis(500)).await;
    assert!(!b_res.is_finished(), "256 requests for received reports were refused");

    // One more is a protocol error.
    let _report = wokio::spawn(a_tx.all_received());
    let res =
        timeout(Duration::from_secs(10), b_res).await.expect("receiving multiplexer still running").unwrap();
    let err = res.expect_err("receiving multiplexer did not fail");
    assert!(err.contains("received reports"), "unexpected error: {err}");

    drop(reports);
}

/// Without item credits, answered requests for received reports no longer count.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn legacy_received_reports_answered() {
    crate::init();

    let (a_client, mut b_server, b_res) = connected_with_result(legacy_cfg(), cfg()).await;
    let (a_tx, _a_rx) = a_client.connect_port().await.unwrap();
    let (_b_tx, mut b_rx) = b_server.accept().await.unwrap().unwrap();
    let receiving = wokio::spawn(async move {
        let _ = b_rx.recv().await;
    });

    for _ in 0..4 {
        let reports = join_all((0..200).map(|_| a_tx.all_received()));
        timeout(Duration::from_secs(10), reports).await.expect("reports were not answered");
    }

    assert!(!b_res.is_finished(), "receiving multiplexer terminated");
    receiving.abort();
}

/// An endpoint configured to refuse legacy credit accounting does not connect to an
/// endpoint without item credits, but does connect to one with them.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn legacy_credit_accounting_refused() {
    crate::init();

    let refuse = || chmux::Cfg { legacy_credit_accounting: LegacyCreditAccounting::Refuse, ..cfg() };

    loop_transport!(0, a_tx, a_rx, b_tx, b_rx);
    let (_a, b) =
        join(chmux::ChMux::new(legacy_cfg(), a_tx, a_rx), chmux::ChMux::new(refuse(), b_tx, b_rx)).await;
    match b {
        Err(ChMuxError::Protocol(err)) => assert!(err.contains("item credits"), "unexpected error: {err}"),
        Err(err) => panic!("unexpected error: {err}"),
        Ok(_) => panic!("connection without item credits was accepted"),
    }

    loop_transport!(0, a_tx, a_rx, b_tx, b_rx);
    let (a, b) = join(chmux::ChMux::new(cfg(), a_tx, a_rx), chmux::ChMux::new(refuse(), b_tx, b_rx)).await;
    assert!(a.is_ok() && b.is_ok(), "connection with item credits was refused");
}

/// Data and requests flow between an endpoint with and one without item credits,
/// using the legacy credit accounting in both directions.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn legacy_endpoint_communicates() {
    crate::init();

    for (a_cfg, b_cfg) in [(legacy_cfg(), cfg()), (cfg(), legacy_cfg())] {
        let a_cfg = chmux::Cfg { port_receive_buffer: 4, ..a_cfg };
        let b_cfg = chmux::Cfg { port_receive_buffer: 4, ..b_cfg };
        let (a_client, mut b_server, b_res) = connected_with_result(a_cfg, b_cfg).await;
        let (mut a_tx, mut a_rx) = a_client.connect_port().await.unwrap();
        let (mut b_tx, mut b_rx) = b_server.accept().await.unwrap().unwrap();
        a_tx.set_global_credits_allowed(false);
        b_tx.set_global_credits_allowed(false);

        let sending = wokio::spawn(async move {
            for i in 0..50u8 {
                a_tx.send(vec![i; 10].into()).await.unwrap();
            }
            a_tx.all_received().await;
            a_tx
        });
        for i in 0..50u8 {
            let data = timeout(Duration::from_secs(10), b_rx.recv()).await.unwrap().unwrap().unwrap();
            assert_eq!(Vec::from(data), vec![i; 10]);
        }
        // The report is answered when the application receives again.
        let receiving = wokio::spawn(async move {
            let _ = b_rx.recv().await;
        });
        let _a_tx = timeout(Duration::from_secs(10), sending).await.unwrap().unwrap();
        receiving.abort();

        b_tx.send(vec![1, 2, 3].into()).await.unwrap();
        let data = timeout(Duration::from_secs(10), a_rx.recv()).await.unwrap().unwrap().unwrap();
        assert_eq!(Vec::from(data), vec![1, 2, 3]);
        assert!(!b_res.is_finished(), "multiplexer terminated");
    }
}

/// A group of requests is sent although the credits left after a request are too few
/// for the next one: the sender waits for more instead of sending empty messages.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn requests_wait_for_credits() {
    crate::init();

    // Credits for two requests, without global credits.
    let b_cfg = chmux::Cfg { port_receive_buffer: 2 * (4 + ITEM_CREDITS), ..cfg() };
    let (a_client, mut b_server) = connected_with_cfg(cfg(), b_cfg).await;
    let (mut a_tx, _a_rx) = a_client.connect_port().await.unwrap();
    let (_b_tx, mut b_rx) = b_server.accept().await.unwrap().unwrap();
    a_tx.set_global_credits_allowed(false);

    // A message of one byte leaves credits for one request and three more.
    a_tx.send(vec![1].into()).await.unwrap();
    let reqs = (0..2).map(|_| a_tx.connect_req().unwrap()).collect();
    let connecting = wokio::spawn(async move { a_tx.connect(reqs).await.map(|connects| connects.len()) });

    // Receiving the message returns its credits, so that the second request is sent.
    match timeout(Duration::from_secs(10), b_rx.recv_any()).await.unwrap().unwrap() {
        Some(Received::Data(data)) => assert_eq!(Vec::from(data), vec![1]),
        other => panic!("unexpected receive result: {other:?}"),
    }
    match timeout(Duration::from_secs(10), b_rx.recv_any()).await.unwrap().unwrap() {
        Some(Received::Requests(requests)) => assert_eq!(requests.len(), 2),
        other => panic!("unexpected receive result: {other:?}"),
    }
    assert_eq!(timeout(Duration::from_secs(10), connecting).await.unwrap().unwrap().unwrap(), 2);
}
