//! Scratch test: does a receiver that forbids global credits actually limit
//! how much the sender can put in flight?

use bytes::Bytes;
use futures::{future::try_join, sink::SinkExt, stream::StreamExt};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use wokio::time::timeout;

use crate::loop_transport;
use remoc::chmux::{self, DynamicBuffer};

fn cfg() -> chmux::Cfg {
    chmux::Cfg {
        connection_timeout: Some(Duration::from_secs(5)),
        chunk_size: 1024,
        port_receive_buffer: 8 * 1024,
        shared_receive_buffer: DynamicBuffer::new(512 * 1024, 512 * 1024),
        ..Default::default()
    }
}

/// Sends 1 kB messages into a channel nobody reads and returns how many were
/// accepted before the sender stalled.
async fn in_flight_until_stalled(forbid_global: bool) -> usize {
    loop_transport!(0, a_tx, a_rx, b_tx, b_rx);
    let ((a_mux, a_client, _), (b_mux, _, mut b_server)) =
        try_join(chmux::ChMux::new(cfg(), a_tx, a_rx), chmux::ChMux::new(cfg(), b_tx, b_rx)).await.unwrap();

    wokio::spawn(async move { a_mux.run().await.unwrap() });
    wokio::spawn(async move { b_mux.run().await.unwrap() });

    // The receiving side accepts the port, optionally forbids global credits and then
    // never receives anything.
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    wokio::spawn(async move {
        let (_tx, mut rx) = b_server.accept().await.unwrap().unwrap();
        rx.set_global_credits_allowed(!forbid_global);
        let _ = ready_tx.send(());
        std::future::pending::<()>().await;
        drop(rx);
    });

    let (mut tx, _rx) = a_client.connect_port().await.unwrap();
    ready_rx.await.unwrap();
    // Give the inhibit message time to reach this side before we start sending.
    wokio::time::sleep(Duration::from_millis(200)).await;

    let msg = vec![0u8; 1024];
    let mut sent = 0;
    while timeout(Duration::from_millis(200), tx.send(msg.clone().into())).await.is_ok() {
        sent += 1;
        if sent > 2000 {
            break;
        }
    }
    sent
}

#[tokio::test]
async fn forbidding_global_credits_limits_in_flight_data() {
    crate::init();

    let allowed = in_flight_until_stalled(false).await;
    let forbidden = in_flight_until_stalled(true).await;
    println!("in flight: {allowed} kB with global credits, {forbidden} kB without");

    assert!(
        forbidden < allowed / 2,
        "forbidding global credits should cut in-flight data sharply, \
         but got {forbidden} kB versus {allowed} kB"
    );
}

/// Transfers data over endpoints whose shared receive buffer has the given sizer.
async fn transfer_with_sizer(sizer: Box<dyn chmux::BufferSizer>) {
    loop_transport!(0, a_tx, a_rx, b_tx, b_rx);
    let cfg = chmux::Cfg { shared_receive_buffer: sizer, ..cfg() };
    let ((a_mux, a_client, _), (b_mux, _, mut b_server)) =
        try_join(chmux::ChMux::new(cfg.clone(), a_tx, a_rx), chmux::ChMux::new(cfg, b_tx, b_rx)).await.unwrap();
    let a_run = wokio::spawn(async move { a_mux.run().await });
    let b_run = wokio::spawn(async move { b_mux.run().await });

    let server = wokio::spawn(async move {
        let (_tx, mut rx) = b_server.accept().await.unwrap().unwrap();
        let mut received = 0;
        while let Some(data) = rx.recv().await.unwrap() {
            assert_eq!(Vec::from(data).len(), 1024);
            received += 1;
        }
        received
    });

    let (mut tx, rx) = a_client.connect_port().await.unwrap();
    for _ in 0..100 {
        tx.send(vec![1u8; 1024].into()).await.unwrap();
    }
    drop(tx);
    drop(rx);

    assert_eq!(timeout(Duration::from_secs(10), server).await.unwrap().unwrap(), 100);
    drop(a_client);
    timeout(Duration::from_secs(10), a_run).await.unwrap().unwrap().unwrap();
    timeout(Duration::from_secs(10), b_run).await.unwrap().unwrap().unwrap();
}

#[tokio::test]
async fn zero_global_credits() {
    crate::init();
    transfer_with_sizer(chmux::FixedBuffer::new(0)).await;
}

#[tokio::test]
async fn dynamic_buffer_from_zero() {
    crate::init();
    transfer_with_sizer(DynamicBuffer::new(0, 512 * 1024)).await;
}

