use std::fs;
use std::path::Path;

use hearth_backend::config::{BackendConfig, load};
use hearth_backend::llm::LlmClient;
use hearth_config::Environment;

const YAML: &str = "\
providers:
  local: {base_url: 'http://127.0.0.1:11434/v1'}
roles:
  fast: {provider: local, model: m}
";

fn load_with(yaml: &str, variables: &[(&str, &str)]) -> Result<BackendConfig, String> {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("backend.yaml");
    fs::write(&path, yaml).unwrap();
    let environment = environment(variables);
    load(&path, &environment).map_err(|error| {
        let error = error.to_string();
        assert!(error.contains("backend.yaml"), "no file name: {error}");
        error
    })
}

fn environment(variables: &[(&str, &str)]) -> Environment {
    Environment::with_variables(variables.iter().copied(), Path::new("absent")).unwrap()
}

fn error(yaml: &str) -> String {
    load_with(yaml, &[]).unwrap_err()
}

#[test]
fn the_example_explains_each_setting_and_works() {
    let example = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../config/backend.example.yaml"
    );
    let text = fs::read_to_string(example).unwrap();
    for line in text.lines() {
        assert!(line.trim().is_empty() || line.contains('#'), "{line}");
    }
    let config = load_with(&text, &[]).unwrap();
    assert_eq!(config.server.port, 8765);
    assert_eq!(config.roles["fast"].model, "gemma4:e2b");
    let provider = &config.providers["openrouter"];
    assert_eq!(provider.api_key_env.as_deref(), Some("OPENROUTER_API_KEY"));
    assert_eq!(config.history.max_turns.get(), 20);
    assert_eq!(config.llm.timeout.as_secs(), 30);

    let variables = [
        ("HEARTH_SERVER__PORT", "9999"),
        ("HEARTH_HISTORY__MAX_TURNS", "3"),
        (
            "HEARTH_PROVIDERS__LOCAL__BASE_URL",
            "https://env.example/v1",
        ),
    ];
    let config = load_with(&text, &variables).unwrap();
    assert_eq!(config.server.port, 9999);
    assert_eq!(config.history.max_turns.get(), 3);
    assert_eq!(config.providers.len(), 2);
    let url = config.providers["local"].base_url.as_str();
    assert_eq!(url, "https://env.example/v1");
}

#[test]
fn optional_settings_have_the_defaults_of_the_example() {
    let config = load_with(YAML, &[]).unwrap();
    assert_eq!(config.server.host, "0.0.0.0");
    assert_eq!(config.server.port, 8765);
    assert_eq!(config.history.window_minutes.get(), 10);
    assert_eq!(config.history.max_turns.get(), 20);
    assert_eq!(config.events.dir, Path::new("data/events"));
    assert_eq!(config.llm.timeout.as_secs(), 30);
}

#[test]
fn names_of_providers_and_roles_follow_the_rule() {
    let rule = "must match [a-z0-9]+([_-][a-z0-9]+)*";
    for name in ["OpenRouter", "my__local", "_x", "x-", ""] {
        let provider = format!("{YAML}  '{name}': {{provider: local, model: m}}\n");
        let message = error(&provider);
        let expected = format!("role name \"{name}\" {rule}");
        assert!(message.contains(&expected), "{message}");

        let message = error(&YAML.replace("local", &format!("'{name}'")));
        let expected = format!("provider name \"{name}\" {rule}");
        assert!(message.contains(&expected), "{message}");
    }
    for name in ["open-router", "lan_box", "x9"] {
        let config = load_with(&YAML.replace("local:", &format!("{name}:")), &[]);
        assert!(config.unwrap_err().contains("roles.fast.provider"));
        let yaml = YAML.replace("local:", &format!("{name}:"));
        let yaml = yaml.replace("provider: local", &format!("provider: {name}"));
        let yaml = format!("{yaml}  {name}: {{provider: {name}, model: m}}\n");
        let config = load_with(&yaml, &[]).unwrap();
        assert!(config.providers.contains_key(name));
        assert!(config.roles.contains_key(name));
    }
}

