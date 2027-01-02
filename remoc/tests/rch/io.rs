//! Tests for the io channel.
//!
//! Like the bin channel, at least one end of the io channel must be remote.
//! These tests send the receiver to remote and keep the sender local.

use bytes::Bytes;
use rand::{Rng, RngExt};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use wokio::time::{sleep, timeout};

#[cfg(all(target_family = "wasm", feature = "js"))]
use wasm_bindgen_test::wasm_bindgen_test;

use crate::loop_channel;
use remoc::{
    RemoteSend,
    rch::{base, bin, io, oneshot},
};

// ============================================================================
// Basic functionality tests
// ============================================================================

/// Test sized channel with simple send/receive.
/// Pattern: Send receiver to remote, keep sender local.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn sized_simple() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<io::Receiver>().await;

    let (mut tx, rx) = io::sized(11);

    // Verify size is known upfront
    assert_eq!(rx.size(), Some(11));
    assert_eq!(tx.expected_size(), Some(11));

    // Send receiver to remote
    a_tx.send(rx).await.unwrap();
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    // Size should still be known after transport
    assert_eq!(rx.size(), Some(11));

    // Run write and read concurrently to avoid flow control blocking
    let write_task = wokio::spawn(async move {
        tx.write_all(b"hello world").await.unwrap();
        tx.shutdown().await.unwrap();
    });

    let mut buf = Vec::new();
    rx.read_to_end(&mut buf).await.unwrap();

    write_task.await.unwrap();

    assert_eq!(buf, b"hello world");
    assert_eq!(rx.bytes_received(), 11);
}

/// Test unsized channel with simple send/receive.
/// Pattern: Send receiver to remote, keep sender local.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn unsized_simple() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<io::Receiver>().await;

    let (mut tx, rx) = io::channel();

    // Size is unknown initially
    assert_eq!(rx.size(), None);
    assert_eq!(tx.expected_size(), None);

    // Send receiver to remote
    a_tx.send(rx).await.unwrap();
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    // Size still unknown
    assert_eq!(rx.size(), None);

    let write_task = wokio::spawn(async move {
        tx.write_all(b"hello world").await.unwrap();
        tx.shutdown().await.unwrap();
    });

    let mut buf = Vec::new();
    rx.read_to_end(&mut buf).await.unwrap();

    write_task.await.unwrap();

    assert_eq!(buf, b"hello world");
    assert_eq!(rx.bytes_received(), 11);
    // Size should now be known after EOF
    assert_eq!(rx.size(), Some(11));
}

/// Test sized channel with sender sent to remote.
/// Pattern: Send sender to remote, keep receiver local.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn sized_send_sender() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<io::Sender>().await;

    let (tx, mut rx) = io::sized(11);

    // Send sender to remote
    a_tx.send(tx).await.unwrap();
    let mut tx = b_rx.recv().await.unwrap().unwrap();

    // Run write and read concurrently
    let read_task = wokio::spawn(async move {
        let mut buf = Vec::new();
        rx.read_to_end(&mut buf).await.unwrap();
        assert_eq!(buf, b"hello world");
        assert_eq!(rx.bytes_received(), 11);
    });

    tx.write_all(b"hello world").await.unwrap();
    tx.shutdown().await.unwrap();

    read_task.await.unwrap();
}

// ============================================================================
// Edge case: Size 0
// ============================================================================

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn sized_zero() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<io::Receiver>().await;

    let (mut tx, rx) = io::sized(0);
    assert_eq!(rx.size(), Some(0));

    a_tx.send(rx).await.unwrap();
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    let write_task = wokio::spawn(async move {
        // Should not be able to write anything, just shutdown
        tx.shutdown().await.unwrap();
    });

    let mut buf = Vec::new();
    rx.read_to_end(&mut buf).await.unwrap();

    write_task.await.unwrap();

    assert!(buf.is_empty());
    assert_eq!(rx.bytes_received(), 0);
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn unsized_zero() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<io::Receiver>().await;

    let (mut tx, rx) = io::channel();

    a_tx.send(rx).await.unwrap();
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    let write_task = wokio::spawn(async move {
        // Write nothing, just shutdown
        tx.shutdown().await.unwrap();
    });

    let mut buf = Vec::new();
    rx.read_to_end(&mut buf).await.unwrap();

    write_task.await.unwrap();

    assert!(buf.is_empty());
    assert_eq!(rx.bytes_received(), 0);
    assert_eq!(rx.size(), Some(0));
}

