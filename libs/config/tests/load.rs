//! The loader with a settings type like the one of the backend.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use hearth_config::{ConfigError, Environment, load, parse_url};
use serde::{Deserialize, Deserializer, de::Error};
use tempfile::TempDir;

#[derive(Debug, Deserialize)]
struct Config {
    #[serde(default)]
    server: Server,
    providers: BTreeMap<String, Provider>,
    token: Option<String>,
    timeout_s: Option<f64>,
}

#[derive(Debug, Deserialize)]
#[serde(default)]
struct Server {
    host: String,
    port: u16,
}

impl Default for Server {
    fn default() -> Self {
        Self {
            host: "0.0.0.0".into(),
            port: 8765,
        }
    }
}

#[derive(Debug, Deserialize)]
struct Provider {
    #[serde(deserialize_with = "http_url")]
    base_url: String,
    api_key_env: Option<String>,
}

fn http_url<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let url = String::deserialize(deserializer)?;
    if url.starts_with("http") {
        Ok(url)
    } else {
        Err(D::Error::custom("must be an http URL"))
    }
}

const YAML: &str = "\
server:
  host: 192.0.2.1
  port: 8000
providers:
  local:
    base_url: http://localhost/v1
token: from-yaml
";

/// A folder with a settings file and a `.env` file.
struct Files {
    folder: TempDir,
}

impl Files {
    fn new(yaml: &str, dotenv: &str) -> Self {
        let folder = tempfile::tempdir().unwrap();
        fs::write(folder.path().join("backend.yaml"), yaml).unwrap();
        fs::write(folder.path().join(".env"), dotenv).unwrap();
        Self { folder }
    }

    fn yaml(&self) -> PathBuf {
        self.folder.path().join("backend.yaml")
    }

    fn environment(&self, process: &[(&str, &str)]) -> Environment {
        let dotenv = self.folder.path().join(".env");
        Environment::with_variables(process.iter().copied(), &dotenv).unwrap()
    }

    fn load(&self, process: &[(&str, &str)]) -> Result<Config, ConfigError> {
        load(&self.yaml(), "HEARTH_", &self.environment(process))
    }
}

/// The message for a settings file, without the changing folder name.
fn error(yaml: &str, process: &[(&str, &str)]) -> String {
    let files = Files::new(yaml, "");
    let message = files.load(process).unwrap_err().to_string();
    let folder = format!("{}/", files.folder.path().display());
    assert!(message.contains(&folder), "no file name: {message}");
    message.replace(&folder, "")
}

#[test]
fn settings_come_from_the_file() {
    let config = Files::new(YAML, "").load(&[]).unwrap();
    assert_eq!(config.server.host, "192.0.2.1");
    assert_eq!(config.server.port, 8000);
    assert_eq!(config.providers["local"].base_url, "http://localhost/v1");
    assert_eq!(config.providers["local"].api_key_env, None);
    assert_eq!(config.token.as_deref(), Some("from-yaml"));
}

#[test]
fn the_environment_wins_over_dotenv_and_dotenv_over_the_file() {
    let files = Files::new(YAML, "HEARTH_TOKEN=from-dotenv\nHEARTH_SERVER__PORT=7777\n");
    let config = files.load(&[("HEARTH_SERVER__PORT", "9000")]).unwrap();
    assert_eq!(config.server.port, 9000);
    assert_eq!(config.token.as_deref(), Some("from-dotenv"));
    assert_eq!(config.server.host, "192.0.2.1");
}

#[test]
fn names_work_in_capital_and_small_letters() {
    for name in [
        "HEARTH_SERVER__HOST",
        "hearth_server__host",
        "Hearth_Server__Host",
    ] {
        let files = Files::new(YAML, "");
        let config = files.load(&[(name, "127.0.0.1")]).unwrap();
        assert_eq!(config.server.host, "127.0.0.1", "{name} in the environment");

        let files = Files::new(YAML, &format!("{name}=127.0.0.1\n"));
        let config = files.load(&[]).unwrap();
        assert_eq!(config.server.host, "127.0.0.1", "{name} in .env");
    }
}

#[test]
fn the_last_of_two_spellings_wins() {
    let files = Files::new(
        YAML,
        "hearth_server__host=192.0.2.2\nHEARTH_SERVER__HOST=127.0.0.1\n",
    );
    assert_eq!(files.load(&[]).unwrap().server.host, "127.0.0.1");
}

