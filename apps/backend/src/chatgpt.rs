//! The sign-in with ChatGPT, which lets hearth use the ChatGPT plan of the user.
//!
//! <https://developers.openai.com/siwc/token-sharing-open-source>

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::Query;
use axum::routing::get;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::Utc;
use futures_util::future::{self, BoxFuture, FutureExt};
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use reqwest::{Client, Response, redirect};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::task::{AbortHandle, spawn_blocking};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use url::Url;
use uuid::Uuid;

use crate::llm::causes;
use crate::redaction::Redactor;

pub const CHATGPT_PATH: &str = "config/chatgpt.json";
/// The browser brings the answer of OpenAI to this address.
pub const CALLBACK_ADDRESS: &str = "127.0.0.1:8766";

const CALLBACK_PATH: &str = "/auth/callback";
/// The client ID for the first sign-in. The answer brings the one to keep.
const FIRST_CLIENT_ID: &str = "dynamic_agent_client";
const SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
/// The permission to use the plan. The user can refuse it.
const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";
const RESOURCE: &str = "https://api.openai.com/v1";
/// A token is renewed this many seconds before it expires.
const RENEW_BEFORE_S: i64 = 60;
/// The limit for one request about a token.
const TOKEN_LIMIT: Duration = Duration::from_secs(30);
/// Time for the browser to receive the last page.
const PAGE_LIMIT: Duration = Duration::from_secs(1);
/// The codes of a session that only a new sign-in can replace.
const ENDED_CODES: [&str; 6] = [
    "invalid_grant",
    "invalid_refresh_token",
    "token_expired",
    "refresh_token_expired",
    "refresh_token_invalidated",
    "refresh_token_reused",
];

/// Where OpenAI is. This is not a setting, because a wrong one would send the tokens
/// to another computer.
pub struct Addresses {
    pub issuer: String,
    pub authorize: Url,
    pub token: Url,
    /// The public keys that sign the ID tokens.
    pub keys: Url,
    /// The questions go here.
    pub responses: Url,
}

impl Addresses {
    pub fn openai() -> Self {
        let url = |text| Url::parse(text).expect("a constant address is valid");
        Self {
            issuer: "https://auth.openai.com".into(),
            authorize: url("https://auth.openai.com/api/accounts/authorize"),
            token: url("https://auth.openai.com/api/accounts/oauth/token"),
            keys: url("https://auth.openai.com/.well-known/jwks.json"),
            responses: url("https://api.openai.com/v1/responses"),
        }
    }
}

/// The sign-in did not work. The message goes to the terminal and contains no token.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct SignInError(String);

impl From<String> for SignInError {
    fn from(message: String) -> Self {
        Self(message)
    }
}

/// Why ChatGPT does not help. The text is for the log and contains no token.
#[derive(Clone, Debug, thiserror::Error)]
pub enum ChatGptError {
    /// The plan, or the part of it for hearth.
    #[error("{0}")]
    AllowanceUsedUp(String),
    /// Only a new sign-in helps.
    #[error("{0}")]
    SignInEnded(String),
    /// OpenAI does not allow this. Another try does not help.
    #[error("{0}")]
    Refused(String),
    /// Another try can help.
    #[error("{0}")]
    Unavailable(String),
}

