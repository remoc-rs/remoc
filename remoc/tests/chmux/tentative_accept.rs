//! Tentative acceptance of pre-connected connection requests.

use bytes::Bytes;
use futures::{SinkExt, StreamExt, future::try_join};
use std::{future::Future, io, time::Duration};
use wokio::time::timeout;

#[cfg(all(target_family = "wasm", feature = "js"))]
use wasm_bindgen_test::wasm_bindgen_test;

use super::{cfg, connected, connected_with_cfg, spawn_forwarder};
use remoc::chmux::{self, OnPortsExhausted, Received, RecvError, SendError, TentativeAcceptError};

/// Time an exchange is given before the test fails.
const LIMIT: Duration = Duration::from_secs(60);

/// A tentatively accepted port that is rejected afterwards is reported as rejected
/// to the requester, even though data has already been exchanged over it.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn reject_after_tentative_accept() {
    crate::init();
    let (a_client, mut b_server) = connected().await;

    // Pre-connecting allows sending data before the request has been answered.
    let req = a_client.connect_req().unwrap().pre_connect().await;
    assert!(req.is_pre_connected(), "port was not pre-connected");
    let (mut a_tx, mut a_rx) = a_client.connect(req).await.unwrap();
    a_tx.send("hello".into()).await.unwrap();

    let b_req = b_server.inspect().await.unwrap().unwrap();
    assert!(b_req.is_pre_connected());
    let (b_tx, mut b_rx, guard) = b_req.accept_tentatively().await.unwrap();

    // Data sent before the decision arrives at the tentatively accepted port.
    let msg = b_rx.recv().await.unwrap().unwrap();
    assert_eq!(Vec::from(msg), b"hello");

    // Reject the connection after having accepted it and discard the port.
    guard.reject(false).await;
    drop(b_tx);
    drop(b_rx);

    // The requester learns why the port went away.
    match a_rx.recv().await {
        Err(RecvError::Rejected { no_ports: false }) => (),
        other => panic!("unexpected receive result: {other:?}"),
    }
    loop {
        match a_tx.send("more".into()).await {
            Err(SendError::Rejected { no_ports: false }) => break,
            Ok(()) => continue,
            other => panic!("unexpected send result: {other:?}"),
        }
    }
}

/// A rejection reports whether the remote endpoint ran out of ports.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn reject_after_tentative_accept_no_ports() {
    crate::init();
    let (a_client, mut b_server) = connected().await;

    let req = a_client.connect_req().unwrap().pre_connect().await;
    let (_a_tx, mut a_rx) = a_client.connect(req).await.unwrap();

    let b_req = b_server.inspect().await.unwrap().unwrap();
    let (b_tx, b_rx, guard) = b_req.accept_tentatively().await.unwrap();
    guard.reject(true).await;
    drop(b_tx);
    drop(b_rx);

    match a_rx.recv().await {
        Err(RecvError::Rejected { no_ports: true }) => (),
        other => panic!("unexpected receive result: {other:?}"),
    }
}

/// A tentatively accepted port that is confirmed works like a normally accepted one
/// and ends without error.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn confirm_after_tentative_accept() {
    crate::init();
    let (a_client, mut b_server) = connected().await;

    let req = a_client.connect_req().unwrap().pre_connect().await;
    let (mut a_tx, mut a_rx) = a_client.connect(req).await.unwrap();
    a_tx.send("ping".into()).await.unwrap();

    let b_req = b_server.inspect().await.unwrap().unwrap();
    let (mut b_tx, mut b_rx, guard) = b_req.accept_tentatively().await.unwrap();
    guard.accept();

    assert_eq!(Vec::from(b_rx.recv().await.unwrap().unwrap()), b"ping");
    b_tx.send("pong".into()).await.unwrap();
    assert_eq!(Vec::from(a_rx.recv().await.unwrap().unwrap()), b"pong");

    // Closing the confirmed port is not reported as a rejection.
    drop(b_tx);
    drop(b_rx);
    assert!(a_rx.recv().await.unwrap().is_none(), "confirmed port reported an error");
}

/// Checks that the multiplexer connection still works by opening a new port.
async fn assert_connection_alive(a_client: &chmux::Client, b_server: &mut chmux::Listener) {
    // Connect and accept concurrently, since the port is not pre-connected when earlier
    // requests still hold all connect credits. Connecting then waits for the acceptance.
    let (a_port, b_port) =
        try_join(timeout(LIMIT, a_client.connect_port()), timeout(LIMIT, b_server.accept())).await.unwrap();
    let (mut a_tx, _a_rx) = a_port.unwrap();
    let (_b_tx, mut b_rx) = b_port.unwrap().unwrap();
    a_tx.send("still alive".into()).await.unwrap();
    assert_eq!(Vec::from(timeout(LIMIT, b_rx.recv()).await.unwrap().unwrap().unwrap()), b"still alive");
}

