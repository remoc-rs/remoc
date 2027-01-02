use bytes::{Buf, Bytes};
use rand::{Rng, RngExt};

#[cfg(all(target_family = "wasm", feature = "js"))]
use wasm_bindgen_test::wasm_bindgen_test;

use crate::loop_channel;
use remoc::{chmux::Received, rch::bin};

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn local() {
    crate::init();

    println!("Creating two local bin channels");
    let (tx1, rx1) = bin::channel();
    let (tx2, rx2) = bin::channel();

    let reply_task = wokio::spawn(async move {
        let mut rx1 = rx1.into_inner().await.unwrap();
        let mut tx2 = tx2.into_inner().await.unwrap();

        loop {
            match rx1.recv_any().await.unwrap() {
                Some(Received::Data(data)) => {
                    println!("Echoing data of length {}", data.remaining());
                    tx2.send(data.into()).await.unwrap();
                }
                Some(Received::Chunks) => {
                    println!("Echoing big data stream");
                    let mut i = 0;
                    let mut cs = tx2.send_chunks();
                    while let Some(chunk) = rx1.recv_chunk().await.unwrap() {
                        println!("Echoing chunk {} of size {}", i, chunk.len());
                        cs = cs.send(chunk).await.unwrap();
                        i += 1;
                    }
                    cs.finish().await.unwrap();
                }
                Some(_) => (),
                None => break,
            }
        }

        eprintln!("reply task ending");
    });

    let mut tx1 = tx1.into_inner().await.unwrap();
    let mut rx2 = rx2.into_inner().await.unwrap();

    rx2.set_max_data_size(1_000_000);

    let mut rng = rand::rng();
    for i in 1..100 {
        let size = if i % 2 == 0 { rng.random_range(0..1_000_000) } else { 1024 };
        let mut data = vec![0u8; size];
        rng.fill_bytes(&mut data);
        let data = Bytes::from(data);

        println!("Sending message of length {}", data.len());
        let (send, recv) = tokio::join!(tx1.send(data.clone()), rx2.recv());
        send.unwrap();
        let data_recv = recv.unwrap().unwrap();
        println!("Received reply of length {}", data_recv.remaining());
        let data_recv = Bytes::from(data_recv);
        assert_eq!(data, data_recv, "mismatched echo reply");
    }
    drop(tx1);

    if rx2.recv().await.unwrap().is_some() {
        panic!("received data after close");
    }

    reply_task.await.unwrap();
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn loopback() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<(bin::Sender, bin::Receiver)>().await;

    println!("Sending remote bin channel sender and receiver");
    let (tx1, rx1) = bin::channel();
    let (tx2, rx2) = bin::channel();
    a_tx.send((tx1, rx2)).await.unwrap();
    println!("Receiving remote bin channel sender and receiver");
    let (tx1, rx2) = b_rx.recv().await.unwrap().unwrap();

    let reply_task = wokio::spawn(async move {
        let mut rx1 = rx1.into_inner().await.unwrap();
        let mut tx2 = tx2.into_inner().await.unwrap();

        loop {
            match rx1.recv_any().await.unwrap() {
                Some(Received::Data(data)) => {
                    println!("Echoing data of length {}", data.remaining());
                    tx2.send(data.into()).await.unwrap();
                }
                Some(Received::Chunks) => {
                    println!("Echoing big data stream");
                    let mut i = 0;
                    let mut cs = tx2.send_chunks();
                    while let Some(chunk) = rx1.recv_chunk().await.unwrap() {
                        println!("Echoing chunk {} of size {}", i, chunk.len());
                        cs = cs.send(chunk).await.unwrap();
                        i += 1;
                    }
                    cs.finish().await.unwrap();
                }
                Some(_) => (),
                None => break,
            }
        }
    });

    let mut tx1 = tx1.into_inner().await.unwrap();
    let mut rx2 = rx2.into_inner().await.unwrap();

    rx2.set_max_data_size(1_000_000);

    let mut rng = rand::rng();
    for i in 1..100 {
        let size = if i % 2 == 0 { rng.random_range(0..1_000_000) } else { 1024 };
        let mut data = vec![0u8; size];
        rng.fill_bytes(&mut data);
        let data = Bytes::from(data);

        println!("Sending message of length {}", data.len());
        let (send, recv) = tokio::join!(tx1.send(data.clone()), rx2.recv());
        send.unwrap();
        let data_recv = recv.unwrap().unwrap();
        println!("Received reply of length {}", data_recv.remaining());
        let data_recv = Bytes::from(data_recv);
        assert_eq!(data, data_recv, "mismatched echo reply");
    }
    drop(tx1);

    if rx2.recv().await.unwrap().is_some() {
        panic!("received data after close");
    }

    reply_task.await.unwrap();
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn forward() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<(bin::Sender, bin::Receiver)>().await;
    let ((mut c_tx, _), (_, mut d_rx)) = loop_channel::<(bin::Sender, bin::Receiver)>().await;

    println!("Sending remote bin channel sender and receiver");
    let (tx1, rx1) = bin::channel();
    let (tx2, rx2) = bin::channel();
    a_tx.send((tx1, rx2)).await.unwrap();

    println!("Receiving remote bin channel sender and receiver");
    let (tx1, rx2) = b_rx.recv().await.unwrap().unwrap();

    println!("Forwarding remote bin channel sender and receiver");
    c_tx.send((tx1, rx2)).await.unwrap();

    println!("Receiving forwarded remote bin channel sender and receiver");
    let (tx1, rx2) = d_rx.recv().await.unwrap().unwrap();

    let reply_task = wokio::spawn(async move {
        let mut rx1 = rx1.into_inner().await.unwrap();
        let mut tx2 = tx2.into_inner().await.unwrap();

        loop {
            match rx1.recv_any().await.unwrap() {
                Some(Received::Data(data)) => {
                    println!("Echoing data of length {}", data.remaining());
                    tx2.send(data.into()).await.unwrap();
                }
                Some(Received::Chunks) => {
                    println!("Echoing big data stream");
                    let mut i = 0;
                    let mut cs = tx2.send_chunks();
                    while let Some(chunk) = rx1.recv_chunk().await.unwrap() {
                        println!("Echoing chunk {} of size {}", i, chunk.len());
                        cs = cs.send(chunk).await.unwrap();
                        i += 1;
                    }
                    cs.finish().await.unwrap();
                }
                Some(_) => (),
                None => break,
            }
        }
    });

    let mut tx1 = tx1.into_inner().await.unwrap();
    let mut rx2 = rx2.into_inner().await.unwrap();

    rx2.set_max_data_size(1_000_000);

    let mut rng = rand::rng();
    for i in 1..100 {
        let size = if i % 2 == 0 { rng.random_range(0..1_000_000) } else { 1024 };
        let mut data = vec![0u8; size];
        rng.fill_bytes(&mut data);
        let data = Bytes::from(data);

        println!("Sending message of length {}", data.len());
        let (send, recv) = tokio::join!(tx1.send(data.clone()), rx2.recv());
        send.unwrap();
        let data_recv = recv.unwrap().unwrap();
        println!("Received reply of length {}", data_recv.remaining());
        let data_recv = Bytes::from(data_recv);
        assert_eq!(data, data_recv, "mismatched echo reply");
    }
    drop(tx1);

    if rx2.recv().await.unwrap().is_some() {
        panic!("received data after close");
    }

    reply_task.await.unwrap();
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn double_forward() {
    crate::init();
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<(bin::Sender, bin::Receiver)>().await;
    let ((mut c_tx, _), (_, mut d_rx)) = loop_channel::<(bin::Sender, bin::Receiver)>().await;
    let ((mut e_tx, _), (_, mut f_rx)) = loop_channel::<(bin::Sender, bin::Receiver)>().await;

    println!("Sending remote bin channel sender and receiver");
    let (tx1, rx1) = bin::channel();
    let (tx2, rx2) = bin::channel();
    a_tx.send((tx1, rx2)).await.unwrap();

    println!("Receiving remote bin channel sender and receiver");
    let (tx1, rx2) = b_rx.recv().await.unwrap().unwrap();

    println!("Forwarding remote bin channel sender and receiver");
    c_tx.send((tx1, rx2)).await.unwrap();

    println!("Receiving forwarded remote bin channel sender and receiver");
    let (tx1, rx2) = d_rx.recv().await.unwrap().unwrap();

    println!("Forwarding remote bin channel sender and receiver again");
    e_tx.send((tx1, rx2)).await.unwrap();

    println!("Receiving forwarded remote bin channel sender and receiver again");
    let (tx1, rx2) = f_rx.recv().await.unwrap().unwrap();

    let reply_task = wokio::spawn(async move {
        let mut rx1 = rx1.into_inner().await.unwrap();
        let mut tx2 = tx2.into_inner().await.unwrap();

        loop {
            match rx1.recv_any().await.unwrap() {
                Some(Received::Data(data)) => {
                    println!("Echoing data of length {}", data.remaining());
                    tx2.send(data.into()).await.unwrap();
                }
                Some(Received::Chunks) => {
                    println!("Echoing big data stream");
                    let mut i = 0;
                    let mut cs = tx2.send_chunks();
                    while let Some(chunk) = rx1.recv_chunk().await.unwrap() {
                        println!("Echoing chunk {} of size {}", i, chunk.len());
                        cs = cs.send(chunk).await.unwrap();
                        i += 1;
                    }
                    cs.finish().await.unwrap();
                }
                Some(_) => (),
                None => break,
            }
        }
    });

    let mut tx1 = tx1.into_inner().await.unwrap();
    let mut rx2 = rx2.into_inner().await.unwrap();

    rx2.set_max_data_size(1_000_000);

    let mut rng = rand::rng();
    for i in 1..100 {
        let size = if i % 2 == 0 { rng.random_range(0..1_000_000) } else { 1024 };
        let mut data = vec![0u8; size];
        rng.fill_bytes(&mut data);
        let data = Bytes::from(data);

        println!("Sending message of length {}", data.len());
        let (send, recv) = tokio::join!(tx1.send(data.clone()), rx2.recv());
        send.unwrap();
        let data_recv = recv.unwrap().unwrap();
        println!("Received reply of length {}", data_recv.remaining());
        let data_recv = Bytes::from(data_recv);
        assert_eq!(data, data_recv, "mismatched echo reply");
    }
    drop(tx1);

    if rx2.recv().await.unwrap().is_some() {
        panic!("received data after close");
    }

    reply_task.await.unwrap();
}

/// Sends channel halves to a remote endpoint after they have been connected and checks
/// that no messages are lost.
///
/// If `received` is true, the halves are received from a remote endpoint before connecting them.
/// If `used` is true, messages are exchanged before sending the halves.
async fn send_connected(send_tx: bool, send_rx: bool, received: bool, used: bool) {
    println!("send_tx={send_tx} send_rx={send_rx} received={received} used={used}");

    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<(Option<bin::Sender>, Option<bin::Receiver>)>().await;
    let (mut tx, mut rx) = bin::channel();

    // Sends the selected halves over the remote channel.
    let mut transfer = async |tx: bin::Sender, rx: bin::Receiver| {
        let (send_tx, keep_tx) = if send_tx { (Some(tx), None) } else { (None, Some(tx)) };
        let (send_rx, keep_rx) = if send_rx { (Some(rx), None) } else { (None, Some(rx)) };
        a_tx.send((send_tx, send_rx)).await.unwrap();
        let (recv_tx, recv_rx) = b_rx.recv().await.unwrap().unwrap();
        (recv_tx.or(keep_tx).unwrap(), recv_rx.or(keep_rx).unwrap())
    };

    if received {
        (tx, rx) = transfer(tx, rx).await;
    }

    let (chmux_tx, chmux_rx) = tokio::join!(tx.get(), rx.get());
    let (chmux_tx, chmux_rx) = (chmux_tx.unwrap(), chmux_rx.unwrap());
    if used {
        chmux_tx.send(Bytes::from_static(b"read")).await.unwrap();
        chmux_tx.send(Bytes::from_static(b"unread")).await.unwrap();
        assert_eq!(Bytes::from(chmux_rx.recv().await.unwrap().unwrap()), "read");
    }

    let (tx, rx) = transfer(tx, rx).await;
    let (tx, rx) = tokio::join!(tx.into_inner(), rx.into_inner());
    let (mut tx, mut rx) = (tx.unwrap(), rx.unwrap());

    tx.send(Bytes::from_static(b"after")).await.unwrap();
    drop(tx);

    if used {
        assert_eq!(Bytes::from(rx.recv().await.unwrap().unwrap()), "unread");
    }
    assert_eq!(Bytes::from(rx.recv().await.unwrap().unwrap()), "after");
    assert!(rx.recv().await.unwrap().is_none());
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn send_connected_sender() {
    crate::init();
    for (received, used) in [(false, false), (false, true), (true, false), (true, true)] {
        send_connected(true, false, received, used).await;
    }
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn send_connected_receiver() {
    crate::init();
    for (received, used) in [(false, false), (false, true), (true, false), (true, true)] {
        send_connected(false, true, received, used).await;
    }
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn send_connected_both() {
    crate::init();
    for (received, used) in [(false, false), (false, true), (true, false), (true, true)] {
        send_connected(true, true, received, used).await;
    }
}