#[test]
fn a_provider_needs_an_http_url() {
    let urls = [
        "ftp://example.com/v1",
        "example.com/v1",
        "http://",
        "http:///127.0.0.1:11434/v1",
        "http://x:99999/v1",
        "http://x/a b",
        " http://x/v1",
    ];
    for url in urls {
        let message = error(&YAML.replace("http://127.0.0.1:11434/v1", url));
        assert!(message.contains("providers.local.base_url: "), "{message}");
        assert!(!message.contains(url), "{message}");

        let variable = ("HEARTH_PROVIDERS__LOCAL__BASE_URL", url);
        let message = load_with(YAML, &[variable]).unwrap_err();
        assert!(message.contains("providers.local.base_url: "), "{message}");
    }
}

#[test]
fn numbers_must_be_in_their_range() {
    let cases = [
        ("server: {port: 65536}", "server.port"),
        ("history: {window_minutes: 0}", "history.window_minutes"),
        ("history: {max_turns: 0}", "history.max_turns"),
        ("llm: {timeout_s: 0}", "llm.timeout_s"),
        ("llm: {timeout_s: -1}", "llm.timeout_s"),
        ("llm: {timeout_s: 'inf'}", "llm.timeout_s"),
        ("llm: {timeout_s: 'nan'}", "llm.timeout_s"),
    ];
    for (line, setting) in cases {
        let message = error(&format!("{YAML}{line}\n"));
        assert!(message.contains(&format!("{setting}: ")), "{message}");
    }
    // The loader refuses these before it knows the setting.
    for value in [".inf", ".nan", "1e400"] {
        let message = error(&format!("{YAML}llm: {{timeout_s: {value}}}\n"));
        assert!(message.contains("line 5, column 18"), "{message}");
    }
}

#[test]
fn the_fast_role_and_its_provider_must_exist() {
    let message = error(&YAML.replace("fast", "slow"));
    assert!(message.contains("roles.fast is required"), "{message}");
    let message = error(&YAML.replace("provider: local", "provider: sk-secret"));
    assert!(message.contains("roles.fast.provider"), "{message}");
    assert!(!message.contains("sk-secret"), "{message}");
}

#[test]
fn a_key_in_the_wrong_place_is_an_error_that_does_not_show_it() {
    let yaml = YAML.replace("'}", "', api_key: sk-secret}");
    let message = error(&yaml);
    assert!(
        message.contains("providers.local: unknown setting"),
        "{message}"
    );
    assert!(!message.contains("sk-secret"), "{message}");

    let yaml = YAML.replace("'}", "', api_key_env: sk-secret}");
    let config = load_with(&yaml, &[]).unwrap();
    let result = LlmClient::new(&config, "fast", &environment(&[]));
    let message = result.err().unwrap().to_string();
    assert!(
        message.contains("backend.yaml: providers.local.api_key_env"),
        "{message}"
    );
    assert!(!message.contains("sk-secret"), "{message}");
}

#[test]
fn a_key_comes_from_the_environment_or_dotenv() {
    let yaml = YAML.replace("'}", "', api_key_env: TEST_API_KEY}");
    let config = load_with(&yaml, &[]).unwrap();
    let variables = environment(&[("TEST_API_KEY", "from-environment")]);
    let key = config.api_key("local", &variables).unwrap();
    assert_eq!(key, Some("from-environment"));

    let folder = tempfile::tempdir().unwrap();
    let dotenv = folder.path().join(".env");
    fs::write(&dotenv, "TEST_API_KEY=from-dotenv\n").unwrap();
    let none: [(&str, &str); 0] = [];
    let variables = Environment::with_variables(none, &dotenv).unwrap();
    let key = config.api_key("local", &variables).unwrap();
    assert_eq!(key, Some("from-dotenv"));

    assert!(config.api_key("local", &environment(&[])).is_err());
}

#[test]
fn a_provider_without_a_variable_needs_no_key() {
    let config = load_with(YAML, &[]).unwrap();
    assert_eq!(config.api_key("local", &environment(&[])).unwrap(), None);
    assert!(LlmClient::new(&config, "fast", &environment(&[])).is_ok());
}
