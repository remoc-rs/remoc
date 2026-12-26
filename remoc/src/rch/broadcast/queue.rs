//! A bounded send queue shared by a subscriber and its local or forwarding reader.

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use std::{
    future::poll_fn,
    sync::{Arc, Mutex, Weak},
    task::Poll,
};
use tokio::sync::{mpsc as local_mpsc, watch};

use super::{
    super::{Sending, mpsc},
    BroadcastMsg,
};
use crate::{RemoteSend, codec};

type Request<T> = mpsc::SendReq<BroadcastMsg<T>>;
type SharedQueue<T> = Arc<Mutex<Queue<T>>>;

struct Queue<T> {
    rx: local_mpsc::Receiver<Request<T>>,
    // The notification precedes the retained values and does not occupy a slot.
    lagged: bool,
}

impl<T> Queue<T> {
    fn take_lagged(&mut self) -> Option<Request<T>> {
        std::mem::take(&mut self.lagged)
            .then_some(mpsc::SendReq { value: Ok(BroadcastMsg::Lagged), result_tx: None })
    }

    async fn recv(queue: &SharedQueue<T>) -> Option<Request<T>> {
        poll_fn(|cx| {
            let mut queue = queue.lock().unwrap();
            match queue.take_lagged() {
                Some(lagged) => Poll::Ready(Some(lagged)),
                None => queue.rx.poll_recv(cx),
            }
        })
        .await
    }
}

// Hand the original send requests to MPSC so delivery is acknowledged only
// after serialization, and a failed send still reports the original item.
impl<T: Send + 'static> mpsc::ErasedMpscRx for SharedQueue<T> {
    fn recv_erased(&mut self) -> BoxFuture<'_, Option<Box<dyn mpsc::ErasedSendReq + Send>>> {
        Box::pin(async {
            Queue::recv(self).await.map(|req| Box::new(req) as Box<dyn mpsc::ErasedSendReq + Send>)
        })
    }
}

pub(super) struct Subscriber<T, Codec> {
    pub(super) tx: mpsc::Sender<BroadcastMsg<T>, Codec, 1>,
    queue: Weak<Mutex<Queue<T>>>,
}

impl<T: RemoteSend, Codec: codec::Codec> Subscriber<T, Codec> {
    pub(super) fn new<const BUFFER: usize, const MAX_ITEM_SIZE: usize>(
        capacity: usize,
    ) -> (Self, Input<T, Codec, BUFFER, MAX_ITEM_SIZE>) {
        assert!(capacity > 0, "local_buffer must not be zero");
        assert!(BUFFER > 0, "buffer size must not be zero");
        let (tx, rx) = local_mpsc::channel(capacity);
        let queue = Arc::new(Mutex::new(Queue { rx, lagged: false }));
        let (closed_tx, closed_rx) = watch::channel(None);
        let (err_tx, err_rx) = watch::channel(None);
        let mut tx = mpsc::Sender::new(tx, closed_rx, err_rx, None);
        tx.set_max_item_size(MAX_ITEM_SIZE);
        let sub = Self { tx, queue: Arc::downgrade(&queue) };

        // MPSC owns the transfer and closure state. At the origin its ordinary
        // input is unused because both readers pull directly from the send queue.
        let transport = mpsc::Receiver::new(local_mpsc::channel(1).1, closed_tx, false, err_tx, None, None);
        (sub, Input { transport, local: Some(queue) })
    }

    pub(super) fn send(
        &self, value: T, evicted: &mut Vec<Request<T>>,
    ) -> Result<Sending<BroadcastMsg<T>>, mpsc::TrySendError<()>> {
        let msg = BroadcastMsg::Value(value);
        match self.tx.try_reserve() {
            Err(mpsc::TrySendError::Full(())) => {
                // Recheck under the reader's lock. Eviction, lag and replacement
                // must be observed together, even for a queue of size one.
                let queue = self.queue.upgrade().ok_or(mpsc::TrySendError::Closed(()))?;
                let mut queue = queue.lock().unwrap();
                if self.tx.capacity() == 0
                    && let Ok(oldest) = queue.rx.try_recv()
                {
                    evicted.push(oldest);
                    queue.lagged = true;
                }
                Ok(self.tx.try_reserve()?.send(msg))
            }
            result => Ok(result?.send(msg)),
        }
    }

    pub(super) fn is_closed(&self) -> bool {
        self.tx.is_closed() || self.queue.strong_count() == 0
    }
}

pub(super) struct Input<T, Codec, const BUFFER: usize, const MAX_ITEM_SIZE: usize> {
    pub(super) transport: mpsc::Receiver<BroadcastMsg<T>, Codec, BUFFER, MAX_ITEM_SIZE>,
    local: Option<SharedQueue<T>>,
}

impl<T: RemoteSend, Codec: codec::Codec, const BUFFER: usize, const MAX_ITEM_SIZE: usize>
    Input<T, Codec, BUFFER, MAX_ITEM_SIZE>
{
    fn receive_local(mut req: Request<T>) -> BroadcastMsg<T> {
        mpsc::ErasedSendReq::result_ok(&mut req);
        req.value.expect("local broadcast sends only values")
    }

    pub(super) async fn recv(&mut self) -> Result<Option<BroadcastMsg<T>>, mpsc::RecvError> {
        match &self.local {
            Some(queue) => Ok(Queue::recv(queue).await.map(Self::receive_local)),
            None => self.transport.recv().await,
        }
    }

    pub(super) fn try_recv(&mut self) -> Result<BroadcastMsg<T>, mpsc::TryRecvError> {
        let Some(queue) = &self.local else { return self.transport.try_recv() };
        let mut queue = queue.lock().unwrap();
        let req = match queue.take_lagged() {
            Some(lagged) => lagged,
            None => queue.rx.try_recv().map_err(|err| match err {
                local_mpsc::error::TryRecvError::Empty => mpsc::TryRecvError::Empty,
                local_mpsc::error::TryRecvError::Disconnected => mpsc::TryRecvError::Closed,
            })?,
        };
        drop(queue);
        Ok(Self::receive_local(req))
    }

    pub(super) fn set_max_item_size<const NEW: usize>(self) -> Input<T, Codec, BUFFER, NEW> {
        Input { transport: self.transport.set_max_item_size(), local: self.local }
    }
}

impl<T: RemoteSend, Codec: codec::Codec, const BUFFER: usize, const MAX_ITEM_SIZE: usize> Serialize
    for Input<T, Codec, BUFFER, MAX_ITEM_SIZE>
{
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        // MPSC starts reading only after takeover. An abandoned serialization
        // drops this reference without consuming anything from the local queue.
        let source =
            self.local.as_ref().map(|queue| Box::new(queue.clone()) as Box<dyn mpsc::ErasedMpscRx + Send>);
        self.transport.serialize_with_source(serializer, source)
    }
}

impl<'de, T: RemoteSend, Codec: codec::Codec, const BUFFER: usize, const MAX_ITEM_SIZE: usize> Deserialize<'de>
    for Input<T, Codec, BUFFER, MAX_ITEM_SIZE>
{
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self { transport: mpsc::Receiver::deserialize(deserializer)?, local: None })
    }
}
