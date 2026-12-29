//! The expected JSON is what the Python version of hearth sends.

use hearth_protocol::*;

fn text(value: &str) -> String {
    value.to_owned()
}

#[test]
fn version_close_codes_and_reasons_are_stable() {
    assert_eq!(PROTOCOL_VERSION, 1);
    assert_eq!(CLOSE_BAD_MESSAGE, 4400);
    assert_eq!(CLOSE_UNAUTHORIZED, 4401);
    assert_eq!(REASON_EXPECTED_HELLO, "expected hello");
    assert_eq!(REASON_UNSUPPORTED_VERSION, "unsupported protocol version");
    assert_eq!(REASON_AUTHENTICATION_FAILED, "authentication failed");
}

#[test]
fn client_messages_have_the_wire_format_of_python() {
    let cases = [
        (
            ClientMessage::Hello {
                device_id: text("desk"),
                token: text("secret"),
                protocol_version: 1,
            },
            r#"{"type":"hello","device_id":"desk","token":"secret","protocol_version":1}"#,
        ),
        (
            ClientMessage::UserText {
                turn_id: text("t1"),
                text: text("Grüße \"you\"\n🙂"),
            },
            r#"{"type":"user_text","turn_id":"t1","text":"Grüße \"you\"\n🙂"}"#,
        ),
    ];
    for (message, json) in cases {
        assert_eq!(message.encode(), json);
        assert_eq!(ClientMessage::decode(json), Ok(message));
    }
}

#[test]
fn server_messages_have_the_wire_format_of_python() {
    let cases = [
        (
            ServerMessage::ReplyDelta {
                turn_id: text("t1"),
                text: text("hel"),
            },
            r#"{"type":"reply_delta","turn_id":"t1","text":"hel"}"#,
        ),
        (
            ServerMessage::ReplyDone {
                turn_id: text("t1"),
            },
            r#"{"type":"reply_done","turn_id":"t1"}"#,
        ),
        (
            ServerMessage::Error {
                turn_id: Some(text("t1")),
                code: text("llm_unavailable"),
                message: text("try later"),
            },
            r#"{"type":"error","turn_id":"t1","code":"llm_unavailable","message":"try later"}"#,
        ),
        (
            ServerMessage::Error {
                turn_id: None,
                code: text("bad_message"),
                message: text("malformed"),
            },
            r#"{"type":"error","turn_id":null,"code":"bad_message","message":"malformed"}"#,
        ),
    ];
    for (message, json) in cases {
        assert_eq!(message.encode(), json);
        assert_eq!(ServerMessage::decode(json), Ok(message));
    }
}

#[test]
fn a_binary_frame_is_decoded_like_a_text_frame() {
    let frame: &[u8] = br#"{"type":"user_text","turn_id":"t1","text":"hi"}"#;
    let expected = ClientMessage::UserText {
        turn_id: text("t1"),
        text: text("hi"),
    };
    assert_eq!(ClientMessage::decode(frame), Ok(expected));
    assert_eq!(ClientMessage::decode(b"\xff\xfe"), Err(DecodeError));
}

#[test]
fn invalid_client_frames_are_rejected() {
    for frame in [
        "not json",
        "",
        "null",
        r#"["user_text","t1","hi"]"#,
        r#"{"type":"user_text","turn_id":"t1","text":"hi"} {}"#,
        // A message of the other direction, an unknown type, no type.
        r#"{"type":"reply_done","turn_id":"t1"}"#,
        r#"{"type":"unknown","turn_id":"t1"}"#,
        r#"{"turn_id":"t1","text":"hi"}"#,
        // An unknown field, a missing field, wrong types.
        r#"{"type":"user_text","turn_id":"t1","text":"hi","extra":true}"#,
        r#"{"type":"user_text","turn_id":"t1"}"#,
        r#"{"type":"user_text","turn_id":1,"text":"hi"}"#,
        r#"{"type":"user_text","turn_id":"t1","text":null}"#,
        r#"{"type":"hello","device_id":"desk","token":"t","protocol_version":"one"}"#,
        r#"{"type":"hello","device_id":"desk","token":"t","protocol_version":1.5}"#,
    ] {
        assert_eq!(ClientMessage::decode(frame), Err(DecodeError), "{frame}");
    }
}

#[test]
fn invalid_server_frames_are_rejected() {
    for frame in [
        r#"{"type":"user_text","turn_id":"t1","text":"hi"}"#,
        r#"{"type":"reply_done","turn_id":"t1","extra":true}"#,
        r#"{"type":"reply_done","turn_id":null}"#,
        r#"{"type":"error","code":"bad_message","message":"no turn_id field"}"#,
    ] {
        assert_eq!(ServerMessage::decode(frame), Err(DecodeError), "{frame}");
    }
}
