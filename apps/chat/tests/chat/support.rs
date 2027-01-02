//! A fake model over HTTP, and the program `hearth-chat` as USER starts it.

use std::convert::Infallible;
use std::fs;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use futures_util::{Stream, StreamExt, stream};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::process::{Child, Command};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::time::{sleep, timeout};

/// Far below the 30 s limit of the chat.
pub const SOON: Duration = Duration::from_secs(5);

pub const KEY: &str = "sk-hearth-test-secret-0123456789";

/// One request that the fake model received.
pub struct Request {
    /// 1 for the first request.
    pub number: usize,
    pub headers: HeaderMap,
}

/// A fake OpenAI-compatible model.
pub struct Model {
    pub url: String,
    bodies: Arc<Mutex<Vec<Value>>>,
    headers: Arc<Mutex<Vec<HeaderMap>>>,
}

impl Model {
    pub async fn start<F, R>(respond: F) -> Self
    where
        F: Fn(Request) -> R + Clone + Send + Sync + 'static,
        R: Future<Output = Response> + Send + 'static,
    {
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let all_headers = Arc::new(Mutex::new(Vec::new()));
        let handler = {
            let bodies = bodies.clone();
            let all_headers = all_headers.clone();
            move |headers: HeaderMap, Json(body): Json<Value>| {
                all_headers.lock().unwrap().push(headers.clone());
                let mut bodies = bodies.lock().unwrap();
                bodies.push(body);
                let number = bodies.len();
                respond(Request { number, headers })
            }
        };
        let app = Router::new().route("/v1/chat/completions", post(handler));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            url,
            bodies,
            headers: all_headers,
        }
    }

    /// A model that always gives the same reply.
    pub async fn replying(pieces: &'static [&'static str]) -> Self {
        Self::start(move |_| async move { reply(pieces) }).await
    }

    /// A model whose replies the test writes.
    pub async fn by_hand() -> (Self, Replies) {
        let (sender, replies) = mpsc::unbounded_channel();
        let model = Self::start(move |_| {
            let (reply, events) = mpsc::unbounded_channel();
            sender.send(reply).unwrap();
            let events = stream::unfold(events, async |mut events| {
                Some((events.recv().await?, events))
            });
            async { streamed(events) }
        })
        .await;
        (model, Replies(replies))
    }

    /// The questions of all requests until now, without the memory.
    pub fn questions(&self) -> Vec<String> {
        let question = |body: &Value| {
            let messages = body["messages"].as_array().unwrap();
            messages.last().unwrap()["content"].as_str().unwrap().into()
        };
        self.requests().iter().map(question).collect()
    }

    /// The bodies of all requests until now.
    pub fn requests(&self) -> Vec<Value> {
        self.bodies.lock().unwrap().clone()
    }

    /// The `Authorization` headers of the last request.
    pub fn credentials(&self) -> Vec<String> {
        let headers = self.headers.lock().unwrap();
        let credentials = headers.last().unwrap().get_all(header::AUTHORIZATION);
        let text = |value: &HeaderValue| value.to_str().unwrap().to_owned();
        credentials.iter().map(text).collect()
    }
}

/// The replies that the test writes.
pub struct Replies(UnboundedReceiver<UnboundedSender<String>>);

impl Replies {
    /// Waits for the next request. Gives the sender of the events of its reply. A dropped
    /// sender ends the reply.
    pub async fn next(&mut self) -> UnboundedSender<String> {
        let request = timeout(SOON, self.0.recv()).await;
        request.expect("the model gets no request").unwrap()
    }
}

/// One event of a streamed reply.
pub fn piece(text: &str) -> String {
    chunk(json!({"content": text}), Value::Null)
}

/// The event that completes a reply.
pub fn finish() -> String {
    chunk(json!({}), json!("stop"))
}

/// The event that ends a reply for which the model has no more room.
pub fn cut() -> String {
    chunk(json!({}), json!("length"))
}

/// The event with the size of the request. It comes after the end of the reply.
pub fn usage(prompt_tokens: u64) -> String {
    let usage = json!({"prompt_tokens": prompt_tokens, "completion_tokens": 1});
    format!("data: {}\n\n", json!({"choices": [], "usage": usage}))
}

fn chunk(delta: Value, finish_reason: Value) -> String {
    let chunk = json!({
        "id": "chatcmpl-stub",
        "object": "chat.completion.chunk",
        "created": 0,
        "model": "stub-model",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish_reason}],
    });
    format!("data: {chunk}\n\n")
}

/// A complete reply.
pub fn reply(pieces: &[&str]) -> Response {
    let mut events: Vec<String> = pieces.iter().map(|text| piece(text)).collect();
    events.push(finish());
    events.push("data: [DONE]\n\n".into());
    started(events)
}

/// A reply with exactly this content.
pub fn started(events: Vec<String>) -> Response {
    streamed(stream::iter(events))
}

/// A reply that sends each part after its wait.
pub fn slowly(parts: Vec<(u64, String)>) -> Response {
    streamed(stream::iter(parts).then(|(wait_ms, part)| async move {
        sleep(Duration::from_millis(wait_ms)).await;
        part
    }))
}

pub fn streamed(parts: impl Stream<Item = String> + Send + 'static) -> Response {
    let body = Body::from_stream(parts.map(|part| Ok::<_, Infallible>(Bytes::from(part))));
    ([(header::CONTENT_TYPE, "text/event-stream")], body).into_response()
}

/// A failure with this code.
pub fn failure(status: u16, headers: &[(&'static str, &str)]) -> Response {
    let mut response = (StatusCode::from_u16(status).unwrap(), "stub failure").into_response();
    for (name, value) in headers {
        response.headers_mut().insert(*name, value.parse().unwrap());
    }
    response
}

/// Settings for a model at this URL.
pub fn settings(url: &str) -> String {
    format!("base_url: {url}\nmodel: stub-model\n")
}

/// A folder with `config/chat.yaml`.
pub fn folder(yaml: &str) -> TempDir {
    let folder = TempDir::new().unwrap();
    fs::create_dir(folder.path().join("config")).unwrap();
    fs::write(folder.path().join("config/chat.yaml"), yaml).unwrap();
    folder
}

/// The program in a folder, without the variables of this computer.
pub fn command(folder: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hearth-chat"));
    command
        .current_dir(folder)
        .env_clear()
        .env("HOME", folder)
        .env("TERM", "xterm-256color")
        .kill_on_drop(true);
    command
}

/// Starts the program with pipes.
pub fn start(command: &mut Command) -> Child {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

/// Runs the program with this standard input and gives its exit code, its
/// standard output and its standard error.
pub async fn run(command: &mut Command, input: &str) -> (Option<i32>, String, String) {
    let mut chat = start(command);
    let mut stdin = chat.stdin.take().unwrap();
    // A program that ends before it reads the input closes the pipe.
    let _ = stdin.write_all(input.as_bytes()).await;
    drop(stdin);
    let output = timeout(SOON, chat.wait_with_output()).await.unwrap();
    let output = output.unwrap();
    (
        output.status.code(),
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

/// Asks the model these lines through a pipe and gives the standard error.
pub async fn ask(model: &Model, input: &str) -> String {
    let folder = folder(&settings(&model.url));
    let (code, _, errors) = run(&mut command(folder.path()), input).await;
    assert_eq!(code, Some(0), "{errors}");
    errors
}
