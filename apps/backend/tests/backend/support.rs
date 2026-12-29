//! A fake model, a server in this process, and a small client.

use std::convert::Infallible;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use futures_util::{SinkExt, Stream, StreamExt, stream};
use hearth_backend::chatgpt::{Addresses, ChatGpt};
use hearth_backend::config::{self, BackendConfig};
use hearth_backend::devices::DeviceStore;
use hearth_backend::llm::LlmClient;
use hearth_backend::server::Server;
use hearth_config::Environment;
use hearth_protocol::{ClientMessage, ServerMessage};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{sleep, timeout};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

/// One request that the fake model received.
pub struct Request {
    /// 1 for the first request.
    pub number: usize,
    pub headers: HeaderMap,
    pub body: Value,
}

impl Request {
    /// The text of the last message.
    pub fn question(&self) -> &str {
        let messages = self.body["messages"].as_array().unwrap();
        messages.last().unwrap()["content"].as_str().unwrap()
    }
}

/// A fake OpenAI-compatible model.
pub struct Model {
    pub url: String,
    bodies: Arc<Mutex<Vec<Value>>>,
}

impl Model {
    pub async fn start<F, R>(respond: F) -> Self
    where
        F: Fn(Request) -> R + Clone + Send + Sync + 'static,
        R: Future<Output = Response> + Send + 'static,
    {
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let count = Arc::new(AtomicUsize::new(0));
        let handler = {
            let bodies = bodies.clone();
            move |State(()): State<()>, headers: HeaderMap, Json(body): Json<Value>| {
                bodies.lock().unwrap().push(body.clone());
                let number = count.fetch_add(1, Ordering::SeqCst) + 1;
                respond(Request {
                    number,
                    headers,
                    body,
                })
            }
        };
        let app = Router::new().route("/v1/chat/completions", post(handler));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { url, bodies }
    }

    /// A model that always gives the same reply.
    pub async fn replying(pieces: &'static [&'static str]) -> Self {
        Self::start(move |_| async move { reply(pieces) }).await
    }

    /// The bodies of all requests until now.
    pub fn requests(&self) -> Vec<Value> {
        self.bodies.lock().unwrap().clone()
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

/// Settings with one provider at `url`, and with these extra lines.
pub fn settings(url: &str, folder: &Path, extra: &str) -> String {
    let events = folder.join("events");
    format!(
        "server: {{host: 127.0.0.1, port: 0}}\n\
         providers: {{stub: {{base_url: '{url}', api_key_env: STUB_KEY}}}}\n\
         roles: {{fast: {{provider: stub, model: stub-model}}}}\n\
         events: {{dir: '{}'}}\n{extra}",
        events.display()
    )
}

pub const KEY: &str = "sk-hearth-test-secret-0123456789";

pub fn load(yaml: &str, folder: &Path) -> (BackendConfig, Environment) {
    let path = folder.join("backend.yaml");
    fs::write(&path, yaml).unwrap();
    let variables = [("STUB_KEY", KEY)];
    let environment = Environment::with_variables(variables, &folder.join(".env")).unwrap();
    (config::load(&path, &environment).unwrap(), environment)
}

/// Waits until this is true.
pub async fn until(condition: impl Fn() -> bool) {
    let there = async {
        while !condition() {
            sleep(Duration::from_millis(5)).await;
        }
    };
    let result = timeout(Duration::from_secs(10), there).await;
    result.expect("the condition becomes true");
}

/// ChatGPT for a test that uses another provider.
pub fn no_chatgpt() -> ChatGpt {
    ChatGpt::new("absent/chatgpt.json", Addresses::openai()).unwrap()
}

/// A server in this process.
pub struct Hearth {
    pub folder: TempDir,
    pub server: Server,
}

impl Hearth {
    pub async fn start(model: &Model) -> Self {
        Self::with_settings(model, "llm: {timeout_s: 5}\n").await
    }

    pub async fn with_settings(model: &Model, extra: &str) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let yaml = settings(&model.url, folder.path(), extra);
        Self::run(folder, &yaml, no_chatgpt()).await
    }

    pub async fn run(folder: TempDir, yaml: &str, chatgpt: ChatGpt) -> Self {
        let (config, environment) = load(yaml, folder.path());
        let llm = LlmClient::new(&config, "fast", &environment, chatgpt).unwrap();
        let devices = DeviceStore::new(folder.path().join("devices.yaml"));
        let server = Server::start(&config, devices, llm).await.unwrap();
        Self { folder, server }
    }

    pub fn devices(&self) -> DeviceStore {
        DeviceStore::new(self.folder.path().join("devices.yaml"))
    }

    pub fn url(&self) -> String {
        format!("ws://{}", self.server.address())
    }

    /// Registers a device and signs it in.
    pub async fn sign_in(&self, device_id: &str) -> Client {
        let token = self.devices().add(device_id).unwrap();
        let mut client = Client::connect(&self.url()).await;
        client.hello(device_id, &token).await;
        client
    }

    pub fn log(&self) -> Log {
        Log(self.folder.path().join("events"))
    }
}

