# hearth

An Alexa-like personal assistant. Today it is two programs on one machine: a terminal
chat with one language model, and a program that plays a tone when it hears "calcifer".
The chat sends each question to an OpenAI-compatible API and prints the reply as it
arrives. It remembers the whole conversation until you enter `/clear` or close the chat.

## Layout

```
libs/config/    hearth-config: settings from YAML, .env and the environment
apps/chat/      hearth-chat: terminal chat
apps/wake/      hearth-wake: a tone for the wake word "calcifer"
config/         example config; the real YAML file is gitignored
models/         calcifer.onnx, the model of the wake word
training/wake-word/  Python tools that record, train and test the wake word
```

`chat` uses `config`. `wake` uses none of the others.

## Commands

`rust-toolchain.toml` selects the Rust version, and rustup installs it. A build on
Linux needs the ALSA headers (`libasound2-dev` on Ubuntu).

```
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
cargo test --locked -- --ignored   # takes 11 minutes
```

The tests of the chat use a fake model.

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

## Wake word

```
cargo run -q --release --bin hearth-wake
```

Say "calcifer". The program shows a line with the time and plays a tone. It listens to
the default microphone of the system and plays on the default output, and follows both
when they change. A new tone needs about 0.3 seconds without the word. Ctrl-C ends it. It
uses no network and saves no sound.

The model is `models/calcifer.onnx`, found from the folder where the program starts. The
tests need it too. `training/wake-word/README.md` tells how to make it.
