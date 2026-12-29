//! The program `hearth-backend` as USER starts it.

use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Output, Stdio};
use std::time::Duration;

use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout};
use url::Url;

use crate::devices::PYTHON_FILE;
use crate::support::{Client, Log, Model, settings};

/// The program in a folder, without the variables of this computer.
fn program(folder: &Path, arguments: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hearth-backend"));
    command
        .args(arguments)
        .current_dir(folder)
        .env_clear()
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}

async fn run(folder: &Path, arguments: &[&str]) -> Output {
    let output = program(folder, arguments).output();
    let output = timeout(Duration::from_secs(10), output).await;
    output.expect("the program ends").unwrap()
}

fn errors(output: &Output) -> &str {
    str::from_utf8(&output.stderr).unwrap()
}

/// A folder with `config/backend.yaml`.
fn folder(yaml: &str) -> TempDir {
    let folder = tempfile::tempdir().unwrap();
    fs::create_dir(folder.path().join("config")).unwrap();
    fs::write(folder.path().join("config/backend.yaml"), yaml).unwrap();
    folder
}

/// Starts the server and reads its address.
async fn serve(mut command: Command) -> (Child, String) {
    let mut child = command.spawn().unwrap();
    let mut output = BufReader::new(child.stdout.as_mut().unwrap());
    let mut line = String::new();
    output.read_line(&mut line).await.unwrap();
    let start = "hearth-backend listening on ";
    let Some(url) = line.trim_end().strip_prefix(start) else {
        let mut text = String::new();
        let errors = child.stderr.as_mut().unwrap();
        errors.read_to_string(&mut text).await.unwrap();
        panic!("no address: {line}{text}");
    };
    (child, url.to_owned())
}

#[tokio::test]
async fn settings_errors_name_the_problem() {
    let folder = tempfile::tempdir().unwrap();
    let output = run(folder.path(), &["serve"]).await;
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        errors(&output),
        "hearth-backend: config file not found: config/backend.yaml\n"
    );
}

#[tokio::test]
async fn settings_errors_do_not_show_a_key() {
    let yaml = settings("http://localhost/v1", Path::new("."), "");
    for (name, setting) in [
        ("api_key", "providers.<name>: unknown setting"),
        ("api_key_env", "providers.<name>.api_key_env"),
    ] {
        let wrong = format!("{name}: super-secret-value");
        let folder = folder(&yaml.replace("api_key_env: STUB_KEY", &wrong));
        let output = run(folder.path(), &["serve"]).await;
        assert_eq!(output.status.code(), Some(1));
        let start = format!("hearth-backend: invalid config config/backend.yaml: {setting}");
        assert!(errors(&output).starts_with(&start), "{}", errors(&output));
        assert!(!errors(&output).contains("super-secret-value"));
    }
}

/// A key that replaced a name leaves the settings below it as they were.
#[tokio::test]
async fn settings_errors_do_not_show_a_key_in_the_place_of_a_name() {
    let good = "\
server: {port: 0}
providers:
  local:
    base_url: http://localhost/v1
  openrouter:
    base_url: https://localhost/v1
    api_key_env: OPENROUTER_API_KEY
roles:
  fast:
    provider: local
    model: m
  slow:
    provider: openrouter
    model: m
";
    let capital = "sk-proj-FakeKey9QQQ";
    let small = "sk-or-v1-123abc456def";
    let provider = |key: &str| good.replace("openrouter:", &format!("{key}:"));
    let used = |key: &str| {
        let yaml = provider(key).replace("provider: local", "provider: openrouter");
        yaml.replace("provider: openrouter", &format!("provider: {key}"))
    };
    let role = |name: &str, key: &str| good.replace(name, &format!("{key}:"));
    let bad_url = |yaml: String| yaml.replace("https://localhost", "localhost");
    let no_model = |yaml: String| yaml.replace("openrouter\n    model: m", "openrouter");

    let rule = "must match [a-z0-9]+([_-][a-z0-9]+)*";
    let bad_provider = format!("a name in providers {rule}");
    let bad_role = format!("a name in roles {rule}");
    let url = "providers.<name>.base_url: must be an http(s) URL with a host";
    let model = "roles.<name>.model: this setting is missing";
    let variable = "providers.<name>.api_key_env names a variable that is not set in the \
                    environment or .env; it is the provider of roles.fast";
    for (yaml, problem) in [
        (provider(capital), &*bad_provider),
        (provider(small), "roles.<name>.provider is not in providers"),
        (bad_url(provider(capital)), url),
        (bad_url(provider(small)), url),
        (used(small), variable),
        (role("slow:", capital), &*bad_role),
        (role("fast:", small), "roles.fast is required"),
        (no_model(role("slow:", capital)), model),
        (no_model(role("slow:", small)), model),
    ] {
        let output = run(folder(&yaml).path(), &["serve"]).await;
        assert_eq!(output.status.code(), Some(1));
        let expected = format!("hearth-backend: invalid config config/backend.yaml: {problem}\n");
        assert_eq!(errors(&output), expected);
    }
}