// ============================================================================
// Failure cases: Size mismatch
// ============================================================================

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn sized_send_more_than_announced() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<io::Receiver>().await;

    let (mut tx, rx) = io::sized(5);

    a_tx.send(rx).await.unwrap();
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    // Start reader to consume data so writer can proceed until it fails
    let read_task = wokio::spawn(async move {
        let mut buf = Vec::new();
        let _ = rx.read_to_end(&mut buf).await;
    });

    // Try to write more than announced - should fail
    let result = tx.write_all(b"hello world").await;
    assert!(result.is_err(), "writing more than announced should fail");
    let err = result.unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::WriteZero);

    read_task.await.unwrap();
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn sized_send_less_than_announced_sender_shutdown() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<io::Receiver>().await;

    let (mut tx, rx) = io::sized(100);

    a_tx.send(rx).await.unwrap();
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    // Start reader
    let read_task = wokio::spawn(async move {
        let mut buf = Vec::new();
        let _ = rx.read_to_end(&mut buf).await;
    });

    // Write less than announced
    tx.write_all(b"short").await.unwrap();
    // Shutdown should fail because we didn't write enough
    let result = tx.shutdown().await;
    assert!(result.is_err(), "shutdown with insufficient data should fail");
    let err = result.unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::UnexpectedEof);

    // The announced size must be kept, so that shutdown fails again.
    assert_eq!(tx.expected_size(), Some(100));
    let err = tx.shutdown().await.unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::UnexpectedEof);

    read_task.await.unwrap();
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn sized_send_less_than_announced_receiver_eof() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<io::Receiver>().await;

    let (mut tx, rx) = io::sized(100);

    a_tx.send(rx).await.unwrap();
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    // Write less than announced
    tx.write_all(b"short").await.unwrap();
    // Drop sender without shutdown to simulate abnormal close
    drop(tx);

    // Receiver should fail with size mismatch
    let mut buf = Vec::new();
    let result = rx.read_to_end(&mut buf).await;
    assert!(result.is_err(), "receiver should fail on size mismatch");
    let err = result.unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::UnexpectedEof);
}

// ============================================================================
// Failure cases: Unsized without shutdown
// ============================================================================

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn unsized_no_shutdown() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<io::Receiver>().await;

    let (mut tx, rx) = io::channel();

    a_tx.send(rx).await.unwrap();
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    // Write some data but don't shutdown
    tx.write_all(b"hello").await.unwrap();
    // Drop sender without shutdown
    drop(tx);

    // Receiver should fail because size was never sent
    let mut buf = Vec::new();
    let result = rx.read_to_end(&mut buf).await;
    assert!(result.is_err(), "receiver should fail without proper shutdown");
    let err = result.unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::UnexpectedEof);

    // The error must be returned again when retrying.
    let err = rx.read(&mut [0]).await.unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::UnexpectedEof);
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn retry_after_failed_connect() {
    crate::init();

    println!("Reading after sender has been dropped");
    let (tx, mut rx): (io::Sender, io::Receiver) = io::channel();
    drop(tx);
    let kind = rx.read(&mut [0]).await.unwrap_err().kind();
    assert_eq!(rx.read(&mut [0]).await.unwrap_err().kind(), kind);

    println!("Writing after receiver has been dropped");
    let (mut tx, rx): (io::Sender, io::Receiver) = io::channel();
    drop(rx);
    let kind = tx.write_all(b"a").await.unwrap_err().kind();
    assert_eq!(tx.write_all(b"b").await.unwrap_err().kind(), kind);
    assert_eq!(tx.shutdown().await.unwrap_err().kind(), kind);
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn retry_after_failed_write() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<io::Receiver>().await;

    let (mut tx, rx) = io::channel();
    a_tx.send(rx).await.unwrap();
    drop(b_rx.recv().await.unwrap().unwrap());

    // The sender may accept some data before it notices that the receiver is gone.
    let kind = loop {
        if let Err(err) = tx.write_all(&[0; 1024]).await {
            println!("Write failed: {err}");
            break err.kind();
        }
    };

    assert_eq!(tx.write_all(b"a").await.unwrap_err().kind(), kind);
    assert_eq!(tx.flush().await.unwrap_err().kind(), kind);
    assert_eq!(tx.shutdown().await.unwrap_err().kind(), kind);
}

// ============================================================================
// Large data transfer
// ============================================================================

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn sized_large_data() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<io::Receiver>().await;

    let mut rng = rand::rng();
    let size: usize = rng.random_range(100_000..500_000);
    let mut data = vec![0u8; size];
    rng.fill_bytes(&mut data);

    let (mut tx, rx) = io::sized(size as u64);

    a_tx.send(rx).await.unwrap();
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    let data_clone = data.clone();
    let write_task = wokio::spawn(async move {
        tx.write_all(&data_clone).await.unwrap();
        tx.shutdown().await.unwrap();
    });

    let mut buf = Vec::new();
    rx.read_to_end(&mut buf).await.unwrap();

    write_task.await.unwrap();

    assert_eq!(buf.len(), size);
    assert_eq!(buf, data);
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn unsized_large_data() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<io::Receiver>().await;

    let mut rng = rand::rng();
    let size: usize = rng.random_range(100_000..500_000);
    let mut data = vec![0u8; size];
    rng.fill_bytes(&mut data);

    let (mut tx, rx) = io::channel();

    a_tx.send(rx).await.unwrap();
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    let data_clone = data.clone();
    let write_task = wokio::spawn(async move {
        tx.write_all(&data_clone).await.unwrap();
        tx.shutdown().await.unwrap();
    });

    let mut buf = Vec::new();
    rx.read_to_end(&mut buf).await.unwrap();

    write_task.await.unwrap();

    assert_eq!(buf.len(), size);
    assert_eq!(buf, data);
    assert_eq!(rx.size(), Some(size as u64));
}

