use bytes::{Buf, Bytes};
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    future::Future,
    io::{self, ErrorKind},
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll, ready},
};
use tokio::io::AsyncRead;
use tokio_util::sync::ReusableBoxFuture;

use super::{SizeInfo, bin};
use crate::{chmux::DataBuf, codec};

/// An I/O channel receiver that implements [`AsyncRead`].
///
/// Reads binary data from the underlying channel.
/// Tracks bytes read and verifies size on completion.
pub struct Receiver<Codec = codec::Default> {
    /// The underlying binary channel receiver.
    bin_receiver: Arc<tokio::sync::Mutex<Option<bin::Receiver>>>,
    /// Size information (known or to be received).
    size_info: Mutex<Option<SizeInfo<Codec>>>,
    /// Total bytes read so far.
    bytes_read: u64,
    /// Current data buffer being consumed.
    current_buf: DataBuf,
    /// State of pending async operation.
    state: Mutex<ReceiverState>,
}

enum ReceiverState {
    Idle,
    Receiving(ReusableBoxFuture<'static, Result<Option<DataBuf>, io::Error>>),
    Failed(ErrorKind),
}

impl<Codec> fmt::Debug for Receiver<Codec> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("Receiver").field("size", &self.size()).field("bytes_read", &self.bytes_read).finish()
    }
}

/// A receiver in transport.
#[derive(Debug)]
struct TransportedReceiver<Codec> {
    /// The underlying binary receiver.
    bin_receiver: bin::Receiver,
    /// Size info for transport.
    size: SizeInfo<Codec>,
    /// Total bytes read so far.
    bytes_read: u64,
    /// Data that has been received but not yet read.
    unread: Bytes,
}

crate::versioned::compact::impl_struct! {
    TransportedReceiver<Codec>,
    fields {
        bin_receiver: bin::Receiver => "_0",
        size: SizeInfo<Codec> => "_1",
        #[serde(default)]
        #[serde(skip_serializing_if = "crate::codec::skip::if_default_ref")]
        bytes_read: u64 => "_2",
        #[serde(default)]
        #[serde(skip_serializing_if = "crate::codec::skip::if_default_ref")]
        unread: Bytes => "_3",
    }
    where Codec: codec::Codec
}

impl<Codec> Receiver<Codec> {
    /// Creates a new receiver.
    pub(super) fn new(bin_receiver: bin::Receiver, size_info: SizeInfo<Codec>) -> Self {
        Self {
            bin_receiver: Arc::new(tokio::sync::Mutex::new(Some(bin_receiver))),
            size_info: Mutex::new(Some(size_info)),
            bytes_read: 0,
            current_buf: DataBuf::default(),
            state: Mutex::new(ReceiverState::Idle),
        }
    }

    /// Returns the total size of the data, if known.
    ///
    /// Returns `Some(size)` for channels created with [`sized`](super::sized),
    /// or after EOF has been received for channels created with [`channel`](super::channel).
    /// Returns `None` if size is not yet known.
    pub fn size(&self) -> Option<u64> {
        match &*self.size_info.lock().unwrap() {
            Some(SizeInfo::Determined(s)) => Some(*s),
            _ => None,
        }
    }

    /// Returns the total number of bytes read so far.
    pub fn bytes_received(&self) -> u64 {
        self.bytes_read
    }

    /// Returns the remaining bytes to be read, if size is known.
    ///
    /// Returns `Some(remaining)` for channels created with [`sized`](super::sized),
    /// or after EOF has been received for channels created with [`channel`](super::channel).
    /// Returns `None` if size is not yet known.
    pub fn remaining(&self) -> Option<u64> {
        self.size().map(|s| s.saturating_sub(self.bytes_read))
    }
}

/// Receives the next data buffer, returning [`None`] on EOF.
///
/// This is cancel safe.
async fn receive_data(
    bin_receiver: Arc<tokio::sync::Mutex<Option<bin::Receiver>>>,
) -> Result<Option<DataBuf>, io::Error> {
    let mut bin_receiver = bin_receiver.lock().await;
    let rx = bin_receiver.as_mut().unwrap();

    let chmux_receiver =
        rx.get().await.map_err(|err| io::Error::new(ErrorKind::ConnectionRefused, err.to_string()))?;
    Ok(chmux_receiver.recv().await?)
}