/// What the sign-in file holds.
#[derive(Clone, Serialize, Deserialize)]
struct SignIn {
    /// Stands for this computer at OpenAI. It never changes.
    ext_agent_host_id: String,
    /// Stands for hearth in the account of the user. OpenAI issues it at the first sign-in.
    client_id: Option<String>,
    /// The account of the user.
    subject: Option<String>,
    access: Access,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum Access {
    NotSignedIn,
    /// The user signed in, but did not allow the use of the plan.
    WithoutPlan,
    /// OpenAI does not accept the tokens any more.
    Ended,
    Granted(Tokens),
}

#[derive(Clone, Serialize, Deserialize)]
struct Tokens {
    access_token: String,
    refresh_token: String,
    /// In Unix seconds.
    expires_at: i64,
}

/// The sign-in of the user. Each call reads the file, so a new sign-in works without a
/// restart. Clones share the renewals.
#[derive(Clone)]
pub struct ChatGpt(Arc<Shared>);

struct Shared {
    file: SignInFile,
    addresses: Addresses,
    http: Client,
    renewals: TaskTracker,
    /// The last renewal, which can still run.
    last: Mutex<Option<Renewal>>,
}

/// A renewal that several questions can wait for.
struct Renewal {
    /// The access token that it replaces.
    old: String,
    task: AbortHandle,
    result: future::Shared<BoxFuture<'static, Result<String, ChatGptError>>>,
}

/// The random values of one sign-in.
struct Attempt {
    state: String,
    nonce: String,
    verifier: String,
    redirect_uri: String,
}

/// What the browser brings back.
#[derive(Deserialize)]
struct Callback {
    state: Option<String>,
    error: Option<String>,
    code: Option<String>,
    client_id: Option<String>,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    /// A sign-in without the plan permission can come without one.
    refresh_token: Option<String>,
    expires_in: i64,
    /// Only a sign-in needs these two.
    id_token: Option<String>,
    scope: Option<String>,
}

#[derive(Deserialize)]
struct Claims {
    sub: String,
    nonce: Option<String>,
}

impl ChatGpt {
    pub fn new(path: impl Into<PathBuf>, addresses: Addresses) -> Result<Self, reqwest::Error> {
        // A redirect could take a token to another computer.
        let http = Client::builder()
            .redirect(redirect::Policy::none())
            .timeout(TOKEN_LIMIT)
            .build()?;
        Ok(Self(Arc::new(Shared {
            file: SignInFile { path: path.into() },
            addresses,
            http,
            renewals: TaskTracker::new(),
            last: Mutex::default(),
        })))
    }

    /// Signs the user in. `show` gets the link, and the browser comes back to `listener`.
    pub async fn sign_in(
        &self,
        listener: TcpListener,
        show: impl FnOnce(&Url),
    ) -> Result<(), SignInError> {
        let mut saved = self.prepare().await?;
        let address = listener.local_addr().map_err(|error| error.to_string())?;
        let attempt = Attempt {
            state: random(),
            nonce: random(),
            verifier: random(),
            redirect_uri: format!("http://{address}{CALLBACK_PATH}"),
        };
        show(&self.link(&saved, &attempt));
        // Another sign-in cannot use the port until this one has saved its result.
        let listener = listener.into_std().map_err(|error| error.to_string())?;
        let _port = listener.try_clone().map_err(|error| error.to_string())?;
        let listener = TcpListener::from_std(listener).map_err(|error| error.to_string())?;
        let callback = receive(listener, attempt.state).await?;
        if let Some(error) = callback.error {
            return Err(match error.as_str() {
                "access_denied" => without_plan(),
                _ => SignInError(format!("OpenAI refused the sign-in: {error}")),
            });
        }
        let client_id = match (&saved.client_id, callback.client_id) {
            (None, Some(issued)) if issued != FIRST_CLIENT_ID => issued,
            (None, _) => return Err(fail("OpenAI did not issue a client ID for hearth")),
            (Some(saved), Some(other)) if *saved != other => {
                return Err(fail("OpenAI answered for another registration of hearth"));
            }
            (Some(saved), _) => saved.clone(),
        };
        let code = callback.code.ok_or_else(|| fail("OpenAI sent no code"))?;
        if saved.client_id.is_none() {
            // Now, so that a failure below does not lead to a second registration.
            saved.client_id = Some(client_id.clone());
            self.save(&saved).await?;
        }

        let response = self
            .request_tokens(&[
                ("grant_type", "authorization_code"),
                ("client_id", &client_id),
                ("code", &code),
                ("code_verifier", &attempt.verifier),
                ("redirect_uri", &attempt.redirect_uri),
                ("resource", RESOURCE),
            ])
            .await
            .map_err(|error| SignInError(format!("OpenAI gave no tokens: {error}")))?;
        let id_token = response.id_token.as_deref();
        let id_token = id_token.ok_or_else(|| fail("OpenAI sent no ID token"))?;
        let subject = self.verify(id_token, &client_id, &attempt.nonce).await?;
        if saved
            .subject
            .as_ref()
            .is_some_and(|saved| *saved != subject)
        {
            let path = self.0.file.path.display();
            return Err(SignInError(format!(
                "this is not the ChatGPT account of the saved sign-in, which stays; \
                 to change the account, delete {path} first"
            )));
        }
        saved.subject = Some(subject);
        let granted = response.scope.as_deref().is_some_and(allows_plan);
        saved.access = if granted {
            Access::Granted(response.tokens().map_err(SignInError)?)
        } else {
            Access::WithoutPlan
        };
        self.save(&saved).await?;
        if granted { Ok(()) } else { Err(without_plan()) }
    }

