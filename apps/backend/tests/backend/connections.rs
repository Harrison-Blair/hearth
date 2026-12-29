//! Sign-in, limits, and the end of a connection.

use std::fs;
use std::time::Duration;

use hearth_protocol::{PROTOCOL_VERSION, ServerMessage};
use serde_json::Value;
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::time::{self, Instant, sleep};
use tokio_tungstenite::tungstenite::Message;

use crate::support::{Client, Hearth, Model};

/// The close code after this first message of the client `desk`.
async fn first_message(message: impl Fn(&str) -> String) -> (u16, Hearth) {
    let hearth = Hearth::start(&Model::replying(&["unused"]).await).await;
    let token = hearth.devices().add("desk").unwrap();
    let mut client = Client::connect(&hearth.url()).await;
    client.send(message(&token)).await;
    (client.close_code().await, hearth)
}

fn hello(device_id: &str, token: &str, version: i64) -> String {
    format!(
        r#"{{"type":"hello","device_id":"{device_id}","token":"{token}","protocol_version":{version}}}"#
    )
}

#[tokio::test]
async fn a_wrong_token_is_rejected_and_logged_without_the_token() {
    let (code, hearth) = first_message(|_| hello("desk", "super-secret-token", 1)).await;
    assert_eq!(code, 4401);
    let records = hearth.log().records();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["event"], "auth_rejected");
    assert_eq!(records[0]["device_id"], "desk");
    assert_eq!(records[0]["reason"], "invalid_credentials");
    assert!(!hearth.log().text().contains("super-secret-token"));
}

/// The name can be a token in the wrong place, also one that was not copied completely.
#[tokio::test]
async fn an_unknown_device_is_rejected_and_logged_without_its_name() {
    let hearth = Hearth::start(&Model::replying(&["unused"]).await).await;
    let token = hearth.devices().add("desk").unwrap();
    let check = async |name: &str| {
        for (version, code, reason) in [
            (PROTOCOL_VERSION, 4401, "invalid_credentials"),
            (PROTOCOL_VERSION + 1, 4400, "protocol_version"),
        ] {
            let mut client = Client::connect(&hearth.url()).await;
            client.send(hello(name, &token, version)).await;
            assert_eq!(client.close_code().await, code);
            let record = hearth.log().records().pop().unwrap();
            assert_eq!(record["event"], "auth_rejected");
            assert_eq!(record["reason"], reason);
            assert_eq!(record.get("device_id"), Some(&Value::Null));
        }
        assert!(!hearth.log().text().contains(name));
    };
    check(&token).await;
    check(&token[..token.len() - 1]).await;

    // A damaged registry cannot confirm any name.
    fs::write(hearth.folder.path().join("devices.yaml"), "- desk\n").unwrap();
    check(&token).await;
    check("desk").await;
    assert_eq!(hearth.log().records().len(), 8);
}

#[tokio::test]
async fn another_protocol_version_is_rejected() {
    let (code, hearth) = first_message(|token| hello("desk", token, PROTOCOL_VERSION + 1)).await;
    assert_eq!(code, 4400);
    let records = hearth.log().records();
    assert_eq!(records[0]["device_id"], "desk");
    assert_eq!(records[0]["reason"], "protocol_version");
}