#[test]
fn the_environment_adds_groups_that_the_file_does_not_have() {
    let files = Files::new("server:\nproviders: {}\n", "");
    let config = files
        .load(&[
            ("HEARTH_SERVER__PORT", "9000"),
            ("HEARTH_PROVIDERS__LAN_BOX__BASE_URL", "http://lan/v1"),
        ])
        .unwrap();
    assert_eq!(config.server.port, 9000);
    assert_eq!(config.server.host, "0.0.0.0");
    assert_eq!(config.providers["lan_box"].base_url, "http://lan/v1");
}

#[test]
fn text_from_the_environment_takes_the_type_of_the_setting() {
    let files = Files::new(YAML, "");
    let config = files
        .load(&[
            ("HEARTH_SERVER__PORT", "9000"),
            ("HEARTH_TOKEN", "12345"),
            ("HEARTH_TIMEOUT_S", "2.5"),
        ])
        .unwrap();
    assert_eq!(config.server.port, 9000);
    assert_eq!(config.token.as_deref(), Some("12345"));
    assert_eq!(config.timeout_s, Some(2.5));
}

#[test]
fn numbers_in_the_file_can_have_quotes_or_no_fraction() {
    let yaml = YAML.replace("8000", "\"8000\"") + "timeout_s: 30\n";
    let config = Files::new(&yaml, "").load(&[]).unwrap();
    assert_eq!(config.server.port, 8000);
    assert_eq!(config.timeout_s, Some(30.0));
}

#[test]
fn unknown_names_are_errors() {
    let server = "server: unknown setting, possible are host, port";
    let provider = "providers.<name>: unknown setting, possible are base_url, api_key_env";
    let top = "unknown setting, possible are server, providers, token, timeout_s";
    let cases = [
        (YAML.replace("  port:", "  prot:"), server),
        (format!("{YAML}extra: 1\n"), top),
        (
            YAML.replace("base_url:", "api_key: k\n    base_url:"),
            provider,
        ),
    ];
    for (yaml, problem) in cases {
        let expected = format!("invalid config backend.yaml: {problem}");
        assert_eq!(error(&yaml, &[]), expected);
    }
    for (name, problem) in [
        ("HEARTH_SERVER__PROT", server),
        ("HEARTH_PROVIDERS__LOCAL__API_KEY", provider),
    ] {
        let expected = format!("invalid config backend.yaml: {problem}");
        assert_eq!(error(YAML, &[(name, "1")]), expected);
    }
}

/// After a forgotten space or a comma in the place of a colon, YAML reads a key as a name.
#[test]
fn a_key_that_became_a_name_is_not_shown() {
    let key = "sk-or-v1-123abc456def";
    let local = "local: {base_url: 'http://h'";
    for (yaml, group) in [
        (
            format!("providers: {{{local}, api_key_env, {key}}}}}"),
            "providers.<name>: ",
        ),
        (
            format!("providers: {{{local}, api_key_env:{key}}}}}"),
            "providers.<name>: ",
        ),
        (format!("providers: {{{local}}}, {key}}}"), "providers: "),
        (format!("providers: {{local:{key}}}"), "providers: "),
        (format!("{{providers: {{}}, token, {key}}}"), "unknown"),
        (format!("{{providers: {{}}, token:{key}}}"), "unknown"),
    ] {
        let message = error(&yaml, &[]);
        let start = format!("invalid config backend.yaml: {group}");
        assert!(message.starts_with(&start), "{message}");
        assert!(!message.contains(key), "{message}");
    }
}

#[test]
fn variables_of_other_programs_are_ignored() {
    let files = Files::new(YAML, "HEARTH_CHAT__TOKEN=t\nOPENROUTER_API_KEY=k\n");
    let process = [("HEARTH_CHAT__DEVICE_ID", "desk"), ("HEARTH_HOME", "/x")];
    assert!(files.load(&process).is_ok());
}

#[test]
fn a_longer_prefix_selects_the_settings_of_one_program() {
    #[derive(Deserialize)]
    struct Chat {
        device_id: String,
        token: String,
    }
    let files = Files::new("device_id: desk\ntoken: old\n", "HEARTH_CHAT__TOKEN=new\n");
    let environment = files.environment(&[("HEARTH_SERVER__PORT", "1")]);
    let chat: Chat = load(&files.yaml(), "HEARTH_CHAT__", &environment).unwrap();
    assert_eq!(
        (chat.device_id.as_str(), chat.token.as_str()),
        ("desk", "new")
    );
}