impl<Codec> Receiver<Codec>
where
    Codec: codec::Codec,
{
    /// Polls to complete any pending receive operation and verifies the size on EOF.
    fn poll_complete(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let state = self.state.get_mut().unwrap();
        if let ReceiverState::Failed(kind) = *state {
            return Poll::Ready(Err(kind.into()));
        }

        if let ReceiverState::Receiving(fut) = state {
            let data = ready!(fut.poll(cx)).inspect_err(|err| *state = ReceiverState::Failed(err.kind()))?;
            *state = ReceiverState::Idle;

            match data {
                Some(data) => self.current_buf = data,
                None => {
                    // EOF: obtain the size, if not yet known, and verify it.
                    // While waiting for the size, EOF is received again on each poll.
                    let size_info = self.size_info.get_mut().unwrap().as_mut().unwrap();
                    let size = match size_info {
                        SizeInfo::Determined(size) => *size,
                        SizeInfo::Undetermined(size_rx) => ready!(Pin::new(size_rx).poll(cx))
                            .map_err(|err| io::Error::new(ErrorKind::UnexpectedEof, err.to_string()))
                            .inspect_err(|err| *state = ReceiverState::Failed(err.kind()))?,
                    };
                    *size_info = SizeInfo::Determined(size);

                    if self.bytes_read != size {
                        *state = ReceiverState::Failed(ErrorKind::UnexpectedEof);
                        return Poll::Ready(Err(io::Error::new(
                            ErrorKind::UnexpectedEof,
                            format!("size mismatch: expected {size} bytes, received {} bytes", self.bytes_read),
                        )));
                    }
                }
            }
        }

        Poll::Ready(Ok(()))
    }
}

impl<Codec> AsyncRead for Receiver<Codec>
where
    Codec: codec::Codec,
{
    fn poll_read(
        mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.as_mut().get_mut();

        loop {
            // Complete any pending operations
            ready!(this.poll_complete(cx))?;

            // Check if we've already reached the expected size
            let remaining_allowed = match &*this.size_info.lock().unwrap() {
                Some(SizeInfo::Determined(expected)) => Some(expected.saturating_sub(this.bytes_read)),
                _ => None,
            };

            if remaining_allowed == Some(0) {
                // We've read exactly the expected amount - signal EOF
                return Poll::Ready(Ok(()));
            }

            // Try to consume any buffered data
            if this.current_buf.has_remaining() {
                let chunk = this.current_buf.chunk();
                let mut to_copy = chunk.len().min(buf.remaining());

                // Don't exceed expected size
                if let Some(remaining) = remaining_allowed {
                    to_copy = to_copy.min(usize::try_from(remaining).unwrap_or(usize::MAX));
                }

                buf.put_slice(&chunk[..to_copy]);
                this.current_buf.advance(to_copy);
                this.bytes_read = this.bytes_read.saturating_add(to_copy as u64);
                return Poll::Ready(Ok(()));
            }

            // Receive more data or obtain EOF
            *this.state.get_mut().unwrap() =
                ReceiverState::Receiving(ReusableBoxFuture::new(receive_data(this.bin_receiver.clone())));
        }
    }
}

impl<Codec> Serialize for Receiver<Codec>
where
    Codec: codec::Codec,
{
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        // Abort a pending receive operation, so that it releases the receiver.
        // No data is lost, because receiving is cancel safe.
        {
            let mut state = self.state.lock().unwrap();
            if let ReceiverState::Receiving(_) = &*state {
                *state = ReceiverState::Idle;
            }
        }

        let size = self.size_info.lock().unwrap().take().unwrap();
        let bin_receiver = self.bin_receiver.try_lock().unwrap().take().unwrap();

        let unread = Bytes::from(self.current_buf.clone());

        let transported =
            TransportedReceiver::<Codec> { bin_receiver, size, bytes_read: self.bytes_read, unread };
        let res = transported.serialize(serializer);

        // Put the inner receivers back. They are handed over to their successors when they are
        // dropped and remain usable if sending fails.
        *self.bin_receiver.try_lock().unwrap() = Some(transported.bin_receiver);
        *self.size_info.lock().unwrap() = Some(transported.size);

        res
    }
}

impl<'de, Codec> Deserialize<'de> for Receiver<Codec>
where
    Codec: codec::Codec,
{
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let transported: TransportedReceiver<Codec> = TransportedReceiver::deserialize(deserializer)?;

        if let SizeInfo::Determined(size) = &transported.size
            && transported.bytes_read > *size
        {
            return Err(serde::de::Error::custom("bytes read exceed size"));
        }

        let mut this = Self::new(transported.bin_receiver, transported.size);
        this.bytes_read = transported.bytes_read;
        this.current_buf = transported.unread.into();
        Ok(this)
    }
}
