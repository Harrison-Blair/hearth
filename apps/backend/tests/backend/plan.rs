//! Replies through the ChatGPT plan.

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use futures_util::{StreamExt, stream};
use hearth_protocol::ServerMessage;
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio::time::sleep;

use crate::openai::{Computer, completed, delta, event, replying};
use crate::support::{Client, Hearth, Model, Request, started, streamed, unavailable, until};

const LIMIT: &str = "subscription_sharing_usage_limit_exceeded";

/// A signed-in server on the plan.
async fn start(computer: &Computer) -> Hearth {
    start_with(computer, ", reasoning_effort: low").await
}

async fn start_with(computer: &Computer, role: &str) -> Hearth {
    let folder = tempfile::tempdir().unwrap();
    let events = folder.path().join("events");
    let yaml = format!(
        "server: {{host: 127.0.0.1, port: 0}}\n\
         providers: {{chatgpt: {{type: chatgpt}}}}\n\
         roles: {{fast: {{provider: chatgpt, model: gpt-6.2-sol{role}}}}}\n\
         events: {{dir: '{}'}}\n\
         llm: {{timeout_s: 5}}\n",
        events.display()
    );
    Hearth::run(folder, &yaml, computer.chatgpt()).await
}

fn answer(computer: &Computer, reply: impl Fn(&Request) -> Response + Send + 'static) {
    computer.openai.answers().reply = Box::new(reply);
}

/// A failure before the reply, which asks for a short wait.
fn failure(status: u16, body: Value) -> Response {
    let headers = [("x-oai-request-id", "req_1"), ("retry-after-ms", "1")];
    (StatusCode::from_u16(status).unwrap(), headers, Json(body)).into_response()
}

fn token(request: &Request) -> &str {
    request.headers["authorization"].to_str().unwrap()
}

/// The code of the error that the chat gets.
async fn code(client: &mut Client) -> String {
    client.ask("t", "hi").await.unwrap_err().0
}

#[tokio::test]
async fn a_question_gets_a_reply_in_pieces() {
    let computer = Computer::signed_in().await;
    answer(&computer, |request| {
        assert_eq!(token(request), "Bearer access-1");
        replying(&["Boil ", "them."])
    });
    let hearth = start(&computer).await;
    let mut client = hearth.sign_in("desk").await;
    client.say("t1", "eggs?").await;
    for text in ["Boil ", "them."] {
        let (turn_id, text) = ("t1".into(), text.into());
        assert_eq!(
            client.receive().await,
            ServerMessage::ReplyDelta { turn_id, text }
        );
    }
    let turn_id = "t1".into();
    assert_eq!(client.receive().await, ServerMessage::ReplyDone { turn_id });
    client.ask("t2", "how long?").await.unwrap();

    let questions = computer.openai.questions();
    assert_eq!(
        questions[0],
        json!({
            "model": "gpt-6.2-sol",
            "input": [{"role": "user", "content": "[desk] eggs?"}],
            "store": false,
            "stream": true,
            "reasoning": {"effort": "low"},
        })
    );
    assert_eq!(
        questions[1]["input"],
        json!([
            {"role": "user", "content": "[desk] eggs?"},
            {"role": "assistant", "content": "Boil them."},
            {"role": "user", "content": "[desk] how long?"},
        ])
    );
}

#[tokio::test]
async fn the_model_chooses_the_effort_if_the_settings_do_not() {
    let computer = Computer::signed_in().await;
    let hearth = start_with(&computer, "").await;
    hearth.sign_in("desk").await.ask("t", "hi").await.unwrap();
    assert!(computer.openai.questions()[0].get("reasoning").is_none());
}

#[tokio::test]
async fn a_piece_reaches_the_chat_before_the_reply_is_complete() {
    let computer = Computer::signed_in().await;
    let received = Arc::new(Notify::new());
    let end = received.clone();
    answer(&computer, move |_| {
        let end = end.clone();
        let last = stream::once(async move {
            end.notified().await;
            completed()
        });
        streamed(stream::iter([delta("first")]).chain(last))
    });
    let hearth = start(&computer).await;
    let mut client = hearth.sign_in("desk").await;
    client.say("t", "hi").await;
    let (turn_id, text) = ("t".into(), "first".into());
    let piece = ServerMessage::ReplyDelta { turn_id, text };
    assert_eq!(client.receive().await, piece);
    received.notify_one();
    let turn_id = "t".into();
    assert_eq!(client.receive().await, ServerMessage::ReplyDone { turn_id });
}

