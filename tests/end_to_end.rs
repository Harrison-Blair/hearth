//! The terminal chat and the push-to-talk with the server and a fake model.

#[allow(dead_code)]
#[path = "../apps/talk/tests/common/mod.rs"]
mod talk;

use std::collections::HashMap;
use std::convert::Infallible;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::header;
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use futures_util::stream;
use hearth_backend::chatgpt::{Addresses, ChatGpt};
use hearth_backend::config;
use hearth_backend::devices::DeviceStore;
use hearth_backend::llm::LlmClient;
use hearth_backend::server::Server;
use hearth_chat::client::ChatClient;
use hearth_config::Environment;
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::{ChildStdout, Command};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::time::timeout;

type Requests = Arc<Mutex<Vec<Value>>>;

/// Starts a model that always replies "Hello, world!" in two pieces. Gives its URL
/// and the requests that it receives.
async fn start_model() -> (String, Requests) {
    let requests = Requests::default();
    let received = requests.clone();
    let reply = async move |Json(body): Json<Value>| {
        received.lock().unwrap().push(body);
        let events = [
            json!({"delta": {"content": "Hello, "}, "finish_reason": null}),
            json!({"delta": {"content": "world!"}, "finish_reason": null}),
            json!({"delta": {}, "finish_reason": "stop"}),
        ]
        .map(|choice| format!("data: {}\n\n", json!({"choices": [choice]})));
        let body = events.concat() + "data: [DONE]\n\n";
        ([(header::CONTENT_TYPE, "text/event-stream")], body).into_response()
    };
    let app = Router::new().route("/v1/chat/completions", post(reply));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, requests)
}

#[tokio::test]
async fn the_chat_client_gets_the_reply_from_the_server() {
    let (model_url, requests) = start_model().await;
    let folder = tempfile::tempdir().unwrap();
    let (server, token) = start_server(&model_url, folder.path()).await;

    let url = format!("ws://{}", server.address());
    let mut client = ChatClient::connect(&url, "desk", &token).await.unwrap();
    let mut pieces = String::new();
    let result = client.ask("hello there", |piece| pieces.push_str(piece));
    let result = result.await.unwrap();

    assert_eq!(result.error, None);
    assert!(!result.turn_id.is_empty());
    assert_eq!(result.text, "Hello, world!");
    assert_eq!(pieces, "Hello, world!");
    let messages = json!([{"role": "user", "content": "[desk] hello there"}]);
    assert_eq!(requests.lock().unwrap()[0]["messages"], messages);
    client.close().await;
    server.stop().await;
}

/// Starts a server that knows the device "desk". Gives also the token of the device.
async fn start_server(model_url: &str, folder: &Path) -> (Server, String) {
    let settings = folder.join("backend.yaml");
    let events = folder.join("events");
    let yaml = format!(
        "server: {{host: 127.0.0.1, port: 0}}\n\
         providers: {{stub: {{base_url: '{model_url}'}}}}\n\
         roles: {{fast: {{provider: stub, model: stub-model}}}}\n\
         events: {{dir: '{}'}}\n",
        events.display()
    );
    fs::write(&settings, yaml).unwrap();
    let variables: [(&str, &str); 0] = [];
    let environment = Environment::with_variables(variables, &folder.join(".env")).unwrap();
    let config = config::load(&settings, &environment).unwrap();
    let devices = DeviceStore::new(folder.join("devices.yaml"));
    let token = devices.add("desk").unwrap();
    let chatgpt = ChatGpt::new(folder.join("chatgpt.json"), Addresses::openai()).unwrap();
    let llm = LlmClient::new(&config, "fast", &environment, chatgpt).unwrap();
    let server = Server::start(&config, devices, llm).await.unwrap();
    (server, token)
}

/// Builds the programs and gives their paths. Cargo gives a test only the programs of
/// its own package.
async fn build_programs() -> HashMap<String, PathBuf> {
    let output = Command::new(env!("CARGO"))
        .args(["build", "--workspace", "--bins", "--locked"])
        .arg("--message-format=json")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .stderr(Stdio::inherit())
        .output()
        .await
        .unwrap();
    assert!(output.status.success());
    let messages = str::from_utf8(&output.stdout).unwrap().lines();
    messages
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter_map(|message| {
            let path = message["executable"].as_str()?;
            Some((message["target"]["name"].as_str()?.into(), path.into()))
        })
        .collect()
}

