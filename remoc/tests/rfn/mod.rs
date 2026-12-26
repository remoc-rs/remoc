mod rfn_const;
mod rfn_mut;
mod rfn_once;
mod tracing;

#[cfg(not(target_family = "wasm"))]
#[tokio::test]
async fn dropping_call_cancels_running_function() {
    use remoc::rfn::{RFn, RFnMut, RFnOnce};
    use std::time::Duration;
    use tokio::sync::{mpsc, oneshot};

    let (started, mut running) = mpsc::unbounded_channel();
    let block = move || {
        let started = started.clone();
        async move {
            // The receiver reports cancellation when this future is dropped.
            let (_guard, stopped) = oneshot::channel::<()>();
            started.send(stopped).unwrap();
            std::future::pending::<()>().await
        }
    };
    type Functions = (RFn<(), ()>, RFnMut<(), ()>, RFnOnce<(), ()>);
    let ((mut tx, _), (_, mut rx)) = crate::tcp_loop_channel::<Functions>(0).await;
    tx.send((RFn::new_0(block.clone()), RFnMut::new_0(block.clone()), RFnOnce::new_0(block))).await.unwrap();
    let (f, mut f_mut, f_once) = rx.recv().await.unwrap().unwrap();

    async fn cancel(call: impl Future, running: &mut mpsc::UnboundedReceiver<oneshot::Receiver<()>>) {
        let mut call = Box::pin(call);
        let stopped = tokio::select! {
            _ = &mut call => panic!("function returned before cancellation"),
            stopped = running.recv() => stopped.unwrap(),
        };
        drop(call);
        tokio::time::timeout(Duration::from_secs(5), stopped).await.unwrap().unwrap_err();
    }
    cancel(f.try_call(), &mut running).await;
    cancel(f_mut.try_call(), &mut running).await;
    cancel(f_once.try_call(), &mut running).await;
}