#[tokio::test]
async fn the_reply_ends_with_its_last_event() {
    let computer = Computer::signed_in().await;
    answer(&computer, |_| {
        let reply = stream::iter([delta("all"), completed()]);
        // OpenAI can keep the connection open.
        streamed(reply.chain(stream::once(async {
            sleep(Duration::from_secs(60)).await;
            String::new()
        })))
    });
    let hearth = start(&computer).await;
    let reply = hearth.sign_in("desk").await.ask("t", "hi").await;
    assert_eq!(reply.unwrap(), "all");
}

#[tokio::test]
async fn a_reply_without_its_last_event_is_an_error_and_not_in_the_memory() {
    let limit = json!({"type": "response.failed", "response": {"error": {"code": LIMIT}}});
    let details = json!({"incomplete_details": {"reason": "content_filter"}});
    let incomplete = json!({"type": "response.incomplete", "response": details});
    for (end, expected) in [
        (String::new(), "llm_unavailable"),
        (event(&limit), "allowance_used_up"),
        (event(&incomplete), "llm_unavailable"),
    ] {
        let computer = Computer::signed_in().await;
        answer(&computer, move |request| match request.number {
            1 => started(vec![delta("partial"), end.clone()]),
            _ => replying(&["ok"]),
        });
        let hearth = start(&computer).await;
        let mut client = hearth.sign_in("desk").await;
        assert_eq!(code(&mut client).await, expected);
        // A reply that has started is not asked for again.
        assert_eq!(computer.openai.questions().len(), 1);
        client.ask("next", "second").await.unwrap();
        let input = &computer.openai.questions()[1]["input"];
        assert_eq!(
            *input,
            json!([{"role": "user", "content": "[desk] second"}])
        );
        assert_eq!(hearth.log().of("reply").len(), 1);
    }
}

/// Each code in the documentation of OpenAI, with its status there.
#[tokio::test]
async fn each_failure_of_openai_has_its_message() {
    let refused = "chatgpt_refused";
    let cases = [
        (403, "subscription_sharing_user_not_eligible", refused, 1),
        (429, LIMIT, "allowance_used_up", 1),
        (
            503,
            "subscription_sharing_usage_unavailable",
            "llm_unavailable",
            3,
        ),
        (
            400,
            "subscription_sharing_unsupported_capability",
            refused,
            1,
        ),
        (403, "subscription_sharing_route_not_supported", refused, 1),
        // Once more with a new token.
        (401, "subscription_sharing_invalid_user", refused, 2),
        (403, "chatpass_v2_scope_not_authorized", refused, 1),
        (403, "chatpass_v2_invalid_authorization_context", refused, 1),
        (
            503,
            "subscription_sharing_user_unavailable",
            "llm_unavailable",
            3,
        ),
    ];
    for (status, error, expected, requests) in cases {
        let body = json!({"error": {"code": error, "param": "model", "message": "secret"}});
        let computer = Computer::signed_in().await;
        let hearth = start(&computer).await;
        let mut client = hearth.sign_in("desk").await;

        let before = body.clone();
        answer(&computer, move |_| failure(status, before.clone()));
        assert_eq!(code(&mut client).await, expected, "{error}");
        assert_eq!(computer.openai.questions().len(), requests, "{error}");

        let failed = json!({"type": "response.failed", "response": body});
        let error_event =
            json!({"type": "error", "code": error, "param": "model", "message": "secret"});
        for inside in [failed, error_event] {
            answer(&computer, move |_| {
                started(vec![delta("partial"), event(&inside)])
            });
            assert_eq!(code(&mut client).await, expected, "{error}");
        }
        assert_eq!(computer.openai.questions().len(), requests + 2, "{error}");

        let details = hearth.log().of("llm_error");
        let detail = format!("Error code: {status} - {error} - model - req_1");
        assert_eq!(details[0]["error"], detail);
        let detail = format!("error during the reply - {error} - model");
        assert_eq!(details[1]["error"], detail);
        assert_eq!(details[2]["error"], detail);
    }
}

