use serde::{Deserialize, Serialize};
use std::{
    fmt, mem,
    sync::{Arc, Mutex},
};

use super::{
    super::{
        ConnectError,
        base::{PortDeserializer, PortSerializer},
    },
    Interlock, Location,
};
use crate::chmux;

#[derive(Default)]
pub(super) enum LocalConnect {
    #[default]
    None,
    Ready(tokio::sync::oneshot::Sender<tokio::sync::oneshot::Sender<chmux::Sender>>),
    Requested(tokio::sync::oneshot::Receiver<chmux::Sender>),
}

/// The sending half of a binary channel.
///
/// Call [`get`](Self::get) to access the byte-oriented
/// [`chmux::Sender`](crate::chmux::Sender). The channel connection is established
/// lazily on first access.
pub struct Sender {
    pub(super) sender: Option<Result<chmux::Sender, ConnectError>>,
    pub(super) sender_rx: tokio::sync::mpsc::UnboundedReceiver<Result<chmux::Sender, ConnectError>>,
    pub(super) receiver_tx: Option<tokio::sync::mpsc::UnboundedSender<Result<chmux::Receiver, ConnectError>>>,
    pub(super) interlock: Arc<Mutex<Interlock>>,
    pub(super) successor_tx: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<Self>>>,
    pub(super) local: LocalConnect,
}

impl fmt::Debug for Sender {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("Sender").finish()
    }
}

/// A binary channel sender in transport.
struct TransportedSender {
    /// chmux port number.
    port: u32,
}

crate::versioned::compact::impl_struct! {
    TransportedSender,
    fields {
        port: u32 => "_0",
    }
}

impl Sender {
    async fn connect(&mut self) {
        if self.sender.is_none() {
            // Request local connection over local channel.
            // Local channel is closed if Sender has been sent to remote endpoint.
            if let LocalConnect::Ready(_) = &self.local {
                let LocalConnect::Ready(tx) = mem::take(&mut self.local) else { unreachable!() };
                let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
                if tx.send(reply_tx).is_ok() {
                    self.local = LocalConnect::Requested(reply_rx);
                }
            }

            // Wait for local connection reply from receiver.
            if let LocalConnect::Requested(reply_rx) = &mut self.local {
                match reply_rx.await {
                    Ok(sender) => {
                        // Both Sender and Receiver are local.
                        self.local = LocalConnect::None;
                        self.sender = Some(Ok(sender));
                        return;
                    }
                    Err(_) => {
                        // Reply channel is closed if Receiver has been sent to remote endpoint.
                        self.local = LocalConnect::None;
                    }
                }
            }

            // Otherwise wait for remote connection.
            self.sender = Some(self.sender_rx.recv().await.unwrap_or(Err(ConnectError::Dropped)));
        }
    }

    /// Establishes the channel connection and returns its byte sender.
    ///
    /// Subsequent calls return the same sender. This method also works when both
    /// binary channel halves remain on the local endpoint.
    pub async fn get(&mut self) -> Result<&mut chmux::Sender, ConnectError> {
        self.connect().await;
        self.sender.as_mut().unwrap().as_mut().map_err(|err| err.clone())
    }

    /// Establishes the channel connection and unwraps its byte sender.
    ///
    /// Use this when ownership of the underlying [`chmux::Sender`] is needed.
    pub async fn into_inner(mut self) -> Result<chmux::Sender, ConnectError> {
        self.connect().await;
        self.sender.take().unwrap()
    }

    /// Forward data.
    async fn forward(successor_rx: tokio::sync::oneshot::Receiver<Self>, rx: super::Receiver) {
        let Ok(tx) = successor_rx.await else { return };
        let Ok(mut tx) = tx.into_inner().await else { return };
        let Ok(mut rx) = rx.into_inner().await else { return };
        if let Err(err) = rx.forward(&mut tx).await {
            tracing::debug!("forwarding binary channel failed: {err}");
        }
    }
}

impl Serialize for Sender {
    /// Serializes this sender for sending over a chmux channel.
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let receiver_tx = self.receiver_tx.clone();
        let interlock_confirm = {
            let mut interlock = self.interlock.lock().unwrap();
            if self.sender.is_none() && interlock.receiver.check_local() {
                Some(interlock.sender.start_send())
            } else {
                None
            }
        };

        match (receiver_tx, interlock_confirm) {
            // Local-remote connection.
            (Some(receiver_tx), Some(interlock_confirm)) => {
                let port = PortSerializer::connect_port(async move |connect| {
                    let _ = interlock_confirm.send(());

                    match connect.await {
                        Ok((_, raw_rx)) => {
                            let _ = receiver_tx.send(Ok(raw_rx));
                        }
                        Err(err) => {
                            let _ = receiver_tx.send(Err(ConnectError::Connect(err)));
                        }
                    }
                })?;

                TransportedSender { port }.serialize(serializer)
            }

            // Forwarding.
            _ => {
                let (successor_tx, successor_rx) = tokio::sync::oneshot::channel();
                *self.successor_tx.lock().unwrap() = Some(successor_tx);
                let (tx, rx) = super::channel();
                PortSerializer::spawn(Self::forward(successor_rx, rx))?;

                tx.serialize(serializer)
            }
        }
    }
}

impl<'de> Deserialize<'de> for Sender {
    /// Deserializes this sender after it has been received over a chmux channel.
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let TransportedSender { port } = TransportedSender::deserialize(deserializer)?;

        let (sender_tx, sender_rx) = tokio::sync::mpsc::unbounded_channel();
        PortDeserializer::accept(port, async move |request| match request.accept().await {
            Ok((raw_tx, _)) => {
                let _ = sender_tx.send(Ok(raw_tx));
            }
            Err(err) => {
                let _ = sender_tx.send(Err(ConnectError::Listen(err)));
            }
        })?;

        Ok(Self {
            sender: None,
            sender_rx,
            receiver_tx: None,
            interlock: Arc::new(Mutex::new(Interlock { sender: Location::Local, receiver: Location::Remote })),
            successor_tx: std::sync::Mutex::new(None),
            local: LocalConnect::None,
        })
    }
}

impl Drop for Sender {
    fn drop(&mut self) {
        let successor_tx = self.successor_tx.lock().unwrap().take();
        if let Some(successor_tx) = successor_tx {
            let dummy = Self {
                sender: None,
                sender_rx: tokio::sync::mpsc::unbounded_channel().1,
                receiver_tx: None,
                interlock: Arc::new(Mutex::new(Interlock::new())),
                successor_tx: std::sync::Mutex::new(None),
                local: LocalConnect::None,
            };
            let _ = successor_tx.send(mem::replace(self, dummy));
        }
    }
}

crate::util::explicit_auto_traits! {
    Sender;
    Send: [];
    Sync: [];
    fields: { sender, sender_rx, receiver_tx, interlock, successor_tx, local }
}
