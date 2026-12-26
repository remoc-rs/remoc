use futures::StreamExt;
use std::time::Duration;
use wokio::time::sleep;

#[cfg(all(target_family = "wasm", feature = "js"))]
use wasm_bindgen_test::wasm_bindgen_test;

use crate::{droppable_loop_channel, loop_channel};
use remoc::rch::{
    base::SendErrorKind,
    watch::{self, ChangedError, ReceiverStream, SendError, TransferStrategy, WatchExt},
};

async fn simple(transfer_strategy: TransferStrategy) {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<watch::Receiver<i16>>().await;

    let start_value = 2;
    let end_value = 124;

    println!("Sending remote mpsc channel receiver");
    let (mut tx, rx) = watch::channel(start_value).with_transfer_strategy(transfer_strategy);
    a_tx.send(rx).await.unwrap();
    println!("Receiving remote mpsc channel receiver");
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    {
        let value = rx.borrow().unwrap();
        println!("Initial value: {value:?}");
    }

    let recv_task = wokio::spawn(async move {
        let mut value = *rx.borrow().unwrap();
        assert_eq!(value, start_value);

        while rx.changed().await.is_ok() {
            value = *rx.borrow_and_update().unwrap();
            println!("Received value change: {value}");
        }

        value = *rx.borrow_and_update().unwrap();
        assert_eq!(value, end_value);
    });

    for value in start_value..=end_value {
        println!("Sending {value}");
        tx.send(value).unwrap();
        assert_eq!(*tx.borrow(), value);

        if value % 10 == 0 {
            sleep(Duration::from_millis(20)).await;
        }
    }

    tx.check().unwrap();
    drop(tx);

    println!("Waiting for receive task");
    recv_task.await.unwrap();
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn simple_single_transfer_strategy() {
    simple(TransferStrategy::Single).await;
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn simple_global_buffered_transfer_strategy() {
    simple(TransferStrategy::GlobalBuffered).await;
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn simple_channel_buffered_transfer_strategy() {
    simple(TransferStrategy::ChannelBuffered).await;
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn simple_stream() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<watch::Receiver<i16>>().await;

    let start_value = 2;
    let end_value = 124;

    println!("Sending remote mpsc channel receiver");
    let (mut tx, rx) = watch::channel(start_value);
    a_tx.send(rx).await.unwrap();
    println!("Receiving remote mpsc channel receiver");
    let rx = b_rx.recv().await.unwrap().unwrap();
    let mut rx = ReceiverStream::from(rx);

    let recv_task = wokio::spawn(async move {
        let mut value = 0;
        while let Some(rxed_value) = rx.next().await {
            value = rxed_value.unwrap();
            println!("Received value change: {value}");
        }

        assert_eq!(value, end_value);
    });

    let mut prev_value = start_value;
    for value in start_value..=end_value {
        println!("Sending {value}");
        let last_value = tx.send_replace(value);
        assert_eq!(last_value, prev_value);
        assert_eq!(*tx.borrow(), value);
        prev_value = value;

        if value % 10 == 0 {
            sleep(Duration::from_millis(20)).await;

            println!("Modifying");
            tx.send_modify(|v| *v -= 1);
            prev_value -= 1;
        }
    }

    tx.check().unwrap();
    drop(tx);

    println!("Waiting for receive task");
    recv_task.await.unwrap();
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn forward() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<watch::Receiver<i16>>().await;

    let start_value = 2;
    let end_value = 124;

    let (tx, local_rx) = tokio::sync::watch::channel(start_value);

    println!("Forwarding remote mpsc channel receiver");
    let (forward, rx) = watch::forward(local_rx);
    a_tx.send(rx).await.unwrap();
    println!("Receiving remote mpsc channel receiver");
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    {
        let value = rx.borrow().unwrap();
        println!("Initial value: {value:?}");
    }

    let recv_task = wokio::spawn(async move {
        let mut value = *rx.borrow().unwrap();
        assert_eq!(value, start_value);

        while rx.changed().await.is_ok() {
            value = *rx.borrow_and_update().unwrap();
            println!("Received value change: {value}");
        }

        value = *rx.borrow_and_update().unwrap();
        assert_eq!(value, end_value);
    });

    for value in start_value..=end_value {
        println!("Sending {value}");
        tx.send(value).unwrap();
        assert_eq!(*tx.borrow(), value);

        if value % 10 == 0 {
            sleep(Duration::from_millis(20)).await;
        }
    }

    drop(tx);

    println!("Waiting for receive task");
    recv_task.await.unwrap();

    println!("Waiting for forward task");
    forward.await.unwrap();
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn forwarded() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<watch::Receiver<i16>>().await;

    let start_value = 2;
    let end_value = 32;

    let (tx, local_rx) = tokio::sync::watch::channel(start_value);

    println!("Forwarding local watch receiver via Receiver::forwarded");
    let rx = watch::Receiver::forwarded(local_rx);
    a_tx.send(rx).await.unwrap();
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    let recv_task = wokio::spawn(async move {
        let mut value = *rx.borrow().unwrap();
        assert_eq!(value, start_value);

        while rx.changed().await.is_ok() {
            value = *rx.borrow_and_update().unwrap();
            println!("Received value change: {value}");
        }

        value = *rx.borrow_and_update().unwrap();
        assert_eq!(value, end_value);
    });

    for value in start_value..=end_value {
        tx.send(value).unwrap();
        if value % 5 == 0 {
            sleep(Duration::from_millis(10)).await;
        }
    }

    drop(tx);

    println!("Waiting for receive task");
    recv_task.await.unwrap();
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn modify_stream() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<watch::Receiver<i16>>().await;

    let start_value = 2;
    let end_value = 124;

    println!("Sending remote mpsc channel receiver");
    let (mut tx, rx) = watch::channel(start_value);
    a_tx.send(rx).await.unwrap();
    println!("Receiving remote mpsc channel receiver");
    let rx = b_rx.recv().await.unwrap().unwrap();
    let mut rx = ReceiverStream::from(rx);

    let recv_task = wokio::spawn(async move {
        let mut value = 0;
        while let Some(rxed_value) = rx.next().await {
            value = rxed_value.unwrap();
            println!("Received value change: {value}");
        }

        assert_eq!(value, end_value);
    });

    for value in (start_value + 1)..=end_value {
        println!("Modifying {value}");
        tx.send_modify(|v| *v += 1);

        if value % 10 == 0 {
            sleep(Duration::from_millis(20)).await;
        }
    }

    tx.check().unwrap();
    drop(tx);

    println!("Waiting for receive task");
    recv_task.await.unwrap();
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn send_if_modified() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<watch::Receiver<i16>>().await;

    let start_value = 2;
    let end_value = 124;

    println!("Sending remote watch channel receiver");
    let (mut tx, rx) = watch::channel(start_value);
    a_tx.send(rx).await.unwrap();
    println!("Receiving remote watch channel receiver");
    let rx = b_rx.recv().await.unwrap().unwrap();
    let mut rx = ReceiverStream::from(rx);

    let recv_task = wokio::spawn(async move {
        let mut last_value = start_value;
        while let Some(rxed_value) = rx.next().await {
            let value = rxed_value.unwrap();
            println!("Received value change: {value}");
            // Only even values should ever be observed, since odd updates are skipped.
            assert_eq!(value % 2, 0);
            last_value = value;
        }
        assert_eq!(last_value, end_value);
    });

    for value in (start_value + 1)..=end_value {
        // Only notify on even values; odd values are written but not notified.
        let notified = tx.send_if_modified(|v| {
            *v = value;
            value % 2 == 0
        });
        assert_eq!(notified, value % 2 == 0);
        assert_eq!(*tx.borrow(), value);

        if value % 10 == 0 {
            sleep(Duration::from_millis(20)).await;
        }
    }

    tx.check().unwrap();
    drop(tx);

    println!("Waiting for receive task");
    recv_task.await.unwrap();
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn send_if_different() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<watch::Receiver<i16>>().await;

    let start_value = 2;
    let end_value = 124;

    println!("Sending remote watch channel receiver");
    let (mut tx, rx) = watch::channel(start_value);
    a_tx.send(rx).await.unwrap();
    println!("Receiving remote watch channel receiver");
    let rx = b_rx.recv().await.unwrap().unwrap();
    let mut rx = ReceiverStream::from(rx);

    let recv_task = wokio::spawn(async move {
        let mut last_value = start_value - 1;
        while let Some(rxed_value) = rx.next().await {
            let value = rxed_value.unwrap();
            println!("Received value change: {value}");
            // The same value should never be observed twice in a row, since
            // unchanged sends are skipped.
            assert_ne!(value, last_value);
            last_value = value;
        }
        assert_eq!(last_value, end_value);
    });

    for value in (start_value + 1)..=end_value {
        // Sending the current value again must not notify receivers.
        let current = *tx.borrow();
        let notified = tx.send_if_different(current);
        assert!(!notified);
        assert_eq!(*tx.borrow(), value - 1);

        // Sending a different value must notify receivers.
        let notified = tx.send_if_different(value);
        assert!(notified);
        assert_eq!(*tx.borrow(), value);

        if value % 10 == 0 {
            sleep(Duration::from_millis(20)).await;
        }
    }

    tx.check().unwrap();
    drop(tx);

    println!("Waiting for receive task");
    recv_task.await.unwrap();
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn close() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<watch::Sender<i16>>().await;

    println!("Sending remote mpsc channel sender");
    let (tx, rx) = watch::channel(123);
    a_tx.send(tx).await.unwrap();
    println!("Receiving remote mpsc channel sender");
    let mut tx = b_rx.recv().await.unwrap().unwrap();

    println!("Cloning receiver");
    let rx2 = rx.clone();

    assert!(!tx.is_closed());

    println!("Dropping first receiver");
    drop(rx);
    assert!(!tx.is_closed());

    println!("Dropping second receiver");
    drop(rx2);

    println!("Waiting for close notification");
    tx.closed().await;
    assert!(tx.is_closed());
    tx.check().unwrap();

    println!("Attempting to send");
    match tx.send(15) {
        Ok(()) => panic!("send succeeded after close"),
        Err(err) if err.is_closed() => (),
        Err(err) => panic!("wrong error after close: {err}"),
    }
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn conn_failure() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx), conn) = droppable_loop_channel::<watch::Sender<i16>>().await;

    println!("Sending remote mpsc channel sender");
    let (tx, rx) = watch::channel(123);
    a_tx.send(tx).await.unwrap();
    println!("Receiving remote mpsc channel sender");
    let mut tx = b_rx.recv().await.unwrap().unwrap();

    println!("Cloning receiver");
    let _rx2 = rx.clone();

    assert!(!tx.is_closed());

    println!("Dropping connection");
    drop(conn);

    println!("Waiting for close notification");
    tx.closed().await;
    assert!(tx.is_closed());
    tx.check().unwrap();

    println!("Attempting to send");
    match tx.send(15) {
        Ok(()) => panic!("send succeeded after close"),
        Err(err) if err.is_closed() => (),
        Err(err) => panic!("wrong error after close: {err}"),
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

    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<watch::Receiver<Vec<u8>>>().await;

    println!("Sending remote mpsc channel receiver");
    let (mut tx, rx) = watch::channel(Vec::new());
    a_tx.send(rx).await.unwrap();
    println!("Receiving remote mpsc channel receiver");
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    assert_eq!(tx.max_item_size(), rx.max_item_size());
    let max_item_size = tx.max_item_size();
    println!("Maximum send and recv item size is {max_item_size}");

    {
        let value = rx.borrow().unwrap();
        println!("Initial value: {value:?}");
    }

    let recv_task = wokio::spawn(async move {
        loop {
            let res = rx.changed().await;
            println!("RX changed result: {res:?}");
            if res.is_err() {
                break res;
            }

            let value = rx.borrow_and_update().unwrap().clone();
            println!("Received value change: {} elements", value.len());
        }
    });

    // Happy case: sent data size is under limit.
    // JSON encoding will result in much larger transfer size.
    let elems = max_item_size / 10;
    println!("Sending {elems} elements");
    let value = vec![100; elems];
    tx.send(value.clone()).unwrap();
    assert_eq!(*tx.borrow(), value);

    sleep(Duration::from_millis(100)).await;

    // Failure case: sent data size exceeds limits.
    let elems = max_item_size * 10;
    println!("Sending {elems} elements");
    let value = vec![100; elems];
    tx.send(value.clone()).unwrap();
    assert_eq!(*tx.borrow(), value);

    println!("Waiting for receive task");
    assert!(matches!(recv_task.await.unwrap(), Err(ChangedError::Closed)));

    // Send one more element to obtain error.
    println!("Sending one more element to obtain error");
    let res = tx.send(vec![1; 1]);
    println!("Result: {res:?}");
    assert!(matches!(res, Err(SendError::Send(SendErrorKind::MaxItemSizeExceeded))));

    // Test error clearing.
    assert!(matches!(tx.error(), Some(SendError::Send(SendErrorKind::MaxItemSizeExceeded))));
    tx.clear_error();
    assert!(tx.error().is_none());
    tx.check().unwrap();
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn max_item_size_exceeded_check() {
    crate::init();
    if !wokio::task::has_threads().await {
        println!("test requires threads");
        return;
    }

    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<watch::Receiver<Vec<u8>>>().await;

    println!("Sending remote mpsc channel receiver");
    let (mut tx, rx) = watch::channel(Vec::new());
    a_tx.send(rx).await.unwrap();
    println!("Receiving remote mpsc channel receiver");
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    assert_eq!(tx.max_item_size(), rx.max_item_size());
    let max_item_size = tx.max_item_size();
    println!("Maximum send and recv item size is {max_item_size}");

    {
        let value = rx.borrow().unwrap();
        println!("Initial value: {value:?}");
    }

    let recv_task = wokio::spawn(async move {
        loop {
            let res = rx.changed().await;
            println!("RX changed result: {res:?}");
            if res.is_err() {
                break res;
            }

            let value = rx.borrow_and_update().unwrap().clone();
            println!("Received value change: {} elements", value.len());
        }
    });

    // Happy case: sent data size is under limit.
    // JSON encoding will result in much larger transfer size.
    let elems = max_item_size / 10;
    println!("Sending {elems} elements");
    let value = vec![100; elems];
    tx.send(value.clone()).unwrap();
    assert_eq!(*tx.borrow(), value);

    sleep(Duration::from_millis(100)).await;

    // Failure case: sent data size exceeds limits.
    let elems = max_item_size * 10;
    println!("Sending {elems} elements");
    let value = vec![100; elems];
    tx.send(value.clone()).unwrap();
    assert_eq!(*tx.borrow(), value);

    println!("Wait for sender close");
    tx.closed().await;
    let res = tx.check();
    println!("Sender check result: {res:?}");
    assert!(matches!(res, Err(SendError::Send(SendErrorKind::MaxItemSizeExceeded))));

    println!("Waiting for receive task");
    assert!(matches!(recv_task.await.unwrap(), Err(ChangedError::Closed)));
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn has_changed() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<watch::Receiver<i16>>().await;

    let (tx, rx) = watch::channel(10);
    a_tx.send(rx).await.unwrap();
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    // After initial borrow_and_update, value is seen — has_changed should be false.
    let value = *rx.borrow_and_update().unwrap();
    assert_eq!(value, 10);
    assert!(!rx.has_changed().unwrap());

    // Send a new value — has_changed should eventually become true.
    tx.send(20).unwrap();
    let mut n = 1000;
    while !rx.has_changed().unwrap() {
        assert!(n > 0, "timed out waiting for has_changed");
        sleep(Duration::from_millis(10)).await;
        n -= 1;
    }

    // After borrow_and_update, has_changed should be false again.
    let value = *rx.borrow_and_update().unwrap();
    assert_eq!(value, 20);
    assert!(!rx.has_changed().unwrap());

    // Drop sender — has_changed should eventually return Err(Closed).
    drop(tx);
    let mut n = 1000;
    loop {
        match rx.has_changed() {
            Err(_) => break,
            Ok(_) => {
                assert!(n > 0, "timed out waiting for closed error");
                sleep(Duration::from_millis(10)).await;
                n -= 1;
            }
        }
    }
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn unseen_value_after_close() {
    let (tx, mut rx) = watch::channel::<_, remoc::codec::Default>(1u32);
    tx.send(2).unwrap();
    drop(tx);
    assert!(rx.has_changed().unwrap());
    assert_eq!(*rx.borrow_and_update().unwrap(), 2);
    assert!(matches!(rx.has_changed(), Err(ChangedError::Closed)));
    rx.mark_changed();
    assert!(rx.has_changed().unwrap());
    rx.changed().await.unwrap();
    assert!(matches!(rx.has_changed(), Err(ChangedError::Closed)));
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn mark_changed_and_unchanged() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<watch::Receiver<i16>>().await;

    let (tx, rx) = watch::channel(10);
    a_tx.send(rx).await.unwrap();
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    // Consume the initial value.
    let _ = rx.borrow_and_update().unwrap();
    assert!(!rx.has_changed().unwrap());

    // mark_changed should make has_changed return true.
    rx.mark_changed();
    assert!(rx.has_changed().unwrap());

    // borrow_and_update should clear the changed flag.
    let _ = rx.borrow_and_update().unwrap();
    assert!(!rx.has_changed().unwrap());

    // Send a new value so has_changed becomes true, then mark_unchanged.
    tx.send(30).unwrap();
    let mut n = 1000;
    while !rx.has_changed().unwrap() {
        assert!(n >= 0, "timed out waiting for has_changed");
        sleep(Duration::from_millis(10)).await;
        n -= 1;
    }

    rx.mark_unchanged();
    assert!(!rx.has_changed().unwrap());

    // The value should still be readable even though we marked unchanged.
    let value = *rx.borrow().unwrap();
    assert_eq!(value, 30);
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn wait_for_immediate() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<watch::Receiver<i16>>().await;

    let (_tx, rx) = watch::channel(42);
    a_tx.send(rx).await.unwrap();
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    // wait_for should return immediately if the current value satisfies the predicate.
    let value = rx.wait_for(|v| *v == 42).await.unwrap();
    assert_eq!(*value, 42);
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn wait_for_future_value() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<watch::Receiver<i16>>().await;

    let (tx, rx) = watch::channel(0);
    a_tx.send(rx).await.unwrap();
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    // Spawn a task that sends the target value after a delay.
    let send_task = wokio::spawn(async move {
        sleep(Duration::from_millis(50)).await;
        tx.send(5).unwrap();
        sleep(Duration::from_millis(50)).await;
        tx.send(10).unwrap();
        sleep(Duration::from_millis(50)).await;
        tx.send(100).unwrap();
        tx
    });

    // wait_for should block until the predicate is satisfied.
    let value = rx.wait_for(|v| *v >= 100).await.unwrap();
    assert!(*value >= 100);

    let _tx = send_task.await.unwrap();
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn wait_for_closed() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<watch::Receiver<i16>>().await;

    let (tx, rx) = watch::channel(0);
    a_tx.send(rx).await.unwrap();
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    // Drop sender after a short delay — wait_for should return an error.
    let _drop_task = wokio::spawn(async move {
        sleep(Duration::from_millis(50)).await;
        drop(tx);
    });

    let result = rx.wait_for(|v| *v == 999).await;
    assert!(result.is_err(), "wait_for should fail when sender is dropped");
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn conn_failure_receiver_changed() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx), conn) = droppable_loop_channel::<watch::Receiver<i16>>().await;

    println!("Sending remote watch receiver");
    let (tx, rx) = watch::channel(123);
    a_tx.send(rx).await.unwrap();
    println!("Receiving remote watch receiver");
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    // Read initial value.
    let initial = *rx.borrow_and_update().unwrap();
    assert_eq!(initial, 123);

    // Send a value and wait for it to be observed, so the channel is fully established.
    tx.send(456).unwrap();
    let changed_res = rx.changed().await;
    println!("changed() after normal send returned: {changed_res:?}");
    assert!(changed_res.is_ok());
    assert_eq!(*rx.borrow_and_update().unwrap(), 456);

    println!("Dropping connection");
    drop(conn);

    // Drop the original sender too, so the only thing that can close the
    // remote receiver's underlying channel is loss of the connection.
    // We keep tx alive on purpose to make sure the close signal comes from
    // the broken connection, not from sender drop.
    let _keep_tx_alive = tx;

    println!("Waiting for changed() on receiver after connection drop");
    let res = rx.changed().await;
    println!("changed() result after connection drop: {res:?}");

    // After the connection is forcefully dropped, the forwarder injects a final
    // `RecvError` into the underlying watch channel. `changed()` must surface
    // this as `Err(ChangedError::RecvError(_))` rather than `Ok(())`.
    let err = match res {
        Err(ChangedError::Recv(err)) => err,
        other => panic!("expected ChangedError::RecvError, got: {other:?}"),
    };
    assert!(err.is_disconnected(), "RecvError reported by changed() must be disconnected");

    // `borrow()` still surfaces the underlying RecvError.
    let borrow_res = rx.borrow().map(|v| *v);
    println!("borrow() after connection drop: {borrow_res:?}");
    assert!(borrow_res.is_err());

    // Subsequent `changed()` calls keep returning the same final RecvError
    // (idempotent terminal state) rather than degrading to `Closed`.
    let res2 = rx.changed().await;
    println!("Second changed() result: {res2:?}");
    assert!(matches!(res2, Err(ChangedError::Recv(ref e)) if e.is_disconnected()));

    // `has_changed()` also surfaces the final RecvError.
    assert!(matches!(rx.has_changed(), Err(ChangedError::Recv(ref e)) if e.is_disconnected()));
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn sender_drop_receiver_changed() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<watch::Receiver<i16>>().await;

    println!("Sending remote watch receiver");
    let (tx, rx) = watch::channel(1);
    a_tx.send(rx).await.unwrap();
    println!("Receiving remote watch receiver");
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    // Establish channel with a regular value change.
    assert_eq!(*rx.borrow_and_update().unwrap(), 1);
    tx.send(2).unwrap();
    let res = rx.changed().await;
    println!("changed() after normal send returned: {res:?}");
    assert!(res.is_ok());
    assert_eq!(*rx.borrow_and_update().unwrap(), 2);

    println!("Dropping remote sender (clean close)");
    drop(tx);

    // A clean sender drop must be reported as Closed, not as a RecvError.
    println!("Waiting for changed() after sender drop");
    let res = rx.changed().await;
    println!("changed() result after sender drop: {res:?}");
    assert!(matches!(res, Err(ChangedError::Closed)));

    // Idempotent: repeated calls keep returning Closed.
    let res2 = rx.changed().await;
    println!("Second changed() result: {res2:?}");
    assert!(matches!(res2, Err(ChangedError::Closed)));

    // `has_changed()` reports closure too.
    assert!(matches!(rx.has_changed(), Err(ChangedError::Closed)));

    // The last value before close is still observable via `borrow()`.
    assert_eq!(*rx.borrow().unwrap(), 2);
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn rate_limit_default_and_set() {
    crate::init();

    // By default rate limiting is disabled.
    let (mut tx, _rx): (watch::Sender<i16>, watch::Receiver<i16>) = watch::channel(0i16);
    assert_eq!(tx.rate_limit(), Duration::ZERO);

    // The rate limit can be changed and read back.
    tx.set_rate_limit(Duration::from_millis(50));
    assert_eq!(tx.rate_limit(), Duration::from_millis(50));

    // A subscribed receiver shares the same rate limit state.
    tx.set_rate_limit(Duration::from_millis(75));
    assert_eq!(tx.rate_limit(), Duration::from_millis(75));
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn rate_limit_coalesces_burst() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<watch::Receiver<i32>>().await;

    let rate_limit = Duration::from_millis(100);
    let end_value = 1000;

    println!("Sending remote watch channel receiver");
    let (mut tx, rx) = watch::channel(0);
    tx.set_rate_limit(rate_limit);
    assert_eq!(tx.rate_limit(), rate_limit);

    a_tx.send(rx).await.unwrap();
    println!("Receiving remote watch channel receiver");
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    let recv_task = wokio::spawn(async move {
        let mut count = 0u32;
        let mut last = *rx.borrow_and_update().unwrap();
        while rx.changed().await.is_ok() {
            last = *rx.borrow_and_update().unwrap();
            count += 1;
            println!("Received update #{count}: {last}");
        }
        (count, last)
    });

    // Send a rapid burst of updates with no delay in between.
    println!("Sending burst of {end_value} updates");
    for value in 1..=end_value {
        tx.send(value).unwrap();
    }

    // Give the rate limiter time to flush the final value.
    sleep(rate_limit * 5).await;

    tx.check().unwrap();
    drop(tx);

    println!("Waiting for receive task");
    let (count, last) = recv_task.await.unwrap();
    println!("Total received updates: {count}, last value: {last}");

    // The final value must always be delivered.
    assert_eq!(last, end_value);

    // Rate limiting must coalesce the burst into far fewer updates than were sent.
    assert!(count < 10, "expected coalescing, but got {count} updates for {end_value} sends");
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn rate_limit_throttles_rate() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<watch::Receiver<i32>>().await;

    let rate_limit = Duration::from_millis(100);
    let send_interval = Duration::from_millis(10);
    let end_value = 100;

    println!("Sending remote watch channel receiver");
    let (mut tx, rx) = watch::channel(0);
    tx.set_rate_limit(rate_limit);

    a_tx.send(rx).await.unwrap();
    println!("Receiving remote watch channel receiver");
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    let recv_task = wokio::spawn(async move {
        let mut count = 0u32;
        let mut last = *rx.borrow_and_update().unwrap();
        while rx.changed().await.is_ok() {
            last = *rx.borrow_and_update().unwrap();
            count += 1;
        }
        (count, last)
    });

    // Send updates continuously at a rate faster than the rate limit.
    // Total sending time is end_value * send_interval = ~1000ms, spanning ~10 windows.
    println!("Sending {end_value} updates spaced {send_interval:?} apart");
    for value in 1..=end_value {
        tx.send(value).unwrap();
        sleep(send_interval).await;
    }

    // Give the rate limiter time to flush the final value.
    sleep(rate_limit * 5).await;

    tx.check().unwrap();
    drop(tx);

    println!("Waiting for receive task");
    let (count, last) = recv_task.await.unwrap();
    println!("Total received updates: {count}, last value: {last}");

    // The final value must always be delivered.
    assert_eq!(last, end_value);

    // The observed update rate must be throttled to roughly one per rate limit window,
    // i.e. far fewer than the number of values sent, but more than one.
    assert!(count > 1, "expected multiple throttled updates, got {count}");
    assert!(count < (end_value / 2) as u32, "expected throttling, but got {count} updates for {end_value} sends");
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn rate_limit_survives_sender_transport() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<watch::Sender<i32>>().await;

    let rate_limit = Duration::from_millis(100);
    let end_value = 1000;

    // Configure the rate limit before transporting the sender.
    let (mut tx, rx) = watch::channel(0);
    tx.set_rate_limit(rate_limit);

    println!("Sending remote watch channel sender");
    a_tx.send(tx).await.unwrap();
    println!("Receiving remote watch channel sender");
    let mut remote_tx = b_rx.recv().await.unwrap().unwrap();

    // The rate limit must survive serialization/transport.
    assert_eq!(remote_tx.rate_limit(), rate_limit);

    let mut rx = rx;
    let recv_task = wokio::spawn(async move {
        let mut count = 0u32;
        let mut last = *rx.borrow_and_update().unwrap();
        while rx.changed().await.is_ok() {
            last = *rx.borrow_and_update().unwrap();
            count += 1;
        }
        (count, last)
    });

    // Send a rapid burst from the transported sender.
    println!("Sending burst of {end_value} updates from transported sender");
    for value in 1..=end_value {
        remote_tx.send(value).unwrap();
    }

    // Give the rate limiter time to flush the final value.
    sleep(rate_limit * 5).await;

    remote_tx.check().unwrap();
    drop(remote_tx);

    println!("Waiting for receive task");
    let (count, last) = recv_task.await.unwrap();
    println!("Total received updates: {count}, last value: {last}");

    // The final value must always be delivered and the burst coalesced.
    assert_eq!(last, end_value);
    assert!(count < 10, "expected coalescing, but got {count} updates for {end_value} sends");
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn receiver_rate_limit_default_and_set() {
    crate::init();

    // By default receiver-side rate limiting is disabled.
    let (_tx, mut rx): (watch::Sender<i16>, watch::Receiver<i16>) = watch::channel(0i16);
    assert_eq!(rx.rate_limit(), Duration::ZERO);

    // The rate limit can be changed and read back.
    rx.set_rate_limit(Duration::from_millis(50));
    assert_eq!(rx.rate_limit(), Duration::from_millis(50));

    rx.set_rate_limit(Duration::from_millis(75));
    assert_eq!(rx.rate_limit(), Duration::from_millis(75));

    // It can be disabled again.
    rx.set_rate_limit(Duration::ZERO);
    assert_eq!(rx.rate_limit(), Duration::ZERO);
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn receiver_rate_limit_coalesces_burst() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<watch::Receiver<i32>>().await;

    let rate_limit = Duration::from_millis(100);
    let end_value = 1000;

    println!("Sending remote watch channel receiver");
    let (mut tx, rx) = watch::channel(0);

    // The sender does not configure any rate limit; throttling is requested by the receiver.
    assert_eq!(tx.rate_limit(), Duration::ZERO);

    a_tx.send(rx).await.unwrap();
    println!("Receiving remote watch channel receiver");
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    // Configure rate limiting on the receiving side.
    assert_eq!(rx.rate_limit(), Duration::ZERO);
    rx.set_rate_limit(rate_limit);
    assert_eq!(rx.rate_limit(), rate_limit);

    // Allow the back channel to propagate the requested rate limit to the sender.
    sleep(rate_limit).await;

    let recv_task = wokio::spawn(async move {
        let mut count = 0u32;
        let mut last = *rx.borrow_and_update().unwrap();
        while rx.changed().await.is_ok() {
            last = *rx.borrow_and_update().unwrap();
            count += 1;
            println!("Received update #{count}: {last}");
        }
        (count, last)
    });

    // Send a rapid burst of updates with no delay in between.
    println!("Sending burst of {end_value} updates");
    for value in 1..=end_value {
        tx.send(value).unwrap();
    }

    // Give the rate limiter time to flush the final value.
    sleep(rate_limit * 5).await;

    tx.check().unwrap();
    drop(tx);

    println!("Waiting for receive task");
    let (count, last) = recv_task.await.unwrap();
    println!("Total received updates: {count}, last value: {last}");

    // The final value must always be delivered.
    assert_eq!(last, end_value);

    // Rate limiting requested by the receiver must coalesce the burst.
    assert!(count < 10, "expected coalescing, but got {count} updates for {end_value} sends");
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn receiver_rate_limit_combines_with_sender_via_max() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<watch::Receiver<i32>>().await;

    // The sender requests a small delay, the receiver a much larger one.
    // The effective delay must be the maximum of the two, i.e. the receiver's.
    let sender_rate_limit = Duration::from_millis(10);
    let receiver_rate_limit = Duration::from_millis(200);
    let send_interval = Duration::from_millis(10);
    let end_value = 100;

    println!("Sending remote watch channel receiver");
    let (mut tx, rx) = watch::channel(0);
    tx.set_rate_limit(sender_rate_limit);

    a_tx.send(rx).await.unwrap();
    println!("Receiving remote watch channel receiver");
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    rx.set_rate_limit(receiver_rate_limit);

    // Allow the back channel to propagate the requested rate limit to the sender.
    sleep(receiver_rate_limit).await;

    let recv_task = wokio::spawn(async move {
        let mut count = 0u32;
        let mut last = *rx.borrow_and_update().unwrap();
        while rx.changed().await.is_ok() {
            last = *rx.borrow_and_update().unwrap();
            count += 1;
        }
        (count, last)
    });

    // Send updates continuously for ~1 second.
    println!("Sending {end_value} updates spaced {send_interval:?} apart");
    for value in 1..=end_value {
        tx.send(value).unwrap();
        sleep(send_interval).await;
    }

    sleep(receiver_rate_limit * 5).await;

    tx.check().unwrap();
    drop(tx);

    println!("Waiting for receive task");
    let (count, last) = recv_task.await.unwrap();
    println!("Total received updates: {count}, last value: {last}");

    // The final value must always be delivered.
    assert_eq!(last, end_value);

    // With the larger receiver rate limit in effect, the number of observed updates
    // over ~1 second must be governed by the receiver's 200ms window (~5 updates),
    // clearly fewer than the sender's 10ms window (~100 updates) would allow.
    assert!(count > 1, "expected multiple throttled updates, got {count}");
    assert!(count < 20, "expected receiver rate limit (max) to dominate, but got {count} updates");
}

/// Classification of send errors into the reason why the channel was closed.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn closed_reason_of_send_errors() {
    use remoc::{chmux, rch::ClosedReason};

    // A watch channel cannot be closed explicitly, thus no receiver remains.
    assert_eq!(SendError::Closed.closed_reason(), Some(ClosedReason::Dropped));

    // The remote endpoint dropped the receiving half or never took it over.
    let err = SendError::Send(SendErrorKind::Send(chmux::SendError::Closed { gracefully: false }));
    assert_eq!(err.closed_reason(), Some(ClosedReason::Dropped));
    let err = SendError::Send(SendErrorKind::Send(chmux::SendError::Rejected { no_ports: false }));
    assert_eq!(err.closed_reason(), Some(ClosedReason::Dropped));
    assert_eq!(SendError::Connect(chmux::ConnectError::Rejected).closed_reason(), Some(ClosedReason::Dropped));

    // The connection failed or the remote endpoint had no port available.
    let err = SendError::Send(SendErrorKind::Send(chmux::SendError::ChMux));
    assert_eq!(err.closed_reason(), Some(ClosedReason::Failed));
    let err = SendError::Send(SendErrorKind::Send(chmux::SendError::Rejected { no_ports: true }));
    assert_eq!(err.closed_reason(), Some(ClosedReason::Failed));

    // Errors caused by the value itself leave the channel usable.
    let err = SendError::Send(SendErrorKind::MaxItemSizeExceeded);
    assert_eq!(err.closed_reason(), None);
    assert!(!err.is_disconnected());

    // The reason for closure determines what the predicates report.
    for err in [
        SendError::Closed,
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
    }
}

/// Forwarding ends without error when the remote endpoint drops the receiver, even
/// while no value is being forwarded.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn forwarding_ends_when_remote_receiver_is_dropped() {
    crate::init();
    let ((mut a_tx, _a_rx), (_b_tx, mut b_rx)) = loop_channel::<watch::Receiver<i16>>().await;

    println!("Forwarding a local channel to the remote endpoint");
    let (local_tx, local_rx) = tokio::sync::watch::channel(1i16);
    let (fwd, rx) = watch::forward(local_rx);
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
async fn sender_new_without_receivers() {
    crate::init();

    let tx: watch::Sender<i32> = watch::Sender::new(1);
    assert_eq!(*tx.borrow(), 1);

    // Without receivers the channel is closed.
    assert!(tx.is_closed());
    tx.closed().await;
    assert!(matches!(tx.send(2), Err(SendError::Closed)));
    assert_eq!(*tx.borrow(), 1);

    // Infallible updates still change the value.
    assert_eq!(tx.send_replace(3), 1);
    tx.send_modify(|v| *v += 1);
    assert_eq!(*tx.borrow(), 4);

    // Subscribing opens the channel and observes the current value.
    let mut rx = tx.subscribe();
    assert!(!tx.is_closed());
    assert_eq!(*rx.borrow().unwrap(), 4);

    tx.send(5).unwrap();
    rx.changed().await.unwrap();
    assert_eq!(*rx.borrow_and_update().unwrap(), 5);

    // Dropping the last receiver closes the channel again.
    drop(rx);
    assert!(tx.is_closed());
    assert!(matches!(tx.send(6), Err(SendError::Closed)));
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn sender_default() {
    crate::init();

    let tx: watch::Sender<String> = Default::default();
    assert!(tx.is_closed());
    assert_eq!(*tx.borrow(), "");

    let rx = tx.subscribe();
    assert_eq!(*rx.borrow().unwrap(), "");
    assert!(!tx.is_closed());
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn sender_new_transported_is_closed() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<watch::Sender<i32>>().await;

    println!("Sending remote watch channel sender without receivers");
    a_tx.send(watch::Sender::new(1)).await.unwrap();
    println!("Receiving remote watch channel sender");
    let remote_tx = b_rx.recv().await.unwrap().unwrap();
    assert_eq!(*remote_tx.borrow(), 1);

    // The remote sender is closed, since there is no receiver.
    println!("Waiting for remote sender to be closed");
    remote_tx.closed().await;
    assert!(remote_tx.is_closed());
    assert!(remote_tx.send(2).is_err());
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn receiver_constant() {
    crate::init();

    let mut rx: watch::Receiver<i32> = watch::Receiver::constant(1);
    assert_eq!(*rx.borrow().unwrap(), 1);
    assert!(matches!(rx.has_changed(), Err(ChangedError::Closed)));
    assert!(matches!(rx.changed().await, Err(ChangedError::Closed)));
    assert_eq!(*rx.borrow_and_update().unwrap(), 1);

    // Clones hold the same value.
    let rx2 = rx.clone();
    assert_eq!(*rx2.borrow().unwrap(), 1);
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn receiver_constant_transported() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<watch::Receiver<i32>>().await;

    println!("Sending constant watch receiver");
    a_tx.send(watch::Receiver::constant(5)).await.unwrap();
    println!("Receiving constant watch receiver");
    let mut remote_rx = b_rx.recv().await.unwrap().unwrap();
    assert_eq!(*remote_rx.borrow().unwrap(), 5);

    // The remote receiver is closed, since there is no sender.
    println!("Waiting for remote receiver to be closed");
    assert!(matches!(remote_rx.changed().await, Err(ChangedError::Closed)));
    assert_eq!(*remote_rx.borrow().unwrap(), 5);
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn receiver_default() {
    crate::init();

    let mut rx: watch::Receiver<String> = Default::default();
    assert_eq!(*rx.borrow().unwrap(), "");
    assert!(matches!(rx.changed().await, Err(ChangedError::Closed)));
}
