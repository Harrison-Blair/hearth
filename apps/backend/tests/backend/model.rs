//! Failures of the model, retries, and time limits.

use std::time::{Duration, Instant, SystemTime};

use axum::Json;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use futures_util::{TryStreamExt, stream};
use hearth_backend::llm::{ChatMessage, LlmClient, LlmError};
use hearth_config::Environment;
use serde_json::json;
use tokio::time::timeout;

use crate::support::{
    Hearth, KEY, Model, failure, finish, load, no_chatgpt, piece, reply, settings, slowly, started,
    streamed, unavailable,
};

/// Asks the model without a server, with a limit of 1 s.
async fn ask(url: &str) -> Result<String, LlmError> {
    let folder = tempfile::tempdir().unwrap();
    let yaml = settings(url, folder.path(), "llm: {timeout_s: 1}\n");
    let (config, environment) = load(&yaml, folder.path());
    let client = LlmClient::new(&config, "fast", &environment, no_chatgpt()).unwrap();
    ask_client(&client).await
}

async fn ask_client(client: &LlmClient) -> Result<String, LlmError> {
    let messages = vec![ChatMessage::user("desk", "hi")];
    client.stream(messages).try_collect().await
}

/// Asks a model that fails twice in this way and then answers.
async fn ask_after(
    status: u16,
    headers: &'static [(&'static str, &'static str)],
) -> (Result<String, LlmError>, usize, Duration) {
    let model = Model::start(move |request| async move {
        if request.number <= 2 {
            failure(status, headers)
        } else {
            reply(&["recovered"])
        }
    })
    .await;
    let start = Instant::now();
    let result = ask(&model.url).await;
    (result, model.requests().len(), start.elapsed())
}

#[tokio::test]
async fn a_failure_gives_a_safe_error_and_the_next_turn_works() {
    let model = Model::start(|request| async move {
        if request.number == 1 {
            failure(400, &[])
        } else {
            reply(&["recovered"])
        }
    })
    .await;
    let hearth = Hearth::start(&model).await;
    let mut client = hearth.sign_in("desk").await;
    assert_eq!(client.ask("first", "first").await, Err(unavailable()));
    assert_eq!(client.ask("second", "second").await.unwrap(), "recovered");
    // The failed turn is not in the memory.
    let messages = &model.requests()[1]["messages"];
    assert_eq!(
        *messages,
        json!([{"role": "user", "content": "[desk] second"}])
    );

    let errors = hearth.log().of("llm_error");
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0]["device_id"], "desk");
    assert_eq!(errors[0]["turn_id"], "first");
    assert_eq!(errors[0]["error"], "Error code: 400");
    assert!(errors[0].get("traceback").is_none());
}

/// A model that shows the header with the key in its error.
async fn refusing_model() -> Model {
    Model::start(|request| async move {
        let header = request.headers["authorization"].to_str().unwrap();
        let message = format!("invalid authorization header: {header}");
        let body = json!({"error": {"message": message}});
        (StatusCode::UNAUTHORIZED, Json(body)).into_response()
    })
    .await
}

#[tokio::test]
async fn spaces_around_the_api_key_do_not_count() {
    let model = refusing_model().await;
    let folder = tempfile::tempdir().unwrap();
    let (config, _) = load(&settings(&model.url, folder.path(), ""), folder.path());
    let variables = [("STUB_KEY", format!(" {KEY}\t "))];
    let environment = Environment::with_variables(variables, &folder.path().join(".env")).unwrap();
    let client = LlmClient::new(&config, "fast", &environment, no_chatgpt()).unwrap();
    let error = ask_client(&client).await.unwrap_err();
    assert_eq!(
        error.detail,
        "Error code: 401 - invalid authorization header: Bearer [REDACTED]"
    );
}

#[tokio::test]
async fn an_error_never_shows_the_api_key() {
    let model = refusing_model().await;
    let hearth = Hearth::start(&model).await;
    let mut client = hearth.sign_in("desk").await;
    assert_eq!(client.ask("t1", "hi").await, Err(unavailable()));
    assert!(!hearth.log().text().contains(KEY));
    assert_eq!(
        hearth.log().of("llm_error")[0]["error"],
        "Error code: 401 - invalid authorization header: Bearer [REDACTED]"
    );
}

