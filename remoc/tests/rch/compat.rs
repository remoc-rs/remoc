//! Adding a channel field with `#[serde(default)]` keeps compatibility with
//! endpoints that use the struct without that field.

use futures::StreamExt;
use serde::{Deserialize, Serialize};
use std::time::Duration;

#[cfg(all(target_family = "wasm", feature = "js"))]
use wasm_bindgen_test::wasm_bindgen_test;

use remoc::{
    RemoteSend,
    rch::{base, mpsc, oneshot, watch},
};

/// Version of a message without channels.
#[derive(Serialize, Deserialize)]
struct Old {
    value: u32,
}

/// Version of the same message with channels added.
#[derive(Serialize, Deserialize)]
struct New {
    value: u32,
    #[serde(default)]
    mpsc_tx: mpsc::Sender<u32>,
    #[serde(default)]
    mpsc_rx: mpsc::Receiver<u32>,
    #[serde(default)]
    oneshot_tx: oneshot::Sender<u32>,
    #[serde(default)]
    oneshot_rx: oneshot::Receiver<u32>,
    #[serde(default)]
    watch_tx: watch::Sender<u32>,
    #[serde(default)]
    watch_rx: watch::Receiver<u32>,
}

/// Whether the default codec tolerates missing and unknown struct fields.
#[allow(deprecated)]
fn codec_supports_evolution() -> bool {
    use std::any::TypeId;
    TypeId::of::<remoc::codec::Default>() == TypeId::of::<remoc::codec::Postbag>()
}

macro_rules! require_codec_evolution {
    () => {
        if !codec_supports_evolution() {
            println!("skipped: default codec does not support missing or unknown fields");
            return;
        }
    };
}

/// Connects two endpoints that send `A` and receive `B` respectively.
async fn asymmetric_loop_channel<A, B>() -> (base::Sender<A>, base::Receiver<B>)
where
    A: RemoteSend,
    B: RemoteSend,
{
    crate::loop_transport!(0, transport_a_tx, transport_a_rx, transport_b_tx, transport_b_rx);
    let cfg = remoc::chmux::Cfg::default();

    let a = remoc::Connect::framed(cfg.clone(), transport_a_tx, transport_a_rx);
    let b = remoc::Connect::framed(cfg, transport_b_tx, transport_b_rx);
    let (a, b) = tokio::join!(a, b);
    let (a_conn, a_tx, _): (_, base::Sender<A>, base::Receiver<()>) = a.unwrap();
    let (b_conn, _, b_rx): (_, base::Sender<()>, base::Receiver<B>) = b.unwrap();
    wokio::spawn(a_conn);
    wokio::spawn(b_conn);

    (a_tx, b_rx)
}

/// A newer endpoint receives a message from an older endpoint, so all
/// channel fields are missing and take their default values.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn new_receives_old() {
    crate::init();
    require_codec_evolution!();
    let (mut tx, mut rx) = asymmetric_loop_channel::<Old, New>().await;

    println!("Sending old message");
    tx.send(Old { value: 1 }).await.unwrap();
    println!("Receiving new message");
    let msg = rx.recv().await.unwrap().unwrap();
    assert_eq!(msg.value, 1);

    let New { value: _, mpsc_tx, mut mpsc_rx, oneshot_tx, oneshot_rx, watch_tx, mut watch_rx } = msg;

    assert!(mpsc_tx.is_closed());
    assert!(matches!(mpsc_tx.send(1).await, Err(mpsc::SendError::Closed(1))));

    assert_eq!(mpsc_rx.recv().await.unwrap(), None);

    assert!(matches!(oneshot_tx.send(1), Err(oneshot::SendError::Closed(1))));

    assert!(matches!(oneshot_rx.await, Err(oneshot::RecvError::Closed)));

    assert!(watch_tx.is_closed());
    assert_eq!(*watch_tx.borrow(), 0);

    assert_eq!(*watch_rx.borrow().unwrap(), 0);
    assert!(matches!(watch_rx.changed().await, Err(watch::ChangedError::Closed)));
}

/// Checks that the local channel halves of the newer endpoint observe that
/// their remote counterparts are gone instead of waiting forever.
async fn assert_local_halves_released(
    local_mpsc_rx: &mut mpsc::Receiver<u32>, local_mpsc_tx: &mpsc::Sender<u32>,
    local_oneshot_rx: oneshot::Receiver<u32>, local_oneshot_tx: &oneshot::Sender<u32>,
    local_watch_rx: &mut watch::Receiver<u32>, local_watch_tx: &watch::Sender<u32>,
) {
    let timeout = Duration::from_secs(10);
    let mut hung = Vec::new();
    macro_rules! check {
        ($name:literal, $fut:expr) => {
            match wokio::time::timeout(timeout, $fut).await {
                Ok(res) => println!("{}: {:?}", $name, res),
                Err(_) => hung.push($name),
            }
        };
    }

    check!("mpsc receiver", local_mpsc_rx.recv());
    check!("mpsc sender", local_mpsc_tx.closed());
    check!("oneshot receiver", local_oneshot_rx);
    check!("oneshot sender", local_oneshot_tx.closed());
    check!("watch receiver", local_watch_rx.changed());
    check!("watch sender", local_watch_tx.closed());

    assert!(hung.is_empty(), "local channel halves wait forever: {hung:?}");
}

