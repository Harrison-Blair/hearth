//! The settings file, the variables that override it, and the API key.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use hearth_chat::config::ChatConfig;
use hearth_config::Environment;
use tempfile::TempDir;

use crate::support::{Model, command, folder, run, settings};

const YAML: &str = "base_url: http://localhost/v1\nmodel: m\n";

fn example() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/chat.example.yaml")
}

fn load(yaml: &str, variables: &[(&str, &str)]) -> Result<ChatConfig, String> {
    let folder = folder(yaml);
    let environment = Environment::with_variables(variables.iter().copied(), Path::new("no .env"));
    let path = folder.path().join("config/chat.yaml");
    ChatConfig::load(&path, &environment.unwrap()).map_err(|error| error.to_string())
}

/// The error of the program for these settings. It starts no chat.
async fn error(yaml: &str, variables: &[(&str, &str)]) -> String {
    let folder = folder(yaml);
    let mut chat = command(folder.path());
    let (code, output, error) = run(chat.envs(variables.iter().copied()), "").await;
    assert_eq!((code, output.as_str()), (Some(1), ""));
    let start = "hearth-chat: invalid config config/chat.yaml: ";
    let problem = error.strip_prefix(start).expect(&error);
    problem.trim_end().to_owned()
}

#[test]
fn the_example_explains_each_setting_and_loads() {
    let text = fs::read_to_string(example()).unwrap();
    for line in text.lines() {
        assert!(line.contains('#'), "no comment: {line}");
    }
    let config = load(&text, &[]).unwrap();
    assert_eq!(config.base_url.as_str(), "http://localhost:11434/v1");
    assert_eq!(config.model, "hearth-gemma4");
    assert_eq!(config.api_key, None);
    assert_eq!(config.timeout, Duration::from_secs(300));

    // The setting for the key works when its line is no comment any more.
    let text = text.replace("# api_key_env", "api_key_env");
    let config = load(&text, &[("OPENROUTER_API_KEY", "k")]).unwrap();
    assert_eq!(config.api_key.as_deref(), Some("k"));
}

/// The steps of "Run locally" in AGENTS.md.
#[tokio::test]
async fn the_example_is_enough_to_start_the_chat() {
    let model = Model::replying(&["Hi there."]).await;
    let folder = folder(&fs::read_to_string(example()).unwrap());
    let mut chat = command(folder.path());
    chat.env("HEARTH_CHAT__BASE_URL", &model.url);
    let result = run(&mut chat, "hello\n").await;
    assert_eq!(result, (Some(0), "> Hi there.\n> ".into(), String::new()));
    assert_eq!(model.requests()[0]["model"], "hearth-gemma4");
}

#[test]
fn the_timeout_can_be_absent() {
    let config = load(YAML, &[]).unwrap();
    assert_eq!(config.timeout, Duration::from_secs(30));
}

#[test]
fn a_variable_overrides_the_file() {
    let config = load(YAML, &[("HEARTH_CHAT__MODEL", "other")]).unwrap();
    assert_eq!(config.model, "other");
}

#[tokio::test]
async fn a_key_comes_from_the_environment_or_dotenv() {
    let model = Model::start(|request| async move {
        crate::support::reply(&[request.headers["authorization"].to_str().unwrap()])
    })
    .await;
    let folder = folder(&format!("{}api_key_env: STUB_KEY\n", settings(&model.url)));
    fs::write(folder.path().join(".env"), "STUB_KEY=from-dotenv\n").unwrap();
    let mut chat = command(folder.path());
    let (_, output, _) = run(&mut chat, "hi\n").await;
    assert_eq!(output, "> Bearer from-dotenv\n> ");
    chat.env("STUB_KEY", "from-environment");
    let (_, output, _) = run(&mut chat, "hi\n").await;
    assert_eq!(output, "> Bearer from-environment\n> ");
}

#[tokio::test]
async fn a_key_variable_that_is_not_set_is_an_error() {
    // The setting can hold the key itself by mistake.
    let yaml = format!("{YAML}api_key_env: sk-secret\n");
    let problem = "api_key_env names a variable that is not set in the environment or .env";
    assert_eq!(error(&yaml, &[]).await, problem);
    assert_eq!(error(&yaml, &[("sk-secret", " ")]).await, problem);
}

#[tokio::test]
async fn the_settings_of_the_old_chat_are_an_error() {
    let yaml = "backend_url: ws://127.0.0.1:8765\ndevice_id: desk\ntoken: secret-token\n";
    assert_eq!(
        error(yaml, &[]).await,
        "unknown setting, possible are base_url, model, api_key_env, timeout_s"
    );
}

#[tokio::test]
async fn a_wrong_url_is_an_error() {
    for url in [
        "ftp://example.com/v1",
        "example.com/v1",
        "http://",
        "http:///127.0.0.1:11434/v1",
        "http://x:99999/v1",
        "http://x/a b",
        " http://x/v1",
    ] {
        let problem = "base_url: must be an http(s) URL with a host";
        let yaml = format!("base_url: '{url}'\nmodel: m\n");
        assert_eq!(error(&yaml, &[]).await, problem, "{url}");
        let variables = [("HEARTH_CHAT__BASE_URL", url)];
        assert_eq!(error(YAML, &variables).await, problem, "{url}");
    }
}

#[tokio::test]
async fn a_timeout_must_be_a_time() {
    for value in ["0", "-1", "'inf'", "'nan'"] {
        let problem = "timeout_s: must be a finite number above 0";
        let yaml = format!("{YAML}timeout_s: {value}\n");
        assert_eq!(error(&yaml, &[]).await, problem, "{value}");
    }
}

#[tokio::test]
async fn a_missing_file_is_an_error() {
    let folder = TempDir::new().unwrap();
    let result = run(&mut command(folder.path()), "").await;
    let error = "hearth-chat: config file not found: config/chat.yaml\n";
    assert_eq!(result, (Some(1), String::new(), error.into()));
}

#[tokio::test]
async fn a_line_in_dotenv_without_a_value_gives_a_warning() {
    let folder = TempDir::new().unwrap();
    let text = "# comment\nEMPTY=\n\nHEARTH_CHAT__MODEL\nexport NAME # comment\nLAST=x\n";
    fs::write(folder.path().join(".env"), text).unwrap();
    let (_, _, errors) = run(&mut command(folder.path()), "").await;
    assert_eq!(
        errors,
        "warning: .env: ignored line 4, which is not NAME=value\n\
         warning: .env: ignored line 5, which is not NAME=value\n\
         hearth-chat: config file not found: config/chat.yaml\n"
    );
}