#[tokio::test]
async fn a_reply_without_an_end_is_an_error() {
    let model = Model::start(|request| async move {
        if request.number == 1 {
            started(vec![piece("partial")])
        } else {
            reply(&["recovered"])
        }
    })
    .await;
    let hearth = Hearth::start(&model).await;
    let mut client = hearth.sign_in("desk").await;
    assert_eq!(client.ask("truncated", "first").await, Err(unavailable()));
    assert_eq!(client.ask("next", "second").await.unwrap(), "recovered");
    // The partial answer is not in the memory.
    assert_eq!(
        model.requests()[1]["messages"],
        json!([{"role": "user", "content": "[desk] second"}])
    );
    assert_eq!(hearth.log().of("llm_error")[0]["turn_id"], "truncated");
    let replies = hearth.log().of("reply");
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["turn_id"], "next");
}

#[tokio::test]
async fn an_error_inside_a_reply_is_not_tried_again() {
    let model = Model::start(|_| async {
        let error = json!({"error": {"message": "overloaded", "code": 502}});
        started(vec![piece("partial"), format!("data: {error}\n\n")])
    })
    .await;
    let error = ask(&model.url).await.unwrap_err();
    assert!(error.detail.contains("overloaded"), "{}", error.detail);
    assert_eq!(model.requests().len(), 1);
}

#[tokio::test]
async fn a_short_failure_is_tried_again_two_times() {
    for status in [408, 409, 429, 500, 503] {
        let (result, requests, elapsed) = ask_after(status, &[]).await;
        assert_eq!(result.unwrap(), "recovered", "{status}");
        assert_eq!(requests, 3);
        // 0.5 s and 1 s, each up to a quarter shorter.
        assert!(elapsed >= Duration::from_millis(1125), "{elapsed:?}");
        assert!(elapsed < Duration::from_millis(2500), "{elapsed:?}");
    }
}

#[tokio::test]
async fn a_third_failure_is_the_error() {
    let model = Model::start(|_| async { failure(500, &[("retry-after-ms", "1")]) }).await;
    let error = ask(&model.url).await.unwrap_err();
    assert_eq!(error.detail, "Error code: 500");
    assert_eq!(model.requests().len(), 3);
}

/// Before the next try, only the headers of a failure count.
#[tokio::test]
async fn a_failure_whose_text_never_comes_is_tried_again_at_once() {
    let model = Model::start(|request| async move {
        if request.number <= 2 {
            let mut response = failure(503, &[("retry-after-ms", "1")]);
            *response.body_mut() = streamed(stream::pending()).into_body();
            response
        } else {
            reply(&["recovered"])
        }
    })
    .await;
    let start = Instant::now();
    assert_eq!(ask(&model.url).await.unwrap(), "recovered");
    // The limit for the text of one failure is 1 s.
    assert!(start.elapsed() < Duration::from_millis(900));
}

#[tokio::test]
async fn other_failures_are_not_tried_again() {
    for status in [400, 401, 403, 404, 422] {
        let (result, requests, _) = ask_after(status, &[]).await;
        assert_eq!(result.unwrap_err().detail, format!("Error code: {status}"));
        assert_eq!(requests, 1);
    }
}

/// The clock of this test jumps to the next timer when nothing else is left to do.
#[tokio::test(start_paused = true)]
async fn the_wait_is_as_long_as_the_model_asks() {
    let cases: [(&[_], _); 3] = [
        (&[("retry-after-ms", "20")], Duration::from_millis(20)),
        (&[("retry-after", "1.5")], Duration::from_millis(1500)),
        (&[("retry-after", "120")], Duration::from_secs(120)),
    ];
    for (headers, wait) in cases {
        let start = tokio::time::Instant::now();
        let (result, ..) = ask_after(429, headers).await;
        let elapsed = start.elapsed();
        assert_eq!(result.unwrap(), "recovered");
        // A timer has steps of 1 ms.
        let expected = 2 * wait..2 * wait + Duration::from_millis(10);
        assert!(expected.contains(&elapsed), "{elapsed:?} for {wait:?}");
    }
}

