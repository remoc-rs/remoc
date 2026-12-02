use remoc::rch::oneshot;

#[cfg(all(target_family = "wasm", feature = "js"))]
use wasm_bindgen_test::wasm_bindgen_test;

use crate::loop_channel;

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn simple() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<(oneshot::Sender<i16>, oneshot::Receiver<i16>)>().await;

    println!("Sending remote oneshot channel sender and receiver");
    let (tx, rx) = oneshot::channel();
    a_tx.send((tx, rx)).await.unwrap();
    println!("Receiving remote oneshot channel sender and receiver");
    let (tx, rx) = b_rx.recv().await.unwrap().unwrap();

    let i = 512;
    println!("Sending {i}");
    let mut sending = tx.send(i).unwrap();

    let r = rx.await.unwrap();
    println!("Received {r}");
    assert_eq!(i, r, "send/receive mismatch");

    sending.try_result().unwrap().unwrap();
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn close() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<oneshot::Sender<i16>>().await;

    println!("Sending remote oneshot channel sender");
    let (tx, mut rx) = oneshot::channel();
    a_tx.send(tx).await.unwrap();
    println!("Receiving remote oneshot channel sender");
    let tx = b_rx.recv().await.unwrap().unwrap();

    assert!(!tx.is_closed());

    println!("Closing receiver");
    rx.close();

    println!("Waiting for close notification");
    tx.closed().await;

    match tx.send(0) {
        Ok(_) => panic!("send after close succeeded"),
        Err(err) if err.is_closed() => (),
        Err(err) => panic!("wrong error after close: {err}"),
    }
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn forward_local() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<oneshot::Receiver<i16>>().await;

    let (local_tx, local_rx) = tokio::sync::oneshot::channel::<i16>();

    println!("Forwarding local oneshot receiver over remote channel");
    let (forward, rx) = oneshot::forward(local_rx);
    a_tx.send(rx).await.unwrap();
    let rx = b_rx.recv().await.unwrap().unwrap();

    let i = 1234;
    local_tx.send(i).unwrap();

    let r = rx.await.unwrap();
    println!("Received {r}");
    assert_eq!(i, r, "forwarded value mismatch");

    println!("Waiting for forward task");
    forward.await.unwrap();
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn forwarded_local() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<oneshot::Receiver<i16>>().await;

    let (local_tx, local_rx) = tokio::sync::oneshot::channel::<i16>();

    println!("Forwarding local oneshot receiver via Receiver::forwarded");
    let rx = oneshot::Receiver::forwarded(local_rx);
    a_tx.send(rx).await.unwrap();
    let rx = b_rx.recv().await.unwrap().unwrap();

    let i = 4321;
    local_tx.send(i).unwrap();

    let r = rx.await.unwrap();
    assert_eq!(i, r, "forwarded value mismatch");
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn forward_local_dropped() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<oneshot::Receiver<i16>>().await;

    let (local_tx, local_rx) = tokio::sync::oneshot::channel::<i16>();

    println!("Forwarding local oneshot receiver, then dropping local sender");
    let (forward, rx) = oneshot::forward(local_rx);
    a_tx.send(rx).await.unwrap();
    let rx = b_rx.recv().await.unwrap().unwrap();

    drop(local_tx);

    match rx.await {
        Ok(_) => panic!("expected receive to fail after local sender dropped"),
        Err(err) => println!("Got expected error: {err}"),
    }

    forward.await.unwrap();
}

/// Classification of send errors into the reason why the channel was closed.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn closed_reason_of_send_errors() {
    use remoc::rch::{ClosedReason, SendErrorExt, oneshot::SendError};

    assert_eq!(SendError::Closed(1i16).closed_reason(), Some(ClosedReason::Closed));
    assert_eq!(SendError::<i16>::Dropped.closed_reason(), Some(ClosedReason::Dropped));
    assert_eq!(SendError::<i16>::Failed.closed_reason(), Some(ClosedReason::Failed));

    // The reason for closure determines what the predicates report.
    for err in [SendError::Closed(1i16), SendError::Dropped, SendError::Failed] {
        assert_eq!(
            SendErrorExt::is_closed(&err),
            matches!(err.closed_reason(), Some(ClosedReason::Closed | ClosedReason::Dropped)),
            "is_closed does not follow closed_reason for {err:?}"
        );
    }
}

