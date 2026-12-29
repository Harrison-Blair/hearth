//! The chat client with a minimal server.

mod common;

use std::time::Duration;

use common::{Peer, listen};
use futures_util::{SinkExt, StreamExt};
use hearth_chat::client::{ChatClient, ChatError, TurnError};
use hearth_protocol::ServerMessage;
use tokio::time::{Instant, timeout};
use tokio_tungstenite::tungstenite::{Bytes, Message};

const MIB: usize = 1 << 20;

async fn connect(url: &str) -> ChatClient {
    ChatClient::connect(url, "desk", "token").await.unwrap()
}

/// A connected client and its server side.
async fn pair() -> (ChatClient, Peer) {
    let (listener, url) = listen().await;
    tokio::join!(connect(&url), Peer::accept(&listener))
}

/// The close code that the next question reports.
async fn close_code(client: &mut ChatClient) -> Option<u16> {
    match client.ask("hello", |_| {}).await {
        Err(ChatError::Closed { code }) => code,
        other => panic!("not closed: {other:?}"),
    }
}

#[tokio::test]
async fn an_address_without_a_host_is_an_error() {
    let (_listener, url) = listen().await;
    // The URL parser would take the first part of the path as the host.
    let url = url.replace("ws://", "ws:///");

    let result = timeout(
        Duration::from_secs(2),
        ChatClient::connect(&url, "desk", "token"),
    )
    .await;

    let error = result.expect("the client connected").err().unwrap();
    assert!(matches!(error, ChatError::InvalidUrl), "{error:?}");
}

#[tokio::test]
async fn ask_returns_safe_error_with_partial_text() {
    let (mut client, mut peer) = pair().await;
    let mut pieces = Vec::new();

    let (result, turn_id) = tokio::join!(
        client.ask("hello", |piece| pieces.push(piece.to_owned())),
        async {
            let (turn_id, text) = peer.question().await;
            assert_eq!(text, "hello");
            peer.piece(&turn_id, "partial ").await;
            peer.error(Some(&turn_id)).await;
            turn_id
        }
    );

    let result = result.unwrap();
    assert_eq!(result.turn_id, turn_id);
    assert_eq!(result.text, "partial ");
    assert_eq!(pieces, ["partial "]);
    let error = TurnError {
        code: "llm_unavailable".into(),
        message: "safe failure".into(),
    };
    assert_eq!(result.error, Some(error));
}

#[tokio::test]
async fn ask_reads_binary_frames_and_ignores_other_turns() {
    let (mut client, mut peer) = pair().await;

    let (result, ()) = tokio::join!(client.ask("hello", |_| {}), async {
        let (turn_id, _) = peer.question().await;
        peer.piece("earlier", "old").await;
        peer.error(Some("earlier")).await;
        peer.done("earlier").await;
        for message in [
            ServerMessage::ReplyDelta {
                turn_id: turn_id.clone(),
                text: "new".into(),
            },
            ServerMessage::ReplyDone { turn_id },
        ] {
            let frame = Message::binary(message.encode().into_bytes());
            peer.0.send(frame).await.unwrap();
        }
    });

    let result = result.unwrap();
    assert_eq!(result.text, "new");
    assert_eq!(result.error, None);
}

#[tokio::test]
async fn an_error_without_a_turn_ends_the_question() {
    let (mut client, mut peer) = pair().await;

    let (result, ()) = tokio::join!(client.ask("hello", |_| {}), async {
        peer.question().await;
        peer.error(None).await;
    });

    assert_eq!(result.unwrap().error.unwrap().code, "llm_unavailable");
}

#[tokio::test]
async fn a_malformed_message_is_an_error() {
    let (mut client, mut peer) = pair().await;

    let (result, ()) = tokio::join!(client.ask("hello", |_| {}), async {
        peer.question().await;
        peer.0.send(Message::text("{}")).await.unwrap();
    });

    assert!(matches!(result, Err(ChatError::Malformed(_))), "{result:?}");
}

