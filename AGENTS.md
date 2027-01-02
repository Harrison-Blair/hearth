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
apps/talk/      hearth-talk: push-to-talk, with the speech code in its library
apps/wake/      hearth-wake: a tone for the wake word "calcifer"
tests/          hearth-tests: the programs together
config/         example configs; the real YAML files are gitignored
models/         calcifer.onnx, the model of the wake word
training/wake-word/  Python tools that record, train and test the wake word
```

`backend` and `chat` depend on `protocol` and `config`. `chat` never imports
`backend`, and `backend` never imports `chat`. `talk` uses the client and the
settings of `chat`. Only `tests/` imports both `backend` and `chat`. `wake` uses none
of the others.

## Commands

`rust-toolchain.toml` selects the Rust version, and rustup installs it. A build on
Linux needs the ALSA headers (`libasound2-dev` on Ubuntu). The first build downloads
the sherpa-onnx library.

```
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
cargo test --locked -- --ignored   # needs the speech model, see "Talk"
```

These tests use a fake microphone. No test records from the real one.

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

## Talk

`hearth-talk` uses the same settings as the chat. This command downloads its English
speech model (0.6 GB):

```
mkdir -p data/models && curl -fL https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-nemo-parakeet-unified-en-0.6b-int8-non-streaming.tar.bz2 | tar -xj -C data/models
```

Then, with the server running:

```
cargo run -q --release --bin hearth-talk
```

Press Enter, speak, and press Enter again. The speech becomes text on this computer,
and only the text goes to the server. Each clip stays in `data/speech/` as a 16 kHz
mono WAV file with its text beside it. The microphone is the default one of the
system.

## Wake word

```
cargo run -q --release --bin hearth-wake
```

Say "calcifer". The program shows a line with the time and plays a tone. It listens to
the default microphone of the system and plays on the default output, and follows both
when they change. A new tone needs about 0.3 seconds without the word. Ctrl-C ends it. It needs
no server, uses no network and saves no sound.

The model is `models/calcifer.onnx`, found from the folder where the program starts. The
tests need it too. `training/wake-word/README.md` tells how to make it.