#[tokio::test]
async fn a_line_in_dotenv_without_a_value_gives_a_warning() {
    let folder = tempfile::tempdir().unwrap();
    let text = "# comment\nEMPTY=\n\nHEARTH_SERVER__HOST\nexport NAME # comment\nLAST=x\n";
    fs::write(folder.path().join(".env"), text).unwrap();
    let output = run(folder.path(), &["serve"]).await;
    assert_eq!(
        errors(&output),
        "warning: .env: ignored line 4, which is not NAME=value\n\
         warning: .env: ignored line 5, which is not NAME=value\n\
         hearth-backend: config file not found: config/backend.yaml\n"
    );
}

#[tokio::test]
async fn a_port_in_use_is_an_error() {
    let used = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = used.local_addr().unwrap().to_string();
    let yaml = settings("http://localhost/v1", Path::new("."), "");
    let yaml = yaml.replace(
        "port: 0",
        &format!("port: {}", used.local_addr().unwrap().port()),
    );
    let folder = folder(&yaml.replace(", api_key_env: STUB_KEY", ""));
    let output = run(folder.path(), &["serve"]).await;
    assert_eq!(output.status.code(), Some(1));
    assert!(errors(&output).contains(&address), "{}", errors(&output));
}

#[tokio::test]
async fn devices_are_added_and_removed() {
    let folder = tempfile::tempdir().unwrap();
    let run = |arguments| run(folder.path(), arguments);
    let added = run(&["add-device", "desk"]).await;
    assert_eq!(added.status.code(), Some(0));
    let token = str::from_utf8(&added.stdout).unwrap().trim_end();
    // 32 random bytes in URL-safe Base64.
    assert_eq!(token.len(), 43);
    let file = folder.path().join("config/devices.yaml");
    assert!(!fs::read_to_string(&file).unwrap().contains(token));

    let again = run(&["add-device", "desk"]).await;
    assert_eq!(again.status.code(), Some(1));
    assert!(errors(&again).contains("already exists"));

    assert_eq!(run(&["remove-device", "desk"]).await.status.code(), Some(0));
    let again = run(&["remove-device", "desk"]).await;
    assert_eq!(again.status.code(), Some(1));
    assert!(errors(&again).contains("does not exist"));
}

#[tokio::test]
async fn a_wrong_command_gives_code_2_and_help_gives_code_0() {
    let folder = tempfile::tempdir().unwrap();
    for (arguments, code) in [
        (&["--help"][..], 0),
        (&[], 2),
        (&["start"], 2),
        (&["add-device"], 2),
    ] {
        let output = run(folder.path(), arguments).await;
        assert_eq!(output.status.code(), Some(code), "{arguments:?}");
    }
}