#[tokio::test]
async fn the_next_question_reports_the_close_code() {
    let (mut client, peer) = pair().await;
    peer.close(4401).await;

    assert_eq!(close_code(&mut client).await, Some(4401));
    // It stays closed.
    assert_eq!(close_code(&mut client).await, Some(4401));
}

#[tokio::test]
async fn a_lost_connection_has_no_close_code() {
    let (mut client, mut peer) = pair().await;

    let (code, ()) = tokio::join!(close_code(&mut client), async {
        peer.question().await;
        drop(peer);
    });

    assert_eq!(code, None);
}

#[tokio::test]
async fn close_and_drop_send_a_normal_close() {
    let (client, peer) = pair().await;
    let ((), code) = tokio::join!(client.close(), peer.closed());
    assert_eq!(code, Some(1000));

    let (client, peer) = pair().await;
    drop(client);
    assert_eq!(peer.closed().await, Some(1000));
}

#[tokio::test]
async fn a_message_can_have_one_mib() {
    let (mut client, mut peer) = pair().await;

    let asking = async {
        let result = client.ask("hello", |_| {}).await.unwrap();
        (result.text.len(), close_code(&mut client).await)
    };
    let answering = async {
        let (turn_id, _) = peer.question().await;
        let empty = ServerMessage::ReplyDelta {
            turn_id: turn_id.clone(),
            text: String::new(),
        };
        let largest = MIB - empty.encode().len();
        peer.piece(&turn_id, &"a".repeat(largest)).await;
        peer.done(&turn_id).await;

        let (turn_id, _) = peer.question().await;
        peer.piece(&turn_id, &"a".repeat(largest + 1)).await;
        (largest, peer.closed().await)
    };
    let both = async { tokio::join!(asking, answering) };
    let ((length, code), (largest, sent_code)) =
        timeout(Duration::from_secs(5), both).await.unwrap();

    assert_eq!(length, largest);
    // The code is the one that the server sends.
    assert_eq!(code, None);
    assert_eq!(sent_code, Some(1009));
}

/// The clock of this test jumps to the next timer when nothing else is left to do.
#[tokio::test(start_paused = true)]
async fn a_silent_server_ends_the_opening_after_10_s() {
    // The system accepts the connection, but nothing answers.
    let (_listener, url) = listen().await;
    let start = Instant::now();

    let result = ChatClient::connect(&url, "desk", "token").await;

    let error = result.err().unwrap();
    assert!(matches!(error, ChatError::OpenTimeout), "{error:?}");
    assert_eq!(start.elapsed().as_secs(), 10);
}

#[tokio::test]
async fn a_server_that_stops_answering_ends_the_reply_after_40_s() {
    let (mut client, mut peer) = pair().await;
    tokio::time::pause();
    let start = Instant::now();

    // The first ping is due 20 s after the connection. The peer does not read after the question, so it answers no ping.
    let waiting = async { tokio::join!(close_code(&mut client), peer.question()) };
    let (code, _) = timeout(Duration::from_secs(100), waiting).await.unwrap();

    assert_eq!(code, None);
    assert_eq!(start.elapsed().as_secs_f64().round(), 40.0);
}

#[tokio::test]
async fn an_idle_client_sends_and_answers_pings() {
    let (mut client, mut peer) = pair().await;
    tokio::time::pause();

    // One minute at the prompt.
    let mut pings = 0;
    let mut pongs = 0;
    let _ = timeout(Duration::from_secs(61), async {
        peer.0
            .send(Message::Ping(Bytes::from_static(b"server")))
            .await
            .unwrap();
        while let Some(Ok(message)) = peer.0.next().await {
            match message {
                Message::Ping(_) => pings += 1,
                Message::Pong(data) if data == "server" => pongs += 1,
                other => panic!("unexpected: {other:?}"),
            }
        }
        panic!("the client closed the connection");
    })
    .await;
    assert_eq!((pings, pongs), (3, 1));

    // The connection still works.
    let (result, ()) = tokio::join!(client.ask("hello", |_| {}), async {
        let (turn_id, _) = peer.question().await;
        peer.done(&turn_id).await;
    });
    assert_eq!(result.unwrap().error, None);
}