#[tokio::test]
async fn a_first_message_that_is_not_a_hello_is_rejected() {
    let text = r#"{"type":"user_text","turn_id":"t1","text":"hi"}"#;
    let cases = [
        (text, "expected hello"),
        ("not json", "malformed"),
        (r#"{"type":"hello"}"#, "malformed"),
    ];
    for (message, reason) in cases {
        let (code, hearth) = first_message(|_| message.into()).await;
        assert_eq!(code, 4400, "{message}");
        let records = hearth.log().records();
        assert_eq!(records[0]["reason"], reason);
        assert!(records[0]["device_id"].is_null());
    }
}

#[tokio::test]
async fn text_and_binary_frames_both_work() {
    let hearth = Hearth::start(&Model::replying(&["ok"]).await).await;
    let token = hearth.devices().add("desk").unwrap();
    let mut client = Client::connect(&hearth.url()).await;
    client.send(hello("desk", &token, 1).into_bytes()).await;
    assert_eq!(client.ask("t1", "hi").await.unwrap(), "ok");
    let question = r#"{"type":"user_text","turn_id":"t2","text":"hi"}"#;
    client.send(question.as_bytes().to_vec()).await;
    assert_eq!(client.outcome("t2").await.unwrap(), "ok");
}

#[tokio::test]
async fn a_bad_message_gives_an_error_and_the_connection_stays() {
    let hearth = Hearth::start(&Model::replying(&["ok"]).await).await;
    let mut client = hearth.sign_in("desk").await;
    let cases = [
        ("not json".to_owned(), "Malformed message."),
        (hello("desk", "t", 1), "Unexpected message."),
    ];
    for (frame, message) in cases {
        client.send(frame).await;
        let expected = ServerMessage::Error {
            turn_id: None,
            code: "bad_message".into(),
            message: message.into(),
        };
        assert_eq!(client.receive().await, expected);
    }
    assert_eq!(client.ask("t1", "hi").await.unwrap(), "ok");
}

/// A valid message with exactly this many bytes.
fn message_of(size: usize) -> String {
    let empty = r#"{"type":"user_text","turn_id":"t1","text":""}"#;
    empty.replace(r#""""#, &format!("\"{}\"", "x".repeat(size - empty.len())))
}

#[tokio::test]
async fn a_message_can_have_1_mib_but_not_more() {
    let hearth = Hearth::start(&Model::replying(&["ok"]).await).await;
    let mut client = hearth.sign_in("desk").await;
    client.send(message_of(1 << 20)).await;
    assert_eq!(client.outcome("t1").await.unwrap(), "ok");
    client.send(message_of((1 << 20) + 1)).await;
    assert_eq!(client.close_code().await, 1009);
    hearth.log().wait_for("disconnected", 1).await;
}

#[tokio::test]
async fn a_client_that_stops_answering_is_disconnected() {
    let hearth = Hearth::start(&Model::replying(&["ok"]).await).await;
    let mut client = hearth.sign_in("desk").await;
    client.ask("t1", "hi").await.unwrap();

    // From here the clock jumps to the next timer whenever nothing else happens.
    time::pause();
    let start = Instant::now();
    hearth.log().wait_for("disconnected", 1).await;
    let elapsed = start.elapsed().as_secs();
    assert!((38..=41).contains(&elapsed), "after {elapsed} s");
    assert_eq!(client.close_code().await, 1011);
}

#[tokio::test]
async fn an_idle_client_that_answers_pings_stays_connected() {
    let hearth = Hearth::start(&Model::replying(&["ok"]).await).await;
    let mut client = hearth.sign_in("desk").await;
    client.ask("t1", "hi").await.unwrap();

    time::pause();
    let mut pings = 0;
    while pings < 5 {
        // The library answers a ping at the next read.
        if let Message::Ping(_) = futures_util::StreamExt::next(&mut client.0)
            .await
            .unwrap()
            .unwrap()
        {
            pings += 1;
        }
    }
    time::resume();
    assert_eq!(client.ask("t2", "hi").await.unwrap(), "ok");
    assert!(hearth.log().of("disconnected").is_empty());
}

#[tokio::test]
async fn a_connection_without_a_handshake_ends_after_10_seconds() {
    let hearth = Hearth::start(&Model::replying(&["ok"]).await).await;
    let mut socket = TcpStream::connect(hearth.server.address()).await.unwrap();
    sleep(Duration::from_millis(50)).await;
    time::pause();
    let start = Instant::now();
    assert_eq!(socket.read(&mut [0; 1]).await.unwrap(), 0);
    let elapsed = start.elapsed().as_secs();
    assert!((9..=11).contains(&elapsed), "after {elapsed} s");
}

#[tokio::test]
async fn an_ipv6_address_does_not_accept_ipv4() {
    let model = Model::replying(&["ok"]).await;
    let hearth = Hearth::with_settings(&model, "server: {host: '::', port: 0}\n").await;
    let port = hearth.server.address().port();
    assert!(TcpStream::connect(("::1", port)).await.is_ok());
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
}

#[tokio::test]
async fn a_stop_ends_each_connection_with_code_1001() {
    let hearth = Hearth::start(&Model::replying(&["ok"]).await).await;
    let mut desk = hearth.sign_in("desk").await;
    let mut kitchen = hearth.sign_in("kitchen").await;
    let log = hearth.log();
    log.wait_for("connected", 2).await;
    let address = hearth.server.address();
    let (desk, kitchen, ()) = tokio::join!(
        desk.close_code(),
        kitchen.close_code(),
        hearth.server.stop()
    );
    assert_eq!((desk, kitchen), (1001, 1001));
    assert_eq!(log.of("disconnected").len(), 2);
    assert!(TcpStream::connect(address).await.is_err());
}
