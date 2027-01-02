//! Failures of the model, retries, and time limits.

use std::time::{Duration, Instant, SystemTime};

use axum::Json;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use hearth_chat::config::ChatConfig;
use hearth_chat::history::History;
use hearth_chat::llm::LlmClient;
use hearth_config::Environment;
use serde_json::json;
use tokio::time::{sleep, timeout};

use crate::support::{
    self, KEY, Model, command, failure, finish, folder, piece, reply, run, settings, slowly,
    started,
};

/// Asks the model in this process, with a limit of 1 s and with this API key.
async fn ask_with_key(url: &str, key: &str) -> Result<String, String> {
    let folder = folder(&format!(
        "{}timeout_s: 1\napi_key_env: STUB_KEY\n",
        settings(url)
    ));
    let environment = Environment::with_variables([("STUB_KEY", key)], &folder.path().join(".env"));
    let path = folder.path().join("config/chat.yaml");
    let config = ChatConfig::load(&path, &environment.unwrap()).unwrap();
    let client = LlmClient::new(config).unwrap();
    let messages = History::default().messages("hi");
    let answer = client.ask(&messages, |_| {}).await;
    answer.map(|answer| answer.text)
}

async fn ask(url: &str) -> Result<String, String> {
    ask_with_key(url, KEY).await
}

/// Lets a test fail if the chat waits much longer than it should.
async fn soon<T>(result: impl Future<Output = T>) -> T {
    let result = timeout(Duration::from_secs(10), result).await;
    result.expect("the chat still waits")
}