#[tokio::test]
async fn a_failure_without_a_code_counts_by_its_status() {
    let detail = json!({"detail": "not in this region"});
    for (status, expected, requests) in [
        (400, "chatgpt_refused", 1),
        // Once more with a new token.
        (401, "chatgpt_refused", 2),
        (403, "chatgpt_refused", 1),
        // Only a busy server, not a used-up allowance.
        (429, "llm_unavailable", 3),
        (503, "llm_unavailable", 3),
    ] {
        let computer = Computer::signed_in().await;
        let body = detail.clone();
        answer(&computer, move |_| failure(status, body.clone()));
        let hearth = start(&computer).await;
        let mut client = hearth.sign_in("desk").await;
        assert_eq!(code(&mut client).await, expected, "{status}");
        assert_eq!(computer.openai.questions().len(), requests, "{status}");
        let detail = format!("Error code: {status} - not in this region - req_1");
        assert_eq!(hearth.log().of("llm_error")[0]["error"], detail);
    }
}

#[tokio::test]
async fn four_failures_have_four_messages_that_say_what_to_do() {
    let computer = Computer::signed_in().await;
    let hearth = start(&computer).await;
    let mut client = hearth.sign_in("desk").await;
    let mut messages = Vec::new();
    // Only the last question needs a new token.
    let revoked = json!({"error": "invalid_grant"});
    computer.openai.answers().refusal = Some((400, revoked));
    for (status, error) in [(429, LIMIT), (403, ""), (503, ""), (401, "")] {
        let body = json!({"error": {"code": error}});
        answer(&computer, move |_| failure(status, body.clone()));
        messages.push(client.ask("t", "hi").await.unwrap_err());
    }
    let limit = "The ChatGPT allowance for hearth is used up.\n\
                 See https://chatgpt.com/settings/usage";
    assert_eq!(messages[0], ("allowance_used_up".into(), limit.into()));
    assert_eq!(messages[1].0, "chatgpt_refused");
    assert!(messages[1].1.contains("choose another provider"));
    assert!(!messages[1].1.contains("sign-in"), "{}", messages[1].1);
    assert_eq!(messages[2], unavailable());
    assert_eq!(messages[3].0, "sign_in_ended");
    assert!(messages[3].1.contains("Run 'hearth-backend sign-in'"));
}

/// Only the token address can end the sign-in.
#[tokio::test]
async fn a_refused_question_does_not_end_the_sign_in() {
    let computer = Computer::signed_in().await;
    let hearth = start(&computer).await;
    let mut client = hearth.sign_in("desk").await;
    let body = json!({"error": {"code": "token_expired"}});
    answer(&computer, move |_| failure(401, body.clone()));
    assert_eq!(code(&mut client).await, "chatgpt_refused");
    assert_eq!(computer.openai.renewals().len(), 1);
    assert_eq!(computer.openai.questions().len(), 2);
    answer(&computer, |_| replying(&["back"]));
    assert_eq!(client.ask("t", "hi").await.unwrap(), "back");
}

/// Puts another token into the sign-in file, as a renewal or a new sign-in does.
fn replace_token(path: &Path, token: &str) {
    let mut file: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    file["access"]["access_token"] = token.into();
    fs::write(path, file.to_string()).unwrap();
}

/// Another question renews the token, and then the user removes the access in ChatGPT.
#[tokio::test]
async fn a_question_with_an_older_token_notices_the_end_of_the_sign_in() {
    let computer = Computer::signed_in().await;
    let revoked = json!({"error": "invalid_grant"});
    computer.openai.answers().refusal = Some((400, revoked));
    let path = computer.path();
    answer(&computer, move |request| {
        if request.number == 1 {
            replace_token(&path, "access-2");
        }
        failure(401, json!({}))
    });
    let hearth = start(&computer).await;
    let mut client = hearth.sign_in("desk").await;
    assert_eq!(code(&mut client).await, "sign_in_ended");
    assert_eq!(computer.openai.questions().len(), 2);
    assert_eq!(computer.openai.renewals().len(), 1);
    assert_eq!(computer.file()["access"]["state"], "ended");
}

#[tokio::test]
async fn a_question_ends_when_others_replace_each_refused_token() {
    let computer = Computer::signed_in().await;
    let path = computer.path();
    answer(&computer, move |request| {
        replace_token(&path, &format!("other-{}", request.number));
        failure(401, json!({}))
    });
    let hearth = start(&computer).await;
    let mut client = hearth.sign_in("desk").await;
    assert_eq!(code(&mut client).await, "chatgpt_refused");
    assert_eq!(computer.openai.questions().len(), 3);
}

