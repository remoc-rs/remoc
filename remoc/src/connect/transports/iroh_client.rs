use crate::{MyInitialReq, MyInitialRsp};
use iroh::{Endpoint, EndpointAddr};
use remoc::prelude::*;

/// Identifies the protocol of your application; replace this with your own name.
const ALPN: &[u8] = b"my-app/1";

/// Connects to a Remoc endpoint over iroh.
///
/// `server` can be just the endpoint id of the server, i.e. its public key.
///
/// Create `endpoint` once using `Endpoint::bind(presets::N0)` and keep it for as long
/// as any of its connections is in use.
pub async fn connect(
    endpoint: &Endpoint, server: impl Into<EndpointAddr>,
) -> Result<
    (rch::base::Sender<MyInitialReq>, rch::base::Receiver<MyInitialRsp>),
    Box<dyn std::error::Error>,
> {
    let connection = endpoint.connect(server, ALPN).await?;
    let (iroh_tx, iroh_rx) = connection.open_bi().await?;

    let (conn, tx, rx) =
        remoc::Connect::io(remoc::Cfg::default(), iroh_rx, iroh_tx).await?;
    tokio::spawn(conn);

    Ok((tx, rx))
}