// ============================================================================
// Multiple writes
// ============================================================================

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn sized_multiple_writes() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<io::Receiver>().await;

    let (mut tx, rx) = io::sized(15);

    a_tx.send(rx).await.unwrap();
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    let write_task = wokio::spawn(async move {
        tx.write_all(b"hello").await.unwrap();
        tx.write_all(b" ").await.unwrap();
        tx.write_all(b"world").await.unwrap();
        tx.write_all(b"!!!!").await.unwrap();
        tx.shutdown().await.unwrap();
    });

    let mut buf = Vec::new();
    rx.read_to_end(&mut buf).await.unwrap();

    write_task.await.unwrap();

    assert_eq!(buf, b"hello world!!!!");
    assert_eq!(rx.bytes_received(), 15);
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn unsized_multiple_writes() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<io::Receiver>().await;

    let (mut tx, rx) = io::channel();

    a_tx.send(rx).await.unwrap();
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    let write_task = wokio::spawn(async move {
        tx.write_all(b"one ").await.unwrap();
        tx.write_all(b"two ").await.unwrap();
        tx.write_all(b"three").await.unwrap();
        tx.shutdown().await.unwrap();
    });

    let mut buf = Vec::new();
    rx.read_to_end(&mut buf).await.unwrap();

    write_task.await.unwrap();

    assert_eq!(buf, b"one two three");
}

// ============================================================================
// Bytes tracking
// ============================================================================

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn bytes_tracking() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<io::Receiver>().await;

    let (mut tx, rx) = io::channel();

    a_tx.send(rx).await.unwrap();
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    assert_eq!(tx.bytes_written(), 0);
    assert_eq!(rx.bytes_received(), 0);

    // Writer in background
    let write_task = wokio::spawn(async move {
        tx.write_all(b"12345").await.unwrap();
        assert_eq!(tx.bytes_written(), 5);
        tx.write_all(b"67890").await.unwrap();
        assert_eq!(tx.bytes_written(), 10);
        tx.shutdown().await.unwrap();
    });

    let mut buf = [0u8; 5];
    rx.read_exact(&mut buf).await.unwrap();
    assert_eq!(rx.bytes_received(), 5);

    rx.read_exact(&mut buf).await.unwrap();
    assert_eq!(rx.bytes_received(), 10);

    write_task.await.unwrap();
}

/// The remaining size may exceed `usize` on 32-bit targets.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn sized_exceeding_32_bit() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<io::Receiver>().await;

    let (mut tx, rx) = io::sized(1 << 32);
    a_tx.send(rx).await.unwrap();
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    tx.write_all(b"abc").await.unwrap();
    tx.flush().await.unwrap();

    let mut data = [0; 3];
    rx.read_exact(&mut data).await.unwrap();
    assert_eq!(&data, b"abc");
    assert_eq!(rx.remaining(), Some((1 << 32) - 3));
}

// ============================================================================
// Forwarding
// ============================================================================

