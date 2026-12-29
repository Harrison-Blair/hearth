//! The connection to the language model. No other file knows HTTP or the provider.

use std::time::{Duration, SystemTime};

use futures_util::{Stream, StreamExt, TryStreamExt, stream};
use hearth_config::{ConfigError, Environment};
use reqwest::{Response, StatusCode, header::HeaderMap};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::{sleep, timeout};
use url::Url;

use crate::config::BackendConfig;
use crate::redaction::Redactor;

const MAX_RETRIES: u32 = 2;
/// The wait before the first retry. It doubles for the next one.
const FIRST_BACKOFF: Duration = Duration::from_millis(500);
/// The longest `Retry-After` that is worth the wait.
const MAX_RETRY_AFTER_S: f64 = 120.0;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ChatMessage {
    pub role: &'static str,
    pub content: String,
}

impl ChatMessage {
    /// A text from a device. The model sees the name of the device.
    pub fn user(device_id: &str, text: &str) -> Self {
        Self {
            role: "user",
            content: format!("[{device_id}] {text}"),
        }
    }
}

/// Why there is no complete reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LlmError {
    /// For the chat program.
    pub code: &'static str,
    /// For the user of the chat.
    pub message: &'static str,
    /// The cause, only for the log. It contains no API key.
    pub detail: String,
}

/// The model of one role.
pub struct LlmClient {
    http: reqwest::Client,
    url: Url,
    api_key: Option<String>,
    model: String,
    timeout: Duration,
    redactor: Redactor,
}

impl LlmClient {
    pub fn new(
        config: &BackendConfig,
        role: &str,
        environment: &Environment,
    ) -> Result<Self, ConfigError> {
        let role = &config.roles[role];
        let api_key = config.api_key(&role.provider, environment)?;
        let mut url = config.providers[&role.provider].base_url.clone();
        url.path_segments_mut()
            .expect("an http URL has a path")
            .pop_if_empty()
            .extend(["chat", "completions"]);
        // A connection that broke while this computer slept must not be used again:
        // HTTP/2 would share it between requests, and HTTP/1 would keep it for long.
        let http = reqwest::Client::builder()
            .http1_only()
            .pool_idle_timeout(Duration::from_secs(5))
            .build()
            .map_err(|error| ConfigError::new(causes(&error)))?;
        let keys = config.providers.keys().filter_map(|provider| {
            let key = config.api_key(provider, environment).ok()??;
            Some(key.to_owned())
        });
        Ok(Self {
            http,
            url,
            api_key: api_key.map(str::to_owned),
            model: role.model.clone(),
            timeout: config.llm.timeout,
            redactor: Redactor::new(keys.collect()),
        })
    }

    /// Streams the pieces of the reply. The stream ends after the first error. A
    /// dropped stream cancels the request.
    pub fn stream(
        &self,
        messages: Vec<ChatMessage>,
    ) -> impl Stream<Item = Result<String, LlmError>> + Send {
        stream::once(self.open(messages))
            .map_ok(|reply| {
                stream::try_unfold(reply, |mut reply| async {
                    let piece = reply.next_piece().await?;
                    Ok(piece.map(|piece| (piece, reply)))
                })
            })
            .try_flatten()
            .map(|piece| {
                piece.map_err(|detail: String| LlmError {
                    code: "llm_unavailable",
                    message: "The assistant is unavailable. Try again.",
                    detail: self.redactor.redact(&detail),
                })
            })
    }

    /// Sends the request until a reply starts. A started reply is never asked for
    /// again, because that could cost twice.
    async fn open(&self, messages: Vec<ChatMessage>) -> Result<Reply, String> {
        let body = json!({"model": self.model, "messages": messages, "stream": true});
        let mut retries = 0;
        loop {
            let result = self.send(&body).await;
            let backoff = FIRST_BACKOFF * 2_u32.pow(retries);
            let backoff = backoff.mul_f64(1.0 - 0.25 * rand::random::<f64>());
            let wait = match &result {
                Ok(response) if response.status().is_success() => {
                    return Ok(Reply::new(result?, self.timeout));
                }
                Ok(response) => retry_wait(response.status(), response.headers(), backoff),
                Err(_) => Some(backoff),
            };
            match wait {
                Some(wait) if retries < MAX_RETRIES => {
                    drop(result);
                    sleep(wait).await;
                    retries += 1;
                }
                _ => return Err(self.status_error(result?).await),
            }
        }
    }

    async fn send(&self, body: &Value) -> Result<Response, String> {
        let mut request = self.http.post(self.url.clone()).json(body);
        if let Some(key) = &self.api_key {
            request = request.bearer_auth(key);
        }
        match timeout(self.timeout, request.send()).await {
            Ok(result) => result.map_err(|error| causes(&error.without_url())),
            Err(_) => Err(format!("no answer within {:?}", self.timeout)),
        }
    }