/// A tentatively accepted port can be rejected after both endpoints have dropped it.
///
/// The rejection must not arrive at the requester after it has freed the port, since
/// that terminates the whole multiplexer connection.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn reject_after_tentative_accept_of_dropped_port() {
    crate::init();
    let (a_client, mut b_server) = connected().await;

    let req = a_client.connect_req().unwrap().pre_connect().await;
    let (a_tx, a_rx) = timeout(LIMIT, a_client.connect(req)).await.unwrap().unwrap();
    let b_req = timeout(LIMIT, b_server.inspect()).await.unwrap().unwrap().unwrap();
    let (b_tx, b_rx, guard) = timeout(LIMIT, b_req.accept_tentatively()).await.unwrap().unwrap();

    // Both endpoints drop the port before the decision has been made.
    drop((a_tx, a_rx, b_tx, b_rx));
    wokio::time::sleep(Duration::from_millis(100)).await;
    guard.reject(false).await;
    wokio::time::sleep(Duration::from_millis(100)).await;

    assert_connection_alive(&a_client, &mut b_server).await;
}

/// The requester learns about a rejection, even when the tentatively accepted port was
/// dropped before it was rejected.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn rejection_precedes_closure_of_tentatively_accepted_port() {
    crate::init();
    let (a_client, mut b_server) = connected().await;

    let req = a_client.connect_req().unwrap().pre_connect().await;
    let (_a_tx, mut a_rx) = timeout(LIMIT, a_client.connect(req)).await.unwrap().unwrap();
    let b_req = timeout(LIMIT, b_server.inspect()).await.unwrap().unwrap().unwrap();
    let (b_tx, b_rx, guard) = timeout(LIMIT, b_req.accept_tentatively()).await.unwrap().unwrap();
    drop((b_tx, b_rx));

    // The closure of the port is held back while the decision is pending.
    assert!(
        timeout(Duration::from_millis(100), a_rx.recv()).await.is_err(),
        "port closed before decision was made"
    );

    guard.reject(true).await;
    match timeout(LIMIT, a_rx.recv()).await.unwrap() {
        Err(RecvError::Rejected { no_ports: true }) => (),
        other => panic!("unexpected receive result: {other:?}"),
    }

    assert_connection_alive(&a_client, &mut b_server).await;
}

/// The closure of a tentatively accepted port that was dropped before it was confirmed
/// is reported once it has been confirmed.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn closure_after_confirmation_of_dropped_port() {
    crate::init();
    let (a_client, mut b_server) = connected().await;

    let req = a_client.connect_req().unwrap().pre_connect().await;
    let (_a_tx, mut a_rx) = timeout(LIMIT, a_client.connect(req)).await.unwrap().unwrap();
    let b_req = timeout(LIMIT, b_server.inspect()).await.unwrap().unwrap().unwrap();
    let (b_tx, b_rx, guard) = timeout(LIMIT, b_req.accept_tentatively()).await.unwrap().unwrap();
    drop((b_tx, b_rx));

    assert!(
        timeout(Duration::from_millis(100), a_rx.recv()).await.is_err(),
        "port closed before decision was made"
    );

    guard.accept();
    assert!(timeout(LIMIT, a_rx.recv()).await.unwrap().unwrap().is_none(), "confirmed port reported an error");

    assert_connection_alive(&a_client, &mut b_server).await;
}

/// Dropping a pre-connected request is reported as a rejection to the requester,
/// not as the closure of the port, and does not disturb the connection, also when
/// the requester drops the port concurrently.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test(flavor = "multi_thread"))]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn drop_pre_connected_request() {
    crate::init();
    let (a_client, mut b_server) = connected().await;

    for i in 0..200 {
        let req = a_client.connect_req().unwrap().pre_connect().await;
        assert!(req.is_pre_connected(), "port was not pre-connected");
        let (a_tx, mut a_rx) = timeout(LIMIT, a_client.connect(req)).await.unwrap().unwrap();
        let b_req = timeout(LIMIT, b_server.inspect()).await.unwrap().unwrap().unwrap();

        if i % 2 == 0 {
            drop(b_req);
            match timeout(LIMIT, a_rx.recv()).await.unwrap() {
                Err(RecvError::Rejected { no_ports: false }) => (),
                other => panic!("unexpected receive result: {other:?}"),
            }
        } else {
            drop((a_tx, a_rx));
            drop(b_req);
        }
    }

    assert_connection_alive(&a_client, &mut b_server).await;
}