/// A busy server that asks for a wait of half a second.
fn busy() -> Response {
    let mut response = failure(503, json!({}));
    let wait = "500".parse().unwrap();
    response.headers_mut().insert("retry-after-ms", wait);
    response
}

#[tokio::test]
async fn a_question_is_not_sent_again_after_the_end_of_the_sign_in() {
    let computer = Computer::signed_in().await;
    answer(&computer, |request| match request.number {
        1 => busy(),
        _ => failure(401, json!({})),
    });
    let hearth = start(&computer).await;
    let mut waiting = hearth.sign_in("desk").await;
    let mut other = hearth.sign_in("kitchen").await;
    waiting.say("t", "hi").await;
    until(|| computer.openai.questions().len() == 1).await;
    let revoked = json!({"error": "invalid_grant"});
    computer.openai.answers().refusal = Some((400, revoked));
    assert_eq!(code(&mut other).await, "sign_in_ended");
    assert_eq!(waiting.outcome("t").await.unwrap_err().0, "sign_in_ended");
    assert_eq!(computer.openai.questions().len(), 2);
}

#[tokio::test]
async fn a_question_is_sent_again_with_the_token_of_a_new_sign_in() {
    let computer = Computer::signed_in().await;
    answer(&computer, |request| match token(request) {
        "Bearer access-1" => busy(),
        _ => replying(&["ok"]),
    });
    let hearth = start(&computer).await;
    let mut client = hearth.sign_in("desk").await;
    client.say("t", "hi").await;
    until(|| computer.openai.questions().len() == 1).await;
    computer.sign_in().await.unwrap();
    assert_eq!(client.outcome("t").await.unwrap(), "ok");
    assert_eq!(computer.openai.questions().len(), 2);
}

#[tokio::test]
async fn a_used_up_allowance_is_asked_once_for_each_question() {
    let computer = Computer::signed_in().await;
    answer(&computer, |request| match request.number {
        1 | 2 => failure(429, json!({"error": {"code": LIMIT}})),
        _ => replying(&["back"]),
    });
    let hearth = start(&computer).await;
    let mut client = hearth.sign_in("desk").await;
    for requests in 1..=2 {
        assert_eq!(code(&mut client).await, "allowance_used_up");
        assert_eq!(computer.openai.questions().len(), requests);
    }
    assert_eq!(client.ask("t", "hi").await.unwrap(), "back");
}

#[tokio::test]
async fn a_refused_token_is_renewed_once() {
    let computer = Computer::signed_in().await;
    answer(&computer, |request| match token(request) {
        "Bearer access-1" => failure(401, json!({"detail": "expired"})),
        _ => replying(&["ok"]),
    });
    let hearth = start(&computer).await;
    let mut client = hearth.sign_in("desk").await;
    for _ in 0..2 {
        assert_eq!(client.ask("t", "hi").await.unwrap(), "ok");
    }
    assert_eq!(computer.openai.renewals().len(), 1);
    assert_eq!(computer.openai.questions().len(), 3);
}

#[tokio::test]
async fn an_ended_sign_in_says_so_until_the_next_one_without_a_restart() {
    let computer = Computer::new().await;
    computer.openai.answers().expires_in = 30;
    computer.sign_in().await.unwrap();
    let hearth = start(&computer).await;
    let mut client = hearth.sign_in("desk").await;
    let revoked = json!({"error": "invalid_grant"});
    computer.openai.answers().refusal = Some((400, revoked));
    assert_eq!(code(&mut client).await, "sign_in_ended");
    assert_eq!(code(&mut client).await, "sign_in_ended");
    assert!(computer.openai.questions().is_empty());

    computer.openai.answers().refusal = None;
    computer.openai.answers().expires_in = 3600;
    computer.sign_in().await.unwrap();
    assert_eq!(client.ask("t", "hi").await.unwrap(), "ok");
}