/// Opens a pre-connected port while the transport is stalled and other requests are queued.
///
/// `change` is applied to the receiver of the port before the transport resumes.
/// If `over_port` is set the port is opened over another port instead of via the client.
/// If `accept` is set the remote endpoint accepts the port, otherwise it leaves the request unanswered.
/// Returns the frames sent by the endpoint that opens the port after the transport has resumed.
async fn frames_of_stalled_pre_connect(
    over_port: bool, accept: bool, change: impl FnOnce(&mut chmux::Receiver),
) -> Vec<Vec<u8>> {
    let (a_tx, mut gate_rx) = futures::channel::mpsc::channel::<Bytes>(0);
    let (mut gate_tx, b_rx) = futures::channel::mpsc::channel::<Bytes>(0);
    let (b_tx, a_rx) = futures::channel::mpsc::channel::<Bytes>(0);
    let a_rx = a_rx.map(Ok::<_, std::io::Error>);
    let b_rx = b_rx.map(Ok::<_, std::io::Error>);

    // Records the frames and forwards them while the gate is open.
    let (open_tx, mut open_rx) = watch::channel(true);
    let (frame_tx, mut frame_rx) = mpsc::unbounded_channel();
    wokio::spawn(async move {
        loop {
            open_rx.wait_for(|open| *open).await.unwrap();
            let Some(frame) = gate_rx.next().await else { break };
            let _ = frame_tx.send(frame.to_vec());
            if gate_tx.send(frame).await.is_err() {
                break;
            }
        }
    });

    let ((a_mux, a_client, _a_server), (b_mux, _b_client, mut b_server)) =
        try_join(chmux::ChMux::new(cfg(), a_tx, a_rx), chmux::ChMux::new(cfg(), b_tx, b_rx)).await.unwrap();
    wokio::spawn(a_mux.run());
    wokio::spawn(b_mux.run());
    let (carrier, carrier_remote) = tokio::join!(a_client.connect_port(), b_server.accept());
    let (mut carrier_tx, _carrier_rx) = carrier.unwrap();
    let _carrier_remote = carrier_remote.unwrap().unwrap();
    wokio::time::sleep(Duration::from_millis(100)).await;

    // While the transport is stalled, requests wait in the send queue.
    open_tx.send(false).unwrap();
    while frame_rx.try_recv().is_ok() {}
    for _ in 0..4 {
        let client = a_client.clone();
        wokio::spawn(async move { client.connect_port().await.map(|_| ()) });
    }
    wokio::time::sleep(Duration::from_millis(100)).await;

    let req = a_client.connect_req().unwrap().pre_connect().await;
    assert!(req.is_pre_connected());
    let connect = if over_port {
        carrier_tx.connect(vec![req]).await.unwrap().pop().unwrap()
    } else {
        a_client.connect(req)
    };
    let (_a_tx, mut a_rx) = connect.await.unwrap();
    change(&mut a_rx);
    wokio::time::sleep(Duration::from_millis(100)).await;

    open_tx.send(true).unwrap();
    if accept {
        // The listener greets on each port, so that the client notices its acceptance.
        wokio::spawn(async move {
            let mut ports = Vec::new();
            while let Ok(Some((mut tx, rx))) = b_server.accept().await {
                let _ = tx.send("hello".into()).await;
                ports.push((tx, rx));
            }
        });
        timeout(Duration::from_secs(5), a_rx.recv()).await.unwrap().unwrap().unwrap();
    }
    wokio::time::sleep(Duration::from_millis(200)).await;

    let mut frames = Vec::new();
    while let Ok(frame) = frame_rx.try_recv() {
        frames.push(frame);
    }
    frames
}

const MSG_OPEN_PORT: u8 = 0x04;
const MSG_PORT_DATA: u8 = 0x08;
const MSG_INHIBIT_BY_LOCAL_PORT: u8 = 0x17;
const MSG_ALLOW_BY_LOCAL_PORT: u8 = 0x18;

/// Checks that a single inhibit message follows the last message of type `open_msg`, which opens the port.
fn assert_inhibit_follows(open_msg: u8, frames: &[Vec<u8>]) {
    let open = frames.iter().rposition(|f| f[0] == open_msg).unwrap();
    let inhibits: Vec<_> = (0..frames.len()).filter(|&i| frames[i][0] == MSG_INHIBIT_BY_LOCAL_PORT).collect();
    assert_eq!(inhibits.len(), 1, "wrong number of inhibit messages: {frames:02x?}");
    assert!(open < inhibits[0], "inhibit message has overtaken the port request: {frames:02x?}");
}

#[tokio::test]
async fn inhibit_does_not_overtake_open_port() {
    crate::init();
    let frames = frames_of_stalled_pre_connect(false, true, |rx| rx.set_global_credits_allowed(false)).await;
    assert_inhibit_follows(MSG_OPEN_PORT, &frames);
}

/// The remote endpoint must know that it may not use global credits before it starts sending.
#[tokio::test]
async fn inhibit_does_not_wait_for_accept() {
    crate::init();
    let frames = frames_of_stalled_pre_connect(false, false, |rx| rx.set_global_credits_allowed(false)).await;
    assert_inhibit_follows(MSG_OPEN_PORT, &frames);
}

#[tokio::test]
async fn inhibit_follows_port_opened_over_port() {
    crate::init();
    let frames = frames_of_stalled_pre_connect(true, false, |rx| rx.set_global_credits_allowed(false)).await;
    assert_inhibit_follows(MSG_PORT_DATA, &frames);
}

#[tokio::test]
async fn inhibit_revoked_before_port_request_is_sent() {
    crate::init();
    let frames = frames_of_stalled_pre_connect(false, true, |rx| {
        rx.set_global_credits_allowed(false);
        rx.set_global_credits_allowed(true);
    })
    .await;

    // The last message, if any, must allow the use of global credits.
    let last = frames.iter().rfind(|f| matches!(f[0], MSG_INHIBIT_BY_LOCAL_PORT | MSG_ALLOW_BY_LOCAL_PORT));
    assert!(last.is_none_or(|f| f[0] == MSG_ALLOW_BY_LOCAL_PORT), "port remains inhibited: {frames:02x?}");
}