/// Asks a model that fails twice in this way and then answers.
async fn ask_after(
    status: u16,
    headers: &'static [(&'static str, &'static str)],
) -> (Result<String, String>, usize, Duration) {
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
async fn a_failure_shows_its_cause_and_the_next_question_works() {
    let model = Model::start(|request| async move {
        if request.number == 1 {
            let body = json!({"error": {"message": "model 'gemma5' not found"}});
            (StatusCode::NOT_FOUND, Json(body)).into_response()
        } else {
            reply(&["recovered"])
        }
    })
    .await;
    let folder = folder(&settings(&model.url));
    let result = run(&mut command(folder.path()), "first\nsecond\n").await;
    let errors = "error [llm_unavailable]: The assistant is unavailable. Try again.\n  \
                  Error code: 404 - model 'gemma5' not found\n";
    let output = "> \n> recovered\n> ";
    assert_eq!(result, (Some(0), output.into(), errors.into()));
    // The failed question is not in the memory.
    assert_eq!(
        model.requests()[1]["messages"],
        json!([{"role": "user", "content": "second"}])
    );
}

/// A model that quotes its credentials and this text in its error, with `gap` after each
/// 10 characters.
async fn refusing_model(text: &'static str, gap: &'static str) -> Model {
    Model::start(move |request| async move {
        let headers = request.headers.get_all("authorization").iter();
        let mut words: Vec<&str> = headers
            .flat_map(|header| header.to_str().unwrap().split(' '))
            .collect();
        words.push(text);
        let wrapped = words.iter().map(|word| {
            let letters: Vec<char> = word.chars().collect();
            let lines: Vec<String> = letters.chunks(10).map(String::from_iter).collect();
            lines.join(gap)
        });
        let message = format!("refused: {}", wrapped.collect::<Vec<_>>().join(", "));
        let body = json!({"error": {"message": message}});
        (StatusCode::UNAUTHORIZED, Json(body)).into_response()
    })
    .await
}

const GAPS: [&str; 4] = ["", " ", "\n", "\r\n\t"];

#[tokio::test]
async fn spaces_around_the_api_key_do_not_count() {
    let model = refusing_model("", "").await;
    let error = ask_with_key(&model.url, &format!(" {KEY}\t ")).await;
    assert_eq!(model.credentials(), [format!("Bearer {KEY}")]);
    assert_eq!(
        error.unwrap_err(),
        "Error code: 401 - refused: Bearer, [REDACTED], "
    );
}

#[tokio::test]
async fn an_error_never_shows_the_api_key() {
    for gap in GAPS {
        let model = refusing_model("", gap).await;
        let folder = folder(&format!("{}api_key_env: STUB_KEY\n", settings(&model.url)));
        let mut chat = command(folder.path());
        let (code, output, errors) = run(chat.env("STUB_KEY", KEY), "hi\n").await;
        assert_eq!((code, output.as_str()), (Some(0), "> \n> "));
        assert_eq!(model.credentials(), [format!("Bearer {KEY}")]);
        assert_eq!(
            errors,
            "error [llm_unavailable]: The assistant is unavailable. Try again.\n  \
             Error code: 401 - refused: Bearer, [REDACTED],\n",
            "{gap:?}"
        );
    }
}

/// The user name and the password of this URL are `user` and `pä ss+wörd&1=@%2`.
fn with_sign_in(url: &str) -> String {
    url.replace("://", "://user:p%C3%A4%20ss+w%C3%B6rd&1=%40%252@")
}

const PASSWORD: &str = "pä ss+wörd&1=@%2";
/// The user name and the password as the HTTP library sends them.
const BASIC: &str = "dXNlcjpww6Qgc3Mrd8O2cmQmMT1AJTI=";

#[tokio::test]
async fn an_error_never_shows_the_sign_in_data_of_the_url() {
    for gap in GAPS {
        let model = refusing_model(PASSWORD, gap).await;
        let error = ask(&with_sign_in(&model.url)).await.unwrap_err();
        let credentials = [format!("Basic {BASIC}"), format!("Bearer {KEY}")];
        assert_eq!(model.credentials(), credentials);
        assert_eq!(
            error, "Error code: 401 - refused: Basic, [REDACTED], Bearer, [REDACTED], [REDACTED]",
            "{gap:?}"
        );
    }
}

#[tokio::test]
async fn a_url_with_sign_in_data_works() {
    let model = Model::replying(&["Hi there."]).await;
    let folder = folder(&settings(&with_sign_in(&model.url)));
    let result = run(&mut command(folder.path()), "hello\n").await;
    assert_eq!(result, (Some(0), "> Hi there.\n> ".into(), String::new()));
    assert_eq!(model.credentials(), [format!("Basic {BASIC}")]);
}

#[tokio::test]
async fn a_cause_cannot_control_the_terminal_and_keeps_its_lines() {
    let model = Model::start(|_| async {
        let message = "\u{1b}]0;title\u{7}first\r\nsecond\tline\u{9b}2J\n";
        let body = json!({"error": {"message": message}});
        (StatusCode::BAD_REQUEST, Json(body)).into_response()
    })
    .await;
    assert_eq!(
        support::ask(&model, "hi\n").await,
        "error [llm_unavailable]: The assistant is unavailable. Try again.\n  \
         Error code: 400 -  ]0;title first\n  second line 2J\n"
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
    let folder = folder(&settings(&model.url));
    let result = run(&mut command(folder.path()), "first\nsecond\n").await;
    let errors = "error [llm_unavailable]: The assistant is unavailable. Try again.\n  \
                  the reply ended without a completion signal\n";
    let output = "> partial\n> recovered\n> ";
    assert_eq!(result, (Some(0), output.into(), errors.into()));
    // The partial reply is not in the memory.
    assert_eq!(
        model.requests()[1]["messages"],
        json!([{"role": "user", "content": "second"}])
    );
}

#[tokio::test]
async fn an_error_inside_a_reply_is_not_tried_again() {
    let model = Model::start(|_| async {
        let error = json!({"error": {"message": "overloaded", "code": 502}});
        started(vec![piece("partial"), format!("data: {error}\n\n")])
    })
    .await;
    let error = ask(&model.url).await.unwrap_err();
    assert!(error.contains("overloaded"), "{error}");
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
    assert_eq!(error, "Error code: 500");
    assert_eq!(model.requests().len(), 3);
}

#[tokio::test]
async fn other_failures_are_not_tried_again() {
    for status in [400, 401, 403, 404, 422] {
        let (result, requests, _) = ask_after(status, &[]).await;
        assert_eq!(result.unwrap_err(), format!("Error code: {status}"));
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
    let (result, requests, _) = soon(ask_after(429, &[("retry-after", "121")])).await;
    assert_eq!(result.unwrap_err(), "Error code: 429");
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
    soon(ask(&model.url)).await.unwrap_err();
    assert_eq!(model.requests().len(), 2);
    assert!(start.elapsed() >= Duration::from_secs(2));
}

#[tokio::test]
async fn a_model_that_is_not_there_is_tried_again() {
    let start = Instant::now();
    // Port 9 of this computer has no server.
    let error = ask("http://127.0.0.1:9/v1").await.unwrap_err();
    assert!(start.elapsed() >= Duration::from_millis(1125));
    assert!(error.contains("onnection refused"), "{}", error);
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
    assert_eq!(soon(ask(&model.url)).await.unwrap(), "recovered");
}

#[tokio::test]
async fn a_slow_first_answer_inside_the_limit_needs_one_request() {
    let model = Model::start(|_| async {
        sleep(Duration::from_millis(700)).await;
        reply(&["slow"])
    })
    .await;
    assert_eq!(ask(&model.url).await.unwrap(), "slow");
    assert_eq!(model.requests().len(), 1);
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

/// The connection can stay open after the last event.
#[tokio::test]
async fn the_chat_does_not_wait_after_the_last_event() {
    let model = Model::start(|_| async {
        let reply = piece("full") + &finish() + "data: [DONE]\n\n";
        slowly(vec![(0, reply), (5000, String::new())])
    })
    .await;
    let start = Instant::now();
    assert_eq!(ask(&model.url).await.unwrap(), "full");
    assert!(start.elapsed() < Duration::from_millis(900));
}

#[tokio::test]
async fn a_slow_piece_inside_the_limit_is_a_part_of_the_reply() {
    let model = Model::start(|_| async {
        slowly(vec![
            (0, piece("slow")),
            (700, piece(" piece")),
            (0, finish()),
        ])
    })
    .await;
    assert_eq!(ask(&model.url).await.unwrap(), "slow piece");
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
    assert!(error.contains("nothing for 1s"), "{error}");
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
async fn a_failed_connection_does_not_show_the_password_of_the_url() {
    let error = ask("http://user:url-password@127.0.0.1:9/v1").await;
    let detail = error.unwrap_err();
    assert!(!detail.contains("url-password"), "{detail}");
}
