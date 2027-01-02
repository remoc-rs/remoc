use futures::{SinkExt, StreamExt, future};
use rand::RngExt;
use std::time::Duration;
use wokio::{
    self,
    time::{sleep, timeout},
};

#[cfg(all(target_family = "wasm", feature = "js"))]
use wasm_bindgen_test::wasm_bindgen_test;

use crate::{droppable_loop_channel, loop_channel};
use remoc::{
    codec,
    rch::{
        ClosedReason, SendResultExt, SendingError,
        base::{self, SendErrorKind},
        mpsc::{self, MpscExt, SendError, TrySendError},
    },
};

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn simple() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<mpsc::Receiver<i16>>().await;

    println!("Sending remote mpsc channel receiver");
    let (tx, rx) = mpsc::with_local_buffer(16);
    a_tx.send(rx).await.unwrap();
    println!("Receiving remote mpsc channel receiver");
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    for i in 1..1024 {
        println!("Sending {i}");
        let tx = tx.clone();
        tx.send(i).await.unwrap();
        let r = rx.recv().await.unwrap().unwrap();
        println!("Received {r}");
        assert_eq!(i, r, "send/receive mismatch");
    }

    println!("Verifying that channel is open");
    assert!(!tx.is_closed());
    assert_eq!(tx.closed_reason(), None);
    rx.close();

    println!("Closing channel");
    tx.closed().await;
    assert!(tx.is_closed());
    assert_eq!(tx.closed_reason(), Some(ClosedReason::Closed));

    println!("Trying send after close");
    match tx.send(0).await {
        Ok(_) => panic!("send succeeded after close"),
        Err(err)
            if err.is_closed() && err.is_disconnected() && err.closed_reason() == Some(ClosedReason::Closed) => {}
        Err(_) => panic!("wrong error after close"),
    }
}