/// A request that was not pre-connected cannot be accepted tentatively, since its
/// requester is still waiting for the accept/reject decision.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn tentative_accept_requires_pre_connect() {
    crate::init();
    let (a_client, mut b_server) = connected().await;

    let req = a_client.connect_req().unwrap();
    assert!(!req.is_pre_connected());
    let connect = a_client.connect(req);

    let b_req = b_server.inspect().await.unwrap().unwrap();
    assert!(!b_req.is_pre_connected());
    match b_req.accept_tentatively().await {
        Err(TentativeAcceptError::NotPreConnected) => (),
        Ok(_) => panic!("tentatively accepted a request that was not pre-connected"),
        Err(err) => panic!("unexpected error: {err:?}"),
    }

    // The request is rejected when it is dropped.
    assert!(matches!(connect.await, Err(chmux::ConnectError::Rejected)));
}

/// A port that is rejected by the final endpoint is reported as rejected to the
/// originator, even when it was pre-connected through a forwarder.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn forwarded_port_rejection_reaches_originator() {
    crate::init();

    // A <-> B <-> C, where B forwards between A and C.
    let (a_client, mut b_a_server) = connected().await;
    let (b_c_client, mut c_server) = connected().await;

    let (a_tx, a_rx) = a_client.connect_port().await.unwrap();
    let b_a = b_a_server.accept().await.unwrap().unwrap();
    let b_c = b_c_client.connect_port().await.unwrap();
    spawn_forwarder(b_a, b_c);
    let (_c_tx, mut c_rx) = c_server.accept().await.unwrap().unwrap();

    // Open a pre-connected port through the forwarder.
    let mut a_tx = a_tx;
    let req = a_tx.connect_req().unwrap().pre_connect().await;
    assert!(req.is_pre_connected(), "port was not pre-connected");
    let connect = a_tx.connect(vec![req]).await.unwrap().remove(0);
    let (_sub_tx, mut sub_rx) = connect.await.unwrap();

    // The final endpoint rejects it.
    match c_rx.recv_any().await.unwrap() {
        Some(Received::Requests(mut reqs)) => {
            assert_eq!(reqs.len(), 1);
            let req = reqs.remove(0);
            assert!(req.is_pre_connected(), "forwarded port lost its pre-connection");
            req.reject(true).await;
        }
        other => panic!("unexpected receive result: {other:?}"),
    }

    // The rejection, including its reason, arrives at the originator.
    match sub_rx.recv().await {
        Err(RecvError::Rejected { no_ports: true }) => (),
        other => panic!("unexpected receive result: {other:?}"),
    }

    drop(a_rx);
}

/// The rejection of a forwarded port must reach the originator before the port is
/// closed, also when the originator has already given up on the port.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn forwarded_port_rejection_after_originator_gave_up() {
    crate::init();

    let (a_client, mut b_a_server) = connected().await;
    let (b_c_client, mut c_server) = connected().await;

    let (mut a_tx, a_rx) = a_client.connect_port().await.unwrap();
    let b_a = b_a_server.accept().await.unwrap().unwrap();
    let b_c = b_c_client.connect_port().await.unwrap();
    spawn_forwarder(b_a, b_c);
    let (_c_tx, mut c_rx) = c_server.accept().await.unwrap().unwrap();

    let req = a_tx.connect_req().unwrap().pre_connect().await;
    let connect = a_tx.connect(vec![req]).await.unwrap().remove(0);
    let (sub_tx, sub_rx) = connect.await.unwrap();

    // The originator loses interest in the port before the rejection arrives.
    drop(sub_tx);
    drop(sub_rx);

    match c_rx.recv_any().await.unwrap() {
        Some(Received::Requests(mut reqs)) => reqs.remove(0).reject(false).await,
        other => panic!("unexpected receive result: {other:?}"),
    }

    // The rejection must not arrive for a port that has already been freed, since
    // that terminates the whole multiplexer connection.
    wokio::time::sleep(Duration::from_millis(200)).await;
    a_tx.send("still alive".into()).await.unwrap();
    drop(a_rx);
}