/// Sends a receiver to a remote endpoint after a read has been aborted.
///
/// If `received` is true, the receiver is received from a remote endpoint before reading.
/// If `connected` is true, a byte is transferred before the read that is aborted.
/// If `arrived` is true, data arrives between aborting the read and sending the receiver.
async fn send_receiver_after_aborted_read(sized: bool, received: bool, connected: bool, arrived: bool) {
    println!("sized={sized} received={received} connected={connected} arrived={arrived}");

    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<io::Receiver>().await;
    let mut data = &b"abcdefgh"[..];
    let mut read = Vec::new();

    let (mut tx, mut rx) = if sized { io::sized(8) } else { io::channel() };
    if received {
        a_tx.send(rx).await.unwrap();
        rx = b_rx.recv().await.unwrap().unwrap();
    }

    if connected {
        let write = async {
            tx.write_all(&data[..1]).await.unwrap();
            tx.flush().await.unwrap();
        };
        let ((), byte) = tokio::join!(write, rx.read_u8());
        read.push(byte.unwrap());
        data = &data[1..];
    }

    timeout(Duration::from_millis(20), rx.read(&mut [0; 3])).await.unwrap_err();

    if arrived {
        tx.write_all(&data[..4]).await.unwrap();
        tx.flush().await.unwrap();
        sleep(Duration::from_millis(20)).await;
        data = &data[4..];
    }

    a_tx.send(rx).await.unwrap();
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    tx.write_all(data).await.unwrap();
    tx.shutdown().await.unwrap();

    rx.read_to_end(&mut read).await.unwrap();
    assert_eq!(read, b"abcdefgh");
    assert_eq!(rx.bytes_received(), 8);
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn send_local_receiver_after_aborted_read() {
    crate::init();
    for sized in [false, true] {
        // Data can only arrive at a local receiver once it is connected.
        for (connected, arrived) in [(false, false), (true, false), (true, true)] {
            send_receiver_after_aborted_read(sized, false, connected, arrived).await;
        }
    }
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn send_received_receiver_after_aborted_read() {
    crate::init();
    for sized in [false, true] {
        for (connected, arrived) in [(false, false), (false, true), (true, false), (true, true)] {
            send_receiver_after_aborted_read(sized, true, connected, arrived).await;
        }
    }
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn send_sender_requires_flush() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<io::Sender>().await;

    let (tx, mut rx) = io::channel();
    a_tx.send(tx).await.unwrap();
    let mut tx = b_rx.recv().await.unwrap().unwrap();

    println!("Sending sender with unfinished write");
    tx.write_all(b"abc").await.unwrap();
    let err = a_tx.send(tx).await.unwrap_err();
    println!("Send error: {err}");
    assert!(err.is_item_specific());

    println!("Sending sender after flush");
    let mut tx = err.item;
    tx.flush().await.unwrap();
    a_tx.send(tx).await.unwrap();
    let mut tx = b_rx.recv().await.unwrap().unwrap();
    assert_eq!(tx.bytes_written(), 3);

    tx.write_all(b"defgh").await.unwrap();
    tx.shutdown().await.unwrap();

    let mut data = Vec::new();
    rx.read_to_end(&mut data).await.unwrap();
    assert_eq!(data, b"abcdefgh");
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn send_finished() {
    crate::init();

    for (sized, received) in [(false, false), (false, true), (true, false), (true, true)] {
        println!("sized={sized} received={received}");

        let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<(io::Sender, io::Receiver)>().await;
        let (mut tx, mut rx) = if sized { io::sized(3) } else { io::channel() };
        if received {
            a_tx.send((tx, rx)).await.unwrap();
            (tx, rx) = b_rx.recv().await.unwrap().unwrap();
        }

        let write = async {
            tx.write_all(b"abc").await.unwrap();
            tx.shutdown().await.unwrap();
        };
        let mut data = Vec::new();
        let ((), res) = tokio::join!(write, rx.read_to_end(&mut data));
        res.unwrap();
        assert_eq!(data, b"abc");

        a_tx.send((tx, rx)).await.unwrap();
        let (mut tx, mut rx) = b_rx.recv().await.unwrap().unwrap();

        assert_eq!(tx.bytes_written(), 3);
        assert_eq!(tx.expected_size(), Some(3));
        tx.shutdown().await.unwrap();
        tx.write_all(b"d").await.unwrap_err();

        assert_eq!(rx.bytes_received(), 3);
        assert_eq!(rx.size(), Some(3));
        assert_eq!(rx.read(&mut [0]).await.unwrap(), 0);
    }
}

/// Checks that a sender or receiver remains usable after sending it to a remote endpoint has failed.
///
/// If `send_tx` is true the sender is sent, otherwise the receiver.
/// If `received` is true, it is received from a remote endpoint before using it.
/// If `used` is true, data is transferred before sending it.
/// If `resend` is true, it is sent again after the failure.
async fn use_after_failed_send(send_tx: bool, sized: bool, received: bool, used: bool, resend: bool) {
    println!("send_tx={send_tx} sized={sized} received={received} used={used} resend={resend}");

    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<(Option<io::Sender>, Option<io::Receiver>)>().await;
    let max_item_size = a_tx.max_item_size();

    // Sends the selected half over the remote channel, returning it on failure.
    let mut transfer = async |tx: io::Sender, rx: io::Receiver, fail: bool| {
        let (item, keep) =
            if send_tx { ((Some(tx), None), (None, Some(rx))) } else { ((None, Some(rx)), (Some(tx), None)) };
        a_tx.set_max_item_size(if fail { 0 } else { max_item_size });
        let (tx, rx) = match a_tx.send(item).await {
            Ok(()) => {
                assert!(!fail, "sending succeeded");
                b_rx.recv().await.unwrap().unwrap()
            }
            Err(err) => {
                assert!(fail, "sending failed: {err}");
                err.item
            }
        };
        (tx.or(keep.0).unwrap(), rx.or(keep.1).unwrap())
    };

    let (mut tx, mut rx) = if sized { io::sized(8) } else { io::channel() };
    if received {
        (tx, rx) = transfer(tx, rx, false).await;
    }

    let mut data = &b"abcdefgh"[..];
    let mut read = Vec::new();
    if used {
        read.resize(3, 0);
        let write = async {
            tx.write_all(&data[..5]).await.unwrap();
            tx.flush().await.unwrap();
        };
        let ((), res) = tokio::join!(write, rx.read_exact(&mut read));
        res.unwrap();
        data = &data[5..];
    }

    (tx, rx) = transfer(tx, rx, true).await;
    if resend {
        (tx, rx) = transfer(tx, rx, false).await;
    }

    let write = async {
        tx.write_all(data).await.unwrap();
        tx.shutdown().await.unwrap();
    };
    let ((), res) = tokio::join!(write, rx.read_to_end(&mut read));
    res.unwrap();
    assert_eq!(read, b"abcdefgh");
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn use_sender_after_failed_send() {
    crate::init();
    for i in 0..16 {
        use_after_failed_send(true, i & 1 != 0, i & 2 != 0, i & 4 != 0, i & 8 != 0).await;
    }
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn use_receiver_after_failed_send() {
    crate::init();
    for i in 0..16 {
        use_after_failed_send(false, i & 1 != 0, i & 2 != 0, i & 4 != 0, i & 8 != 0).await;
    }
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn send_receiver_after_sender_dropped() {
    crate::init();

    for (sized, received) in [(false, false), (false, true), (true, false), (true, true)] {
        println!("sized={sized} received={received}");

        let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<io::Receiver>().await;
        let (mut tx, mut rx) = if sized { io::sized(8) } else { io::channel() };
        if received {
            a_tx.send(rx).await.unwrap();
            rx = b_rx.recv().await.unwrap().unwrap();
        }

        let write = async move {
            tx.write_all(b"abc").await.unwrap();
            tx.flush().await.unwrap();
        };
        let mut data = Vec::new();
        let ((), res) = tokio::join!(write, rx.read_to_end(&mut data));
        assert_eq!(res.unwrap_err().kind(), std::io::ErrorKind::UnexpectedEof);
        assert_eq!(data, b"abc");

        // The incomplete stream must also be reported to the new owner.
        a_tx.send(rx).await.unwrap();
        let mut rx = b_rx.recv().await.unwrap().unwrap();
        assert_eq!(rx.bytes_received(), 3);
        assert_eq!(rx.read(&mut [0]).await.unwrap_err().kind(), std::io::ErrorKind::UnexpectedEof);
    }
}

/// Sends a receiver to a remote endpoint after 3 of 8 bytes have been read.
///
/// If `received` is true, the receiver is received from a remote endpoint before reading.
/// `first_write` is the number of bytes written before reading.
async fn send_receiver_after_read(sized: bool, received: bool, first_write: usize) {
    println!("sized={sized} received={received} first_write={first_write}");

    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<io::Receiver>().await;
    let data = b"abcdefgh";
    let size = sized.then_some(8);

    let (mut tx, mut rx) = if sized { io::sized(8) } else { io::channel() };
    if received {
        a_tx.send(rx).await.unwrap();
        rx = b_rx.recv().await.unwrap().unwrap();
    }

    let mut start = [0; 3];
    let write = async {
        tx.write_all(&data[..first_write]).await.unwrap();
        tx.flush().await.unwrap();
    };
    let ((), res) = tokio::join!(write, rx.read_exact(&mut start));
    res.unwrap();
    assert_eq!(&start, b"abc");

    a_tx.send(rx).await.unwrap();
    let mut rx = b_rx.recv().await.unwrap().unwrap();
    assert_eq!(rx.bytes_received(), 3);
    assert_eq!(rx.size(), size);
    assert_eq!(rx.remaining(), size.map(|size| size - 3));

    tx.write_all(&data[first_write..]).await.unwrap();
    tx.shutdown().await.unwrap();

    let mut rest = Vec::new();
    rx.read_to_end(&mut rest).await.unwrap();
    assert_eq!(rest, b"defgh");
    assert_eq!(rx.bytes_received(), 8);
    assert_eq!(rx.size(), Some(8));
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn sized_send_receiver_after_read() {
    crate::init();
    for received in [false, true] {
        for first_write in [3, 5, 8] {
            send_receiver_after_read(true, received, first_write).await;
        }
    }
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn unsized_send_receiver_after_read() {
    crate::init();
    for received in [false, true] {
        for first_write in [3, 5, 8] {
            send_receiver_after_read(false, received, first_write).await;
        }
    }
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn sized_forward() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<io::Receiver>().await;
    let ((mut c_tx, _), (_, mut d_rx)) = loop_channel::<io::Receiver>().await;

    let (mut tx, rx) = io::sized(11);

    // Send to first remote
    a_tx.send(rx).await.unwrap();
    let rx = b_rx.recv().await.unwrap().unwrap();

    // Forward to second remote
    c_tx.send(rx).await.unwrap();
    let mut rx = d_rx.recv().await.unwrap().unwrap();

    let write_task = wokio::spawn(async move {
        tx.write_all(b"hello world").await.unwrap();
        tx.shutdown().await.unwrap();
    });

    let mut buf = Vec::new();
    rx.read_to_end(&mut buf).await.unwrap();

    write_task.await.unwrap();

    assert_eq!(buf, b"hello world");
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn unsized_forward() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<io::Receiver>().await;
    let ((mut c_tx, _), (_, mut d_rx)) = loop_channel::<io::Receiver>().await;

    let (mut tx, rx) = io::channel();

    // Size unknown initially
    assert_eq!(rx.size(), None);

    // Send to first remote
    a_tx.send(rx).await.unwrap();
    let rx = b_rx.recv().await.unwrap().unwrap();

    // Forward to second remote
    c_tx.send(rx).await.unwrap();
    let mut rx = d_rx.recv().await.unwrap().unwrap();

    let write_task = wokio::spawn(async move {
        tx.write_all(b"hello world").await.unwrap();
        tx.shutdown().await.unwrap();
    });

    let mut buf = Vec::new();
    rx.read_to_end(&mut buf).await.unwrap();

    write_task.await.unwrap();

    assert_eq!(buf, b"hello world");
    // Size should now be known after EOF
    assert_eq!(rx.size(), Some(11));
}

// ============================================================================
// Empty write
// ============================================================================

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn empty_write() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<io::Receiver>().await;

    let (mut tx, rx) = io::sized(5);

    a_tx.send(rx).await.unwrap();
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    let write_task = wokio::spawn(async move {
        // Empty write should be a no-op
        tx.write_all(b"").await.unwrap();
        tx.write_all(b"hello").await.unwrap();
        tx.write_all(b"").await.unwrap();
        tx.shutdown().await.unwrap();
    });

    let mut buf = Vec::new();
    rx.read_to_end(&mut buf).await.unwrap();

    write_task.await.unwrap();

    assert_eq!(buf, b"hello");
}

// ============================================================================
// Partial read
// ============================================================================

/// Test partial reads with sized channel using read_exact.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn sized_partial_reads() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<io::Receiver>().await;

    let (mut tx, rx) = io::sized(10);

    a_tx.send(rx).await.unwrap();
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    // Check remaining before any reads
    assert_eq!(rx.remaining(), Some(10));

    let write_task = wokio::spawn(async move {
        tx.write_all(b"0123456789").await.unwrap();
        tx.shutdown().await.unwrap();
    });

    // Read in small chunks
    let mut buf = [0u8; 3];
    rx.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"012");
    assert_eq!(rx.bytes_received(), 3);
    assert_eq!(rx.remaining(), Some(7));

    let mut buf = [0u8; 4];
    rx.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"3456");
    assert_eq!(rx.bytes_received(), 7);
    assert_eq!(rx.remaining(), Some(3));

    let mut buf = [0u8; 3];
    rx.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"789");
    assert_eq!(rx.bytes_received(), 10);
    assert_eq!(rx.remaining(), Some(0));

    // Next read should return EOF (0 bytes)
    let mut buf = [0u8; 1];
    let n = rx.read(&mut buf).await.unwrap();
    assert_eq!(n, 0);

    write_task.await.unwrap();
}

// ============================================================================
// File transfer simulation
// ============================================================================

/// Simulates a file transfer use case where metadata and io::Receiver are sent together.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn file_transfer_simulation() {
    use serde::{Deserialize, Serialize};

    crate::init();

    /// File transfer request - demonstrates embedding io::Receiver in a struct.
    #[derive(Debug, Serialize, Deserialize)]
    struct FileTransfer {
        filename: String,
        size: u64,
        data: io::Receiver,
    }

    let ((mut client_tx, _), (_, mut server_rx)) = loop_channel::<FileTransfer>().await;

    // Simulate file content
    let file_content = b"This is the content of the file being transferred.\n".repeat(100);
    let file_size = file_content.len() as u64;

    // Create io channel with known size
    let (mut io_tx, io_rx) = io::sized(file_size);

    // Client sends transfer request with embedded receiver
    client_tx
        .send(FileTransfer { filename: "example.txt".to_string(), size: file_size, data: io_rx })
        .await
        .unwrap();

    // Client writes file content (in background to avoid deadlock)
    let file_content_clone = file_content.clone();
    let write_task = wokio::spawn(async move {
        // Simulate chunked file reading
        for chunk in file_content_clone.chunks(1024) {
            io_tx.write_all(chunk).await.unwrap();
        }
        io_tx.shutdown().await.unwrap();
    });

    // Server receives transfer request
    let transfer = server_rx.recv().await.unwrap().unwrap();
    assert_eq!(transfer.filename, "example.txt");
    assert_eq!(transfer.size, file_size);

    // Server can check size from receiver too
    let mut data_rx = transfer.data;
    assert_eq!(data_rx.size(), Some(file_size));
    assert_eq!(data_rx.remaining(), Some(file_size));

    // Server reads file content
    let mut received = Vec::new();
    data_rx.read_to_end(&mut received).await.unwrap();

    // Verify
    assert_eq!(received.len() as u64, file_size);
    assert_eq!(received, file_content);
    assert_eq!(data_rx.bytes_received(), file_size);
    assert_eq!(data_rx.remaining(), Some(0));

    write_task.await.unwrap();
}

/// Test with unknown size - useful for streaming content of unknown length.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn streaming_transfer_unknown_size() {
    use serde::{Deserialize, Serialize};

    crate::init();

    /// Streaming data request - size unknown upfront.
    #[derive(Debug, Serialize, Deserialize)]
    struct StreamTransfer {
        name: String,
        data: io::Receiver,
    }

    let ((mut client_tx, _), (_, mut server_rx)) = loop_channel::<StreamTransfer>().await;

    // Create io channel with unknown size
    let (mut io_tx, io_rx) = io::channel();

    // Client sends transfer request
    client_tx.send(StreamTransfer { name: "live_stream".to_string(), data: io_rx }).await.unwrap();

    // Client writes data in chunks (simulating live data)
    let write_task = wokio::spawn(async move {
        for i in 0..10 {
            let chunk = format!("Chunk {}\n", i);
            io_tx.write_all(chunk.as_bytes()).await.unwrap();
        }
        io_tx.shutdown().await.unwrap();
    });

    // Server receives
    let transfer = server_rx.recv().await.unwrap().unwrap();
    assert_eq!(transfer.name, "live_stream");

    let mut data_rx = transfer.data;
    // Size unknown initially
    assert_eq!(data_rx.size(), None);
    assert_eq!(data_rx.remaining(), None);

    // Read all data
    let mut received = Vec::new();
    data_rx.read_to_end(&mut received).await.unwrap();

    // After EOF, size becomes known
    assert!(data_rx.size().is_some());
    assert_eq!(data_rx.remaining(), Some(0));

    // Verify content
    let expected: String = (0..10).map(|i| format!("Chunk {}\n", i)).collect();
    assert_eq!(String::from_utf8(received).unwrap(), expected);

    write_task.await.unwrap();
}

// ============================================================================
// tokio::io::copy integration tests
// ============================================================================

/// Test that tokio::io::copy works with io channel.
/// Important: tokio::io::copy does NOT call shutdown - caller must do it.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn tokio_copy_integration() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<io::Receiver>().await;

    let data = b"Hello from tokio::io::copy!".repeat(100);
    let size = data.len() as u64;

    let (mut tx, rx) = io::sized(size);

    a_tx.send(rx).await.unwrap();
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    let data_clone = data.clone();
    let write_task = wokio::spawn(async move {
        let mut reader = std::io::Cursor::new(data_clone);

        // tokio::io::copy just copies bytes, does NOT call shutdown
        let copied = tokio::io::copy(&mut reader, &mut tx).await.unwrap();
        assert_eq!(copied, size);

        // We MUST call shutdown ourselves
        tx.shutdown().await.unwrap();
    });

    // Read using tokio::io::copy to a Vec
    let mut output = Vec::new();
    let received = tokio::io::copy(&mut rx, &mut output).await.unwrap();

    write_task.await.unwrap();

    assert_eq!(received, size);
    assert_eq!(output, data);
}

