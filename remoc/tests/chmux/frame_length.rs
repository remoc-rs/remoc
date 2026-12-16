//! Messages must fit into the maximum frame length of the receiving endpoint.

use futures::{StreamExt, future::try_join};
use std::io;

#[cfg(all(target_family = "wasm", feature = "js"))]
use wasm_bindgen_test::wasm_bindgen_test;

use super::{cfg, panic_with_mux_result};
use remoc::chmux;

/// A `PortData` message carrying as many ports as the chunk size permits must not
/// exceed the maximum frame length of the receiving endpoint, which a length-delimited
/// transport such as [`Connect::io`](remoc::Connect::io) enforces.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn port_data_fits_into_frame() {
    crate::init();

    // The port credits allow sending the ports the chunk size permits in one message,
    // each costing 4 credits plus 128 item credits.
    let chunk_size = cfg().chunk_size;
    let cfg = chmux::Cfg { max_ports: 65_536, port_receive_buffer: chunk_size / 4 * (4 + 128), ..cfg() };
    let max_frame_len = cfg.max_frame_length() as usize;

    // In-memory transport that enforces the maximum frame length at the receiver.
    let (a_tx, b_rx) = futures::channel::mpsc::channel::<bytes::Bytes>(0);
    let (b_tx, a_rx) = futures::channel::mpsc::channel::<bytes::Bytes>(0);
    let a_rx = a_rx.map(Ok::<_, io::Error>);
    let b_rx = b_rx.map(move |frame| {
        if frame.len() > max_frame_len {
            Err(io::Error::new(io::ErrorKind::InvalidData, format!("frame of {} bytes too long", frame.len())))
        } else {
            Ok(frame)
        }
    });

    let ((a_mux, a_client, _a_server), (b_mux, _b_client, mut b_server)) =
        try_join(chmux::ChMux::new(cfg.clone(), a_tx, a_rx), chmux::ChMux::new(cfg.clone(), b_tx, b_rx))
            .await
            .unwrap();
    wokio::spawn(async move {
        let _ = a_mux.run().await;
    });
    let b_mux = wokio::spawn(b_mux.run());

    let (a_port, b_port) =
        tokio::join!(a_client.connect_port(), async { b_server.accept().await.unwrap().unwrap() });
    let (mut a_tx, _a_rx) = a_port.unwrap();
    let (_b_tx, mut b_port_rx) = b_port;

    // Send the ports the chunk size permits in one message, each with an id.
    let count = cfg.chunk_size as usize / 4;
    let reqs = (0..count).map(|_| a_tx.connect_req().unwrap().with_id(1_000_000)).collect();
    let _connects = a_tx.connect(reqs).await.unwrap();

    // The remote endpoint must receive all port requests.
    b_port_rx.set_max_ports(count);
    match b_port_rx.recv_any().await {
        Ok(Some(chmux::Received::Requests(reqs))) => assert_eq!(reqs.len(), count),
        other => panic_with_mux_result(format!("receiving port requests failed: {other:?}"), b_mux).await,
    }
}
