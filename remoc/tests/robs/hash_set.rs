use std::{collections::HashSet, time::Duration};
use wokio::time::sleep;

#[cfg(all(target_family = "wasm", feature = "js"))]
use wasm_bindgen_test::wasm_bindgen_test;

use remoc::robs::{
    RecvError,
    hash_set::{HashSetEvent, ObservableHashSet},
};

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn standalone() {
    let mut obs: ObservableHashSet<_, remoc::codec::Default> = ObservableHashSet::new();

    obs.insert(10);
    obs.insert(20);
    assert_eq!(obs.get(&10), Some(&10));
    assert_eq!(obs.get(&20), Some(&20));

    obs.remove(&10);
    assert_eq!(obs.get(&10), None);

    obs.clear();
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn events() {
    let mut obs: ObservableHashSet<_, remoc::codec::Default> = ObservableHashSet::new();

    let mut sub = obs.subscribe(1024);
    assert!(!sub.is_complete());
    assert!(!sub.is_done());

    assert_eq!(sub.take_initial(), Some(HashSet::new()));
    assert!(sub.is_complete());
    assert!(!sub.is_done());

    obs.insert(10u32);
    assert_eq!(sub.recv().await.unwrap(), Some(HashSetEvent::Set(10)));

    obs.insert(20);
    assert_eq!(sub.recv().await.unwrap(), Some(HashSetEvent::Set(20)));

    obs.remove(&10);
    assert_eq!(sub.recv().await.unwrap(), Some(HashSetEvent::Remove(10)));

    obs.clear();
    assert_eq!(sub.recv().await.unwrap(), Some(HashSetEvent::Clear));

    obs.done();
    assert_eq!(sub.recv().await.unwrap(), Some(HashSetEvent::Done));
    assert!(sub.is_done());
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn events_incremental() {
    let mut hs = HashSet::new();
    hs.insert(0u32);
    hs.insert(1);
    hs.insert(2);

    let mut obs: ObservableHashSet<_, remoc::codec::Default> = ObservableHashSet::from(hs.clone());

    let mut sub = obs.subscribe_incremental(1024);
    assert!(!sub.is_complete());
    assert!(!sub.is_done());

    let mut hs2 = HashSet::new();
    for _ in 0..3 {
        match sub.recv().await.unwrap() {
            Some(HashSetEvent::Set(k)) => {
                hs2.insert(k);
            }
            other => panic!("unexpected event {other:?}"),
        }
    }
    assert_eq!(hs, hs2);

    assert_eq!(sub.recv().await.unwrap(), Some(HashSetEvent::InitialComplete));
    assert!(sub.is_complete());
    assert!(!sub.is_done());

    obs.done();
    assert_eq!(sub.recv().await.unwrap(), Some(HashSetEvent::Done));
    assert!(sub.is_done());
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn mirrored() {
    let mut pre = HashSet::new();
    for i in 1000..1500i32 {
        pre.insert(i);
    }
    let len = pre.len();

    let mut obs: ObservableHashSet<_, remoc::codec::Default> = ObservableHashSet::from(pre);
    assert_eq!(obs.len(), len);

    let sub = obs.subscribe(1024);
    let mut mirror = sub.mirror(1000);

    for i in 1..500 {
        obs.insert(i);
    }

    loop {
        let mb = mirror.borrow_and_update().await.unwrap();
        assert!(mb.is_complete());
        assert!(!mb.is_done());

        println!("original: {obs:?}");
        println!("mirrored: {mb:?}");
        if *mb == *obs {
            break;
        }

        drop(mb);
        sleep(Duration::from_millis(100)).await;
    }

    println!("remove");
    obs.remove(&10);
    mirror.changed().await;
    obs.shrink_to_fit();
    mirror.changed().await;

    {
        let mb = mirror.borrow_and_update().await.unwrap();
        assert_eq!(*mb, *obs);
    }

    println!("clear");
    obs.clear();
    mirror.changed().await;

    {
        let mb = mirror.borrow().await.unwrap();
        assert!(mb.is_empty());
        assert!(!mb.is_done());
    }

    assert!(!obs.is_done());
    println!("done");
    obs.done();
    assert!(obs.is_done());
    mirror.changed().await;

    {
        let mb = mirror.borrow().await.unwrap();
        assert!(mb.is_done());
    }
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn mirrored_disconnect() {
    let mut obs: ObservableHashSet<_, remoc::codec::Default> = ObservableHashSet::new();

    let sub = obs.subscribe(1024);
    let mut mirror = sub.mirror(1000);

    for i in 1..500 {
        obs.insert(i);
    }

    println!("drop");
    drop(obs);

    loop {
        mirror.changed().await;
        if let Err(RecvError::Closed) = mirror.borrow().await {
            break;
        }
    }
    assert!(matches!(mirror.borrow().await, Err(RecvError::Closed)));
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn mirrored_disconnect_after_done() {
    let mut obs: ObservableHashSet<_, remoc::codec::Default> = ObservableHashSet::new();

    let sub = obs.subscribe(1024);
    let mut mirror = sub.mirror(1000);

    for i in 1..500 {
        obs.insert(i);
    }

    println!("done and drop");
    obs.done();
    let hs = obs.into_inner();

    loop {
        let mb = mirror.borrow_and_update().await.unwrap();
        assert!(mb.is_complete());

        println!("original: {hs:?}");
        println!("mirrored: {mb:?}");
        if *mb == hs {
            break;
        }

        drop(mb);
        sleep(Duration::from_millis(100)).await;
    }

    let mb = mirror.borrow_and_update().await.unwrap();
    assert!(mb.is_done());
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn incremental() {
    let mut pre = HashSet::new();
    for i in 0..5000 {
        pre.insert(i);
    }
    let len = pre.len();

    let obs: ObservableHashSet<_, remoc::codec::Default> = ObservableHashSet::from(pre);
    assert_eq!(obs.len(), len);

    let sub = obs.subscribe_incremental(1024);
    let mut mirror = sub.mirror(10000);

    loop {
        let mb = mirror.borrow_and_update().await.unwrap();
        #[allow(clippy::comparison_chain)]
        if mb.len() < len {
            assert!(!mb.is_complete());
        } else if mb.len() > len {
            assert!(mb.is_complete());
        }

        println!("original: {obs:?}");
        println!("mirrored: {mb:?}");
        if *mb == *obs {
            break;
        }

        drop(mb);
        sleep(Duration::from_millis(100)).await;
    }
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn replace_updates_mirror_but_duplicate_insert_does_not() {
    use std::hash::{Hash, Hasher};

    #[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
    struct Item {
        id: u32,
        revision: u32,
    }

    impl PartialEq for Item {
        fn eq(&self, other: &Self) -> bool {
            self.id == other.id
        }
    }
    impl Eq for Item {}
    impl Hash for Item {
        fn hash<H: Hasher>(&self, state: &mut H) {
            self.id.hash(state);
        }
    }

    let mut obs: ObservableHashSet<Item> = ObservableHashSet::new();
    assert!(obs.insert(Item { id: 7, revision: 1 }));
    let mut mirror = obs.subscribe(8).mirror(1);
    let mut sub = obs.subscribe(8);
    sub.take_initial().unwrap();

    assert_eq!(obs.replace(Item { id: 7, revision: 2 }).unwrap().revision, 1);
    assert!(!obs.insert(Item { id: 7, revision: 3 }));
    obs.done();

    while !mirror.borrow_and_update().await.unwrap().is_done() {
        mirror.changed().await;
    }
    assert_eq!(obs.iter().next().unwrap().revision, 2);
    assert_eq!(mirror.borrow().await.unwrap().iter().next().unwrap().revision, 2);
    assert!(matches!(sub.recv().await.unwrap(), Some(HashSetEvent::Set(Item { id: 7, revision: 2 }))));
    assert_eq!(sub.recv().await.unwrap(), Some(HashSetEvent::Done));
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn incremental_mirror_after_done() {
    let mut obs: ObservableHashSet<u32> = ObservableHashSet::new();
    obs.extend([1, 2, 3]);
    obs.done();

    let mut mirror = obs.subscribe_incremental(8).mirror(3);
    while !mirror.borrow_and_update().await.unwrap().is_done() {
        mirror.changed().await;
    }
    let view = mirror.borrow().await.unwrap();
    assert!(view.is_complete());
    assert_eq!(*view, *obs);
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn mirror_rejects_oversized_snapshot() {
    let mut obs: ObservableHashSet<u32> = ObservableHashSet::new();
    obs.extend([1, 2, 3]);

    let mirror = obs.subscribe(8).mirror(2);
    assert!(matches!(mirror.borrow().await, Err(RecvError::MaxSizeExceeded(2))));
    assert!(mirror.detach().await.is_empty());
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn mirror_rejects_growth_before_applying_it() {
    let mut obs: ObservableHashSet<u32> = ObservableHashSet::new();
    obs.insert(1);
    let mut mirror = obs.subscribe(8).mirror(1);

    obs.insert(2);
    mirror.changed().await;
    assert!(matches!(mirror.borrow().await, Err(RecvError::MaxSizeExceeded(1))));
    assert_eq!(mirror.detach().await, HashSet::from([1]));
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn mirrored_subscribe() {
    let mut obs: ObservableHashSet<_, remoc::codec::Default> = ObservableHashSet::new();
    for i in 0..100 {
        obs.insert(i);
    }

    let sub = obs.subscribe(1024);
    let mut mirror = sub.mirror(10000);

    // Wait until the mirror is in sync with the observed hash set.
    loop {
        let mb = mirror.borrow_and_update().await.unwrap();
        if *mb == *obs {
            break;
        }
        drop(mb);
        sleep(Duration::from_millis(100)).await;
    }

    // Subscribe to the mirror itself.
    let mut sub2 = mirror.subscribe(1024).await.unwrap();
    assert!(!sub2.is_incremental());
    assert!(!sub2.is_done());

    let initial = sub2.take_initial().unwrap();
    assert_eq!(initial, *obs);
    assert!(sub2.is_complete());
    assert!(!sub2.is_done());

    // A change to the observed hash set must propagate through the mirror to the subscription.
    obs.insert(1000);
    assert_eq!(sub2.recv().await.unwrap(), Some(HashSetEvent::Set(1000)));

    obs.remove(&0);
    assert_eq!(sub2.recv().await.unwrap(), Some(HashSetEvent::Remove(0)));

    // When the original observed hash set ends, the subscription to the mirror must end as well.
    obs.done();
    assert_eq!(sub2.recv().await.unwrap(), Some(HashSetEvent::Done));
    assert!(sub2.is_done());
    assert_eq!(sub2.recv().await.unwrap(), None);
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn mirrored_subscribe_incremental() {
    let mut obs: ObservableHashSet<_, remoc::codec::Default> = ObservableHashSet::new();
    for i in 0..100 {
        obs.insert(i);
    }

    let sub = obs.subscribe(1024);
    let mut mirror = sub.mirror(10000);

    // Wait until the mirror is in sync with the observed hash set.
    loop {
        let mb = mirror.borrow_and_update().await.unwrap();
        if *mb == *obs {
            break;
        }
        drop(mb);
        sleep(Duration::from_millis(100)).await;
    }

    // Subscribe to the mirror itself with incremental transfer of the current contents.
    let mut sub2 = mirror.subscribe_incremental(1024).await.unwrap();
    assert!(sub2.is_incremental());
    assert!(!sub2.is_done());

    // Receive the current contents incrementally.
    let mut hs2 = HashSet::new();
    loop {
        match sub2.recv().await.unwrap() {
            Some(HashSetEvent::Set(k)) => {
                hs2.insert(k);
            }
            Some(HashSetEvent::InitialComplete) => break,
            other => panic!("unexpected event {other:?}"),
        }
    }
    assert_eq!(hs2, *obs);
    assert!(sub2.is_complete());
    assert!(!sub2.is_done());

    // A change to the observed hash set must propagate through the mirror to the subscription.
    obs.insert(1000);
    assert_eq!(sub2.recv().await.unwrap(), Some(HashSetEvent::Set(1000)));

    obs.remove(&0);
    assert_eq!(sub2.recv().await.unwrap(), Some(HashSetEvent::Remove(0)));

    // When the original observed hash set ends, the subscription to the mirror must end as well.
    obs.done();
    assert_eq!(sub2.recv().await.unwrap(), Some(HashSetEvent::Done));
    assert!(sub2.is_done());
    assert_eq!(sub2.recv().await.unwrap(), None);
}