#[tokio::test]
async fn a_wait_of_more_than_120_seconds_is_the_error() {
    let (result, requests, _) = ask_after(429, &[("retry-after", "121")]).await;
    assert_eq!(result.unwrap_err().detail, "Error code: 429");
    assert_eq!(requests, 1);
}

#[tokio::test]
async fn the_wait_can_be_a_date() {
    let model = Model::start(|request| async move {
        let wait = Duration::from_secs(if request.number == 1 { 3 } else { 3600 });
        let date = httpdate::fmt_http_date(SystemTime::now() + wait);
        failure(503, &[("retry-after", &date)])
    })
    .await;
    let start = Instant::now();
    ask(&model.url).await.unwrap_err();
    assert_eq!(model.requests().len(), 2);
    assert!(start.elapsed() >= Duration::from_secs(2));
}

#[tokio::test]
async fn a_model_that_is_not_there_is_tried_again() {
    let start = Instant::now();
    // Port 9 of this computer has no server.
    let error = ask("http://127.0.0.1:9/v1").await.unwrap_err();
    assert!(start.elapsed() >= Duration::from_millis(1125));
    assert!(
        error.detail.contains("onnection refused"),
        "{}",
        error.detail
    );
}

#[tokio::test]
async fn a_model_that_does_not_answer_is_tried_again() {
    let model = Model::start(|request| async move {
        if request.number <= 2 {
            std::future::pending().await
        } else {
            reply(&["recovered"])
        }
    })
    .await;
    // Three times the limit of 1 s, and the waits between the tries.
    let result = timeout(Duration::from_secs(8), ask(&model.url)).await;
    assert_eq!(result.expect("there is a limit").unwrap(), "recovered");
}

#[tokio::test]
async fn a_long_reply_is_not_cut() {
    let model = Model::start(|_| async {
        let mut parts = vec![(300, piece("x")); 10];
        parts.push((0, finish()));
        slowly(parts)
    })
    .await;
    let start = Instant::now();
    assert_eq!(ask(&model.url).await.unwrap(), "x".repeat(10));
    assert!(start.elapsed() >= Duration::from_secs(3));
}

#[tokio::test]
async fn comments_of_the_model_count_as_life() {
    let model = Model::start(|_| async {
        let mut parts = vec![(300, ": still working\n\n".to_owned()); 10];
        parts.push((0, piece("done") + &finish()));
        slowly(parts)
    })
    .await;
    assert_eq!(ask(&model.url).await.unwrap(), "done");
}

#[tokio::test]
async fn a_silence_inside_a_reply_is_an_error() {
    let model = Model::start(|_| async {
        slowly(vec![
            (0, piece("partial")),
            (2000, piece("late") + &finish()),
        ])
    })
    .await;
    let start = Instant::now();
    let error = ask(&model.url).await.unwrap_err();
    assert!(start.elapsed() < Duration::from_millis(1900));
    assert!(error.detail.contains("nothing for 1s"), "{}", error.detail);
    assert_eq!(model.requests().len(), 1);
}

/// Network packets can end in the middle of a line or of a letter.
#[tokio::test]
async fn events_can_be_split_anywhere() {
    let model = Model::start(|_| async {
        let text = (piece("Grüße") + &finish()).replace('\n', "\r\n");
        let text = text.replace(r"\u", "u");
        let bytes: Vec<_> = text.into_bytes();
        let parts = bytes
            .into_iter()
            .map(|byte| Ok::<_, std::convert::Infallible>(axum::body::Bytes::from(vec![byte])));
        axum::body::Body::from_stream(futures_util::stream::iter(parts)).into_response()
    })
    .await;
    assert_eq!(ask(&model.url).await.unwrap(), "Grüße");
}

#[tokio::test]
async fn sign_in_data_in_the_url_is_used_but_not_logged() {
    let error = ask("http://user:url-password@127.0.0.1:9/v1").await;
    let detail = error.unwrap_err().detail;
    assert!(!detail.contains("url-password"), "{detail}");
}
