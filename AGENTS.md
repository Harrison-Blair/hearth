# hearth

An Alexa-like personal assistant. The walking skeleton is a console chat client
that sends text over WebSocket to a backend. The backend streams the text to one
LLM through an OpenAI-compatible API and streams the reply back.

## Layout

```
libs/protocol/  hearth-protocol: WebSocket messages
libs/config/    hearth-config: settings from YAML, .env and the environment
apps/backend/   hearth-backend: server, LLM, history
apps/chat/      hearth-chat: terminal chat
tests/          hearth-tests: the chat together with the server
config/         example configs; the real YAML files are gitignored
```

`backend` and `chat` depend on `protocol` and `config`. `chat` never imports
`backend`, and `backend` never imports `chat`. Only `tests/` imports both.

## Commands

`rust-toolchain.toml` selects the Rust version, and rustup installs it.

```
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

## Secrets

LLM API keys live only in environment variables or `.env`. YAML names the
environment variable with `api_key_env`; it never holds the key. Device tokens
live in `config/chat.yaml` or `HEARTH_CHAT__TOKEN`, and `config/devices.yaml`
stores only their SHA-256 hashes. `config/backend.yaml`, `config/chat.yaml`,
`config/devices.yaml`, `.env`, and `data/` are gitignored.

## Run locally

```
cp config/backend.example.yaml config/backend.yaml
cargo run -q --release --bin hearth-backend add-device desk
cp config/chat.example.yaml config/chat.yaml   # put the printed token in token:
cargo run -q --release --bin hearth-backend serve
cargo run -q --release --bin hearth-chat        # in another terminal
```

The first command after a change builds the program and prints nothing until it is
ready.

Point `roles.fast` at a local Ollama model (`gemma4:e2b` by default) or another
OpenAI-compatible provider. `slow` is configured but unused by the skeleton.
