//! A fake OpenAI, with a browser in which the user approves the sign-in.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::Utc;
use hearth_backend::chatgpt::{Addresses, ChatGpt, SignInError};
use jsonwebtoken::jwk::{Jwk, JwkSet};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use rcgen::{KeyPair, PKCS_RSA_SHA256};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::time::sleep;
use url::Url;

use crate::support::{Request, started};

pub const PLAN: &str = "chatgpt.tokens.use.direct";
/// The permission that brings a refresh token.
pub const OFFLINE: &str = "offline_access";
const SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
const RESOURCE: &str = "https://api.openai.com/v1";
/// The client ID that this OpenAI issues.
pub const ISSUED: &str = "oaiapp_1";

pub type Fields = HashMap<String, String>;

static KEY: LazyLock<EncodingKey> = LazyLock::new(new_key);

pub fn new_key() -> EncodingKey {
    let pem = KeyPair::generate_for(&PKCS_RSA_SHA256)
        .unwrap()
        .serialize_pem();
    EncodingKey::from_rsa_pem(pem.as_bytes()).unwrap()
}

/// How this OpenAI answers. A test changes what must go wrong.
pub struct Answers {
    pub scope: String,
    pub expires_in: i64,
    /// Replaces parts of the callback. An empty text removes the part.
    pub callback: Vec<(&'static str, &'static str)>,
    /// Replaces parts of the ID token.
    pub claims: Value,
    pub key: EncodingKey,
    pub algorithm: Algorithm,
    /// The answer to the next requests for tokens, instead of tokens.
    pub refusal: Option<(u16, Value)>,
    /// The time that a renewal takes.
    pub renewal_time: Duration,
    /// The time that the keys take, which only a sign-in needs.
    pub keys_time: Duration,
    /// Answers the questions.
    pub reply: Box<dyn Fn(&Request) -> Response + Send>,
}

#[derive(Default)]
struct Records {
    links: Vec<Fields>,
    exchanges: Vec<Fields>,
    renewals: Vec<Fields>,
    questions: Vec<Value>,
    /// The number of the last tokens.
    tokens: usize,
}

struct Shared {
    url: String,
    answers: Mutex<Answers>,
    records: Mutex<Records>,
}

#[derive(Clone)]
pub struct OpenAi(Arc<Shared>);

impl OpenAi {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let openai = Self(Arc::new(Shared {
            url: format!("http://{}", listener.local_addr().unwrap()),
            answers: Mutex::new(Answers {
                scope: SCOPES.into(),
                expires_in: 3600,
                callback: Vec::new(),
                claims: json!({}),
                key: KEY.clone(),
                algorithm: Algorithm::RS256,
                refusal: None,
                renewal_time: Duration::ZERO,
                keys_time: Duration::ZERO,
                reply: Box::new(|_| replying(&["ok"])),
            }),
            records: Mutex::default(),
        }));
        let app = Router::new()
            .route("/token", post(tokens))
            .route("/keys", get(keys))
            .route("/responses", post(responses))
            .with_state(openai.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        openai
    }

    pub fn addresses(&self) -> Addresses {
        let url = |path: &str| Url::parse(&format!("{}{path}", self.0.url)).unwrap();
        Addresses {
            issuer: self.0.url.clone(),
            authorize: url("/authorize"),
            token: url("/token"),
            keys: url("/keys"),
            responses: url("/responses"),
        }
    }

    pub fn answers(&self) -> MutexGuard<'_, Answers> {
        self.0.answers.lock().unwrap()
    }

    fn records(&self) -> MutexGuard<'_, Records> {
        self.0.records.lock().unwrap()
    }

    /// The parameters of each link that the browser opened.
    pub fn links(&self) -> Vec<Fields> {
        self.records().links.clone()
    }

    pub fn exchanges(&self) -> Vec<Fields> {
        self.records().exchanges.clone()
    }

    pub fn renewals(&self) -> Vec<Fields> {
        self.records().renewals.clone()
    }

    /// The bodies of all questions until now.
    pub fn questions(&self) -> Vec<Value> {
        self.records().questions.clone()
    }

    /// Opens the link, approves it, and goes to the callback address.
    pub async fn browse(self, link: Url) {
        let link: Fields = link.query_pairs().into_owned().collect();
        self.records().links.push(link.clone());
        let mut callback: Fields = [("code", "code-1"), ("client_id", ISSUED)]
            .map(|(name, value)| (name.into(), value.into()))
            .into();
        callback.insert("state".into(), link["state"].clone());
        for (name, value) in &self.answers().callback {
            callback.insert((*name).into(), (*value).into());
        }
        callback.retain(|_, value| !value.is_empty());
        let url = Url::parse_with_params(&link["redirect_uri"], callback).unwrap();
        let page = reqwest::get(url).await.unwrap().text().await.unwrap();
        assert!(page.contains("Go back to the terminal"), "{page}");
    }

    fn new_tokens(&self) -> Value {
        let mut records = self.records();
        records.tokens += 1;
        let number = records.tokens;
        let answers = self.answers();
        let mut tokens = json!({
            "access_token": format!("access-{number}"),
            "token_type": "Bearer",
            "expires_in": answers.expires_in,
            "scope": answers.scope,
        });
        if answers.scope.contains(OFFLINE) {
            tokens["refresh_token"] = format!("refresh-{number}").into();
        }
        tokens
    }

    fn id_token(&self) -> String {
        let mut claims = json!({
            "iss": self.0.url,
            "aud": ISSUED,
            "sub": "user-1",
            "exp": Utc::now().timestamp() + 3600,
            "nonce": self.links().last().unwrap()["nonce"],
        });
        let answers = self.answers();
        for (name, value) in answers.claims.as_object().unwrap() {
            claims[name] = value.clone();
        }
        let mut header = Header::new(answers.algorithm);
        header.kid = Some("key-1".into());
        encode(&header, &claims, &answers.key).unwrap()
    }
}