    async fn status_error(&self, response: Response) -> String {
        let error = format!("Error code: {}", response.status().as_u16());
        let body: Value = match timeout(self.timeout, response.json()).await {
            Ok(Ok(body)) => body,
            _ => return error,
        };
        match error_message(body.get("error").unwrap_or(&body)) {
            Some(message) => format!("{error} - {message}"),
            None => error,
        }
    }
}

/// How long to wait before the next try, or `None` if there must be no other try.
fn retry_wait(status: StatusCode, headers: &HeaderMap, backoff: Duration) -> Option<Duration> {
    if !(matches!(status.as_u16(), 408 | 409 | 429) || status.is_server_error()) {
        return None;
    }
    match retry_after_s(headers) {
        Some(seconds) if seconds > MAX_RETRY_AFTER_S => None,
        Some(seconds) if seconds > 0.0 => Some(Duration::from_secs_f64(seconds)),
        _ => Some(backoff),
    }
}

fn retry_after_s(headers: &HeaderMap) -> Option<f64> {
    let text = |name: &str| headers.get(name)?.to_str().ok().map(str::trim);
    let number = |name: &str| text(name)?.parse::<f64>().ok();
    number("retry-after-ms")
        .map(|milliseconds| milliseconds / 1000.0)
        .or_else(|| number("retry-after"))
        .or_else(|| {
            let date = httpdate::parse_http_date(text("retry-after")?).ok()?;
            let wait = date.duration_since(SystemTime::now()).ok()?;
            Some(wait.as_secs_f64())
        })
}

/// A reply that has started: a stream of server-sent events.
struct Reply {
    response: Response,
    timeout: Duration,
    /// Received bytes that are not yet a full line.
    buffer: Vec<u8>,
    /// The `data` lines of the event that is not yet complete.
    data: Vec<String>,
    /// The model said that the reply is complete.
    finished: bool,
}

#[derive(Deserialize)]
struct Chunk {
    error: Option<Value>,
    choices: Option<Vec<Choice>>,
}

#[derive(Deserialize)]
struct Choice {
    delta: Delta,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct Delta {
    content: Option<String>,
}

impl Reply {
    fn new(response: Response, timeout: Duration) -> Self {
        Self {
            response,
            timeout,
            buffer: Vec::new(),
            data: Vec::new(),
            finished: false,
        }
    }

    /// The next text, or `None` after a complete reply.
    async fn next_piece(&mut self) -> Result<Option<String>, String> {
        loop {
            while let Some(data) = self.next_event()? {
                if data.starts_with("[DONE]") {
                    return self.end();
                }
                if let Some(piece) = self.read_chunk(&data)? {
                    return Ok(Some(piece));
                }
            }
            // Only the wait for the model counts, not the time that a slow chat needs.
            match timeout(self.timeout, self.response.chunk()).await {
                Ok(Ok(Some(bytes))) => self.buffer.extend_from_slice(&bytes),
                Ok(Ok(None)) => return self.end(),
                Ok(Err(error)) => return Err(causes(&error.without_url())),
                Err(_) => return Err(format!("the model sent nothing for {:?}", self.timeout)),
            }
        }
    }

    fn end(&self) -> Result<Option<String>, String> {
        if self.finished {
            Ok(None)
        } else {
            Err("the reply ended without a completion signal".into())
        }
    }

    /// Takes the data of the next complete event from the buffer.
    fn next_event(&mut self) -> Result<Option<String>, String> {
        while let Some(end) = self.buffer.iter().position(|&byte| byte == b'\n') {
            let line: Vec<u8> = self.buffer.drain(..=end).collect();
            let line = str::from_utf8(&line).map_err(|error| causes(&error))?;
            let line = line.trim_end_matches(['\r', '\n']);
            if let Some(value) = line.strip_prefix("data:") {
                self.data
                    .push(value.strip_prefix(' ').unwrap_or(value).to_owned());
            } else if line.is_empty() && !self.data.is_empty() {
                return Ok(Some(std::mem::take(&mut self.data).join("\n")));
            }
        }
        Ok(None)
    }

    fn read_chunk(&mut self, data: &str) -> Result<Option<String>, String> {
        let chunk: Chunk = serde_json::from_str(data)
            .map_err(|error| format!("invalid data from the model: {error}"))?;
        if let Some(error) = chunk.error {
            let message = error_message(&error).unwrap_or("no reason given");
            return Err(format!("error during the reply: {message}"));
        }
        let Some(choice) = chunk.choices.into_iter().flatten().next() else {
            return Ok(None);
        };
        self.finished |= choice.finish_reason.is_some();
        Ok(choice.delta.content.filter(|content| !content.is_empty()))
    }
}

fn error_message(error: &Value) -> Option<&str> {
    let message = error.get("message")?.as_str()?;
    Some(message).filter(|message| !message.is_empty())
}

/// The message of an error and of each cause below it.
fn causes(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut cause = error.source();
    while let Some(error) = cause {
        text = format!("{text}: {error}");
        cause = error.source();
    }
    text
}