    /// Checks before the start that there was a sign-in. It can have ended since then,
    /// because the next one works without a restart.
    pub fn check(&self) -> Result<(), SignInError> {
        match self.0.file.read()?.map(|saved| saved.access) {
            Some(Access::Granted(_) | Access::Ended) => Ok(()),
            Some(Access::WithoutPlan) => Err(fail(
                "the sign-in with ChatGPT does not allow the use of your plan; \
                 run 'hearth-backend sign-in' again and allow it",
            )),
            Some(Access::NotSignedIn) | None => Err(fail(
                "there is no sign-in with ChatGPT; run 'hearth-backend sign-in' first",
            )),
        }
    }

    pub(crate) fn responses(&self) -> &Url {
        &self.0.addresses.responses
    }

    /// An access token for the next request. Renews it shortly before it expires.
    pub async fn access_token(&self) -> Result<String, ChatGptError> {
        let (_, tokens) = self.0.file.tokens()?;
        if tokens.expires_at - Utc::now().timestamp() > RENEW_BEFORE_S {
            return Ok(tokens.access_token);
        }
        let (token, _) = self.renew(tokens.access_token).await?;
        Ok(token)
    }

    /// An access token instead of this one, which expires soon or was refused, and whether
    /// it comes from a renewal. While a renewal of it runs, all callers get the result of
    /// that one.
    pub async fn renew(&self, old: String) -> Result<(String, bool), ChatGptError> {
        let result = {
            let mut last = self.0.last.lock().expect("no code panics with this lock");
            let (_, tokens) = self.0.file.tokens()?;
            if tokens.access_token != old {
                // It is already replaced. Another renewal can run for the new one.
                return Ok((tokens.access_token, false));
            }
            match &*last {
                Some(last) if last.old == old && !last.task.is_finished() => last.result.clone(),
                _ => {
                    let renewal = self.start_renewal(old);
                    let result = renewal.result.clone();
                    *last = Some(renewal);
                    result
                }
            }
        };
        Ok((result.await?, true))
    }

    fn start_renewal(&self, old: String) -> Renewal {
        // OpenAI accepts a refresh token only once. In a task of its own, the renewal also
        // saves the new one when the chat that waits for it closes.
        let (chatgpt, token) = (self.clone(), old.clone());
        let renewal = async move { chatgpt.renew_and_save(&token).await };
        let renewal = self.0.renewals.spawn(renewal);
        let task = renewal.abort_handle();
        let result = renewal.map(|result| result.expect("a renewal does not panic"));
        let result = result.boxed().shared();
        Renewal { old, task, result }
    }

    /// Waits for the renewals that still run. Call this before the program ends.
    pub async fn finish_renewals(&self) {
        self.0.renewals.close();
        self.0.renewals.wait().await;
    }

    async fn renew_and_save(&self, old: &str) -> Result<String, ChatGptError> {
        let file = &self.0.file;
        let lock = file.lock().await.map_err(ChatGptError::Unavailable)?;
        let (mut saved, tokens) = file.tokens()?;
        if tokens.access_token != old {
            // Another question renewed it, or the user signed in again.
            return Ok(tokens.access_token);
        }
        let client_id = saved.client_id.as_deref().unwrap_or_default();
        let renewed = self
            .request_tokens(&[
                ("grant_type", "refresh_token"),
                ("client_id", client_id),
                ("refresh_token", &tokens.refresh_token),
                ("resource", RESOURCE),
            ])
            .await;
        // The user can delete or replace the file in spite of the lock.
        let (_, current) = file.tokens()?;
        if current.access_token != old {
            return Ok(current.access_token);
        }
        let result = match renewed {
            // Without a scope in the answer, the permissions stay.
            Ok(response) if !response.scope.as_deref().is_none_or(allows_plan) => {
                saved.access = Access::WithoutPlan;
                let reason = "the sign-in does not allow the use of the plan any more";
                Err(ChatGptError::SignInEnded(reason.into()))
            }
            Ok(response) => {
                let tokens = response.tokens().map_err(ChatGptError::Unavailable)?;
                let access_token = tokens.access_token.clone();
                saved.access = Access::Granted(tokens);
                Ok(access_token)
            }
            Err(error @ ChatGptError::SignInEnded(_)) => {
                saved.access = Access::Ended;
                Err(error)
            }
            Err(error) => return Err(error),
        };
        file.write(&lock, &saved)
            .map_err(ChatGptError::Unavailable)?;
        result
    }