#[tokio::test]
async fn a_chat_that_closes_during_a_renewal_does_not_lose_the_sign_in() {
    let computer = Computer::new().await;
    computer.openai.answers().expires_in = 30;
    computer.sign_in().await.unwrap();
    computer.openai.answers().expires_in = 3600;
    computer.openai.answers().renewal_time = Duration::from_millis(300);
    let hearth = start(&computer).await;
    let mut client = hearth.sign_in("desk").await;
    client.say("t", "hi").await;
    until(|| !computer.openai.renewals().is_empty()).await;
    drop(client);
    hearth.log().wait_for("disconnected", 1).await;
    assert_eq!(computer.file()["access"]["access_token"], "access-1");
    until(|| computer.file()["access"]["access_token"] == "access-2").await;
    assert!(computer.openai.questions().is_empty());
}

/// An OpenAI that shows the tokens in each text that hearth logs.
#[tokio::test]
async fn no_token_is_in_the_log_or_in_a_message() {
    let computer = Computer::signed_in().await;
    let hearth = start(&computer).await;
    let mut client = hearth.sign_in("desk").await;
    let mut shown = String::new();
    // The first question uses two tokens, because its first failure causes a renewal.
    answer(&computer, |_| {
        failure(401, json!({"detail": "access-1, then access-2"}))
    });
    shown += &client.ask("t", "hi").await.unwrap_err().1;
    let first = "Error code: 401 - [REDACTED], then [REDACTED] - req_1";
    assert_eq!(hearth.log().of("llm_error")[0]["error"], first);

    let echo = |request: &Request| {
        let token = token(request);
        json!({"message": token, "code": token, "param": token})
    };
    for status in [400, 403, 429, 500] {
        answer(&computer, move |request| {
            let body = json!({"error": echo(request), "detail": token(request)});
            failure(status, body)
        });
        shown += &client.ask("t", "hi").await.unwrap_err().1;
    }
    for kind in ["response.failed", "response.incomplete", "error"] {
        answer(&computer, move |request| {
            let mut inside = echo(request);
            inside["type"] = kind.into();
            let details = json!({"reason": token(request)});
            inside["response"] = json!({"error": echo(request), "incomplete_details": details});
            started(vec![event(&inside)])
        });
        shown += &client.ask("t", "hi").await.unwrap_err().1;
    }
    let error = json!({"code": "refresh_token_reused", "param": "refresh-2"});
    let refusal = json!({"error": error, "detail": "refresh-2"});
    computer.openai.answers().refusal = Some((401, refusal));
    answer(&computer, |_| failure(401, json!({})));
    shown += &client.ask("t", "hi").await.unwrap_err().1;

    assert_eq!(computer.openai.renewals().len(), 2);
    let details = hearth.log().of("llm_error");
    assert_eq!(details.len(), 9);
    for detail in details {
        let detail = detail["error"].as_str().unwrap();
        assert!(detail.contains("[REDACTED]"), "{detail}");
    }
    shown += &hearth.log().text();
    for token in ["access-", "refresh-"] {
        assert!(!shown.contains(token), "{shown}");
    }
}

#[tokio::test]
async fn a_token_that_a_question_takes_after_a_wait_is_not_in_the_log() {
    let computer = Computer::signed_in().await;
    answer(&computer, |request| match token(request) {
        "Bearer access-1" => busy(),
        other => failure(403, json!({"detail": other})),
    });
    let hearth = start(&computer).await;
    let mut client = hearth.sign_in("desk").await;
    client.say("t", "hi").await;
    until(|| computer.openai.questions().len() == 1).await;
    computer.sign_in().await.unwrap();
    assert_eq!(client.outcome("t").await.unwrap_err().0, "chatgpt_refused");
    let expected = "Error code: 403 - Bearer [REDACTED] - req_1";
    assert_eq!(hearth.log().of("llm_error")[0]["error"], expected);
}

/// The user allowed the way to OpenAI, not to another computer.
#[tokio::test]
async fn a_question_does_not_follow_a_redirect() {
    let computer = Computer::signed_in().await;
    let other = Model::replying(&["from another computer"]).await;
    let location = format!("{}/chat/completions", other.url);
    answer(&computer, move |_| {
        let headers = [("location", location.clone())];
        (StatusCode::TEMPORARY_REDIRECT, headers).into_response()
    });
    let hearth = start(&computer).await;
    let mut client = hearth.sign_in("desk").await;
    assert_eq!(code(&mut client).await, "llm_unavailable");
    assert!(other.requests().is_empty());
    assert_eq!(hearth.log().of("llm_error")[0]["error"], "Error code: 307");
}
