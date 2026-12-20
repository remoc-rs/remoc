//! Shares a whiteboard over an in-memory connection.
#![cfg(not(target_family = "wasm"))]

use remoc::{codec, prelude::*};
use remoc_whiteboard_example::*;
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{duplex, split},
    sync::mpsc::{UnboundedReceiver, unbounded_channel},
    time::timeout,
};

/// Connects a visitor to the board, returning its client and the task serving it.
async fn connect(board: Arc<BoardObj>) -> (BoardClient, tokio::task::JoinHandle<()>) {
    let (a, b) = duplex(4096);
    let task = tokio::spawn(async move {
        let (rx, tx) = split(a);
        let (server, client) = BoardServerShared::<_, codec::Default>::new(board);
        let (conn, mut base_tx, _base_rx) =
            remoc::Connect::io::<_, _, _, (), codec::Default>(remoc::Cfg::default(), rx, tx).await.unwrap();
        base_tx.send(client).await.unwrap();
        tokio::select! {
            _ = conn => (),
            _ = async { server.serve().await.ok(); std::future::pending::<()>().await } => (),
        }
    });
    let (rx, tx) = split(b);
    (remoc::Connect::io(remoc::Cfg::default(), rx, tx).consume().await.unwrap(), task)
}

async fn wait_for(events: &mut UnboundedReceiver<Event>, expected: Event) {
    timeout(Duration::from_secs(5), async { while events.recv().await.unwrap() != expected {} })
        .await
        .unwrap_or_else(|_| panic!("no event {expected:?}"));
}

#[tokio::test]
async fn share_board() {
    let (a, b) = (Point { x: 0.1, y: 0.2 }, Point { x: 0.3, y: 0.4 });

    // The host uses its own board without any connection.
    let (host_tx, mut host_events) = unbounded_channel();
    let board = Arc::new(BoardObj::new(host_tx.clone()));
    let (server, client) = BoardServerShared::<_, codec::Default>::new(board.clone());
    tokio::spawn(server.serve());
    let host = Session::join(client, host_tx).await.unwrap();
    assert_eq!(host.color(), 0);
    host.draw(a, b).await;
    let first = Event::Line(Line { color: 0, from: a, to: b });
    wait_for(&mut host_events, first.clone()).await;

    // A visitor receives what has been drawn before it joined.
    let (client, connection) = connect(board.clone()).await;
    let (visitor_tx, mut visitor_events) = unbounded_channel();
    let visitor = Session::join(client, visitor_tx).await.unwrap();
    assert_eq!(visitor.color(), 1);
    wait_for(&mut visitor_events, first).await;

    // Lines and cursors are shown on the other side, invalid ones are not.
    visitor.draw(a, Point { x: f32::NAN, y: 0. }).await;
    visitor.draw(b, a).await;
    let line = timeout(Duration::from_secs(5), async {
        loop {
            if let Event::Line(line) = host_events.recv().await.unwrap() {
                break line;
            }
        }
    });
    assert_eq!(line.await.unwrap(), Line { color: 1, from: b, to: a });
    visitor.move_cursor(Some(a));
    wait_for(&mut host_events, Event::Cursor { color: 1, position: Some(a) }).await;

    // The board calls both pages.
    host.wave().await.unwrap();
    wait_for(&mut host_events, Event::Waved { color: 0 }).await;
    wait_for(&mut visitor_events, Event::Waved { color: 0 }).await;
    visitor.clear().await.unwrap();
    wait_for(&mut host_events, Event::Clear).await;

    // Both pages are told that the board is being closed.
    let (tx, mut events) = unbounded_channel();
    let expiring = Arc::new(BoardObj::new(tx.clone()));
    let (client, _expiring_connection) = connect(expiring.clone()).await;
    let _session = Session::join(client, tx).await.unwrap();
    expiring.expire();
    wait_for(&mut events, Event::Expired).await;

    // Losing the connection is noticed by both sides and frees the color.
    connection.abort();
    wait_for(&mut visitor_events, Event::Disconnected).await;
    wait_for(&mut host_events, Event::Cursor { color: 1, position: None }).await;
    let (client, _connection) = connect(board.clone()).await;
    let (tx, _events) = unbounded_channel();
    assert_eq!(Session::join(client, tx).await.unwrap().color(), 1);
}

#[tokio::test]
async fn board_full() {
    let (tx, _events) = unbounded_channel();
    let board = Arc::new(BoardObj::new(tx.clone()));
    let (server, client) = BoardServerShared::<_, codec::Default>::new(board);
    tokio::spawn(server.serve());
    let mut sessions = Vec::new();
    for _ in 0..MAX_PARTICIPANTS {
        sessions.push(Session::join(client.clone(), tx.clone()).await.unwrap());
    }
    assert!(matches!(Session::join(client, tx).await, Err(JoinError::Full)));
}