    /// Reads the file. The first time, this chooses the ID of this computer.
    async fn prepare(&self) -> Result<SignIn, String> {
        if let Some(saved) = self.0.file.read()? {
            return Ok(saved);
        }
        let new = SignIn {
            ext_agent_host_id: Uuid::new_v4().urn().to_string(),
            client_id: None,
            subject: None,
            access: Access::NotSignedIn,
        };
        self.save(&new).await?;
        Ok(new)
    }

    async fn save(&self, sign_in: &SignIn) -> Result<(), String> {
        let lock = self.0.file.lock().await?;
        self.0.file.write(&lock, sign_in)
    }

    fn link(&self, saved: &SignIn, attempt: &Attempt) -> Url {
        let mut url = self.0.addresses.authorize.clone();
        let mut query = url.query_pairs_mut();
        match &saved.client_id {
            Some(client_id) => query.append_pair("client_id", client_id),
            None => query
                .append_pair("client_id", FIRST_CLIENT_ID)
                .append_pair("agent_name_hint", "hearth"),
        };
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(&attempt.verifier));
        query
            .append_pair("ext_agent_host_id", &saved.ext_agent_host_id)
            .append_pair("response_type", "code")
            .append_pair("redirect_uri", &attempt.redirect_uri)
            .append_pair("scope", SCOPES)
            .append_pair("resource", RESOURCE)
            .append_pair("state", &attempt.state)
            .append_pair("nonce", &attempt.nonce)
            .append_pair("code_challenge_method", "S256")
            .append_pair("code_challenge", &challenge);
        if matches!(saved.access, Access::WithoutPlan) {
            // Without this, OpenAI would not ask again.
            query.append_pair("prompt", "consent");
        }
        drop(query);
        url
    }

    async fn request_tokens(&self, form: &[(&str, &str)]) -> Result<TokenResponse, ChatGptError> {
        let request = self.0.http.post(self.0.addresses.token.clone()).form(form);
        let failed = |error: reqwest::Error| ChatGptError::Unavailable(causes(&error));
        let response = request.send().await.map_err(failed)?;
        if !response.status().is_success() {
            let error = ChatGptError::read(response, TOKEN_LIMIT, true).await;
            let secrets = ["refresh_token", "code", "code_verifier"];
            let secrets = form.iter().filter(|(name, _)| secrets.contains(name));
            let secrets = secrets.map(|(_, value)| (*value).to_owned()).collect();
            return Err(error.redacted(&Redactor::new(secrets)));
        }
        let body = response.bytes().await.map_err(failed)?;
        // The message of serde_json can quote a token.
        serde_json::from_slice(&body)
            .map_err(|_| ChatGptError::Unavailable("invalid token response".into()))
    }

    /// Checks the ID token and returns the account.
    async fn verify(&self, token: &str, client_id: &str, nonce: &str) -> Result<String, String> {
        let request = self.0.http.get(self.0.addresses.keys.clone()).send();
        let response = request.await.and_then(Response::error_for_status);
        let failed = |error| format!("cannot read the keys of OpenAI: {}", causes(&error));
        let keys: JwkSet = response.map_err(failed)?.json().await.map_err(failed)?;

        let invalid = |error| format!("the ID token is not valid: {error}");
        let id = decode_header(token).map_err(invalid)?.kid;
        let key = id.and_then(|id| keys.find(&id));
        let key = key.ok_or("no key of OpenAI belongs to the ID token")?;
        let key = DecodingKey::from_jwk(key).map_err(invalid)?;
        let mut rules = Validation::new(Algorithm::RS256);
        rules.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        rules.set_issuer(&[&self.0.addresses.issuer]);
        rules.set_audience(&[client_id]);
        let claims = decode::<Claims>(token, &key, &rules)
            .map_err(invalid)?
            .claims;
        if claims.nonce.as_deref() != Some(nonce) {
            return Err("the ID token belongs to another sign-in".into());
        }
        Ok(claims.sub)
    }
}

