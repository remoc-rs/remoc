//! Default constructors of channel halves must work outside of a Tokio runtime.
//!
//! These are plain `#[test]` functions, so no runtime is present. Each test
//! creates the value, uses its synchronous methods and drops it.

use remoc::rch::{ClosedReason, broadcast, mpsc, oneshot, watch};

fn assert_no_runtime() {
    assert!(tokio::runtime::Handle::try_current().is_err(), "test must run outside of a Tokio runtime");
}

#[test]
fn mpsc_sender_default() {
    assert_no_runtime();

    let tx: mpsc::Sender<i32> = Default::default();
    assert!(tx.is_closed());
    assert_eq!(tx.closed_reason(), Some(ClosedReason::Closed));
    assert!(matches!(tx.try_send(1), Err(mpsc::TrySendError::Closed(1))));
    let tx2 = tx.clone();
    drop(tx);
    drop(tx2);

    drop(mpsc::Sender::<i32>::new_closed());
}

#[test]
fn mpsc_receiver_default() {
    assert_no_runtime();

    let mut rx: mpsc::Receiver<i32> = Default::default();
    assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Closed)));
    assert!(rx.is_empty());
    drop(rx);

    // A zero buffer size must not panic either.
    drop(mpsc::Receiver::<i32, remoc::codec::Default, 0>::new_closed());
}

#[test]
fn oneshot_sender_default() {
    assert_no_runtime();

    let tx: oneshot::Sender<i32> = Default::default();
    assert!(tx.is_closed());
    assert!(matches!(tx.send(1), Err(oneshot::SendError::Closed(1))));

    drop(oneshot::Sender::<i32>::new_closed());
}

#[test]
fn oneshot_receiver_default() {
    assert_no_runtime();

    let mut rx: oneshot::Receiver<i32> = Default::default();
    assert!(matches!(rx.try_recv(), Err(oneshot::TryRecvError::Closed)));
    drop(rx);

    drop(oneshot::Receiver::<i32>::new_closed());
}

#[test]
fn watch_sender_default() {
    assert_no_runtime();

    let tx: watch::Sender<i32> = Default::default();
    assert!(tx.is_closed());
    assert_eq!(*tx.borrow(), 0);
    tx.send_modify(|v| *v = 1);

    let rx = tx.subscribe();
    assert_eq!(*rx.borrow().unwrap(), 1);
    drop(rx);
    drop(tx);

    drop(watch::Sender::<i32>::new(1));
}

#[test]
fn watch_receiver_default() {
    assert_no_runtime();

    let rx: watch::Receiver<i32> = Default::default();
    assert_eq!(*rx.borrow().unwrap(), 0);
    assert!(matches!(rx.has_changed(), Err(watch::ChangedError::Closed)));
    let rx2 = rx.clone();
    drop(rx);
    drop(rx2);

    drop(watch::Receiver::<i32>::constant(1));
}

#[test]
fn broadcast_sender_default() {
    assert_no_runtime();

    let tx: broadcast::Sender<i32> = Default::default();
    let weak = tx.downgrade();
    assert!(weak.upgrade().is_some());
    drop(tx);
    assert!(weak.upgrade().is_none());

    let weak: broadcast::WeakSender<i32> = Default::default();
    assert!(weak.upgrade().is_none());
}