/// Test sized channel behavior: receiver uses size as contract, not EOF.
/// With sized(N), once N bytes are received, transfer is complete.
/// Shutdown is still recommended for cleanup but receiver doesn't require it.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn tokio_copy_sized_no_shutdown_succeeds() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<io::Receiver>().await;

    let data = b"data without explicit shutdown";
    let size = data.len() as u64;

    let (mut tx, rx) = io::sized(size);

    a_tx.send(rx).await.unwrap();
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    let write_task = wokio::spawn(async move {
        let mut reader = std::io::Cursor::new(data);
        tokio::io::copy(&mut reader, &mut tx).await.unwrap();
        // NOT calling shutdown - for sized channels this still works
        // because size IS the contract
        drop(tx);
    });

    // For sized channels, receiver succeeds once it reads the expected bytes
    let mut output = Vec::new();
    let result = tokio::io::copy(&mut rx, &mut output).await;
    assert!(result.is_ok());
    assert_eq!(output, data);

    write_task.await.unwrap();
}

/// Test unsized channel: NOT calling shutdown causes receiver error.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn tokio_copy_unsized_no_shutdown_fails() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<io::Receiver>().await;

    let data = b"data without proper shutdown";

    let (mut tx, rx) = io::channel(); // unsized!

    a_tx.send(rx).await.unwrap();
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    let write_task = wokio::spawn(async move {
        let mut reader = std::io::Cursor::new(data);
        tokio::io::copy(&mut reader, &mut tx).await.unwrap();
        // NOT calling shutdown - for unsized, this causes receiver error
        drop(tx);
    });

    // Receiver should fail because size was never sent
    let mut output = Vec::new();
    let result = tokio::io::copy(&mut rx, &mut output).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::UnexpectedEof);

    write_task.await.unwrap();
}