async fn keys(State(openai): State<OpenAi>) -> Json<JwkSet> {
    let time = openai.answers().keys_time;
    sleep(time).await;
    let mut key = Jwk::from_encoding_key(&KEY, Algorithm::RS256).unwrap();
    key.common.key_id = Some("key-1".into());
    Json(JwkSet { keys: vec![key] })
}

async fn responses(
    State(openai): State<OpenAi>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let mut records = openai.records();
    records.questions.push(body.clone());
    let number = records.questions.len();
    drop(records);
    let request = Request {
        number,
        headers,
        body,
    };
    (openai.answers().reply)(&request)
}

/// One event of a reply.
pub fn event(event: &Value) -> String {
    let name = event["type"].as_str().unwrap();
    format!("event: {name}\ndata: {event}\n\n")
}

pub fn delta(text: &str) -> String {
    event(&json!({"type": "response.output_text.delta", "delta": text}))
}

pub fn completed() -> String {
    event(&json!({"type": "response.completed", "response": {"status": "completed"}}))
}

/// A complete reply.
pub fn replying(pieces: &[&str]) -> Response {
    let mut events = vec![event(&json!({"type": "response.created", "response": {}}))];
    events.extend(pieces.iter().map(|text| delta(text)));
    events.push(completed());
    started(events)
}

fn oauth_error(code: &str) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"error": code}))).into_response()
}

/// Gives tokens only for a request that the documentation of OpenAI allows.
async fn tokens(State(openai): State<OpenAi>, Form(form): Form<Fields>) -> Response {
    let renewal = form["grant_type"] == "refresh_token";
    let last = openai.records().tokens;
    if renewal {
        openai.records().renewals.push(form.clone());
        let time = openai.answers().renewal_time;
        sleep(time).await;
    } else {
        openai.records().exchanges.push(form.clone());
    }
    if let Some((status, body)) = openai.answers().refusal.clone() {
        return (StatusCode::from_u16(status).unwrap(), Json(body)).into_response();
    }
    if form["client_id"] != ISSUED {
        return oauth_error("invalid_client");
    }
    assert_eq!(form["resource"], RESOURCE);
    if renewal {
        if form["refresh_token"] != format!("refresh-{last}") {
            return oauth_error("refresh_token_reused");
        }
        return Json(openai.new_tokens()).into_response();
    }
    let link = openai.links().pop().unwrap();
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(&form["code_verifier"]));
    if form["code"] != "code-1"
        || link["code_challenge"] != challenge
        || link["redirect_uri"] != form["redirect_uri"]
    {
        return oauth_error("invalid_grant");
    }
    let mut tokens = openai.new_tokens();
    tokens["id_token"] = openai.id_token().into();
    Json(tokens).into_response()
}

/// A folder with the sign-in file of one computer.
pub struct Computer {
    pub folder: TempDir,
    pub openai: OpenAi,
}

impl Computer {
    /// A computer that never signed in.
    pub async fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let openai = OpenAi::start().await;
        Self { folder, openai }
    }

    pub async fn signed_in() -> Self {
        let computer = Self::new().await;
        computer.sign_in().await.unwrap();
        computer
    }

    pub fn path(&self) -> PathBuf {
        self.folder.path().join("config/chatgpt.json")
    }

    /// The content of the sign-in file.
    pub fn file(&self) -> Value {
        serde_json::from_slice(&std::fs::read(self.path()).unwrap()).unwrap()
    }

    /// The sign-in as a program sees it that starts now.
    pub fn chatgpt(&self) -> ChatGpt {
        ChatGpt::new(self.path(), self.openai.addresses()).unwrap()
    }

    /// Runs the sign-in, and the user approves it in the browser.
    pub async fn sign_in(&self) -> Result<(), SignInError> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let browse = |link: &Url| {
            tokio::spawn(self.openai.clone().browse(link.clone()));
        };
        self.chatgpt().sign_in(listener, browse).await
    }
}