/// The files of today: the example settings, a registry from Python, and variables in
/// capital and small letters.
#[tokio::test]
async fn the_server_starts_with_existing_files() {
    let model = Model::replying(&["Hi there."]).await;
    let example = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../config/backend.example.yaml"
    );
    let folder = folder(&fs::read_to_string(example).unwrap());
    fs::write(folder.path().join("config/devices.yaml"), PYTHON_FILE).unwrap();
    let dotenv = "LOCALHOST=127.0.0.1\nhearth_server__host=${LOCALHOST}\n";
    fs::write(folder.path().join(".env"), dotenv).unwrap();
    let mut command = program(folder.path(), &["serve"]);
    command.env("hearth_server__port", "0");
    command.env("HEARTH_PROVIDERS__LOCAL__BASE_URL", &model.url);
    let (_child, url) = serve(command).await;
    assert!(url.starts_with("ws://127.0.0.1:"), "{url}");

    let mut client = Client::connect(&url).await;
    client.hello("desk", "token-from-python").await;
    assert_eq!(client.ask("t1", "hello").await.unwrap(), "Hi there.");
    assert_eq!(model.requests()[0]["model"], "gemma4:e2b");
    let log = Log(folder.path().join("data/events"));
    log.wait_for("reply", 1).await;
}

#[tokio::test]
async fn ctrl_c_closes_the_chats_and_ends_with_code_0() {
    let model = Model::replying(&["ok"]).await;
    let folder = folder(&settings(&model.url, Path::new("."), ""));
    let config = folder.path().join("config/devices.yaml");
    fs::write(config, PYTHON_FILE).unwrap();
    let mut command = program(folder.path(), &["serve"]);
    command.env("STUB_KEY", "k");
    let (mut child, url) = serve(command).await;
    let mut clients = [Client::connect(&url).await, Client::connect(&url).await];
    for client in &mut clients {
        client.hello("desk", "token-from-python").await;
        client.ask("t1", "hi").await.unwrap();
    }

    let id = Pid::from_raw(child.id().unwrap().try_into().unwrap());
    kill(id, Signal::SIGINT).unwrap();
    for client in &mut clients {
        assert_eq!(client.close_code().await, 1001);
    }
    let status = timeout(Duration::from_secs(5), child.wait()).await;
    assert_eq!(status.unwrap().unwrap().code(), Some(0));
    assert_eq!(
        Log(folder.path().join("events")).of("disconnected").len(),
        2
    );
}

/// The user refuses in the browser, so the program asks OpenAI for nothing.
#[tokio::test]
async fn sign_in_shows_the_link_and_opens_the_browser() {
    let folder = tempfile::tempdir().unwrap();
    let browser = folder.path().join("xdg-open");
    fs::write(&browser, "#!/bin/sh\necho \"$1\" > opened\n").unwrap();
    fs::set_permissions(&browser, Permissions::from_mode(0o755)).unwrap();
    let mut command = program(folder.path(), &["sign-in"]);
    command.env("PATH", folder.path());
    let mut child = command.spawn().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    for expected in [
        "Your questions and the recent conversation will go to OpenAI.",
        "Open this link to continue with ChatGPT:",
    ] {
        assert_eq!(lines.next_line().await.unwrap().unwrap(), expected);
    }
    let link = lines.next_line().await.unwrap().unwrap();
    let start = "https://auth.openai.com/api/accounts/authorize?";
    assert!(link.starts_with(start), "{link}");
    let opened = folder.path().join("opened");
    let there = async {
        while fs::read_to_string(&opened).unwrap_or_default() != format!("{link}\n") {
            sleep(Duration::from_millis(10)).await;
        }
    };
    timeout(Duration::from_secs(10), there).await.unwrap();

    let link = Url::parse(&link).unwrap();
    let value = |name| link.query_pairs().find(|pair| pair.0 == name).unwrap().1;
    let callback = value("redirect_uri");
    assert_eq!(callback, "http://127.0.0.1:8766/auth/callback");
    let answer = [("error", "access_denied"), ("state", &value("state"))];
    let answer = Url::parse_with_params(&callback, answer).unwrap();
    reqwest::get(answer).await.unwrap();
    let output = child.wait_with_output().await.unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        errors(&output),
        "hearth-backend: hearth may not use your ChatGPT plan; run sign-in again and allow it\n"
    );
}