/// Test behavior when read error occurs during copy.
/// Important: if read fails, shutdown must NOT be called!
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn tokio_copy_read_error_no_shutdown() {
    use std::{
        pin::Pin,
        task::{Context, Poll},
    };
    use tokio::io::AsyncRead;

    crate::init();

    /// A reader that fails after reading some bytes.
    struct FailingReader {
        data: Vec<u8>,
        pos: usize,
        fail_at: usize,
    }

    impl AsyncRead for FailingReader {
        fn poll_read(
            mut self: Pin<&mut Self>, _cx: &mut Context<'_>, buf: &mut tokio::io::ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            if self.pos >= self.fail_at {
                return Poll::Ready(Err(std::io::Error::other("simulated read error")));
            }
            let remaining = self.data.len() - self.pos;
            let to_read = remaining.min(buf.remaining()).min(self.fail_at - self.pos);
            if to_read > 0 {
                buf.put_slice(&self.data[self.pos..self.pos + to_read]);
                self.pos += to_read;
            }
            Poll::Ready(Ok(()))
        }
    }

    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<io::Receiver>().await;

    let full_data = b"0123456789".repeat(100); // 1000 bytes
    let size = full_data.len() as u64;

    let (mut tx, rx) = io::sized(size);

    a_tx.send(rx).await.unwrap();
    let mut rx = b_rx.recv().await.unwrap().unwrap();

    // Writer: read from failing source, DO NOT shutdown on error
    let write_task = wokio::spawn(async move {
        let mut reader = FailingReader {
            data: full_data.clone(),
            pos: 0,
            fail_at: 500, // Fail after 500 bytes
        };

        let result = tokio::io::copy(&mut reader, &mut tx).await;

        // Read failed!
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::Other);

        // IMPORTANT: We do NOT call shutdown because read failed.
        // Just drop the sender - this signals error to receiver.
        drop(tx);
    });

    // Receiver: should fail because not enough data was sent
    let mut output = Vec::new();
    let result = tokio::io::copy(&mut rx, &mut output).await;

    // Receiver gets error (channel closed with size mismatch)
    assert!(result.is_err());

    write_task.await.unwrap();
}

