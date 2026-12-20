use crate::{MyInitialReq, MyInitialRsp};
use iroh::{Endpoint, SecretKey, endpoint::presets};
use remoc::prelude::*;

/// Identifies the protocol of your application; replace this with your own name.
const ALPN: &[u8] = b"my-app/1";

/// Serves Remoc endpoints over iroh.
///
/// The endpoint id of the server is the public key belonging to `secret_key`.
/// Generate the key once using `SecretKey::generate()` and store it.
pub async fn serve(secret_key: SecretKey) -> Result<(), Box<dyn std::error::Error>> {
    let endpoint = Endpoint::builder(presets::N0)
        .secret_key(secret_key)
        .alpns(vec![ALPN.to_vec()])
        .bind()
        .await?;
    println!("Clients can connect to {}", endpoint.id());

    while let Some(incoming) = endpoint.accept().await {
        tokio::spawn(async move {
            let Ok(connection) = incoming.await else { return };
            println!("Accepted connection from {}", connection.remote_id());
            let Ok((iroh_tx, iroh_rx)) = connection.accept_bi().await else { return };

            let Ok((conn, tx, rx)) =
                remoc::Connect::io(remoc::Cfg::default(), iroh_rx, iroh_tx).await
            else {
                return;
            };
            tokio::spawn(conn);

            serve_client(tx, rx).await;
        });
    }

    Ok(())
}

async fn serve_client(
    mut tx: rch::base::Sender<MyInitialRsp>, mut rx: rch::base::Receiver<MyInitialReq>,
) {
    while let Ok(Some(_req)) = rx.recv().await {
        // Handle the initial request here; from this point on your application
        // exchanges further channels and remote objects over the connection.
        if tx.send(MyInitialRsp {}).await.is_err() {
            break;
        }
    }
}