fn fail(message: &str) -> SignInError {
    SignInError(message.into())
}

fn allows_plan(scopes: &str) -> bool {
    scopes.split(' ').any(|scope| scope == PLAN_SCOPE)
}

fn without_plan() -> SignInError {
    fail("hearth may not use your ChatGPT plan; run sign-in again and allow it")
}

/// 32 random bytes as text for a URL.
fn random() -> String {
    URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>())
}

/// Waits until the browser opens the callback address with this state.
async fn receive(listener: TcpListener, state: String) -> Result<Callback, String> {
    let (sender, mut receiver) = mpsc::channel(1);
    let page = async move |Query(callback): Query<Callback>| {
        if callback.state.as_ref() != Some(&state) {
            return "This link is old. Open the last link that the terminal shows.";
        }
        // Only the first answer counts.
        let _ = sender.try_send(callback);
        "hearth has the answer. Go back to the terminal."
    };
    let app = Router::new().route(CALLBACK_PATH, get(page));
    let stop = CancellationToken::new();
    let server = axum::serve(listener, app).with_graceful_shutdown(stop.clone().cancelled_owned());
    let server = tokio::spawn(server.into_future());
    let callback = receiver.recv().await;
    stop.cancel();
    // A browser can keep a connection open without a request.
    let _ = timeout(PAGE_LIMIT, server).await;
    callback.ok_or_else(|| "cannot receive the answer of the browser".into())
}

impl TokenResponse {
    /// The tokens to save for the use of the plan.
    fn tokens(self) -> Result<Tokens, String> {
        Ok(Tokens {
            access_token: self.access_token,
            refresh_token: self.refresh_token.ok_or("OpenAI sent no refresh token")?,
            expires_at: Utc::now().timestamp() + self.expires_in,
        })
    }
}

impl ChatGptError {
    /// Reads an answer that is a failure. `about_token` is for a request to the token
    /// address. The text can still contain a token of the request.
    pub(crate) async fn read(response: Response, limit: Duration, about_token: bool) -> Self {
        let status = response.status().as_u16();
        let request_id = request_id(&response);
        // Some failures have no JSON. Then the status must do.
        let body = timeout(limit, response.json()).await;
        let body: Value = body.ok().and_then(Result::ok).unwrap_or_default();
        let text = format!("Error code: {status}");
        Self::new(status, text, &body, request_id.as_deref(), about_token)
    }

    /// Reads a failure inside a reply, which has no status of its own. The text can still
    /// contain a token of the request.
    pub(crate) fn inside_reply(error: &Value, request_id: Option<&str>) -> Self {
        let status = match error_code(error) {
            Some(
                "subscription_sharing_unsupported_capability"
                | "subscription_sharing_invalid_user"
                | "subscription_sharing_user_not_eligible"
                | "subscription_sharing_route_not_supported"
                | "chatpass_v2_scope_not_authorized"
                | "chatpass_v2_invalid_authorization_context",
            ) => 403,
            _ => 500,
        };
        let text = "error during the reply".to_owned();
        Self::new(status, text, error, request_id, false)
    }

    /// The error without these secrets.
    fn redacted(self, redactor: &Redactor) -> Self {
        match self {
            Self::AllowanceUsedUp(text) => Self::AllowanceUsedUp(redactor.redact(&text)),
            Self::SignInEnded(text) => Self::SignInEnded(redactor.redact(&text)),
            Self::Refused(text) => Self::Refused(redactor.redact(&text)),
            Self::Unavailable(text) => Self::Unavailable(redactor.redact(&text)),
        }
    }

    fn new(
        status: u16,
        mut text: String,
        body: &Value,
        request_id: Option<&str>,
        about_token: bool,
    ) -> Self {
        let code = error_code(body);
        let param = body["error"]["param"].as_str();
        // An event has it at the top.
        let param = param.or_else(|| body["param"].as_str());
        // The only reason in a failure that has no code.
        let detail = body["detail"].as_str();
        for part in [code, param, detail, request_id].into_iter().flatten() {
            text = format!("{text} - {part}");
        }
        match (code, status) {
            (Some("subscription_sharing_usage_limit_exceeded"), _) => Self::AllowanceUsedUp(text),
            (Some("invalid_client"), _) => Self::Refused(text),
            (Some(code), _) if about_token && ENDED_CODES.contains(&code) => {
                Self::SignInEnded(text)
            }
            // Without one of these codes, this can be a short failure.
            (_, 401) if about_token => Self::Unavailable(text),
            (_, 408 | 409 | 429) => Self::Unavailable(text),
            (_, 400..500) => Self::Refused(text),
            _ => Self::Unavailable(text),
        }
    }
}