// ============================================================================
// Invalid data from remote endpoint
// ============================================================================

/// Forged transported representations of the channel halves.
mod forged {
    use bytes::Bytes;
    use remoc::rch::{bin, oneshot};
    use serde::{Deserialize, Serialize};

    #[derive(Serialize, Deserialize)]
    pub enum ReceiverSize {
        #[serde(rename = "_0")]
        Determined(u64),
        #[serde(rename = "_1")]
        Undetermined(oneshot::Receiver<u64>),
    }

    #[derive(Serialize, Deserialize)]
    pub struct Receiver {
        #[serde(rename = "_0")]
        pub bin_receiver: bin::Receiver,
        #[serde(rename = "_1")]
        pub size: ReceiverSize,
        #[serde(rename = "_2")]
        pub bytes_read: u64,
        #[serde(rename = "_3")]
        pub unread: Bytes,
    }

    #[derive(Serialize, Deserialize)]
    pub enum SenderSize {
        #[serde(rename = "_0")]
        Known(u64),
        #[serde(rename = "_1")]
        Unknown(oneshot::Sender<u64>),
    }

    #[derive(Serialize, Deserialize)]
    pub struct Sender {
        #[serde(rename = "_0")]
        pub bin_sender: Option<bin::Sender>,
        #[serde(rename = "_1")]
        pub size_mode: SenderSize,
        #[serde(rename = "_2")]
        pub bytes_written: u64,
    }
}

