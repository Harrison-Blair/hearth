# hearth

An Alexa-like personal assistant. Today it is a terminal chat with one language model
on one machine. The chat sends each question to an OpenAI-compatible API and prints the
reply as it arrives. It remembers the whole conversation until you enter `/clear` or
close the chat.

## Layout

```
libs/config/    hearth-config: settings from YAML, .env and the environment
apps/chat/      hearth-chat: terminal chat
config/         example config; the real YAML file is gitignored
```

## Commands

`rust-toolchain.toml` selects the Rust version, and rustup installs it. A build on
Linux needs the ALSA headers (`libasound2-dev` on Ubuntu).

```
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
cargo test --locked -- --ignored   # takes 11 minutes
```

The tests use a fake model.

## Secrets

LLM API keys live only in environment variables or `.env`. YAML names the
environment variable with `api_key_env`; it never holds the key. `config/chat.yaml`,
`.env`, and `data/` are gitignored.

## Run locally

```
printf 'FROM gemma4:e2b\nPARAMETER num_ctx 131072\n' | ollama create hearth-gemma4 -f /dev/stdin   # once
cp config/chat.example.yaml config/chat.yaml
cargo run -q --release --bin hearth-chat
```

`hearth-gemma4` is `gemma4:e2b` with more room: Ollama alone can give a conversation as
little as 4,096 tokens, and the model can hold 131,072.

The first `cargo run` after a change builds the program and prints nothing until it is
ready.

Point `base_url` and `model` at a local Ollama model (`hearth-gemma4` by default) or
another OpenAI-compatible service. `HEARTH_CHAT__*` variables override the file.
Ctrl-D or Ctrl-C closes the chat.