/// The folder of an event log.
pub struct Log(pub PathBuf);

impl Log {
    pub fn text(&self) -> String {
        let Ok(files) = fs::read_dir(&self.0) else {
            return String::new();
        };
        let mut files: Vec<_> = files.map(|file| file.unwrap().path()).collect();
        files.sort();
        let texts = files.iter().map(|file| fs::read_to_string(file).unwrap());
        texts.collect()
    }

    pub fn records(&self) -> Vec<Value> {
        let text = self.text();
        text.lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// The records of one event.
    pub fn of(&self, event: &str) -> Vec<Value> {
        let mut records = self.records();
        records.retain(|record| record["event"] == event);
        records
    }

    /// Waits until an event is there this many times.
    pub async fn wait_for(&self, event: &str, count: usize) {
        let there = async {
            while self.of(event).len() < count {
                sleep(Duration::from_millis(10)).await;
            }
        };
        let limit = Duration::from_secs(100);
        let result = timeout(limit, there).await;
        assert!(result.is_ok(), "no {count} times {event}:\n{}", self.text());
    }
}

pub struct Client(pub WebSocketStream<MaybeTlsStream<TcpStream>>);

impl Client {
    pub async fn connect(url: &str) -> Self {
        Self(connect_async(url).await.unwrap().0)
    }

    pub async fn send(&mut self, frame: impl Into<Message>) {
        self.0.send(frame.into()).await.unwrap();
    }

    pub async fn hello(&mut self, device_id: &str, token: &str) {
        let hello = ClientMessage::Hello {
            device_id: device_id.into(),
            token: token.into(),
            protocol_version: 1,
        };
        self.send(hello.encode()).await;
    }

    pub async fn say(&mut self, turn_id: &str, text: &str) {
        let message = ClientMessage::UserText {
            turn_id: turn_id.into(),
            text: text.into(),
        };
        self.send(message.encode()).await;
    }

    async fn next(&mut self) -> Message {
        loop {
            let next = timeout(Duration::from_secs(10), self.0.next()).await;
            match next.expect("the server sends something").unwrap().unwrap() {
                Message::Ping(_) => {}
                message => return message,
            }
        }
    }

    pub async fn receive(&mut self) -> ServerMessage {
        match self.next().await {
            Message::Text(text) => ServerMessage::decode(text).unwrap(),
            other => panic!("not a text frame: {other:?}"),
        }
    }

    /// Reads until the end of the turn. Gives the reply, or the code and the message
    /// of the error.
    pub async fn outcome(&mut self, turn: &str) -> Result<String, (String, String)> {
        let mut reply = String::new();
        loop {
            match self.receive().await {
                ServerMessage::ReplyDelta { turn_id, text } => {
                    assert_eq!(turn_id, turn);
                    reply.push_str(&text);
                }
                ServerMessage::ReplyDone { turn_id } => {
                    assert_eq!(turn_id, turn);
                    return Ok(reply);
                }
                ServerMessage::Error {
                    turn_id,
                    code,
                    message,
                } => {
                    assert_eq!(turn_id.as_deref(), Some(turn));
                    return Err((code, message));
                }
            }
        }
    }

    pub async fn ask(&mut self, turn_id: &str, text: &str) -> Result<String, (String, String)> {
        self.say(turn_id, text).await;
        self.outcome(turn_id).await
    }

    /// Reads the close message of the server and answers it.
    pub async fn close_code(&mut self) -> u16 {
        let code = match self.next().await {
            Message::Close(Some(frame)) => frame.code.into(),
            other => panic!("not a close message: {other:?}"),
        };
        // The library sends the answer at the next read.
        while let Some(Ok(_)) = self.0.next().await {}
        code
    }
}

/// The error that a chat gets when the model fails.
pub fn unavailable() -> (String, String) {
    (
        "llm_unavailable".into(),
        "The assistant is unavailable. Try again.".into(),
    )
}
