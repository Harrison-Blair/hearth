use std::fs;
use std::path::{Path, PathBuf};

use hearth_chat::config::ChatConfig;
use hearth_config::Environment;
use tempfile::TempDir;

fn example() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/chat.example.yaml")
}

fn environment(variables: &[(&str, &str)]) -> Environment {
    Environment::with_variables(variables.iter().copied(), Path::new("no .env")).unwrap()
}

/// The error for a settings file with this content.
fn error(yaml: &str) -> String {
    let folder = TempDir::new().unwrap();
    let path = folder.path().join("chat.yaml");
    fs::write(&path, yaml).unwrap();
    let result = ChatConfig::load(&path, &environment(&[]));
    result.err().unwrap().to_string()
}

#[test]
fn example_has_comments_and_loads() {
    for line in fs::read_to_string(example()).unwrap().lines() {
        assert!(
            line.trim().is_empty() || line.contains('#'),
            "no comment: {line}"
        );
    }

    let config = ChatConfig::load(&example(), &environment(&[])).unwrap();

    assert_eq!(config.backend_url, "ws://127.0.0.1:8765");
    assert_eq!(config.device_id, "desk");
    assert_eq!(config.token, "replace-with-device-token");
}

#[test]
fn token_can_come_from_environment() {
    let environment = environment(&[("HEARTH_CHAT__TOKEN", "from-environment")]);

    let config = ChatConfig::load(&example(), &environment).unwrap();

    assert_eq!(config.token, "from-environment");
}

#[test]
fn token_can_come_from_dotenv() {
    let folder = TempDir::new().unwrap();
    let dotenv = folder.path().join(".env");
    fs::write(&dotenv, "HEARTH_CHAT__TOKEN=from-dotenv\n").unwrap();
    let environment = Environment::with_variables([("", ""); 0], &dotenv).unwrap();

    let config = ChatConfig::load(&example(), &environment).unwrap();

    assert_eq!(config.token, "from-dotenv");
}

#[test]
fn invalid_backend_url_is_rejected() {
    for url in [
        "http://127.0.0.1:8765",
        "not-a-url",
        "ws://",
        "ws://host:99999",
        "ws://my host",
        "ws:///host/chat",
    ] {
        let from_file = error(&format!(
            "backend_url: {url}\ndevice_id: desk\ntoken: token\n"
        ));
        assert!(from_file.contains("backend_url"), "{url}: {from_file}");

        let environment = environment(&[("HEARTH_CHAT__BACKEND_URL", url)]);
        let from_environment = ChatConfig::load(&example(), &environment);
        let from_environment = from_environment.err().unwrap().to_string();
        assert!(
            from_environment.contains("backend_url"),
            "{url}: {from_environment}"
        );
    }
}

#[test]
fn missing_file_is_a_clear_error() {
    let result = ChatConfig::load(Path::new("missing.yaml"), &environment(&[]));

    let error = result.err().unwrap().to_string();
    assert!(error.contains("config file not found"), "{error}");
}

#[test]
fn invalid_yaml_is_a_clear_error() {
    let error = error("backend_url: [unclosed\n");

    assert!(error.contains("invalid YAML"), "{error}");
}

#[test]
fn an_error_does_not_show_the_token() {
    for yaml in [
        // The token is in the wrong place.
        "backend_url: secret-token\ndevice_id: desk\ntoken: token\n",
        // Another setting is wrong.
        "backend_url: http://host\ndevice_id: desk\ntoken: secret-token\n",
        "backend_url: ws://host\ntoken: secret-token\n",
        "backend_url: ws://host\ndevice_id: desk\ntoken: [secret-token]\n",
        "backend_url: ws://host\ndevice_id: desk\ntoken: {secret-token\n",
    ] {
        let error = error(yaml);
        assert!(!error.contains("secret-token"), "{error}");
    }
}
