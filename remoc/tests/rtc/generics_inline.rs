//! Remote traits with bounds specified directly on the generic parameters,
//! const generic parameters and parameters with a default.

#[cfg(all(target_family = "wasm", feature = "js"))]
use wasm_bindgen_test::wasm_bindgen_test;

use crate::loop_channel;

// Avoid imports here to test if proc macro works without imports.

/// Bounds on the parameters.
#[remoc::rtc::remote]
pub trait Store<K: remoc::RemoteSend + Clone + Sync, V: remoc::RemoteSend + Clone + Sync> {
    async fn get(&self) -> Result<Vec<(K, V)>, remoc::rtc::CallError>;
    async fn put(&mut self, key: K, value: V) -> Result<(), remoc::rtc::CallError>;
}

/// Bounds on the parameter and in the where clause, along with a by-value method.
#[remoc::rtc::remote]
pub trait Mixed<T: remoc::RemoteSend>
where
    T: Clone + Sync,
{
    async fn finish(self) -> Result<T, remoc::rtc::CallError>;
}

/// Const parameter only.
#[remoc::rtc::remote(debug)]
pub trait Size<const N: usize> {
    async fn size(&self) -> Result<usize, remoc::rtc::CallError>;
}

/// Const parameters before and after type parameters and an associated type.
#[remoc::rtc::remote]
pub trait Everything<const A: u8, T: remoc::RemoteSend + Clone + Sync, const B: bool> {
    type Item: remoc::RemoteSend + Sync;
    async fn get(&self, value: T) -> Result<(u8, T, bool), remoc::rtc::CallError>;
    async fn item(&mut self) -> Result<Self::Item, remoc::rtc::CallError>;
}

/// Parameters with defaults.
#[remoc::rtc::remote]
pub trait Defaults<T: remoc::RemoteSend + Clone + Sync = u16, const N: usize = 3> {
    async fn values(&self) -> Result<Vec<T>, remoc::rtc::CallError>;
}

/// Default in combination with an associated type.
#[remoc::rtc::remote]
pub trait DefaultsAssoc<T: remoc::RemoteSend + Clone + Sync = u16> {
    type Item: remoc::RemoteSend;
    async fn convert(&self, value: T) -> Result<Self::Item, remoc::rtc::CallError>;
}

#[derive(Default)]
pub struct Obj<K, V>(Vec<(K, V)>);

impl<K, V> Store<K, V> for Obj<K, V>
where
    K: remoc::RemoteSend + Clone + Sync,
    V: remoc::RemoteSend + Clone + Sync,
{
    async fn get(&self) -> Result<Vec<(K, V)>, remoc::rtc::CallError> {
        Ok(self.0.clone())
    }

    async fn put(&mut self, key: K, value: V) -> Result<(), remoc::rtc::CallError> {
        self.0.push((key, value));
        Ok(())
    }
}

pub struct Unit;

impl Mixed<String> for Unit {
    async fn finish(self) -> Result<String, remoc::rtc::CallError> {
        Ok("finished".to_string())
    }
}

impl<const N: usize> Size<N> for Unit {
    async fn size(&self) -> Result<usize, remoc::rtc::CallError> {
        Ok(N)
    }
}

impl<const A: u8, const B: bool> Everything<A, String, B> for Unit {
    type Item = u64;

    async fn get(&self, value: String) -> Result<(u8, String, bool), remoc::rtc::CallError> {
        Ok((A, value, B))
    }

    async fn item(&mut self) -> Result<u64, remoc::rtc::CallError> {
        Ok(99)
    }
}

impl Defaults for Unit {
    async fn values(&self) -> Result<Vec<u16>, remoc::rtc::CallError> {
        Ok(vec![7; 3])
    }
}

impl DefaultsAssoc for Unit {
    type Item = String;

    async fn convert(&self, value: u16) -> Result<String, remoc::rtc::CallError> {
        Ok(value.to_string())
    }
}

fn _assert_remote_sendable<T: remoc::RemoteSend + Clone + Sync, const N: usize>() {
    fn assert<X: remoc::RemoteSend>() {}
    assert::<StoreClient<T, T>>();
    assert::<StoreReqReceiver<T, T>>();
    assert::<SizeClient<N>>();
    assert::<SizeReqReceiver<N>>();
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn bounds() {
    use remoc::rtc::{Server, ServerRefMut, ServerSharedMut};

    crate::init();

    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<StoreClient<String, u32>>().await;
    let obj = std::sync::Arc::new(tokio::sync::RwLock::new(Obj::default()));
    let (server, client) = StoreServerSharedMut::new(obj);
    wokio::spawn(server.serve());
    a_tx.send(client).await.unwrap();

    let mut client = b_rx.recv().await.unwrap().unwrap();
    client.put("a".to_string(), 1).await.unwrap();
    assert_eq!(client.get().await.unwrap(), [("a".to_string(), 1)]);

    // Local server borrowing its target.
    let mut obj = Obj(vec![(1u8, 2u8)]);
    let (server, mut client) = StoreServerRefMut::new(&mut obj);
    let (res, _) = tokio::join!(server.serve(), async move {
        client.put(3, 4).await.unwrap();
    });
    res.unwrap();
    assert_eq!(obj.0, [(1, 2), (3, 4)]);

    let (server, client) = MixedServer::new(Unit);
    wokio::spawn(server.serve());
    assert_eq!(client.finish().await.unwrap(), "finished");
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn const_params() {
    use remoc::rtc::{ServerShared, ServerSharedMut};

    crate::init();

    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<SizeClient<5>>().await;
    let (server, client) = SizeServerShared::new(std::sync::Arc::new(Unit));
    wokio::spawn(server.serve());
    a_tx.send(client).await.unwrap();
    let client = b_rx.recv().await.unwrap().unwrap();
    assert_eq!(client.size().await.unwrap(), 5);

    // The request receiver is sent instead of the client.
    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<SizeReqReceiver<6>>().await;
    let (client, req_rx) = SizeClient::<6>::new();
    a_tx.send(req_rx).await.unwrap();
    let req_rx = b_rx.recv().await.unwrap().unwrap();
    wokio::spawn(req_rx.into_server_shared(std::sync::Arc::new(Unit)).serve());
    assert_eq!(client.size().await.unwrap(), 6);

    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<EverythingClient<1, String, true, u64>>().await;
    let obj = std::sync::Arc::new(tokio::sync::RwLock::new(Unit));
    let (server, client) = EverythingServerSharedMut::new(obj);
    wokio::spawn(server.serve());
    a_tx.send(client).await.unwrap();
    let mut client = b_rx.recv().await.unwrap().unwrap();
    assert_eq!(client.get("x".to_string()).await.unwrap(), (1, "x".to_string(), true));
    assert_eq!(client.item().await.unwrap(), 99);
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn default_params() {
    use remoc::rtc::ServerShared;

    crate::init();

    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<DefaultsClient>().await;
    let (server, client) = DefaultsServerShared::new(std::sync::Arc::new(Unit));
    wokio::spawn(server.serve());
    a_tx.send(client).await.unwrap();
    let client = b_rx.recv().await.unwrap().unwrap();
    assert_eq!(client.values().await.unwrap(), [7, 7, 7]);

    let (server, client) = DefaultsAssocServerShared::new(std::sync::Arc::new(Unit));
    wokio::spawn(server.serve());
    assert_eq!(client.convert(12).await.unwrap(), "12");
}