/// Closes a remote receiver while its queue is full and checks that the sender
/// is notified before any queued value is received.
async fn close_while_queue_full(parallel: usize) {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<mpsc::Receiver<u32, codec::Default, 1>>().await;

    let (tx, rx) = mpsc::channel().with_buffer::<1>().with_parallel(parallel);
    a_tx.send(rx).await.unwrap();
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    // The first value fills the queue and the second one waits for a free slot.
    for value in 1..=2 {
        tx.send(value).await.unwrap().await.unwrap();
    }
    while rx.is_empty() {
        sleep(Duration::from_millis(1)).await;
    }
    // Make sure that the second value has arrived and is blocked.
    sleep(Duration::from_millis(100)).await;

    rx.close();
    timeout(Duration::from_secs(5), tx.closed()).await.expect("sender not notified while queue is full");
    assert_eq!(tx.closed_reason(), Some(ClosedReason::Closed));
    assert!(tx.send(3).await.unwrap_err().is_closed());

    // Values already in flight can still be received.
    assert_eq!(rx.recv().await.unwrap(), Some(1));
    assert_eq!(rx.recv().await.unwrap(), Some(2));
    assert_eq!(rx.recv().await.unwrap(), None);
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn close_while_queue_full_single() {
    close_while_queue_full(0).await;
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn close_while_queue_full_parallel() {
    close_while_queue_full(4).await;
}

/// Closes a remote receiver while the sender is blocked because nothing is being
/// received and checks that the sender is notified before any value is received.
async fn close_while_sender_blocked(parallel: usize) {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) =
        loop_channel::<mpsc::Receiver<(u32, Vec<u8>), codec::Default, 1>>().await;

    let (tx, rx) = mpsc::channel().with_buffer::<1>().with_parallel(parallel);
    a_tx.send(rx).await.unwrap();
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    // Send until all buffers are full.
    let mut accepted = 0;
    while let Ok(res) = timeout(Duration::from_millis(500), tx.send((accepted, vec![1; 20_000]))).await {
        res.unwrap();
        accepted += 1;
    }
    println!("Sender blocked after {accepted} values");

    rx.close();
    timeout(Duration::from_secs(5), tx.closed()).await.expect("sender not notified while it is blocked");
    assert_eq!(tx.closed_reason(), Some(ClosedReason::Closed));

    // Values already transferred can still be received without gaps.
    let mut received = 0;
    while let Some((n, data)) = rx.recv().await.unwrap() {
        assert_eq!(n, received);
        assert_eq!(data.len(), 20_000);
        received += 1;
    }
    println!("Received {received} values after close");
    assert!(received > 0);
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn close_while_sender_blocked_single() {
    close_while_sender_blocked(0).await;
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn close_while_sender_blocked_parallel() {
    close_while_sender_blocked(4).await;
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn simple_stream() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<mpsc::Receiver<i16>>().await;

    println!("Sending remote mpsc channel receiver");
    let (tx, rx) = mpsc::with_local_buffer(16);
    a_tx.send(rx).await.unwrap();
    println!("Receiving remote mpsc channel receiver");
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    for i in 1..1024 {
        println!("Sending {i}");
        let tx = tx.clone();
        tx.send(i).await.unwrap();
        let r = rx.next().await.unwrap().unwrap();
        println!("Received {r}");
        assert_eq!(i, r, "send/receive mismatch");
    }

    println!("Verifying that channel is open");
    assert!(!tx.is_closed());
    assert_eq!(tx.closed_reason(), None);
    rx.close();

    println!("Closing channel");
    tx.closed().await;
    assert!(tx.is_closed());
    assert_eq!(tx.closed_reason(), Some(ClosedReason::Closed));

    println!("Trying send after close");
    match tx.send(0).await {
        Ok(_) => panic!("send succeeded after close"),
        Err(err)
            if err.is_closed() && err.is_disconnected() && err.closed_reason() == Some(ClosedReason::Closed) => {}
        Err(_) => panic!("wrong error after close"),
    }
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn simple_sink() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<mpsc::Receiver<i16>>().await;

    let (tx, rx) = mpsc::with_local_buffer(16);
    let mut tx = mpsc::SenderSink::from(tx);

    println!("Sending remote mpsc channel receiver");
    a_tx.send(rx).await.unwrap();
    println!("Receiving remote mpsc channel receiver");
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    for i in 1..1024 {
        println!("Sending {i}");
        tx.send(i).await.unwrap();
        let r = rx.recv().await.unwrap().unwrap();
        println!("Received {r}");
        assert_eq!(i, r, "send/receive mismatch");
    }

    println!("Verifying that channel is open");
    assert!(!tx.get_ref().unwrap().is_closed());
    assert_eq!(tx.get_ref().unwrap().closed_reason(), None);

    println!("Closing sending sink");
    tx.close().await.unwrap();
    assert!(matches!(tx.send(1).await, Err(SendError::Closed(()))));

    println!("Trying receive after close");
    assert!(rx.recv().await.unwrap().is_none());
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn recv_many() {
    const CAP: usize = 50;

    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<mpsc::Receiver<i16, codec::Default, CAP>>().await;

    println!("Sending remote mpsc channel receiver");
    let (tx, rx) = mpsc::with_local_buffer(16);
    let rx = rx.set_buffer();
    a_tx.send(rx).await.unwrap();
    println!("Receiving remote mpsc channel receiver");
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    let rng = 1..1024;
    let rng2 = rng.clone();
    wokio::spawn(async move {
        for i in rng2 {
            println!("Sending {i}");
            let tx = tx.clone();
            tx.send(i).await.unwrap();
        }
    });

    let mut i = rng.start;
    let mut max_batch_size = 0;
    loop {
        let mut buf = Vec::with_capacity(CAP);
        let n = rx.recv_many(&mut buf, CAP).await.unwrap();

        println!("Received batch of size {n} / {CAP}");
        if n == 0 {
            break;
        }
        assert_eq!(n, buf.len());
        assert!(n <= CAP);

        for r in buf {
            println!("Received {r}");
            assert_eq!(i, r);
            i += 1;
        }

        if n < 25 {
            sleep(Duration::from_millis(100)).await;
        }
        max_batch_size = max_batch_size.max(n);
    }
    assert_eq!(i, rng.end);
    assert!(max_batch_size >= 10);
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn recv_len() {
    const CAP: usize = 50;

    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<mpsc::Receiver<i16, codec::Default, CAP>>().await;

    println!("Sending remote mpsc channel receiver");
    let (tx, rx) = mpsc::with_local_buffer(16);
    let rx = rx.set_buffer();
    a_tx.send(rx).await.unwrap();
    println!("Receiving remote mpsc channel receiver");
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    assert_eq!(rx.len(), 0);
    assert!(rx.is_empty());

    let rng = 1..1024;
    let rng2 = rng.clone();
    wokio::spawn(async move {
        for i in rng2 {
            println!("Sending {i}");
            let tx = tx.clone();
            tx.send(i).await.unwrap();
        }
    });

    while rx.len() < CAP {
        sleep(Duration::from_millis(100)).await;
    }

    assert!(!rx.is_empty());

    for i in 0..CAP {
        assert_eq!(rx.len(), CAP - i);
        rx.recv().await.unwrap();
    }

    assert_eq!(rx.len(), 0);
    assert!(rx.is_empty());
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn simple_close() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<mpsc::Receiver<i16>>().await;

    println!("Sending remote mpsc channel receiver");
    let (tx, rx) = mpsc::with_local_buffer(16);
    a_tx.send(rx).await.unwrap();
    println!("Receiving remote mpsc channel receiver");
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    for i in 1..1024 {
        println!("Sending {i}");
        let tx = tx.clone();

        if tx.send(i).await.into_closed().unwrap() {
            println!("Receiver was closed");
            break;
        }

        let r = rx.recv().await.unwrap().unwrap();
        println!("Received {r}");
        assert_eq!(i, r, "send/receive mismatch");

        if r == 512 {
            println!("Closing receiver");
            rx.close();
        }
    }

    println!("Verifying that channel is closed");
    assert!(tx.is_closed());
    assert_eq!(tx.closed_reason(), Some(ClosedReason::Closed));

    println!("Trying send after close");
    match tx.send(0).await {
        Ok(_) => panic!("send succeeded after close"),
        Err(err)
            if err.is_closed() && err.is_disconnected() && err.closed_reason() == Some(ClosedReason::Closed) => {}
        Err(_) => panic!("wrong error after close"),
    }
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn simple_drop() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<mpsc::Receiver<i16>>().await;

    println!("Sending remote mpsc channel receiver");
    let (tx, rx) = mpsc::with_local_buffer(16);
    a_tx.send(rx).await.unwrap();
    println!("Receiving remote mpsc channel receiver");
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    for i in 1..1024 {
        println!("Sending {i}");
        let tx = tx.clone();
        tx.send(i).await.unwrap();
        let r = rx.recv().await.unwrap().unwrap();
        println!("Received {r}");
        assert_eq!(i, r, "send/receive mismatch");
    }

    println!("Verifying that channel is open");
    assert!(!tx.is_closed());
    assert_eq!(tx.closed_reason(), None);
    drop(rx);

    println!("Dropping channel");
    tx.closed().await;
    assert!(tx.is_closed());
    assert_eq!(tx.closed_reason(), Some(ClosedReason::Dropped));

    println!("Trying send after drop");
    match tx.send(0).await {
        Ok(_) => panic!("send succeeded after close"),
        Err(err)
            if err.is_disconnected() && err.is_closed() && err.closed_reason() == Some(ClosedReason::Dropped) => {
        }
        Err(_) => panic!("wrong error after close"),
    }
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn simple_conn_failure() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx), conn) = droppable_loop_channel::<mpsc::Receiver<i16>>().await;

    println!("Sending remote mpsc channel receiver");
    let (tx, rx) = mpsc::with_local_buffer(16);
    a_tx.send(rx).await.unwrap();
    println!("Receiving remote mpsc channel receiver");
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    for i in 1..1024 {
        println!("Sending {i}");
        let tx = tx.clone();
        tx.send(i).await.unwrap();
        let r = rx.recv().await.unwrap().unwrap();
        println!("Received {r}");
        assert_eq!(i, r, "send/receive mismatch");
    }

    println!("Verifying that channel is open");
    assert!(!tx.is_closed());
    assert_eq!(tx.closed_reason(), None);
    drop(conn);

    println!("Dropping connection");
    tx.closed().await;
    assert!(tx.is_closed());
    assert_eq!(tx.closed_reason(), Some(ClosedReason::Failed));

    println!("Trying send after drop");
    match tx.send(0).await {
        Ok(_) => panic!("send succeeded after close"),
        Err(err)
            if err.is_disconnected() && !err.is_closed() && err.closed_reason() == Some(ClosedReason::Failed) => {
        }
        Err(_) => panic!("wrong error after close"),
    }
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn two_sender_conn_failure() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx), conn1) = droppable_loop_channel::<mpsc::Sender<i16>>().await;
    let ((mut c_tx, _), (_, mut d_rx), _conn2) = droppable_loop_channel::<mpsc::Sender<i16>>().await;

    let mut conn1 = Some(conn1);

    println!("Sending two remote mpsc channel senders");
    let (tx, mut rx) = mpsc::with_local_buffer(16);
    a_tx.send(tx.clone()).await.unwrap();
    c_tx.send(tx.clone()).await.unwrap();

    println!("Receiving two remote mpsc channel receivers");
    let tx1 = b_rx.recv().await.unwrap().unwrap();
    let tx2 = d_rx.recv().await.unwrap().unwrap();

    for i in 1..100 {
        println!("Sending {i} over connection 1");
        match tx1.send(i).await {
            Ok(sent) => println!("Send ok: {sent:?}"),
            Err(err) => {
                if conn1.is_some() {
                    panic!("Send failed before connection drop");
                }
                println!("Send failed: {} with reason {:?}", err, err.closed_reason());
                assert_eq!(err.closed_reason(), Some(ClosedReason::Failed));
            }
        }

        println!("Sending {i} over connection 2");
        tx2.send(i).await.unwrap();

        if i == 50 {
            println!("Dropping connection 1");
            conn1 = None;
        }

        if conn1.is_some() {
            let r = rx.recv().await.unwrap().unwrap();
            println!("Received {r} first time");
            assert_eq!(i, r, "send/receive mismatch");

            let r = rx.recv().await.unwrap().unwrap();
            println!("Received {r} second time");
            assert_eq!(i, r, "send/receive mismatch");
        } else {
            let r = rx.recv().await.unwrap().unwrap();
            println!("Received {r} first time");

            if let Ok(r) = rx.try_recv() {
                println!("Received {r} second time");
            }
        }
    }

    println!("Waiting for sender 1 to be closed");
    tx1.closed().await;
    assert!(tx1.is_closed());
    assert_eq!(tx1.closed_reason(), Some(ClosedReason::Failed));

    println!("Trying send after connection failure over sender 1");
    match tx1.send(0).await {
        Ok(_) => panic!("send succeeded after close"),
        Err(err) if err.is_disconnected() && err.closed_reason() == Some(ClosedReason::Failed) => (),
        Err(_) => panic!("wrong error after close"),
    }

    println!("Verifying that channel is open");
    assert!(!tx.is_closed());
    assert_eq!(tx.closed_reason(), None);

    println!("Closing receiver");
    rx.close();

    println!("Waiting for sender 2 to be closed");
    tx2.closed().await;
    assert!(tx2.is_closed());
    assert_eq!(tx2.closed_reason(), Some(ClosedReason::Closed));

    println!("Trying send after close over sender 2");
    match tx2.send(0).await {
        Ok(_) => panic!("send succeeded after close"),
        Err(err) if err.is_disconnected() && err.closed_reason() == Some(ClosedReason::Closed) => (),
        Err(_) => panic!("wrong error after close"),
    }
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn multiple() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<mpsc::Receiver<mpsc::Sender<i16>>>().await;

    println!("Sending remote mpsc channel receiver");
    let (tx, rx) = mpsc::with_local_buffer(16);
    a_tx.send(rx).await.unwrap();
    println!("Receiving remote mpsc channel receiver");
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    let mut rng = rand::rng();

    let mut tasks = Vec::new();
    for i in 1..1024 {
        println!("Sending sender");
        let (n_tx, mut n_rx) = mpsc::with_local_buffer(1);
        tx.send(n_tx).await.unwrap();
        println!("Receiving sender");
        let n_tx = rx.recv().await.unwrap().unwrap();

        let dur = Duration::from_millis(rng.random_range(0..100));
        let task = wokio::spawn(async move {
            sleep(dur).await;

            println!("Sending {i}");
            n_tx.send(i).await.unwrap();
            let r = n_rx.recv().await.unwrap().unwrap();
            println!("Received {r}");
            assert_eq!(i, r, "send/receive mismatch");

            drop(n_tx);
            assert!(n_rx.recv().await.unwrap().is_none());
        });
        tasks.push(task);
    }

    future::try_join_all(tasks).await.unwrap();
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn forward() {
    crate::init();
    let ((mut a0_tx, _), (_, mut b0_rx)) = loop_channel::<mpsc::Sender<i16>>().await;
    let ((mut a1_tx, _), (_, mut b1_rx)) = loop_channel::<mpsc::Sender<i16>>().await;
    let ((mut a2_tx, _), (_, mut b2_rx)) = loop_channel::<mpsc::Receiver<i16>>().await;
    let ((mut a3_tx, _), (_, mut b3_rx)) = loop_channel::<mpsc::Receiver<i16>>().await;

    let (tx, rx) = mpsc::with_local_buffer(16);

    println!("Sender 0");
    a0_tx.send(tx).await.unwrap();
    let tx = b0_rx.recv().await.unwrap().unwrap();
    println!("Sender 1");
    a1_tx.send(tx).await.unwrap();
    let tx = b1_rx.recv().await.unwrap().unwrap();
    println!("Sender 0");
    a0_tx.send(tx).await.unwrap();
    let tx = b0_rx.recv().await.unwrap().unwrap();

    println!("Receiver 2");
    a2_tx.send(rx).await.unwrap();
    let rx = b2_rx.recv().await.unwrap().unwrap();
    println!("Receiver 3");
    a3_tx.send(rx).await.unwrap();
    let rx = b3_rx.recv().await.unwrap().unwrap();
    println!("Receiver 3");
    a3_tx.send(rx).await.unwrap();
    let mut rx = b3_rx.recv().await.unwrap().unwrap();

    for i in 1..1024 {
        println!("Sending {i}");
        let tx = tx.clone();
        tx.send(i).await.unwrap();
        let r = rx.recv().await.unwrap().unwrap();
        println!("Received {r}");
        assert_eq!(i, r, "send/receive mismatch");
    }

    println!("Verifying that channel is open");
    assert!(!tx.is_closed());
    assert_eq!(tx.closed_reason(), None);
    rx.close();

    println!("Closing channel");
    tx.closed().await;
    assert!(tx.is_closed());
    assert_eq!(tx.closed_reason(), Some(ClosedReason::Closed));

    println!("Trying send after close");
    match tx.send(0).await {
        Ok(_) => panic!("send succeeded after close"),
        Err(err) if err.is_closed() && err.closed_reason() == Some(ClosedReason::Closed) => (),
        Err(_) => panic!("wrong error after close"),
    }
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn max_item_size_exceeded() {
    crate::init();
    if !wokio::task::has_threads().await {
        println!("test requires threads");
        return;
    }

    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<mpsc::Receiver<Vec<u8>>>().await;

    println!("Sending remote mpsc channel receiver");
    let (tx, rx) = mpsc::with_local_buffer(16);
    a_tx.send(rx).await.unwrap();
    println!("Receiving remote mpsc channel receiver");
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    assert_eq!(tx.max_item_size(), rx.max_item_size());
    let max_item_size = tx.max_item_size();
    println!("Maximum send and recv item size is {max_item_size}");

    // Happy case: sent data size is under limit.
    // JSON encoding will result in much larger transfer size.
    let elems = max_item_size / 10;
    let data = vec![127; elems];
    println!("Sending {elems} elements, which is under limit");
    let mut sendings = Vec::new();
    sendings.push(tx.send(data.clone()).await.unwrap());
    println!("Receiving...");
    let rxed = rx.recv().await.unwrap().unwrap();
    println!("Received {} elements", rxed.len());
    assert_eq!(data, rxed, "send/receive mismatch");
    println!();

    for sending in sendings {
        sending.await.unwrap();
    }

    // Failure case: sent data size exceeds limits.
    let elems = max_item_size * 10;
    let data = vec![127; elems];
    println!("Sending {elems} elements, which is over limit");
    let failed_sending = tx.send(data.clone()).await.unwrap();

    println!("Receiving...");
    let rxed = rx.recv().await;
    println!("Receive result: {rxed:?}");
    assert!(matches!(rxed, Ok(None)));
    assert!(matches!(
        failed_sending.await,
        Err(SendingError::Send(base::SendError { kind: SendErrorKind::MaxItemSizeExceeded, .. }))
    ));

    // Send one more element to obtain error.
    println!("Sending 1 element");
    let res = tx.send(vec![1]).await;
    println!("Send result: {res:?}");
    assert!(matches!(res, Err(SendError::Send(SendErrorKind::MaxItemSizeExceeded))));
    println!();

    println!("Verifying that sender is closed");
    assert!(tx.is_closed());
    assert_eq!(tx.closed_reason(), Some(ClosedReason::Failed));
    println!("Close reason: {:?}", tx.closed_reason());
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn try_reserve_send() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<mpsc::Receiver<i16>>().await;

    println!("Sending remote mpsc channel receiver");
    let (tx, rx) = mpsc::with_local_buffer(16);
    a_tx.send(rx).await.unwrap();
    println!("Receiving remote mpsc channel receiver");
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    for i in 1..100 {
        println!("Reserving slot for {i}");
        let permit = tx.try_reserve().expect("try_reserve should succeed");
        println!("Sending {i} via permit");
        permit.send(i);
        let r = rx.recv().await.unwrap().unwrap();
        println!("Received {r}");
        assert_eq!(i, r, "send/receive mismatch");
    }

    println!("Verifying that channel is open");
    assert!(!tx.is_closed());
    assert_eq!(tx.closed_reason(), None);
    rx.close();

    println!("Closing channel");
    tx.closed().await;
    assert!(tx.is_closed());
    assert_eq!(tx.closed_reason(), Some(ClosedReason::Closed));
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn try_reserve_full() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<mpsc::Receiver<i16>>().await;

    println!("Sending remote mpsc channel receiver");
    let buffer_size = 4;
    let (tx, rx) = mpsc::with_local_buffer(buffer_size);
    a_tx.send(rx).await.unwrap();
    println!("Receiving remote mpsc channel receiver");
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    println!("Filling the channel buffer");
    let mut permits = Vec::new();
    for i in 0..buffer_size {
        println!("Reserving slot {i}");
        let permit = tx.try_reserve().expect("try_reserve should succeed while buffer not full");
        permits.push(permit);
    }

    println!("Trying to reserve when channel is full");
    match tx.try_reserve() {
        Err(TrySendError::Full(())) => println!("Correctly got Full error"),
        Ok(_) => panic!("try_reserve should fail when channel is full"),
        Err(other) => panic!("expected Full error, got: {other}"),
    }

    println!("Sending values via permits");
    for (i, permit) in permits.into_iter().enumerate() {
        permit.send(i as i16);
    }

    println!("Receiving all sent values");
    for i in 0..buffer_size {
        let r = rx.recv().await.unwrap().unwrap();
        println!("Received {r}");
        assert_eq!(i as i16, r, "send/receive mismatch");
    }

    println!("Verifying try_reserve works again after draining");
    let permit = tx.try_reserve().expect("try_reserve should succeed after draining buffer");
    permit.send(42);
    let r = rx.recv().await.unwrap().unwrap();
    assert_eq!(42, r);
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn try_reserve_closed() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<mpsc::Receiver<i16>>().await;

    println!("Sending remote mpsc channel receiver");
    let (tx, rx) = mpsc::with_local_buffer(16);
    a_tx.send(rx).await.unwrap();
    println!("Receiving remote mpsc channel receiver");
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    println!("Verifying try_reserve works before close");
    let permit = tx.try_reserve().expect("try_reserve should succeed on open channel");
    permit.send(1);
    let r = rx.recv().await.unwrap().unwrap();
    assert_eq!(1, r);

    println!("Closing receiver");
    rx.close();

    println!("Waiting for sender to notice closure");
    tx.closed().await;
    assert!(tx.is_closed());
    assert_eq!(tx.closed_reason(), Some(ClosedReason::Closed));

    println!("Trying try_reserve after close");
    match tx.try_reserve() {
        Err(err) => {
            println!("Got expected error: {err}");
            assert!(err.is_closed(), "error should indicate closed");
            assert!(err.is_disconnected(), "error after close should be disconnected");
        }
        Ok(_) => panic!("try_reserve should fail after channel is closed"),
    }
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn reserve_send() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<mpsc::Receiver<i16>>().await;

    println!("Sending remote mpsc channel receiver");
    let (tx, rx) = mpsc::with_local_buffer(16);
    a_tx.send(rx).await.unwrap();
    println!("Receiving remote mpsc channel receiver");
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    for i in 1..100 {
        println!("Reserving slot for {i}");
        let permit = tx.reserve().await.expect("reserve should succeed");
        println!("Sending {i} via permit");
        permit.send(i);
        let r = rx.recv().await.unwrap().unwrap();
        println!("Received {r}");
        assert_eq!(i, r, "send/receive mismatch");
    }

    println!("Verifying that channel is open");
    assert!(!tx.is_closed());
    assert_eq!(tx.closed_reason(), None);
    rx.close();

    println!("Closing channel");
    tx.closed().await;
    assert!(tx.is_closed());
    assert_eq!(tx.closed_reason(), Some(ClosedReason::Closed));
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn reserve_closed() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<mpsc::Receiver<i16>>().await;

    println!("Sending remote mpsc channel receiver");
    let (tx, rx) = mpsc::with_local_buffer(16);
    a_tx.send(rx).await.unwrap();
    println!("Receiving remote mpsc channel receiver");
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    println!("Verifying reserve works before close");
    let permit = tx.reserve().await.expect("reserve should succeed on open channel");
    permit.send(1);
    let r = rx.recv().await.unwrap().unwrap();
    assert_eq!(1, r);

    println!("Closing receiver");
    rx.close();

    println!("Waiting for sender to notice closure");
    tx.closed().await;
    assert!(tx.is_closed());
    assert_eq!(tx.closed_reason(), Some(ClosedReason::Closed));

    println!("Trying reserve after close");
    match tx.reserve().await {
        Err(err) => {
            println!("Got expected error: {err}");
            assert!(err.is_closed() && err.is_disconnected(), "error should indicate closed/disconnected");
            assert_eq!(err.closed_reason(), Some(ClosedReason::Closed));
        }
        Ok(_) => panic!("reserve should fail after channel is closed"),
    }
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn forward_local() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<mpsc::Receiver<i16>>().await;

    println!("Creating local tokio mpsc channel");
    let (local_tx, local_rx) = tokio::sync::mpsc::channel::<i16>(8);

    println!("Forwarding local mpsc receiver over remote channel");
    let (forward, rx) = mpsc::forward(local_rx);
    a_tx.send(rx).await.unwrap();
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    let send_task = wokio::spawn(async move {
        for i in 1..=100 {
            local_tx.send(i).await.unwrap();
        }
    });

    for i in 1..=100 {
        let r = rx.recv().await.unwrap().unwrap();
        assert_eq!(i, r, "forwarded value mismatch");
    }

    send_task.await.unwrap();

    println!("Waiting for forward task");
    forward.await.unwrap();
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn forwarded_local() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<mpsc::Receiver<i16>>().await;

    let (local_tx, local_rx) = tokio::sync::mpsc::channel::<i16>(8);

    println!("Forwarding local mpsc receiver via Receiver::forwarded");
    let rx = mpsc::Receiver::forwarded(local_rx);
    a_tx.send(rx).await.unwrap();
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    let send_task = wokio::spawn(async move {
        for i in 1..=50 {
            local_tx.send(i).await.unwrap();
        }
    });

    for i in 1..=50 {
        let r = rx.recv().await.unwrap().unwrap();
        assert_eq!(i, r, "forwarded value mismatch");
    }

    send_task.await.unwrap();

    println!("Closing local sender and expecting channel to end");
    assert!(rx.recv().await.unwrap().is_none());
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn parallel_32() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<mpsc::Receiver<i16>>().await;

    println!("Sending remote mpsc channel receiver");
    let (tx, rx) = mpsc::with_local_buffer(16).with_parallel(32);
    a_tx.send(rx).await.unwrap();
    println!("Receiving remote mpsc channel receiver");
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    for i in 1..8192 {
        println!("Sending {i}");
        let tx = tx.clone();
        tx.send(i).await.unwrap();
        let r = rx.recv().await.unwrap().unwrap();
        println!("Received {r}");
        assert_eq!(i, r, "send/receive mismatch");
    }

    println!("Verifying that channel is open");
    assert!(!tx.is_closed());
    assert_eq!(tx.closed_reason(), None);
    rx.close();

    println!("Closing channel");
    tx.closed().await;
    assert!(tx.is_closed());
    assert_eq!(tx.closed_reason(), Some(ClosedReason::Closed));

    println!("Trying send after close");
    match tx.send(0).await {
        Ok(_) => panic!("send succeeded after close"),
        Err(err)
            if err.is_closed() && err.is_disconnected() && err.closed_reason() == Some(ClosedReason::Closed) => {}
        Err(_) => panic!("wrong error after close"),
    }
}

/// Classification of send errors into the reason why the channel was closed.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn closed_reason_of_send_errors() {
    use remoc::chmux;

    // The reason for closure determines what the predicates report.
    let check = |err: &SendError<i16>| {
        assert_eq!(
            err.is_closed(),
            matches!(err.closed_reason(), Some(ClosedReason::Closed | ClosedReason::Dropped)),
            "is_closed does not follow closed_reason for {err:?}"
        );
        assert_eq!(
            err.is_disconnected(),
            err.closed_reason().is_some(),
            "is_disconnected does not follow closed_reason for {err:?}"
        );
    };

    // The receiver explicitly closed the channel.
    let err: SendError<i16> = SendError::Closed(0);
    assert_eq!(err.closed_reason(), Some(ClosedReason::Closed));

    // The remote endpoint dropped the receiving half.
    let err: SendError<i16> =
        SendError::Send(SendErrorKind::Send(chmux::SendError::Closed { gracefully: false }));
    assert_eq!(err.closed_reason(), Some(ClosedReason::Dropped));

    // The channel was never taken over by the remote endpoint, either because the
    // pre-connected port was rejected or because connecting it was.
    let err: SendError<i16> =
        SendError::Send(SendErrorKind::Send(chmux::SendError::Rejected { no_ports: false }));
    assert_eq!(err.closed_reason(), Some(ClosedReason::Dropped));
    let err: SendError<i16> = SendError::Connect(chmux::ConnectError::Rejected);
    assert_eq!(err.closed_reason(), Some(ClosedReason::Dropped));

    // The remote endpoint had no port available, which is a failure to connect
    // rather than the receiver going away.
    let err: SendError<i16> = SendError::Send(SendErrorKind::Send(chmux::SendError::Rejected { no_ports: true }));
    assert_eq!(err.closed_reason(), Some(ClosedReason::Failed));
    let err: SendError<i16> = SendError::Connect(chmux::ConnectError::RemotePortsExhausted);
    assert_eq!(err.closed_reason(), Some(ClosedReason::Failed));

    // The connection failed.
    let err: SendError<i16> = SendError::Send(SendErrorKind::Send(chmux::SendError::ChMux));
    assert_eq!(err.closed_reason(), Some(ClosedReason::Failed));

    // Errors caused by the item itself leave the channel usable.
    let err: SendError<i16> = SendError::Send(SendErrorKind::MaxItemSizeExceeded);
    assert_eq!(err.closed_reason(), None);
    assert!(!err.is_disconnected());

    for err in [
        SendError::Closed(0),
        SendError::Send(SendErrorKind::Send(chmux::SendError::Closed { gracefully: true })),
        SendError::Send(SendErrorKind::Send(chmux::SendError::Rejected { no_ports: false })),
        SendError::Send(SendErrorKind::Send(chmux::SendError::Rejected { no_ports: true })),
        SendError::Send(SendErrorKind::Send(chmux::SendError::ChMux)),
        SendError::Send(SendErrorKind::MaxItemSizeExceeded),
        SendError::Connect(chmux::ConnectError::Rejected),
        SendError::Connect(chmux::ConnectError::RemotePortsExhausted),
        SendError::Listen(chmux::ListenerError::ChMux),
        SendError::Forward,
    ] {
        check(&err);
    }

    // A full channel is not closed at all.
    let err: TrySendError<i16> = TrySendError::Full(0);
    assert_eq!(err.closed_reason(), None);
    assert!(!err.is_closed());
    assert!(!err.is_disconnected());

    // Trying to send classifies errors in the same way.
    let err: TrySendError<i16> =
        TrySendError::Send(SendErrorKind::Send(chmux::SendError::Rejected { no_ports: false }));
    assert_eq!(err.closed_reason(), Some(ClosedReason::Dropped));
    assert!(err.is_closed());
}

/// Forwarding ends without error when the remote endpoint drops the receiver, even
/// while no value is being forwarded.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn forwarding_ends_when_remote_receiver_is_dropped() {
    crate::init();
    let ((mut a_tx, _a_rx), (_b_tx, mut b_rx)) = loop_channel::<mpsc::Receiver<i16>>().await;

    println!("Forwarding a local channel to the remote endpoint");
    let (local_tx, local_rx) = tokio::sync::mpsc::channel(1);
    let (fwd, rx) = mpsc::forward(local_rx);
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

    let tx: mpsc::Sender<i32> = mpsc::Sender::new_closed();
    assert!(tx.is_closed());
    assert_eq!(tx.closed_reason(), Some(ClosedReason::Closed));
    tx.closed().await;
    assert_eq!(tx.capacity(), 0);
    assert!(matches!(tx.send(1).await, Err(SendError::Closed(1))));
    assert!(matches!(tx.try_send(2), Err(TrySendError::Closed(2))));
    assert!(tx.reserve().await.is_err());

    // Clones are closed as well.
    let tx2 = tx.clone();
    assert!(tx2.is_closed());
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn sender_new_closed_transported() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<mpsc::Sender<i32>>().await;

    println!("Sending closed mpsc sender");
    a_tx.send(mpsc::Sender::new_closed()).await.unwrap();
    println!("Receiving closed mpsc sender");
    let remote_tx = b_rx.recv().await.unwrap().unwrap();

    assert!(remote_tx.is_closed());
    assert_eq!(remote_tx.closed_reason(), Some(ClosedReason::Closed));
    remote_tx.closed().await;
    assert!(matches!(remote_tx.send(1).await, Err(SendError::Closed(1))));
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn sender_default() {
    crate::init();

    let tx: mpsc::Sender<i32> = Default::default();
    assert!(tx.is_closed());
    assert_eq!(tx.closed_reason(), Some(ClosedReason::Closed));
    assert!(matches!(tx.try_send(1), Err(TrySendError::Closed(1))));
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn receiver_new_closed() {
    crate::init();

    let mut rx: mpsc::Receiver<i32> = mpsc::Receiver::new_closed();
    assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Closed)));
    assert_eq!(rx.recv().await.unwrap(), None);

    let rx: mpsc::Receiver<i32> = Default::default();
    let items: Vec<_> = rx.collect().await;
    assert!(items.is_empty());
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn receiver_new_closed_transported() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<mpsc::Receiver<i32>>().await;

    println!("Sending closed mpsc receiver");
    a_tx.send(mpsc::Receiver::new_closed()).await.unwrap();
    println!("Receiving closed mpsc receiver");
    let mut remote_rx = b_rx.recv().await.unwrap().unwrap();

    println!("Waiting for end of remote receiver");
    assert_eq!(remote_rx.recv().await.unwrap(), None);
}