/// OpenAI can find a request by this. The name of the header depends on the address.
pub(crate) fn request_id(response: &Response) -> Option<String> {
    let names = ["x-oai-request-id", "openai-request-id", "x-request-id"];
    let id = names
        .iter()
        .find_map(|name| response.headers().get(*name))?;
    Some(id.to_str().ok()?.to_owned())
}

/// The code in `{"error": "code"}`, as OAuth has it, in `{"error": {"code": "code"}}`, or
/// in `{"code": "code"}`, as an event has it.
fn error_code(body: &Value) -> Option<&str> {
    let Some(error) = body.get("error") else {
        return body.get("code")?.as_str();
    };
    error.as_str().or_else(|| error.get("code")?.as_str())
}

/// The file with the sign-in. Whoever writes it holds the lock.
struct SignInFile {
    path: PathBuf,
}

impl SignInFile {
    /// `None` if there was never a sign-in.
    fn read(&self) -> Result<Option<SignIn>, String> {
        let path = self.path.display();
        let read = || {
            let mode = fs::metadata(&self.path)?.permissions().mode();
            Ok::<_, std::io::Error>((mode, fs::read(&self.path)?))
        };
        let (mode, json) = match read() {
            Ok(content) => content,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("cannot read {path}: {error}")),
        };
        if mode & 0o077 != 0 {
            return Err(format!(
                "{path} is open to other users; run 'chmod 600 {path}'"
            ));
        }
        // The message of the library can quote a token, so give only the place.
        serde_json::from_slice(&json).map(Some).map_err(|error| {
            let (line, column) = (error.line(), error.column());
            format!("{path} is not a ChatGPT sign-in at line {line}, column {column}")
        })
    }

    /// The sign-in and its tokens.
    fn tokens(&self) -> Result<(SignIn, Tokens), ChatGptError> {
        let ended = |reason: &str| Err(ChatGptError::SignInEnded(reason.into()));
        let Some(saved) = self.read().map_err(ChatGptError::Unavailable)? else {
            return ended("no sign-in with ChatGPT");
        };
        match &saved.access {
            Access::Granted(tokens) => {
                let tokens = tokens.clone();
                Ok((saved, tokens))
            }
            Access::NotSignedIn => ended("no sign-in with ChatGPT"),
            Access::WithoutPlan => ended("the sign-in does not allow the use of the plan"),
            Access::Ended => ended("the sign-in with ChatGPT has ended"),
        }
    }

    /// Waits for the lock, which the server and the sign-in command share. The end of the
    /// returned file frees it.
    async fn lock(&self) -> Result<File, String> {
        let path = self.path.with_extension("lock");
        let failed = format!("cannot lock {}", path.display());
        let lock = spawn_blocking(move || {
            let folder = path.parent().expect("the path names a file");
            fs::create_dir_all(folder)?;
            let mut options = OpenOptions::new();
            let options = options.create(true).truncate(false).write(true).mode(0o600);
            let file = options.open(path)?;
            file.lock()?;
            Ok::<_, std::io::Error>(file)
        });
        let lock = lock.await.expect("the lock does not panic");
        lock.map_err(|error| format!("{failed}: {error}"))
    }

    /// Replaces the file in one step, so that a crash leaves the old or the new one.
    fn write(&self, _lock: &File, sign_in: &SignIn) -> Result<(), String> {
        let mut json = serde_json::to_string_pretty(sign_in).expect("text is always valid JSON");
        json.push('\n');
        let new = self.path.with_extension("json.tmp");
        let replace = || {
            // A crash can leave one, with other rights.
            match fs::remove_file(&new) {
                Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
                _ => {}
            }
            let mut options = OpenOptions::new();
            let mut file = options
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&new)?;
            file.write_all(json.as_bytes())?;
            file.sync_all()?;
            fs::rename(&new, &self.path)
        };
        replace().map_err(|error| format!("cannot write {}: {error}", self.path.display()))
    }
}