/// Sending to a receiver that the remote endpoint dropped reports that it was
/// dropped, rather than an unspecified failure.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn send_to_dropped_receiver_reports_dropped() {
    crate::init();
    let ((mut a_tx, _a_rx), (_b_tx, mut b_rx)) = loop_channel::<oneshot::Receiver<i16>>().await;

    println!("Sending the receiver to the remote endpoint");
    let (tx, rx) = oneshot::channel();
    a_tx.send(rx).await.unwrap();

    println!("Taking the receiver over and dropping it");
    let remote_rx = b_rx.recv().await.unwrap().unwrap();
    drop(remote_rx);

    println!("Waiting for the closure to be reported");
    tx.closed().await;

    match tx.send(1) {
        Ok(_) => panic!("send succeeded although the receiver was dropped"),
        Err(remoc::rch::oneshot::SendError::Dropped) => (),
        Err(other) => panic!("unexpected error: {other:?}"),
    }
}

/// Forwarding ends without error when the remote endpoint drops the receiver, even
/// while no value is being forwarded.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn forwarding_ends_when_remote_receiver_is_dropped() {
    crate::init();
    let ((mut a_tx, _a_rx), (_b_tx, mut b_rx)) = loop_channel::<oneshot::Receiver<i16>>().await;

    println!("Forwarding a local channel to the remote endpoint");
    let (local_tx, local_rx) = tokio::sync::oneshot::channel::<i16>();
    let (fwd, rx) = oneshot::forward(local_rx);
    a_tx.send(rx).await.unwrap();

    println!("Taking the receiver over and dropping it");
    let remote_rx = b_rx.recv().await.unwrap().unwrap();
    drop(remote_rx);

    // No value is forwarded and the local sender is kept alive, thus forwarding can only
    // end by noticing that the receiving endpoint went away.
    println!("Waiting for forwarding to end");
    fwd.await.expect("forwarding to a dropped receiver reported an error");
    drop(local_tx);
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn sender_new_closed() {
    crate::init();

    let tx: oneshot::Sender<i32> = oneshot::Sender::new_closed();
    assert!(tx.is_closed());
    assert_eq!(tx.closed_reason(), Some(remoc::rch::ClosedReason::Closed));
    tx.closed().await;
    assert!(matches!(tx.send(1), Err(oneshot::SendError::Closed(1))));

    let tx: oneshot::Sender<i32> = Default::default();
    assert!(tx.is_closed());
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn sender_new_closed_transported() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<oneshot::Sender<i32>>().await;

    println!("Sending closed oneshot sender");
    a_tx.send(oneshot::Sender::new_closed()).await.unwrap();
    println!("Receiving closed oneshot sender");
    let remote_tx = b_rx.recv().await.unwrap().unwrap();

    assert!(remote_tx.is_closed());
    assert_eq!(remote_tx.closed_reason(), Some(remoc::rch::ClosedReason::Closed));
    assert!(matches!(remote_tx.send(1), Err(oneshot::SendError::Closed(1))));
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn receiver_new_closed() {
    crate::init();

    let mut rx: oneshot::Receiver<i32> = oneshot::Receiver::new_closed();
    assert!(matches!(rx.try_recv(), Err(oneshot::TryRecvError::Closed)));
    assert!(matches!(rx.await, Err(oneshot::RecvError::Closed)));

    let rx: oneshot::Receiver<i32> = Default::default();
    assert!(matches!(rx.await, Err(oneshot::RecvError::Closed)));
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn receiver_new_closed_transported() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<oneshot::Receiver<i32>>().await;

    println!("Sending closed oneshot receiver");
    a_tx.send(oneshot::Receiver::new_closed()).await.unwrap();
    println!("Receiving closed oneshot receiver");
    let remote_rx = b_rx.recv().await.unwrap().unwrap();

    println!("Waiting for remote receiver to fail");
    assert!(matches!(remote_rx.await, Err(oneshot::RecvError::Closed)));
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn receiver_is_terminated() {
    use futures::future::FusedFuture;

    crate::init();

    let (tx, mut rx) = oneshot::channel::<i32, remoc::codec::Default>();
    assert!(!rx.is_terminated());
    assert!(rx.is_empty());

    assert!(futures::FutureExt::now_or_never(&mut rx).is_none());
    assert!(!rx.is_terminated());

    tx.send(1).unwrap();
    assert!(!rx.is_terminated());
    assert!(!rx.is_empty());

    assert_eq!((&mut rx).await.unwrap(), 1);
    assert!(rx.is_terminated());
    assert!(FusedFuture::is_terminated(&rx));
    assert!(rx.is_empty());

    // Polling a terminated receiver yields an error instead of panicking.
    assert!(matches!((&mut rx).await, Err(oneshot::RecvError::Closed)));
    assert!(matches!(rx.try_recv(), Err(oneshot::TryRecvError::Closed)));
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn receiver_is_terminated_after_error() {
    crate::init();

    let (tx, mut rx) = oneshot::channel::<i32, remoc::codec::Default>();
    drop(tx);
    assert!(matches!((&mut rx).await, Err(oneshot::RecvError::Closed)));
    assert!(rx.is_terminated());

    let mut rx: oneshot::Receiver<i32> = oneshot::Receiver::new_closed();
    assert!(!rx.is_terminated());
    assert!(matches!(rx.try_recv(), Err(oneshot::TryRecvError::Closed)));
    assert!(rx.is_terminated());
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn try_recv_terminates() {
    crate::init();

    let (tx, mut rx) = oneshot::channel::<i32, remoc::codec::Default>();
    assert!(matches!(rx.try_recv(), Err(oneshot::TryRecvError::Empty)));
    assert!(!rx.is_terminated());

    tx.send(1).unwrap();
    assert_eq!(rx.try_recv().unwrap(), 1);
    assert!(rx.is_terminated());
    assert!(matches!(rx.try_recv(), Err(oneshot::TryRecvError::Closed)));
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn receiver_in_select_loop() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<oneshot::Receiver<i32>>().await;

    let (tx, rx) = oneshot::channel();
    a_tx.send(rx).await.unwrap();
    let mut rx = b_rx.recv().await.unwrap().unwrap();
    tx.send(1).unwrap();

    // A terminated receiver is skipped by the select loop.
    let mut values = Vec::new();
    let mut ticks_after_value = 0;
    for _ in 0..1000 {
        tokio::select! {
            res = &mut rx, if !rx.is_terminated() => values.push(res.unwrap()),
            () = wokio::time::sleep(std::time::Duration::from_millis(10)) => {
                if rx.is_terminated() {
                    ticks_after_value += 1;
                    if ticks_after_value == 3 {
                        break;
                    }
                }
            }
        }
    }
    assert_eq!(ticks_after_value, 3);
    assert_eq!(values, [1]);
}

#[cfg(not(target_family = "wasm"))]
#[tokio::test]
async fn blocking_recv() {
    crate::init();

    let (tx, rx) = oneshot::channel::<i32, remoc::codec::Default>();
    let recv = tokio::task::spawn_blocking(move || rx.blocking_recv());
    tx.send(1).unwrap();
    assert_eq!(recv.await.unwrap().unwrap(), 1);

    let rx: oneshot::Receiver<i32> = oneshot::Receiver::new_closed();
    let recv = tokio::task::spawn_blocking(move || rx.blocking_recv());
    assert!(matches!(recv.await.unwrap(), Err(oneshot::RecvError::Closed)));
}
