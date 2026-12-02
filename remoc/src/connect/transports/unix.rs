use crate::{MyInitialReq, MyInitialRsp};
use remoc::prelude::*;
use std::{fs, io, os::unix::fs::PermissionsExt, path::Path};
use tokio::net::{UnixListener, UnixStream};

/// Connects to a Remoc endpoint over a Unix domain socket.
pub async fn connect(
    path: impl AsRef<Path>,
) -> Result<
    (rch::base::Sender<MyInitialReq>, rch::base::Receiver<MyInitialRsp>),
    Box<dyn std::error::Error>,
> {
    let socket = UnixStream::connect(path).await?;
    let (socket_rx, socket_tx) = socket.into_split();

    let (conn, tx, rx) =
        remoc::Connect::io(remoc::Cfg::default(), socket_rx, socket_tx).await?;
    tokio::spawn(conn);

    Ok((tx, rx))
}

/// Serves Remoc endpoints over a Unix domain socket.
pub async fn serve(path: impl AsRef<Path>) -> Result<(), Box<dyn std::error::Error>> {
    let path = path.as_ref();

    // A socket file left behind by a previous server makes binding fail.
    // Remove it, unless another server is still listening on it.
    match UnixStream::connect(path).await {
        Ok(_) => return Err(format!("{} is already in use", path.display()).into()),
        Err(err) if err.kind() == io::ErrorKind::ConnectionRefused => {
            fs::remove_file(path)?
        }
        Err(_) => (),
    }

    let listener = UnixListener::bind(path)?;

    // Only allow the current user to connect.
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;

    loop {
        let (socket, _peer) = listener.accept().await?;

        tokio::spawn(async move {
            let (socket_rx, socket_tx) = socket.into_split();

            let Ok((conn, tx, rx)) =
                remoc::Connect::io(remoc::Cfg::default(), socket_rx, socket_tx).await
            else {
                return;
            };
            tokio::spawn(conn);

            serve_client(tx, rx).await;
        });
    }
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