/// Copies an example file of the settings with these changes.
fn copy_example(name: &str, folder: &Path, changes: &[(&str, &str)]) {
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../config");
    let example = examples.join(format!("{name}.example.yaml"));
    let mut yaml = fs::read_to_string(example).unwrap();
    for (old, new) in changes {
        assert!(yaml.contains(old), "{old} is not in the example");
        yaml = yaml.replace(old, new);
    }
    fs::write(folder.join(format!("config/{name}.yaml")), yaml).unwrap();
}

/// Reads until the output ends with this text.
async fn read_until(output: &mut (impl AsyncReadExt + Unpin), end: &str) -> String {
    let mut text = Vec::new();
    let reading = async {
        while !text.ends_with(end.as_bytes()) {
            text.push(output.read_u8().await.expect("the program ended"));
        }
    };
    let result = timeout(Duration::from_secs(10), reading).await;
    let text = String::from_utf8(text).unwrap();
    assert!(result.is_ok(), "no {end:?} in {text:?}");
    text
}

/// The steps of "Run locally" in AGENTS.md, with the local provider instead of a sign-in.
#[tokio::test]
async fn the_programs_work_together() {
    let programs = build_programs().await;
    let (model_url, _) = start_model().await;
    let folder = tempfile::tempdir().unwrap();
    let folder = folder.path();
    fs::create_dir(folder.join("config")).unwrap();
    let command = |name: &str| {
        let mut command = Command::new(&programs[name]);
        command
            .current_dir(folder)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        command
    };

    let changes = [
        ("0.0.0.0", "127.0.0.1"),
        ("port: 8765", "port: 0"),
        ("http://localhost:11434/v1", &model_url),
        ("    provider: chatgpt", "    provider: local"),
        ("gpt-6.2-sol", "gemma4:e2b"),
        ("    reasoning_effort: low", "    "),
    ];
    copy_example("backend", folder, &changes);
    let added = command("hearth-backend")
        .args(["add-device", "desk"])
        .output();
    let added = added.await.unwrap();
    assert!(added.status.success());
    let token = str::from_utf8(&added.stdout).unwrap().trim_end();

    let mut server = command("hearth-backend").arg("serve").spawn().unwrap();
    let mut line = String::new();
    let mut output = BufReader::new(server.stdout.take().unwrap());
    output.read_line(&mut line).await.unwrap();
    let start = "hearth-backend listening on ";
    let url = line.trim_end().strip_prefix(start).expect("the address");

    let changes = [
        ("ws://127.0.0.1:8765", url),
        ("replace-with-device-token", token),
    ];
    copy_example("chat", folder, &changes);
    let mut chat = command("hearth-chat").spawn().unwrap();
    let mut keyboard = chat.stdin.take().unwrap();
    let mut screen = chat.stdout.take().unwrap();
    read_until(&mut screen, "> ").await;
    keyboard.write_all(b"hello there\n").await.unwrap();
    assert_eq!(read_until(&mut screen, "> ").await, "Hello, world!\n> ");

    let id = server.id().unwrap().try_into().unwrap();
    kill(Pid::from_raw(id), Signal::SIGINT).unwrap();
    let ended = timeout(Duration::from_secs(10), server.wait()).await;
    assert_eq!(ended.expect("the server ends").unwrap().code(), Some(0));

    // The chat shows the clean close at its next line.
    keyboard.write_all(b"again\n").await.unwrap();
    let ended = timeout(Duration::from_secs(10), chat.wait_with_output()).await;
    let ended = ended.expect("the chat ends").unwrap();
    assert_eq!(ended.status.code(), Some(0));
    let errors = str::from_utf8(&ended.stderr).unwrap();
    assert_eq!(errors, "\nhearth-chat: connection closed (1001)\n");
}

/// Starts a model whose replies the test writes. Gives its URL, and for each request
/// its messages and the sender of the reply. A dropped sender ends the reply.
async fn start_slow_model() -> (String, UnboundedReceiver<(Value, UnboundedSender<String>)>) {
    let (sender, requests) = mpsc::unbounded_channel();
    let reply = async move |Json(mut body): Json<Value>| {
        let (reply, pieces) = mpsc::unbounded_channel::<String>();
        sender.send((body["messages"].take(), reply)).unwrap();
        let events = stream::unfold(pieces, async |mut pieces| {
            Some((Ok::<_, Infallible>(pieces.recv().await?), pieces))
        });
        let events = Body::from_stream(events);
        ([(header::CONTENT_TYPE, "text/event-stream")], events).into_response()
    };
    let app = Router::new().route("/v1/chat/completions", post(reply));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, requests)
}

