#![recursion_limit = "256"]

#[cfg(feature = "rch")]
use futures::StreamExt;

#[allow(unused_imports)]
use std::{net::Ipv4Addr, sync::Once};

#[cfg(feature = "rch")]
#[cfg(not(target_family = "wasm"))]
use tokio::net::{TcpListener, TcpStream};

#[cfg(feature = "rch")]
use remoc::{RemoteSend, rch::base};

mod chmux;

#[cfg(feature = "serde")]
mod codec;

#[cfg(feature = "rch")]
mod connect;

#[cfg(any(feature = "rfn", feature = "robj"))]
mod provider;

#[cfg(feature = "rch")]
mod rch;

#[cfg(feature = "rfn")]
mod rfn;

#[cfg(feature = "robj")]
mod robj;

#[cfg(feature = "robs")]
mod robs;

#[cfg(feature = "rtc")]
mod rtc;

mod versioned;

static INIT: Once = Once::new();

/// Timestamps of log messages; the time is not available on WebAssembly.
#[cfg(not(target_family = "wasm"))]
type Timer = tracing_subscriber::fmt::time::SystemTime;
#[cfg(target_family = "wasm")]
type Timer = NoTime;

/// Omits the timestamps of log messages.
#[cfg(target_family = "wasm")]
#[derive(Default)]
struct NoTime;

#[cfg(target_family = "wasm")]
impl tracing_subscriber::fmt::time::FormatTime for NoTime {
    fn format_time(&self, _w: &mut tracing_subscriber::fmt::format::Writer<'_>) -> std::fmt::Result {
        Ok(())
    }
}

/// Installs the global tracing subscriber.
///
/// It logs as specified by the `RUST_LOG` environment variable and forwards
/// to the layer registered by [`test_layer`] on the current thread.
pub fn init() {
    INIT.call_once(|| {
        use tracing_subscriber::{
            Layer, filter::EnvFilter, fmt::format::FmtSpan, layer::SubscriberExt, util::SubscriberInitExt,
        };
        tracing_subscriber::registry()
            .with(test_layer::Forwarder.with_filter(test_layer::filter()))
            .with(
                tracing_subscriber::fmt::layer()
                    .with_span_events(FmtSpan::NEW)
                    .with_timer(Timer::default())
                    .with_filter(EnvFilter::from_default_env()),
            )
            .init();
    });
}

pub use test_layer::test_layer;

/// Forwarding of the global tracing subscriber to the layer of a test.
///
/// A test cannot install a tracing subscriber of its own, since the tasks of
/// Remoc outlive the test. Their spans, created by the subscriber of the test,
/// would then be closed while the global subscriber is the default, which panics
/// in `tracing_subscriber::Registry`, since it releases the parent of a closed
/// span using the default subscriber.
/// Thus all spans live in the registry of the global subscriber and a test
/// only registers a layer to observe them.
mod test_layer {
    use std::{cell::RefCell, sync::Arc};
    use tracing::{Event, Metadata, span};
    use tracing_subscriber::{
        Layer, Registry,
        filter::{DynFilterFn, dynamic_filter_fn},
        layer::Context,
    };

    type DynLayer = Arc<dyn Layer<Registry> + Send + Sync>;

    thread_local! {
        static CURRENT: RefCell<Option<DynLayer>> = const { RefCell::new(None) };
    }

    /// Registers the layer of a test on the current thread, until the returned guard is dropped.
    ///
    /// All spans and events are enabled while it is registered.
    #[must_use = "the layer is unregistered when the guard is dropped"]
    pub fn test_layer(layer: impl Layer<Registry> + Send + Sync) -> TestLayerGuard {
        crate::init();
        CURRENT.with(|current| *current.borrow_mut() = Some(Arc::new(layer)));
        TestLayerGuard
    }

    /// Unregisters the layer of the test when dropped.
    pub struct TestLayerGuard;

    impl Drop for TestLayerGuard {
        fn drop(&mut self) {
            CURRENT.with(|current| *current.borrow_mut() = None);
        }
    }

    /// The registered layer, if any.
    fn current() -> Option<DynLayer> {
        CURRENT.try_with(|current| current.borrow().clone()).ok().flatten()
    }

    /// Enables spans and events while a layer is registered on the current thread.
    pub(super) fn filter() -> DynFilterFn<Registry> {
        dynamic_filter_fn(|_: &Metadata, _: &Context<Registry>| current().is_some())
    }

    /// Forwards to the registered layer.
    pub(super) struct Forwarder;

    impl Layer<Registry> for Forwarder {
        fn on_new_span(&self, attrs: &span::Attributes<'_>, id: &span::Id, ctx: Context<'_, Registry>) {
            if let Some(layer) = current() {
                layer.on_new_span(attrs, id, ctx);
            }
        }

        fn on_record(&self, id: &span::Id, values: &span::Record<'_>, ctx: Context<'_, Registry>) {
            if let Some(layer) = current() {
                layer.on_record(id, values, ctx);
            }
        }

        fn on_event(&self, event: &Event<'_>, ctx: Context<'_, Registry>) {
            if let Some(layer) = current() {
                layer.on_event(event, ctx);
            }
        }

        fn on_enter(&self, id: &span::Id, ctx: Context<'_, Registry>) {
            if let Some(layer) = current() {
                layer.on_enter(id, ctx);
            }
        }

        fn on_exit(&self, id: &span::Id, ctx: Context<'_, Registry>) {
            if let Some(layer) = current() {
                layer.on_exit(id, ctx);
            }
        }