/// A forwarder that runs out of ports rejects the port it cannot forward, but keeps
/// forwarding the channel that carried the request.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn forwarded_port_exhaustion_keeps_channel_alive() {
    crate::init();

    // A <-> B <-> C, where the connection between A and B must allow enough concurrent
    // connect requests, while B has no port left for the connection to C once the
    // channel that is forwarded has been established.
    const PORTS: usize = 4;
    let wide_cfg = chmux::Cfg { connect_queue: PORTS as u16 * 2, ..cfg() };
    let (a_client, mut b_a_server) = connected_with_cfg(wide_cfg.clone(), wide_cfg).await;
    let b_cfg = chmux::Cfg { max_ports: 1, connect_queue: 1, ports_exhausted: OnPortsExhausted::Fail, ..cfg() };
    let (b_c_client, mut c_server) = connected_with_cfg(b_cfg, cfg()).await;

    let (mut a_tx, mut a_rx) = a_client.connect_port().await.unwrap();
    let b_a = b_a_server.accept().await.unwrap().unwrap();
    let b_c = b_c_client.connect_port().await.unwrap();
    spawn_forwarder(b_a, b_c);
    let (mut c_tx, mut c_rx) = c_server.accept().await.unwrap().unwrap();

    // Request ports that the forwarder has no local port for.
    let mut reqs = Vec::new();
    for _ in 0..PORTS {
        reqs.push(a_tx.connect_req().unwrap().pre_connect().await);
    }
    let connects = a_tx.connect(reqs).await.unwrap();

    // Each of them is reported as rejected for lack of ports.
    for connect in connects {
        let (_sub_tx, mut sub_rx) = connect.await.unwrap();
        match sub_rx.recv().await {
            Err(RecvError::Rejected { no_ports: true }) => (),
            other => panic!("unexpected receive result: {other:?}"),
        }
    }

    // The channel that carried the requests keeps working in both directions.
    a_tx.send("still forwarding".into()).await.unwrap();
    assert_eq!(Vec::from(c_rx.recv().await.unwrap().unwrap()), b"still forwarding");
    c_tx.send("in both directions".into()).await.unwrap();
    assert_eq!(Vec::from(a_rx.recv().await.unwrap().unwrap()), b"in both directions");
}

/// A pre-connected port that is sent over a port arrives pre-connected, also when it
/// carries an id that differs from its port number.
///
/// The id and the pre-connect flag are encoded independently of each other, so a
/// differing id must not affect whether the port is pre-connected.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn pre_connect_survives_id() {
    crate::init();
    let (a_client, mut b_server) = connected().await;

    let (mut a_tx, _a_rx) = timeout(LIMIT, a_client.connect_port()).await.unwrap().unwrap();
    let (_b_tx, mut b_rx) = timeout(LIMIT, b_server.accept()).await.unwrap().unwrap().unwrap();

    let req = timeout(LIMIT, a_tx.connect_req().unwrap().with_id(4711).pre_connect()).await.unwrap();
    assert!(req.is_pre_connected(), "port was not pre-connected");
    let _connect = timeout(LIMIT, a_tx.connect(vec![req])).await.unwrap().unwrap().remove(0);

    match timeout(LIMIT, b_rx.recv_any()).await.unwrap().unwrap() {
        Some(Received::Requests(reqs)) => {
            assert_eq!(reqs[0].id(), 4711, "the id was lost");
            assert!(reqs[0].is_pre_connected(), "the pre-connect flag was lost in transit");
        }
        other => panic!("unexpected receive result: {other:?}"),
    }
}

/// Only the ports that are pre-connected arrive pre-connected, when a batch of ports
/// mixes pre-connected and normal ones.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn pre_connect_of_mixed_ports() {
    crate::init();
    let (a_client, mut b_server) = connected().await;

    let (mut a_tx, _a_rx) = timeout(LIMIT, a_client.connect_port()).await.unwrap().unwrap();
    let (_b_tx, mut b_rx) = timeout(LIMIT, b_server.accept()).await.unwrap().unwrap().unwrap();

    // Every second port is pre-connected and all of them carry a custom id.
    let mut reqs = Vec::new();
    for i in 0..4u32 {
        let req = a_tx.connect_req().unwrap().with_id(100 + i);
        let req = if i % 2 == 0 { timeout(LIMIT, req.pre_connect()).await.unwrap() } else { req };
        assert_eq!(req.is_pre_connected(), i % 2 == 0);
        reqs.push(req);
    }
    let _connects = timeout(LIMIT, a_tx.connect(reqs)).await.unwrap().unwrap();

    match timeout(LIMIT, b_rx.recv_any()).await.unwrap().unwrap() {
        Some(Received::Requests(reqs)) => {
            assert_eq!(reqs.len(), 4, "not all ports arrived");
            for (i, req) in reqs.iter().enumerate() {
                assert_eq!(req.id(), 100 + i as u32, "the id of port {i} was lost");
                assert_eq!(
                    req.is_pre_connected(),
                    i % 2 == 0,
                    "port {i} arrived with the wrong pre-connect state"
                );
            }
        }
        other => panic!("unexpected receive result: {other:?}"),
    }
}