fn piece(text: &str) -> String {
    let choice = json!({"delta": {"content": text}, "finish_reason": null});
    format!("data: {}\n\n", json!({"choices": [choice]}))
}

fn done() -> String {
    let choice = json!({"delta": {}, "finish_reason": "stop"});
    format!("data: {}\n\ndata: [DONE]\n\n", json!({"choices": [choice]}))
}

#[tokio::test]
#[ignore = "needs the speech model"]
async fn spoken_and_typed_questions_share_one_conversation() {
    let programs = build_programs().await;
    let (model_url, mut requests) = start_slow_model().await;
    let folder = tempfile::tempdir().unwrap();
    let folder = folder.path();
    let (server, token) = start_server(&model_url, folder).await;
    fs::create_dir(folder.join("config")).unwrap();
    let url = format!("ws://{}", server.address());
    let changes = [
        ("ws://127.0.0.1:8765", url.as_str()),
        ("replace-with-device-token", &token),
    ];
    copy_example("chat", folder, &changes);
    let microphone = talk::Microphone::new(folder, &talk::to_48_khz_stereo(&talk::test_clip()));
    let start = |name: &str| {
        let mut command = Command::new(&programs[name]);
        microphone.connect(&mut command, folder);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let mut talk = start("hearth-talk");
    let mut keyboard = talk.stdin.take().unwrap();
    let mut screen = talk.stdout.take().unwrap();
    let mut errors = BufReader::new(talk.stderr.take().unwrap());
    let mut speak = async |screen: &mut ChildStdout| {
        read_until(screen, "speak.").await;
        keyboard.write_all(b"\n").await.unwrap();
        read_until(screen, "send.").await;
        microphone.wait();
        keyboard.write_all(b"\n").await.unwrap();
        let shown = read_until(screen, "\n").await;
        shown.strip_prefix("> ").unwrap().trim_end().to_owned()
    };
    let user = |text: &str| json!({"role": "user", "content": format!("[desk] {text}")});
    let assistant = |text: &str| json!({"role": "assistant", "content": text});

    // The first piece is on the screen before the model sends the second one.
    let words = speak(&mut screen).await;
    talk::assert_words(&words);
    let (messages, reply) = requests.recv().await.unwrap();
    assert_eq!(messages, json!([user(&words)]));
    reply.send(piece("About ")).unwrap();
    read_until(&mut screen, "About ").await;
    reply.send(piece("7 minutes.") + &done()).unwrap();
    read_until(&mut screen, "7 minutes.\n").await;

    // A typed question sees the spoken one.
    let mut chat = start("hearth-chat");
    let mut typing = chat.stdin.take().unwrap();
    typing.write_all(b"and for two\n").await.unwrap();
    let (messages, reply) = requests.recv().await.unwrap();
    let mut history = vec![
        user(&words),
        assistant("About 7 minutes."),
        user("and for two"),
    ];
    assert_eq!(messages, json!(history));
    reply.send(piece("The same.") + &done()).unwrap();
    read_until(&mut chat.stdout.take().unwrap(), "The same.\n").await;

    // After a reply that breaks off, the next question works.
    speak(&mut screen).await;
    let (_, reply) = requests.recv().await.unwrap();
    reply.send(piece("Half")).unwrap();
    read_until(&mut screen, "Half").await;
    drop(reply);
    let mut error = String::new();
    errors.read_line(&mut error).await.unwrap();
    assert!(
        error.ends_with("The assistant is unavailable. Try again.\n"),
        "{error}"
    );
    // The model can set other punctuation this time.
    let words = speak(&mut screen).await;
    let (messages, reply) = requests.recv().await.unwrap();
    history.extend([assistant("The same."), user(&words)]);
    assert_eq!(messages, json!(history));
    reply.send(piece("Full.") + &done()).unwrap();
    read_until(&mut screen, "Full.\n").await;

    // The end of the server ends the program at the next question.
    server.stop().await;
    speak(&mut screen).await;
    let ended = timeout(Duration::from_secs(10), talk.wait()).await;
    assert_eq!(ended.expect("the program ends").unwrap().code(), Some(0));
    let mut end = String::new();
    errors.read_to_string(&mut end).await.unwrap();
    assert_eq!(end, "\nhearth-talk: connection closed (1001)\n");
}