        fn on_close(&self, id: span::Id, ctx: Context<'_, Registry>) {
            if let Some(layer) = current() {
                layer.on_close(id, ctx);
            }
        }
    }
}

#[macro_export]
macro_rules! loop_transport {
    ($queue_length:expr_2021, $a_tx:ident, $a_rx:ident, $b_tx:ident, $b_rx:ident) => {
        let ($a_tx, $b_rx) = futures::channel::mpsc::channel::<bytes::Bytes>($queue_length);
        let ($b_tx, $a_rx) = futures::channel::mpsc::channel::<bytes::Bytes>($queue_length);

        let $a_rx = $a_rx.map(Ok::<_, std::io::Error>);
        let $b_rx = $b_rx.map(Ok::<_, std::io::Error>);
    };
}

/// Whether the default codec supports recoverable deserialization.
///
/// Only the Postbag codecs provide it. With any other codec a value that fails to
/// deserialize makes the whole enclosing message undecodable, since the codec cannot
/// know where the undecodable value ends.
#[cfg(feature = "serde")]
#[allow(deprecated)]
pub fn codec_supports_recovery() -> bool {
    use std::any::TypeId;

    let default = TypeId::of::<remoc::codec::Default>();
    default == TypeId::of::<remoc::codec::Postbag>() || default == TypeId::of::<remoc::codec::PostbagSlim>()
}

/// Ends the calling test when the default codec does not support recoverable
/// deserialization.
#[macro_export]
macro_rules! require_codec_recovery {
    () => {
        if !$crate::codec_supports_recovery() {
            #[allow(deprecated)]
            {
                println!(
                    "skipped: codec {} does not support recoverable deserialization",
                    std::any::type_name::<remoc::codec::Default>()
                );
            }
            return;
        }
    };
}

#[cfg(feature = "rch")]
pub async fn loop_channel<T>() -> ((base::Sender<T>, base::Receiver<T>), (base::Sender<T>, base::Receiver<T>))
where
    T: RemoteSend,
{
    let cfg = remoc::chmux::Cfg::default();
    loop_channel_with_cfg(cfg).await
}

#[cfg(feature = "rch")]
pub async fn droppable_loop_channel<T>()
-> ((base::Sender<T>, base::Receiver<T>), (base::Sender<T>, base::Receiver<T>), tokio::sync::mpsc::Receiver<()>)
where
    T: RemoteSend,
{
    let cfg = remoc::chmux::Cfg::default();
    droppable_loop_channel_with_cfg(cfg).await
}

#[cfg(feature = "rch")]
pub async fn loop_channel_with_cfg<T>(
    cfg: remoc::chmux::Cfg,
) -> ((base::Sender<T>, base::Receiver<T>), (base::Sender<T>, base::Receiver<T>))
where
    T: RemoteSend,
{
    let (a, b, mut drop_rx) = droppable_loop_channel_with_cfg(cfg).await;
    wokio::spawn(async move {
        let _ = drop_rx.recv().await;
    });
    (a, b)
}

#[cfg(feature = "rch")]
pub async fn droppable_loop_channel_with_cfg<T>(
    cfg: remoc::chmux::Cfg,
) -> ((base::Sender<T>, base::Receiver<T>), (base::Sender<T>, base::Receiver<T>), tokio::sync::mpsc::Receiver<()>)
where
    T: RemoteSend,
{
    let (drop_tx, drop_rx) = tokio::sync::mpsc::channel(1);
    loop_transport!(0, transport_a_tx, transport_a_rx, transport_b_tx, transport_b_rx);

    let a_cfg = cfg.clone();
    let a_drop_tx = drop_tx.clone();
    let a = async move {
        let (conn, tx, rx) = remoc::Connect::framed(a_cfg, transport_a_tx, transport_a_rx).await.unwrap();
        wokio::spawn(async move {
            tokio::select! {
                biased;
                _ = a_drop_tx.closed() => (),
                _ = conn => (),
            }
        });
        (tx, rx)
    };

    let b_cfg = cfg.clone();
    let b = async move {
        let (conn, tx, rx) = remoc::Connect::framed(b_cfg, transport_b_tx, transport_b_rx).await.unwrap();
        wokio::spawn(async move {
            tokio::select! {
                biased;
                _ = drop_tx.closed() => (),
                _ = conn => (),
            }
        });
        (tx, rx)
    };

    let (a, b) = tokio::join!(a, b);
    (a, b, drop_rx)
}

#[cfg(feature = "rch")]
#[cfg(not(target_family = "wasm"))]
pub async fn tcp_loop_channel<T>(
    tcp_port: u16,
) -> ((base::Sender<T>, base::Receiver<T>), (base::Sender<T>, base::Receiver<T>))
where
    T: RemoteSend,
{
    // Bind first so tests can request a distinct ephemeral port with port zero.
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, tcp_port)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = async move {
        let (socket, _) = listener.accept().await.unwrap();
        let (socket_rx, socket_tx) = socket.into_split();
        let cfg = remoc::Cfg { io_buffer_size: 100_000, ..Default::default() };
        let (conn, tx, rx) = remoc::Connect::io(cfg, socket_rx, socket_tx).await.unwrap();
        wokio::spawn(conn);
        (tx, rx)
    };

    let client = async move {
        let socket = TcpStream::connect(addr).await.unwrap();
        let (socket_rx, socket_tx) = socket.into_split();
        let cfg = remoc::Cfg { io_buffer_size: 8721, ..Default::default() };
        let (conn, tx, rx) = remoc::Connect::io(cfg, socket_rx, socket_tx).await.unwrap();
        wokio::spawn(conn);
        (tx, rx)
    };

    tokio::join!(server, client)
}