/// Sends a forged value to a remote endpoint that receives it as type `T`.
async fn send_forged<F, T>(forged: F) -> Result<T, base::RecvError>
where
    F: RemoteSend,
    T: RemoteSend,
{
    let (a, b) = tokio::io::duplex(4096);
    let (a_rx, a_tx) = tokio::io::split(a);
    let (b_rx, b_tx) = tokio::io::split(b);

    let a = async {
        let (conn, tx, rx): (_, base::Sender<F>, base::Receiver<()>) =
            remoc::Connect::io(Default::default(), a_rx, a_tx).await.unwrap();
        wokio::spawn(conn);
        (tx, rx)
    };
    let b = async {
        let (conn, tx, rx): (_, base::Sender<()>, base::Receiver<T>) =
            remoc::Connect::io(Default::default(), b_rx, b_tx).await.unwrap();
        wokio::spawn(conn);
        (tx, rx)
    };
    let ((mut a_tx, _a_rx), (_b_tx, mut b_rx)) = tokio::join!(a, b);

    a_tx.send(forged).await.unwrap();
    b_rx.recv().await.map(|value| value.unwrap())
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn forged_receiver_position() {
    crate::init();

    let forge = |size, bytes_read| {
        let (_, bin_receiver) = bin::channel();
        forged::Receiver { bin_receiver, size, bytes_read, unread: Bytes::from_static(b"abc") }
    };

    println!("Valid position");
    let mut rx: io::Receiver = send_forged(forge(forged::ReceiverSize::Determined(8), 5)).await.unwrap();
    let mut data = Vec::new();
    rx.read_to_end(&mut data).await.unwrap();
    assert_eq!(data, b"abc");

    println!("Position beyond size");
    let res = send_forged::<_, io::Receiver>(forge(forged::ReceiverSize::Determined(8), 9)).await;
    assert!(matches!(res, Err(base::RecvError::Deserialize(_))));

    println!("Overflowing position");
    let (_size_tx, size_rx) = oneshot::channel();
    let forged = forge(forged::ReceiverSize::Undetermined(size_rx), u64::MAX - 1);
    let mut rx: io::Receiver = send_forged(forged).await.unwrap();
    let mut data = [0; 3];
    rx.read_exact(&mut data).await.unwrap();
    assert_eq!(&data, b"abc");
    assert_eq!(rx.bytes_received(), u64::MAX);
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn forged_sender_position() {
    crate::init();

    println!("Position beyond size");
    let (bin_sender, _bin_receiver) = bin::channel();
    let res = send_forged::<_, io::Sender>(forged::Sender {
        bin_sender: Some(bin_sender),
        size_mode: forged::SenderSize::Known(8),
        bytes_written: 9,
    })
    .await;
    assert!(matches!(res, Err(base::RecvError::Deserialize(_))));

    println!("Overflowing position");
    let (bin_sender, _bin_receiver) = bin::channel();
    let (size_tx, _size_rx) = oneshot::channel();
    let mut tx: io::Sender = send_forged(forged::Sender {
        bin_sender: Some(bin_sender),
        size_mode: forged::SenderSize::Unknown(size_tx),
        bytes_written: u64::MAX - 1,
    })
    .await
    .unwrap();
    tx.write_all(b"abc").await.unwrap();
    assert_eq!(tx.bytes_written(), u64::MAX);
}
