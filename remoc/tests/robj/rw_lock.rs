#[cfg(all(target_family = "wasm", feature = "js"))]
use wasm_bindgen_test::wasm_bindgen_test;

use crate::loop_channel;
use remoc::robj::rw_lock::{LockError, Owner, RwLock};

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
fn rejected_lock_reply_distinguishes_port_exhaustion() {
    use remoc::{
        chmux,
        rch::{base, oneshot},
    };

    let receive = |err| LockError::from(oneshot::RecvError::Receive(base::RecvError::Receive(err)));
    let connect = |err| LockError::from(oneshot::RecvError::Connect(err));
    assert!(matches!(receive(chmux::RecvError::Rejected { no_ports: false }), LockError::Dropped));
    assert!(matches!(connect(chmux::ConnectError::Rejected), LockError::Dropped));
    assert!(matches!(receive(chmux::RecvError::Rejected { no_ports: true }), LockError::Receive(_)));
    assert!(matches!(connect(chmux::ConnectError::RemotePortsExhausted), LockError::Connect(_)));
    assert!(matches!(receive(chmux::RecvError::ChMux), LockError::Receive(_)));
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn read_guard_invalidated_when_owner_exits() {
    crate::init();
    let ((mut tx, _), (_, mut rx)) = loop_channel::<RwLock<u32>>().await;

    for extract in [false, true] {
        let owner = Owner::new(29);
        tx.send(owner.rw_lock()).await.unwrap();
        let lock = rx.recv().await.unwrap().unwrap();
        let guard = lock.read().await.unwrap();
        assert!(!guard.is_invalidated());

        if extract {
            assert_eq!(owner.into_inner().await, 29);
        } else {
            drop(owner);
        }

        wokio::time::timeout(std::time::Duration::from_secs(2), guard.invalidated()).await.unwrap();
        assert!(guard.is_invalidated());
        drop(guard);
        let read = lock.read().await;
        assert!(matches!(read, Err(LockError::Dropped)), "read after owner exit (extract={extract}): {read:?}");
        let write = lock.write().await;
        assert!(
            matches!(write, Err(LockError::Dropped)),
            "write after owner exit (extract={extract}): {write:?}"
        );
    }
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn immediate_reread_after_invalidation() {
    crate::init();
    let ((mut tx, _), (_, mut rx)) = loop_channel::<RwLock<u32>>().await;
    let owner = Owner::new(0);
    tx.send(owner.rw_lock()).await.unwrap();
    let reader = rx.recv().await.unwrap().unwrap();

    // A new read can acquire the cache lock before the invalidation task does.
    // It must release the old value for the writer to make progress.
    wokio::time::timeout(std::time::Duration::from_secs(10), async {
        for expected in 1..=20 {
            let guard = reader.read().await.unwrap();
            assert_eq!(*guard, expected - 1);
            let writer = owner.rw_lock();
            let update = wokio::spawn(async move {
                let mut write = writer.write().await.unwrap();
                *write += 1;
                write.commit().await.unwrap();
            });
            guard.invalidated().await;
            drop(guard);
            assert_eq!(*reader.read().await.unwrap(), expected);
            update.await.unwrap();
        }
    })
    .await
    .expect("the writer and the next reader must both make progress");
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn simple() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<RwLock<String>>().await;

    let value = "test string".to_string();
    let new_value = "new value".to_string();

    println!("Creating owner");
    let owner = Owner::new(value.clone());

    println!("Sending RwLocks");
    a_tx.send(owner.rw_lock()).await.unwrap();
    a_tx.send(owner.rw_lock()).await.unwrap();

    println!("Receiving RwLocks");
    let rw_lock1 = b_rx.recv().await.unwrap().unwrap();
    let rw_lock2 = b_rx.recv().await.unwrap().unwrap();

    {
        let read1 = rw_lock1.read().await.unwrap();
        let read2 = rw_lock2.read().await.unwrap();
        println!("Read value 1: {}", *read1);
        println!("Read value 2: {}", *read1);
        assert_eq!(*read1, value);
        assert_eq!(*read2, value);

        assert!(!read1.is_invalidated());
        assert!(!read2.is_invalidated());

        let rw_lock3 = rw_lock1.clone();
        let read3 = rw_lock3.read().await.unwrap();
        println!("Read value 3: {}", *read3);
        assert_eq!(*read3, value);
        assert!(!read3.is_invalidated());
        drop(read3);

        println!("Making write request");
        let write_req = wokio::spawn(async move { rw_lock3.write().await.unwrap() });

        println!("Waiting for invalidation");
        read1.invalidated().await;
        assert!(read1.is_invalidated());
        println!("read1 invalidated");
        read2.invalidated().await;
        assert!(read2.is_invalidated());
        println!("read2 invalidated");

        drop(read1);
        drop(read2);

        write_req.await.unwrap();
    }

    println!("Making write request");
    let mut write1 = rw_lock1.write().await.unwrap();
    *write1 = new_value.clone();
    println!("Committing");
    write1.commit().await.unwrap();

    let read1 = rw_lock1.read().await.unwrap();
    let read2 = rw_lock2.read().await.unwrap();
    println!("Read value: {}", *read1);
    assert_eq!(*read1, new_value);
    assert_eq!(*read2, new_value);

    assert!(!read1.is_invalidated());
    assert!(!read2.is_invalidated());
}
