//! The connection to the language model. Only `chatgpt` knows HTTP and a provider too, for
//! the sign-in.

use std::time::{Duration, SystemTime};

use futures_util::{Stream, StreamExt, TryStreamExt, stream};
use hearth_config::{ConfigError, Environment};
use reqwest::{Response, StatusCode, header::HeaderMap, redirect};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::{sleep, timeout};
use url::Url;

use crate::chatgpt::{ChatGpt, ChatGptError, SignInError, request_id};
use crate::config::{BackendConfig, ProviderConfig};
use crate::redaction::Redactor;

const ALLOWANCE_USED_UP: &str = "allowance_used_up";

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
    /// The cause, only for the log. It contains no API key and no token.
    pub detail: String,
}

impl LlmError {
    fn redacted(self, redactor: &Redactor) -> Self {
        Self {
            detail: redactor.redact(&self.detail),
            ..self
        }
    }
}

impl From<String> for LlmError {
    fn from(detail: String) -> Self {
        Self {
            code: "llm_unavailable",
            message: "The assistant is unavailable. Try again.",
            detail,
        }
    }
}

impl From<ChatGptError> for LlmError {
    fn from(error: ChatGptError) -> Self {
        let detail = error.to_string();
        let (code, message) = match error {
            ChatGptError::AllowanceUsedUp(_) => (
                ALLOWANCE_USED_UP,
                "The ChatGPT allowance for hearth is used up.\n\
                 See https://chatgpt.com/settings/usage",
            ),
            ChatGptError::SignInEnded(_) => (
                "sign_in_ended",
                "ChatGPT needs a new sign-in. Run 'hearth-backend sign-in' on the computer \
                 of the server, then ask again.",
            ),
            ChatGptError::Refused(_) => (
                "chatgpt_refused",
                "OpenAI does not allow this ChatGPT account, region or model. The event log of \
                 the server has the reason. To go on, choose another provider in the settings \
                 of the server.",
            ),
            ChatGptError::Unavailable(_) => return detail.into(),
        };
        Self {
            code,
            message,
            detail,
        }
    }
}

/// What the providers do in different ways.
enum Api {
    /// Chat Completions, with an API key if the provider needs one.
    Compatible { key: Option<String> },
    /// Responses, paid by the ChatGPT plan of the user.
    ChatGpt {
        chatgpt: ChatGpt,
        reasoning_effort: Option<String>,
    },
}

/// The model of one role.
pub struct LlmClient {
    http: reqwest::Client,
    url: Url,
    api: Api,
    model: String,
    timeout: Duration,
    redactor: Redactor,
}