/// An older endpoint receives a message from a newer endpoint and ignores the
/// channel fields.
///
/// Since the old message has no channels, the old endpoint only rejects the
/// ignored channels when it receives again, as a server loop does.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn old_receives_new() {
    crate::init();
    require_codec_evolution!();
    let (mut tx, mut rx) = asymmetric_loop_channel::<New, Old>().await;

    let (mpsc_tx, mut local_mpsc_rx) = mpsc::channel();
    let (local_mpsc_tx, mpsc_rx) = mpsc::channel();
    let (oneshot_tx, local_oneshot_rx) = oneshot::channel();
    let (local_oneshot_tx, oneshot_rx) = oneshot::channel();
    let (watch_tx, mut local_watch_rx) = watch::channel(0);
    let (local_watch_tx, watch_rx) = watch::channel(0);

    println!("Sending new message");
    tx.send(New { value: 1, mpsc_tx, mpsc_rx, oneshot_tx, oneshot_rx, watch_tx, watch_rx }).await.unwrap();
    println!("Receiving old message");
    let msg = rx.recv().await.unwrap().unwrap();
    assert_eq!(msg.value, 1);

    println!("Receiving again");
    wokio::spawn(async move { while let Ok(Some(_)) = rx.recv().await {} });

    assert_local_halves_released(
        &mut local_mpsc_rx,
        &local_mpsc_tx,
        local_oneshot_rx,
        &local_oneshot_tx,
        &mut local_watch_rx,
        &local_watch_tx,
    )
    .await;
}

/// Version of a message with a channel.
#[derive(Serialize, Deserialize)]
struct OldWithChannel {
    value: u32,
    reply: oneshot::Sender<u32>,
}

/// Version of the same message with more channels added.
#[derive(Serialize, Deserialize)]
struct NewWithChannel {
    value: u32,
    reply: oneshot::Sender<u32>,
    #[serde(default)]
    mpsc_tx: mpsc::Sender<u32>,
    #[serde(default)]
    mpsc_rx: mpsc::Receiver<u32>,
    #[serde(default)]
    oneshot_tx: oneshot::Sender<u32>,
    #[serde(default)]
    oneshot_rx: oneshot::Receiver<u32>,
    #[serde(default)]
    watch_tx: watch::Sender<u32>,
    #[serde(default)]
    watch_rx: watch::Receiver<u32>,
}

/// An older endpoint receives a message from a newer endpoint and ignores the
/// added channel fields.
///
/// Since the old message has a channel, the old endpoint rejects the ignored
/// channels immediately, while the known channel keeps working.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn old_with_channel_receives_new() {
    crate::init();
    require_codec_evolution!();
    let (mut tx, mut rx) = asymmetric_loop_channel::<NewWithChannel, OldWithChannel>().await;

    let (reply, reply_rx) = oneshot::channel();
    let (mpsc_tx, mut local_mpsc_rx) = mpsc::channel();
    let (local_mpsc_tx, mpsc_rx) = mpsc::channel();
    let (oneshot_tx, local_oneshot_rx) = oneshot::channel();
    let (local_oneshot_tx, oneshot_rx) = oneshot::channel();
    let (watch_tx, mut local_watch_rx) = watch::channel(0);
    let (local_watch_tx, watch_rx) = watch::channel(0);

    println!("Sending new message");
    tx.send(NewWithChannel { value: 1, reply, mpsc_tx, mpsc_rx, oneshot_tx, oneshot_rx, watch_tx, watch_rx })
        .await
        .unwrap();
    println!("Receiving old message");
    let msg = rx.recv().await.unwrap().unwrap();
    assert_eq!(msg.value, 1);

    assert_local_halves_released(
        &mut local_mpsc_rx,
        &local_mpsc_tx,
        local_oneshot_rx,
        &local_oneshot_tx,
        &mut local_watch_rx,
        &local_watch_tx,
    )
    .await;

    println!("Replying over known channel");
    msg.reply.send(2).unwrap();
    assert_eq!(reply_rx.await.unwrap(), 2);
    drop(rx);
}

/// An older endpoint consumes a value provided by a newer endpoint and ignores
/// the channel fields.
///
/// Since consume drops the base channel after receiving the value, the ignored
/// channels are rejected although the old message has no channels.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn old_consumes_new() {
    use remoc::ConnectExt;

    crate::init();
    require_codec_evolution!();
    crate::loop_transport!(0, transport_a_tx, transport_a_rx, transport_b_tx, transport_b_rx);
    let cfg = remoc::chmux::Cfg::default();

    let (mpsc_tx, mut local_mpsc_rx) = mpsc::channel();
    let (local_mpsc_tx, mpsc_rx) = mpsc::channel();
    let (oneshot_tx, local_oneshot_rx) = oneshot::channel();
    let (local_oneshot_tx, oneshot_rx) = oneshot::channel();
    let (watch_tx, mut local_watch_rx) = watch::channel(0);
    let (local_watch_tx, watch_rx) = watch::channel(0);
    let msg = New { value: 1, mpsc_tx, mpsc_rx, oneshot_tx, oneshot_rx, watch_tx, watch_rx };

    println!("Providing new message and consuming old message");
    let provide = remoc::Connect::framed(cfg.clone(), transport_a_tx, transport_a_rx).provide(msg);
    let consume = remoc::Connect::framed(cfg, transport_b_tx, transport_b_rx).consume();
    let (provided, consumed): (_, Result<Old, _>) = tokio::join!(provide, consume);
    provided.unwrap();
    let old = consumed.unwrap();
    assert_eq!(old.value, 1);

    assert_local_halves_released(
        &mut local_mpsc_rx,
        &local_mpsc_tx,
        local_oneshot_rx,
        &local_oneshot_tx,
        &mut local_watch_rx,
        &local_watch_tx,
    )
    .await;
}
