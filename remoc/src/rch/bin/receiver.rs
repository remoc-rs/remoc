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
use crate::{Cfg, Connect, chmux, codec};
use futures::FutureExt;

#[derive(Default)]
pub(super) enum LocalConnect {
    #[default]
    None,
    Ready(tokio::sync::oneshot::Receiver<tokio::sync::oneshot::Sender<chmux::Sender>>),
    Requested(tokio::sync::oneshot::Sender<chmux::Sender>),
}

/// The receiving half of a binary channel.
///
/// Call [`get`](Self::get) to access the byte-oriented
/// [`chmux::Receiver`](crate::chmux::Receiver). The channel connection is
/// established lazily on first access.
pub struct Receiver {
    pub(super) receiver: Option<Result<chmux::Receiver, ConnectError>>,
    pub(super) sender_tx: Option<tokio::sync::mpsc::UnboundedSender<Result<chmux::Sender, ConnectError>>>,
    pub(super) receiver_rx: tokio::sync::mpsc::UnboundedReceiver<Result<chmux::Receiver, ConnectError>>,
    pub(super) interlock: Arc<Mutex<Interlock>>,
    pub(super) successor_tx: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<Self>>>,
    pub(super) local: LocalConnect,
}

impl fmt::Debug for Receiver {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("Receiver").finish()
    }
}

/// A chmux channel receiver in transport.
struct TransportedReceiver {
    /// chmux port number.
    port: u32,
}

crate::versioned::compact::impl_struct! {
    TransportedReceiver,
    fields {
        port: u32 => "_0",
    }
}

impl Receiver {
    async fn connect(&mut self) {
        if self.receiver.is_none() {
            if let LocalConnect::Ready(local_rx) = &mut self.local {
                // Check for local connection request over local channel.
                // Local channel is closed if Receiver has been sent to remote endpoint.
                match local_rx.await {
                    Ok(reply_tx) => self.local = LocalConnect::Requested(reply_tx),
                    Err(_) => self.local = LocalConnect::None,
                }
            }

            if let LocalConnect::Requested(_) = &self.local {
                // Sender requested local connection. Set up loopback chmux and reply.
                let (loopback, tx, rx) = Connect::loopback::<(), (), codec::Dummy>(Cfg::default()).boxed().await;
                let LocalConnect::Requested(reply_tx) = mem::take(&mut self.local) else { unreachable!() };
                if reply_tx.send(tx.into_inner()).is_ok() {
                    wokio::spawn(loopback);
                    self.receiver = Some(Ok(rx.into_inner()));
                    return;
                }
            }

            self.receiver = Some(self.receiver_rx.recv().await.unwrap_or(Err(ConnectError::Dropped)));
        }
    }

    /// Establishes the channel connection and returns its byte receiver.
    ///
    /// Subsequent calls return the same receiver. This method also works when both
    /// binary channel halves remain on the local endpoint.
    pub async fn get(&mut self) -> Result<&mut chmux::Receiver, ConnectError> {
        self.connect().await;
        self.receiver.as_mut().unwrap().as_mut().map_err(|err| err.clone())
    }

    /// Establishes the channel connection and unwraps its byte receiver.
    ///
    /// Use this when ownership of the underlying [`chmux::Receiver`] is needed.
    pub async fn into_inner(mut self) -> Result<chmux::Receiver, ConnectError> {
        self.connect().await;
        self.receiver.take().unwrap()
    }

    /// Forward data.
    async fn forward(successor_rx: tokio::sync::oneshot::Receiver<Self>, tx: super::Sender) {
        let Ok(rx) = successor_rx.await else { return };
        let Ok(mut rx) = rx.into_inner().await else { return };
        let Ok(mut tx) = tx.into_inner().await else { return };
        if let Err(err) = rx.forward(&mut tx).await {
            tracing::debug!("forwarding binary channel failed: {err}");
        }
    }
}

impl Serialize for Receiver {
    /// Serializes this receiver for sending over a chmux channel.
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let sender_tx = self.sender_tx.clone();
        let interlock_confirm = {
            let mut interlock = self.interlock.lock().unwrap();
            if self.receiver.is_none() && interlock.sender.check_local() {
                Some(interlock.receiver.start_send())
            } else {
                None
            }
        };

        match (sender_tx, interlock_confirm) {
            // Local-remote connection.
            (Some(sender_tx), Some(interlock_confirm)) => {
                let port = PortSerializer::connect_port(async move |connect| {
                    let _ = interlock_confirm.send(());

                    match connect.await {
                        Ok((raw_tx, _)) => {
                            let _ = sender_tx.send(Ok(raw_tx));
                        }
                        Err(err) => {
                            let _ = sender_tx.send(Err(ConnectError::Connect(err)));
                        }
                    }
                })?;

                TransportedReceiver { port }.serialize(serializer)
            }

            // Forwarding.
            _ => {
                let (successor_tx, successor_rx) = tokio::sync::oneshot::channel();
                *self.successor_tx.lock().unwrap() = Some(successor_tx);
                let (tx, rx) = super::channel();
                PortSerializer::spawn(Self::forward(successor_rx, tx))?;

                rx.serialize(serializer)
            }
        }
    }
}

impl<'de> Deserialize<'de> for Receiver {
    /// Deserializes this receiver after it has been received over a chmux channel.
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let TransportedReceiver { port } = TransportedReceiver::deserialize(deserializer)?;

        let (receiver_tx, receiver_rx) = tokio::sync::mpsc::unbounded_channel();
        PortDeserializer::accept(port, async move |request| match request.accept().await {
            Ok((_, raw_rx)) => {
                let _ = receiver_tx.send(Ok(raw_rx));
            }
            Err(err) => {
                let _ = receiver_tx.send(Err(ConnectError::Listen(err)));
            }
        })?;

        Ok(Self {
            receiver: None,
            sender_tx: None,
            receiver_rx,
            interlock: Arc::new(Mutex::new(Interlock { sender: Location::Remote, receiver: Location::Local })),
            successor_tx: std::sync::Mutex::new(None),
            local: LocalConnect::None,
        })
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        let successor_tx = self.successor_tx.lock().unwrap().take();
        if let Some(successor_tx) = successor_tx {
            let dummy = Self {
                receiver: None,
                sender_tx: None,
                receiver_rx: tokio::sync::mpsc::unbounded_channel().1,
                interlock: Arc::new(Mutex::new(Interlock::new())),
                successor_tx: std::sync::Mutex::new(None),
                local: LocalConnect::None,
            };
            let _ = successor_tx.send(mem::replace(self, dummy));
        }
    }
}

crate::util::explicit_auto_traits! {
    Receiver;
    Send: [];
    fields: { receiver, sender_tx, receiver_rx, interlock, successor_tx, local }
}
