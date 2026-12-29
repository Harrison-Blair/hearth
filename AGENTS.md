# hearth

An Alexa-like personal assistant. The walking skeleton is a console chat client
that sends text over WebSocket to a backend. The backend sends the text to one LLM,
through the ChatGPT plan of USER or an OpenAI-compatible API, and streams the
reply back.

## Layout

```
libs/protocol/  hearth-protocol: WebSocket messages
libs/config/    hearth-config: settings from YAML, .env and the environment
apps/backend/   hearth-backend: server, LLM, history
apps/chat/      hearth-chat: terminal chat
apps/talk/      hearth-talk: push-to-talk, with the speech code in its library
tests/          hearth-tests: the programs together
config/         example configs; the real YAML files are gitignored
```

`backend` and `chat` depend on `protocol` and `config`. `chat` never imports
`backend`, and `backend` never imports `chat`. `talk` uses the client and the
settings of `chat`. Only `tests/` imports both `backend` and `chat`.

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
stores only their SHA-256 hashes. The sign-in with ChatGPT lives in
`config/chatgpt.json`, which only its owner can read. Never print it, log it or
copy it: OpenAI accepts each refresh token only once. Next to it are
`chatgpt.lock` and, during a change, `chatgpt.json.tmp`. `config/backend.yaml`,
`config/chat.yaml`, `config/devices.yaml`, the three ChatGPT files, `.env`, and
`data/` are gitignored.

## ChatGPT plan

`hearth-backend sign-in` lets hearth use the ChatGPT plan of USER. Only USER may
use hearth on this plan, on each device with a token. If another person will use
it, switch to a provider with an API key first.

The sign-in belongs on the computer that runs the server. The browser comes back
to port 8766 of its own computer. To sign in for a server on the Nest, connect
that port first, run `sign-in` on the Nest, and open its link on this computer:

```
ssh -L 8766:127.0.0.1:8766 nest
```

## Run locally

```
cp config/backend.example.yaml config/backend.yaml
cargo run -q --release --bin hearth-backend add-device desk
cp config/chat.example.yaml config/chat.yaml   # put the printed token in token:
cargo run -q --release --bin hearth-backend sign-in   # once; opens the browser
cargo run -q --release --bin hearth-backend serve
cargo run -q --release --bin hearth-chat        # in another terminal
```

The first command after a change builds the program and prints nothing until it is
ready.

The example answers with `gpt-6.2-sol` on the ChatGPT plan of USER. `serve` stops
without the sign-in. To use a local Ollama model or another OpenAI-compatible
provider instead, change `roles.fast` as the example explains; then no sign-in is
necessary. hearth never switches by itself. `slow` is configured but unused by
the skeleton.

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