impl LlmClient {
    /// `chatgpt` is only used if the provider of the role is `chatgpt`.
    pub fn new(
        config: &BackendConfig,
        role: &str,
        environment: &Environment,
        chatgpt: ChatGpt,
    ) -> Result<Self, ConfigError> {
        let api_key = config.api_key(role, environment)?;
        let role = &config.roles[role];
        let (url, api) = match &config.providers[&role.provider] {
            ProviderConfig::Compatible { base_url, .. } => {
                let mut url = base_url.clone();
                url.path_segments_mut()
                    .expect("an http URL has a path")
                    .pop_if_empty()
                    .extend(["chat", "completions"]);
                let key = api_key.map(str::to_owned);
                (url, Api::Compatible { key })
            }
            ProviderConfig::ChatGpt => {
                let failed = |error: SignInError| ConfigError::new(error.to_string());
                chatgpt.check().map_err(failed)?;
                let url = chatgpt.responses().clone();
                let reasoning_effort = role.reasoning_effort.clone();
                let api = Api::ChatGpt {
                    chatgpt,
                    reasoning_effort,
                };
                (url, api)
            }
        };
        // A connection that broke while this computer slept must not be used again:
        // HTTP/2 would share it between requests, and HTTP/1 would keep it for long.
        let mut http = reqwest::Client::builder()
            .http1_only()
            .pool_idle_timeout(Duration::from_secs(5));
        if let Api::ChatGpt { .. } = api {
            // The user allowed only OpenAI to get the questions.
            http = http.redirect(redirect::Policy::none());
        }
        let http = http
            .build()
            .map_err(|error| ConfigError::new(causes(&error)))?;
        let providers = config.providers.values();
        let keys = providers.filter_map(|provider| provider.api_key(environment));
        Ok(Self {
            http,
            url,
            api,
            model: role.model.clone(),
            timeout: config.llm.timeout,
            redactor: Redactor::new(keys.map(str::to_owned).collect()),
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
                    let piece = reply.next_piece().await;
                    let piece = piece.map_err(|error| error.redacted(&reply.keys))?;
                    Ok(piece.map(|piece| (piece, reply)))
                })
            })
            .try_flatten()
            .map(|piece| piece.map_err(|error: LlmError| error.redacted(&self.redactor)))
    }

    async fn open(&self, messages: Vec<ChatMessage>) -> Result<Reply, LlmError> {
        let mut keys = Vec::new();
        let response = self.request(messages, &mut keys).await;
        let keys = Redactor::new(keys);
        match response {
            Ok(response) => {
                let is_chatgpt = matches!(self.api, Api::ChatGpt { .. });
                Ok(Reply::new(response, self.timeout, is_chatgpt, keys))
            }
            Err(error) => Err(error.redacted(&keys)),
        }
    }

    /// Sends the request until a reply starts. A started reply is never asked for
    /// again, because that could cost twice. `keys` gets each key or token that this uses.
    async fn request(
        &self,
        messages: Vec<ChatMessage>,
        keys: &mut Vec<String>,
    ) -> Result<Response, LlmError> {
        let body = self.body(messages);
        let mut key = self.key().await?;
        let mut renewed = false;
        let mut replaced = false;
        let mut retries = 0;
        loop {
            keys.extend(key.clone());
            let result = self.send(&body, key.as_deref()).await;
            let backoff = FIRST_BACKOFF * 2_u32.pow(retries);
            let backoff = backoff.mul_f64(1.0 - 0.25 * rand::random::<f64>());
            let wait = match &result {
                Ok(response) if response.status().is_success() => return Ok(result?),
                Ok(response) => retry_wait(response.status(), response.headers(), backoff),
                Err(_) => Some(backoff),
            };
            let wait = wait.filter(|_| retries < MAX_RETRIES);
            if let Some(wait) = wait
                && let Api::Compatible { .. } = self.api
            {
                // The body can take long, and nothing in it changes the next step.
                drop(result);
                sleep(wait).await;
                retries += 1;
                continue;
            }
            let unauthorized = matches!(&result, Ok(response) if response.status() == 401);
            if let Api::ChatGpt { chatgpt, .. } = &self.api
                && unauthorized
                && !renewed
                && let Some(old) = key
            {
                let (token, by_renewal) = chatgpt.renew(old).await?;
                key = Some(token);
                // The token in the file can be refused too, and then it needs a renewal.
                // A second one from the file counts as the renewal, so that this ends.
                renewed = by_renewal || replaced;
                replaced = true;
                continue;
            }
            let error = match result {
                Ok(response) => self.status_error(response).await,
                Err(detail) => detail.into(),
            };
            match wait {
                // OpenAI reports a used-up allowance like a server that is only busy.
                Some(wait) if error.code != ALLOWANCE_USED_UP => {
                    sleep(wait).await;
                    retries += 1;
                    // During the wait, the sign-in can end or get a new token.
                    key = self.key().await?;
                }
                _ => return Err(error),
            }
        }
    }

    /// The key or token for the next request.
    async fn key(&self) -> Result<Option<String>, LlmError> {
        Ok(match &self.api {
            Api::Compatible { key } => key.clone(),
            Api::ChatGpt { chatgpt, .. } => Some(chatgpt.access_token().await?),
        })
    }

    fn body(&self, messages: Vec<ChatMessage>) -> Value {
        let Api::ChatGpt {
            reasoning_effort, ..
        } = &self.api
        else {
            return json!({"model": self.model, "messages": messages, "stream": true});
        };
        // OpenAI accepts only this on a plan: it stores nothing and streams the reply.
        let mut body =
            json!({"model": self.model, "input": messages, "store": false, "stream": true});
        if let Some(effort) = reasoning_effort {
            body["reasoning"] = json!({"effort": effort});
        }
        body
    }

    async fn send(&self, body: &Value, key: Option<&str>) -> Result<Response, String> {
        let mut request = self.http.post(self.url.clone()).json(body);
        if let Some(key) = key {
            request = request.bearer_auth(key);
        }
        match timeout(self.timeout, request.send()).await {
            Ok(result) => result.map_err(|error| causes(&error.without_url())),
            Err(_) => Err(format!("no answer within {:?}", self.timeout)),
        }
    }

    async fn status_error(&self, response: Response) -> LlmError {
        if let Api::ChatGpt { .. } = self.api {
            let error = ChatGptError::read(response, self.timeout, false);
            return error.await.into();
        }
        let error = format!("Error code: {}", response.status().as_u16());
        let body: Value = match timeout(self.timeout, response.json()).await {
            Ok(Ok(body)) => body,
            _ => return error.into(),
        };
        match error_message(body.get("error").unwrap_or(&body)) {
            Some(message) => format!("{error} - {message}").into(),
            None => error.into(),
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
    /// Whether the events are those of Responses and not of Chat Completions.
    is_chatgpt: bool,
    /// Removes the keys and tokens of the request from an error.
    keys: Redactor,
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
    fn new(response: Response, timeout: Duration, is_chatgpt: bool, keys: Redactor) -> Self {
        Self {
            response,
            timeout,
            is_chatgpt,
            keys,
            buffer: Vec::new(),
            data: Vec::new(),
            finished: false,
        }
    }

    /// The next text, or `None` after a complete reply.
    async fn next_piece(&mut self) -> Result<Option<String>, LlmError> {
        loop {
            while let Some(data) = self.next_event()? {
                if self.is_chatgpt {
                    match self.read_event(&data)? {
                        Some(piece) => return Ok(Some(piece)),
                        None if self.finished => return Ok(None),
                        None => continue,
                    }
                }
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
                Ok(Err(error)) => return Err(causes(&error.without_url()).into()),
                Err(_) => {
                    return Err(format!("the model sent nothing for {:?}", self.timeout).into());
                }
            }
        }
    }

    fn end(&self) -> Result<Option<String>, LlmError> {
        if self.finished {
            Ok(None)
        } else {
            let detail = "the reply ended without a completion signal";
            Err(detail.to_owned().into())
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

    /// Reads an event of Responses.
    fn read_event(&mut self, data: &str) -> Result<Option<String>, LlmError> {
        let event: Value = serde_json::from_str(data)
            .map_err(|error| format!("invalid data from the model: {error}"))?;
        let failure = match event["type"].as_str() {
            Some("response.output_text.delta") => {
                let piece = event["delta"].as_str().unwrap_or_default();
                return Ok(Some(piece.to_owned()).filter(|piece| !piece.is_empty()));
            }
            Some("response.completed") => {
                self.finished = true;
                return Ok(None);
            }
            Some("response.incomplete") => {
                let reason = &event["response"]["incomplete_details"]["reason"];
                return Err(format!("the reply is incomplete: {reason}").into());
            }
            Some("response.failed") => &event["response"],
            Some("error") => &event,
            // Many events only report progress.
            _ => return Ok(None),
        };
        let request_id = request_id(&self.response);
        Err(ChatGptError::inside_reply(failure, request_id.as_deref()).into())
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
pub(crate) fn causes(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut cause = error.source();
    while let Some(error) = cause {
        text = format!("{text}: {error}");
        cause = error.source();
    }
    text
}
