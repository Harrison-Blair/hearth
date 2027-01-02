//! The connection to the language model. No other file knows HTTP or the provider.

use std::time::{Duration, SystemTime};

use hearth_config::ConfigError;
use reqwest::header::{AUTHORIZATION, HeaderMap};
use reqwest::{Response, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::{sleep, timeout};
use url::{Url, form_urlencoded};

use crate::config::ChatConfig;

const MAX_RETRIES: u32 = 2;
/// The wait before the first retry. It doubles for the next one.
const FIRST_BACKOFF: Duration = Duration::from_millis(500);
/// The longest `Retry-After` that is worth the wait.
const MAX_RETRY_AFTER_S: f64 = 120.0;

#[derive(Clone, Serialize)]
pub struct ChatMessage {
    pub role: &'static str,
    pub content: String,
}

impl ChatMessage {
    pub fn user(text: &str) -> Self {
        Self {
            role: "user",
            content: text.to_owned(),
        }
    }
}

/// A complete reply of the model.
#[derive(Debug)]
pub struct Answer {
    pub text: String,
    /// The model had no room for the rest of the text.
    pub is_cut: bool,
    /// The size of the request, if the service tells it.
    pub prompt_tokens: Option<u64>,
}

/// The language model.
pub struct LlmClient {
    http: reqwest::Client,
    url: Url,
    api_key: Option<String>,
    model: String,
    timeout: Duration,
    /// What the cause of a failure must not show.
    secrets: Vec<String>,
}

impl LlmClient {
    pub fn new(config: ChatConfig) -> Result<Self, ConfigError> {
        let mut url = config.base_url;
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
        let mut secrets = Vec::from_iter(config.api_key.clone());
        if let Some(password) = url.password() {
            secrets.push(percent_decode(password));
        }
        // The HTTP library makes this header from the sign-in data of the URL.
        let request = http.post(url.clone()).build();
        let request = request.map_err(|error| ConfigError::new(causes(&error.without_url())))?;
        if let Some(header) = request.headers().get(AUTHORIZATION) {
            let header = String::from_utf8_lossy(header.as_bytes());
            secrets.push(header.replacen("Basic ", "", 1));
        }
        Ok(Self {
            http,
            url,
            api_key: config.api_key,
            model: config.model,
            timeout: config.timeout,
            secrets,
        })
    }

    /// Gives each piece of the reply to `show` when it arrives, and returns the full reply.
    /// The error is the cause of the failure, without the secrets.
    pub async fn ask(
        &self,
        messages: &[ChatMessage],
        mut show: impl FnMut(&str),
    ) -> Result<Answer, String> {
        let answer = async {
            let mut reply = self.open(messages).await?;
            let mut text = String::new();
            while let Some(piece) = reply.next_piece().await? {
                show(&piece);
                text.push_str(&piece);
            }
            Ok(Answer {
                text,
                is_cut: reply.is_cut,
                prompt_tokens: reply.prompt_tokens,
            })
        };
        answer
            .await
            .map_err(|cause: String| redact(&cause, &self.secrets))
    }

    /// Sends the request until a reply starts. A started reply is never asked for
    /// again, because that could cost twice.
    async fn open(&self, messages: &[ChatMessage]) -> Result<Reply, String> {
        let body = json!({
            "model": self.model,
            "messages": messages,
            "stream": true,
            "stream_options": {"include_usage": true},
        });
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
    is_cut: bool,
    prompt_tokens: Option<u64>,
}

#[derive(Deserialize)]
struct Chunk {
    error: Option<Value>,
    choices: Option<Vec<Choice>>,
    #[serde(default)]
    usage: Value,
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
            is_cut: false,
            prompt_tokens: None,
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
        // The event with the usage can have no choice.
        let prompt_tokens = chunk.usage["prompt_tokens"].as_u64();
        self.prompt_tokens = prompt_tokens.or(self.prompt_tokens);
        let Some(choice) = chunk.choices.into_iter().flatten().next() else {
            return Ok(None);
        };
        self.finished |= choice.finish_reason.is_some();
        self.is_cut |= choice.finish_reason.as_deref() == Some("length");
        Ok(choice.delta.content.filter(|content| !content.is_empty()))
    }
}

fn error_message(error: &Value) -> Option<&str> {
    let message = error.get("message")?.as_str()?;
    Some(message).filter(|message| !message.is_empty())
}

/// Decodes the `%` codes of a part of a URL.
fn percent_decode(text: &str) -> String {
    // This is the decoder for forms, where `+` and `&` have a meaning of their own.
    let text = text.replace('+', "%2B").replace('&', "%26");
    let decoded = form_urlencoded::parse(text.as_bytes()).next();
    decoded.map_or_else(String::new, |(text, _)| text.into_owned())
}

/// Hides each secret, also when the text has spaces or line breaks inside it.
fn redact(text: &str, secrets: &[String]) -> String {
    let is_visible = |c: &char| !c.is_whitespace() && !c.is_control();
    let chars = text.char_indices().filter(|(_, c)| is_visible(c));
    let chars: Vec<(usize, char)> = chars.collect();
    let mut hidden = vec![false; text.len()];
    for secret in secrets {
        let secret: Vec<char> = secret.chars().filter(is_visible).collect();
        if secret.is_empty() {
            continue;
        }
        for found in chars.windows(secret.len()) {
            if found.iter().map(|(_, c)| c).eq(&secret) {
                hidden[found[0].0..=found[secret.len() - 1].0].fill(true);
            }
        }
    }
    let mut result = String::new();
    for (start, c) in text.char_indices() {
        if !hidden[start] {
            result.push(c);
        } else if start == 0 || !hidden[start - 1] {
            result.push_str("[REDACTED]");
        }
    }
    result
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