/// Waits until `cond` becomes true, failing after a timeout.
async fn eventually(what: &str, mut cond: impl FnMut() -> bool) {
    for _ in 0..1000 {
        if cond() {
            return;
        }
        sleep(Duration::from_millis(10)).await;
    }
    panic!("timeout waiting for {what}");
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn receiver_is_closed() {
    crate::init();

    let (tx, mut rx) = mpsc::channel::<i32, codec::Default>();
    assert!(!rx.is_closed());
    tx.send(1).await.unwrap();
    drop(tx);
    eventually("receiver to be closed after sender was dropped", || rx.is_closed()).await;
    assert_eq!(rx.recv().await.unwrap(), Some(1));
    assert_eq!(rx.recv().await.unwrap(), None);

    let (_tx, mut rx) = mpsc::channel::<i32, codec::Default>();
    assert!(!rx.is_closed());
    rx.close();
    assert!(rx.is_closed());

    let rx: mpsc::Receiver<i32> = mpsc::Receiver::new_closed();
    assert!(rx.is_closed());
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn receiver_is_closed_remote_sender() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<mpsc::Sender<i32>>().await;

    let (tx, mut rx) = mpsc::channel();
    println!("Sending mpsc sender");
    a_tx.send(tx).await.unwrap();
    let remote_tx = b_rx.recv().await.unwrap().unwrap();

    remote_tx.send(1).await.unwrap();
    assert_eq!(rx.recv().await.unwrap(), Some(1));
    assert!(!rx.is_closed());

    println!("Dropping remote mpsc sender");
    drop(remote_tx);
    eventually("receiver to be closed after remote sender was dropped", || rx.is_closed()).await;
    assert_eq!(rx.recv().await.unwrap(), None);
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn send_timeout() {
    crate::init();

    let (tx, mut rx) = mpsc::with_local_buffer::<i32, codec::Default>(1);
    tx.send_timeout(1, Duration::from_millis(100)).await.unwrap();

    println!("Sending to full channel");
    let err = tx.send_timeout(2, Duration::from_millis(100)).await.unwrap_err();
    assert!(err.is_timeout());
    assert!(!err.is_disconnected());
    assert!(matches!(err, mpsc::SendTimeoutError::Timeout(2)));

    assert_eq!(rx.recv().await.unwrap(), Some(1));
    tx.send_timeout(3, Duration::from_millis(100)).await.unwrap();
    assert_eq!(rx.recv().await.unwrap(), Some(3));

    println!("Sending to closed channel");
    drop(rx);
    let err = tx.send_timeout(4, Duration::from_secs(10)).await.unwrap_err();
    assert!(err.is_closed());
    assert!(matches!(err, mpsc::SendTimeoutError::Closed(4)));

    let tx: mpsc::Sender<i32> = mpsc::Sender::new_closed();
    assert!(matches!(tx.send_timeout(5, Duration::from_secs(10)).await, Err(mpsc::SendTimeoutError::Closed(5))));
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn send_timeout_remote() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<mpsc::Receiver<i32>>().await;

    let (tx, rx) = mpsc::channel();
    println!("Sending mpsc receiver");
    a_tx.send(rx).await.unwrap();
    let mut remote_rx = b_rx.recv().await.unwrap().unwrap();

    tx.send_timeout(1, Duration::from_secs(10)).await.unwrap();
    assert_eq!(remote_rx.recv().await.unwrap(), Some(1));
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn poll_recv_many() {
    crate::init();

    let (tx, mut rx) = mpsc::channel::<i32, codec::Default>();
    for i in 0..5 {
        tx.send(i).await.unwrap();
    }

    let mut buffer = Vec::new();
    let n = future::poll_fn(|cx| rx.poll_recv_many(cx, &mut buffer, 0)).await.unwrap();
    assert_eq!(n, 0);
    assert!(buffer.is_empty());

    let n = future::poll_fn(|cx| rx.poll_recv_many(cx, &mut buffer, 3)).await.unwrap();
    assert_eq!(n, 3);
    assert_eq!(buffer, [0, 1, 2]);

    let n = future::poll_fn(|cx| rx.poll_recv_many(cx, &mut buffer, 10)).await.unwrap();
    assert_eq!(n, 2);
    assert_eq!(buffer, [0, 1, 2, 3, 4]);

    drop(tx);
    let n = future::poll_fn(|cx| rx.poll_recv_many(cx, &mut buffer, 10)).await.unwrap();
    assert_eq!(n, 0);
}