#[test]
fn errors_name_the_setting_but_never_show_the_value() {
    let secret = "sk-secret";
    let cases = [
        // A wrong type, a key in the place of a group, a failed check of the program.
        (YAML.replace("8000", secret), "server.port"),
        (YAML.replace("from-yaml", "[sk-secret]"), "token"),
        (YAML.replace("from-yaml", "{a: sk-secret}"), "token"),
        (format!("{YAML}timeout_s: {secret}\n"), "timeout_s"),
        (format!("providers: {secret}\n"), "providers"),
        (format!("providers:\n  local: {secret}\n"), "providers"),
        (
            YAML.replace("http://localhost/v1", secret),
            "providers.<name>.base_url",
        ),
    ];
    for (yaml, setting) in cases {
        let message = error(&yaml, &[]);
        let start = format!("invalid config backend.yaml: {setting}: ");
        assert!(message.starts_with(&start), "{message}");
        assert!(!message.contains(secret), "{message}");
    }
    let message = error(YAML, &[("HEARTH_SERVER__PORT", secret)]);
    assert_eq!(
        message,
        "invalid config backend.yaml: server.port: expected a whole number from 0 to 65535"
    );
    // Unquoted digits in the file are a number, not a token.
    let message = error(&YAML.replace("from-yaml", "918273"), &[]);
    assert!(message.contains(": token: "), "{message}");
    assert!(!message.contains("918273"), "{message}");
}

/// The messages of serde for these types show the value.
#[test]
fn errors_of_other_types_do_not_show_the_value() {
    #[derive(Deserialize)]
    struct One<T> {
        #[serde(rename = "token")]
        _token: T,
    }
    #[derive(Deserialize)]
    #[serde(tag = "kind")]
    enum Tagged {
        Known,
    }

    fn message<T: serde::de::DeserializeOwned>(yaml: &str) -> String {
        let files = Files::new(yaml, "");
        let result = load::<One<T>>(&files.yaml(), "HEARTH_", &files.environment(&[]));
        result.err().unwrap().to_string()
    }

    let _ = Tagged::Known;
    for message in [
        message::<Vec<String>>("token: sk-secret"),
        message::<char>("token: sk-secret"),
        message::<Tagged>("token: {kind: sk-secret}"),
    ] {
        assert!(message.contains(": token"), "{message}");
        assert!(!message.contains("sk-secret"), "{message}");
    }
}