/// Pre-connects a port whose request is answered by `answer`, while the relay to the requester
/// replaces each `PortOpened` or `Rejected` message by those that `relay` returns for it.
///
/// Returns the result of the multiplexer of the requester.
async fn relayed_answer<Fut>(
    relay: impl Fn(&Bytes) -> Vec<Bytes> + Send + 'static, answer: impl FnOnce(chmux::Request) -> Fut,
) -> Result<(), chmux::ChMuxError<io::Error, io::Error>>
where
    Fut: Future<Output = ()>,
{
    let (b_tx, mut b_out) = futures::channel::mpsc::channel::<Bytes>(16);
    let (a_tx, b_rx) = futures::channel::mpsc::channel::<Bytes>(16);
    let (mut fwd_tx, a_rx) = futures::channel::mpsc::channel::<Bytes>(16);
    wokio::spawn(async move {
        while let Some(frame) = b_out.next().await {
            let frames = if matches!(frame.first(), Some(0x05 | 0x06)) { relay(&frame) } else { vec![frame] };
            for frame in frames {
                if fwd_tx.send(frame).await.is_err() {
                    return;
                }
            }
        }
    });

    let ((a_mux, a_client, _a_server), (b_mux, _b_client, mut b_server)) = try_join(
        chmux::ChMux::new(cfg(), a_tx.sink_map_err(io::Error::other), a_rx.map(Ok::<_, io::Error>)),
        chmux::ChMux::new(cfg(), b_tx.sink_map_err(io::Error::other), b_rx.map(Ok::<_, io::Error>)),
    )
    .await
    .unwrap();
    let a_mux = wokio::spawn(a_mux.run());
    wokio::spawn(async move {
        let _ = b_mux.run().await;
    });

    let req = a_client.connect_req().unwrap().pre_connect().await;
    let port = a_client.connect(req).await.unwrap();
    answer(b_server.inspect().await.unwrap().unwrap()).await;

    // The port ends by itself if the multiplexer does not fail.
    let res = timeout(Duration::from_secs(2), a_mux).await;
    drop(port);
    match res {
        Ok(res) => res.unwrap(),
        Err(_) => Ok(()),
    }
}

/// An acceptance may be followed by one rejection, and everything else that answers a
/// request again is a protocol error.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn repeated_answer_is_protocol_error() {
    crate::init();

    fn assert_protocol_error(res: Result<(), chmux::ChMuxError<io::Error, io::Error>>, msg: &str) {
        match res {
            Err(chmux::ChMuxError::Protocol(err)) => assert!(err.contains(msg), "unexpected error: {err}"),
            other => panic!("unexpected result: {other:?}"),
        }
    }

    async fn accept(req: chmux::Request) {
        req.accept().await.unwrap();
    }

    async fn reject(req: chmux::Request) {
        req.reject(false).await;
    }

    async fn reject_tentative(req: chmux::Request) {
        let (_tx, _rx, guard) = req.accept_tentatively().await.unwrap();
        guard.reject(false).await;
    }

    let once = |frame: &Bytes| vec![frame.clone()];
    let twice = |frame: &Bytes| vec![frame.clone(), frame.clone()];
    // `PortOpened` for the same port, for which the requester ignores the server port.
    let opened_after = |frame: &Bytes| {
        let mut opened = frame.to_vec();
        opened[0] = 0x05;
        opened.push(1);
        vec![frame.clone(), opened.into()]
    };

    relayed_answer(once, accept).await.unwrap();
    relayed_answer(once, reject).await.unwrap();
    relayed_answer(once, reject_tentative).await.unwrap();

    assert_protocol_error(relayed_answer(twice, accept).await, "PortOpened");
    assert_protocol_error(relayed_answer(twice, reject).await, "Rejected");
    assert_protocol_error(relayed_answer(opened_after, reject).await, "PortOpened");
}
