//! Constructing servers and clients without specifying the codec uses the default codec,
//! while any other codec can still be specified.

#[cfg(all(target_family = "wasm", feature = "js"))]
use wasm_bindgen_test::wasm_bindgen_test;

use remoc::{
    RemoteSend,
    codec::{self, Codec},
    prelude::*,
    rtc::{CallError, Req},
};
use std::{any::TypeId, sync::Arc};
use tokio::sync::RwLock;

use crate::loop_channel;

#[rtc::remote]
pub trait Value {
    async fn value(&self) -> Result<u32, CallError>;
}

#[rtc::remote]
pub trait Generic<T>
where
    T: RemoteSend + Clone + Sync,
{
    async fn values(&self) -> Result<Vec<T>, CallError>;
}

#[rtc::remote]
pub trait Assoc {
    type Item: RemoteSend;
    async fn item(&self) -> Result<Self::Item, CallError>;
}

#[rtc::remote]
pub trait Factory {
    #[allow(clippy::new_ret_no_self, clippy::wrong_self_convention)]
    async fn new(&self) -> Result<u32, CallError>;
}

/// The generated constructors must not cause warnings if they are unused.
#[deny(warnings)]
mod unused {
    #[remoc::rtc::remote]
    pub(super) trait Unused {
        async fn value(&self) -> Result<u32, remoc::rtc::CallError>;
    }

    #[test]
    fn client_is_used() {
        fn _f(_: UnusedClient) {}
    }
}

struct Obj;

impl Value for Obj {
    async fn value(&self) -> Result<u32, CallError> {
        Ok(42)
    }
}

impl Generic<String> for Obj {
    async fn values(&self) -> Result<Vec<String>, CallError> {
        Ok(vec!["abc".to_string(); 2])
    }
}

impl Assoc for Obj {
    type Item = u8;
    async fn item(&self) -> Result<u8, CallError> {
        Ok(7)
    }
}

impl Factory for Obj {
    async fn new(&self) -> Result<u32, CallError> {
        Ok(9)
    }
}

fn assert_codec<C: Codec>(_client: &ValueClient<C>, expected: TypeId) {
    assert_eq!(TypeId::of::<C>(), expected);
}

/// None of the constructors gets a hint which codec to use.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn all_servers() {
    let default = TypeId::of::<codec::Default>();

    let (_server, client) = ValueServer::new(Obj);
    assert_codec(&client, default);
    let (_server, client) = ValueServerRef::new(&Obj);
    assert_codec(&client, default);
    let mut obj = Obj;
    let (_server, client) = ValueServerRefMut::new(&mut obj);
    assert_codec(&client, default);
    let (_server, client) = ValueServerShared::new(Arc::new(Obj));
    assert_codec(&client, default);
    let (_server, client) = ValueServerSharedMut::new(Arc::new(RwLock::new(Obj)));
    assert_codec(&client, default);
    let (_req_rx, client) = ValueReqReceiver::new();
    assert_codec(&client, default);

    let (_server, client) = ValueServerShared::with_request_buffer(Arc::new(Obj), 3);
    assert_codec(&client, default);
    let (_req_rx, client) = ValueReqReceiver::with_request_buffer(3);
    assert_codec(&client, default);

    let (client, _req_rx) = ValueClient::new();
    assert_codec(&client, default);
    let (client, _req_rx) = ValueClient::with_request_buffer(3);
    assert_codec(&client, default);
}

/// The codec can be specified, also if it is a type parameter.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn other_codec() {
    fn generic<C: Codec>() -> ValueClient<C> {
        let (_server, client) = ValueServerShared::<_, C>::new(Arc::new(Obj));
        let (_server, _client) = ValueServerRef::<_, C>::with_request_buffer(&Obj, 3);
        let (_req_rx, _client) = ValueReqReceiver::<C>::new();
        let (_client, _req_rx) = ValueClient::<C>::new();
        client
    }

    assert_codec(&generic::<codec::Postbag>(), TypeId::of::<codec::Postbag>());
    assert_codec(&generic::<codec::PostbagSlim>(), TypeId::of::<codec::PostbagSlim>());

    let (_server, client) = ValueServerShared::<_, codec::PostbagSlim>::new(Arc::new(Obj));
    assert_codec(&client, TypeId::of::<codec::PostbagSlim>());
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn remote_call() {
    crate::init();

    let ((mut a_tx, _), (_, mut b_rx)) = loop_channel::<ValueClient>().await;
    let (server, client) = ValueServerShared::new(Arc::new(Obj));
    wokio::spawn(server.serve());
    a_tx.send(client).await.unwrap();
    let client = b_rx.recv().await.unwrap().unwrap();
    assert_eq!(client.value().await.unwrap(), 42);
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn generic_and_associated_types() {
    crate::init();

    let (server, client) = GenericServerShared::new(Arc::new(Obj));
    wokio::spawn(server.serve());
    assert_eq!(client.values().await.unwrap(), ["abc", "abc"]);

    let (server, client) = AssocServerShared::new(Arc::new(Obj));
    wokio::spawn(server.serve());
    assert_eq!(client.item().await.unwrap(), 7);

    let (client, req_rx) = GenericClient::new();
    wokio::spawn(req_rx.into_server_shared(Arc::new(Obj)).serve());
    let values: Vec<String> = client.values().await.unwrap();
    assert_eq!(values, ["abc", "abc"]);

    let (client, req_rx) = AssocClient::new();
    wokio::spawn(req_rx.into_server_shared(Arc::new(Obj)).serve());
    assert_eq!(client.item().await.unwrap(), 7);
}

/// The constructors do not get in the way of trait methods of the same name.
#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn method_named_new() {
    crate::init();

    let (client, req_rx) = FactoryClient::new();
    wokio::spawn(req_rx.into_server_shared(Arc::new(Obj)).serve());
    assert_eq!(client.new().await.unwrap(), 9);
}

#[cfg_attr(not(all(target_family = "wasm", feature = "js")), tokio::test)]
#[cfg_attr(all(target_family = "wasm", feature = "js"), wasm_bindgen_test)]
async fn req_receiver() {
    crate::init();

    let (mut req_rx, client) = ValueReqReceiver::new();
    wokio::spawn(async move {
        while let Some(req) = req_rx.recv().await.unwrap() {
            match req {
                Req::Ref(ValueReqRef::Value { __rsp }) => {
                    let _ = __rsp.send(Ok(5));
                }
                _ => unreachable!(),
            }
        }
    });
    assert_eq!(client.value().await.unwrap(), 5);
}