#[test]
fn one_variable_cannot_replace_a_whole_group() {
    let process = [
        ("HEARTH_SERVER", r#"{"port": 1}"#),
        ("HEARTH_SERVER__PORT", "2"),
    ];
    let expected = "invalid config backend.yaml: server: expected a group of settings";
    assert_eq!(error(YAML, &process[..1]), expected);
    assert_eq!(error(YAML, &process), expected);
    assert_eq!(error(YAML, &[process[1], process[0]]), expected);
}

#[test]
fn a_variable_cannot_go_deeper_than_a_setting() {
    let absent = "providers: {}\n";
    for (name, setting) in [
        ("HEARTH_SERVER__HOST__", "server.host"),
        ("HEARTH_SERVER__HOST__IP", "server.host"),
        ("HEARTH_SERVER__PORT__X", "server.port"),
        ("HEARTH_TOKEN__X", "token"),
        (
            "HEARTH_PROVIDERS__SK-SECRET__BASE_URL__X",
            "providers.<name>.base_url",
        ),
    ] {
        for yaml in [YAML, absent] {
            let message = error(yaml, &[(name, "127.0.0.2")]);
            let start = format!("invalid config backend.yaml: {setting}: ");
            assert!(message.starts_with(&start), "{name}: {message}");
        }
    }
}

#[test]
fn a_url_needs_a_host() {
    let read = |text| parse_url(text, &["ws", "wss"]).map(String::from);
    for (text, url) in [
        ("ws://desk:8765", "ws://desk:8765/"),
        ("WSS://desk/chat", "wss://desk/chat"),
        ("ws://name:password@[::1]:1/", "ws://name:password@[::1]:1/"),
    ] {
        assert_eq!(read(text).as_deref(), Some(url));
    }
    for text in [
        "ws:///desk/chat",
        "ws:////desk",
        "ws:/desk",
        "ws:desk",
        r"ws:\\desk",
        r"ws://\desk",
        "ws:desk/a://b",
        "ws://:80/desk",
        "ws://name@/desk",
        "ws://?desk",
        "ws://",
        "ws://my desk",
        " ws://desk",
        "http://desk",
        "desk",
    ] {
        assert_eq!(read(text), None, "{text}");
    }
}

#[test]
fn a_missing_setting_is_named() {
    assert_eq!(
        error("providers:\n  local: {}\n", &[]),
        "invalid config backend.yaml: providers.<name>.base_url: this setting is missing"
    );
    assert_eq!(
        error("", &[]),
        "invalid config backend.yaml: providers: this setting is missing"
    );
}

#[test]
fn invalid_yaml_gives_the_place_but_not_the_text() {
    let message = error("token: sk-secret\nserver: [unclosed\n", &[]);
    assert!(
        message.starts_with("invalid YAML in backend.yaml at line "),
        "{message}"
    );
    assert!(!message.contains("sk-secret"), "{message}");
    assert!(!message.contains("unclosed"), "{message}");
}

#[test]
fn a_missing_file_is_named() {
    let files = Files::new(YAML, "");
    let path = files.folder.path().join("absent.yaml");
    let result = load::<Config>(&path, "HEARTH_", &files.environment(&[]));
    assert_eq!(
        result.unwrap_err().to_string(),
        format!("config file not found: {}", path.display())
    );
}

#[test]
fn a_named_variable_comes_from_the_environment_or_dotenv() {
    let files = Files::new(YAML, "KEY=from-dotenv\nEMPTY=\nONLY_DOTENV=x\n");
    let environment = files.environment(&[("KEY", "from-process"), ("ONLY_DOTENV", "")]);
    assert_eq!(environment.get("KEY"), Some("from-process"));
    assert_eq!(environment.get("ONLY_DOTENV"), Some("x"));
    assert_eq!(environment.get("EMPTY"), None);
    assert_eq!(environment.get("ABSENT"), None);
    assert_eq!(environment.get("key"), None);
}

#[test]
fn dotenv_can_be_absent() {
    let folder = tempfile::tempdir().unwrap();
    let process = [("KEY", "k")];
    let environment = Environment::with_variables(process, &folder.path().join(".env")).unwrap();
    assert_eq!(environment.get("KEY"), Some("k"));
}

/// The expected values come from python-dotenv 1.2.
#[test]
fn dotenv_files_mean_the_same_as_in_python() {
    let dotenv = r#"
# comment
PLAIN = value with spaces   # comment
export EXPORTED=yes
HASH=a#b
DOLLAR=abc$PLAIN
SINGLE='a # b \n \' c'
DOUBLE="line 1\nline \"2\""
LINES="first
second"
BASE=192.0.2
HOST=${BASE}.7
FROM_PROCESS=${HOME_FOLDER}/x
DEFAULT=${ABSENT:-fallback}${ABSENT}
QUOTED='${BASE}'
not a statement
AFTER=ok
HEARTH_SERVER__HOST=${HOST}
"#;
    let files = Files::new(YAML, dotenv);
    let environment = files.environment(&[("HOME_FOLDER", "/home/x"), ("BASE", "process")]);
    for (name, value) in [
        ("PLAIN", "value with spaces"),
        ("EXPORTED", "yes"),
        ("HASH", "a#b"),
        ("DOLLAR", "abc$PLAIN"),
        ("SINGLE", r"a # b \n ' c"),
        ("DOUBLE", "line 1\nline \"2\""),
        ("LINES", "first\nsecond"),
        ("HOST", "192.0.2.7"),
        ("FROM_PROCESS", "/home/x/x"),
        ("DEFAULT", "fallback"),
        ("QUOTED", "192.0.2"),
        ("AFTER", "ok"),
    ] {
        // The process has its own BASE, but `.env` uses the one of `.env`.
        assert_eq!(environment.get(name), Some(value), "{name}");
    }
    let config: Config = load(&files.yaml(), "HEARTH_", &environment).unwrap();
    assert_eq!(config.server.host, "192.0.2.7");
}
