//! Push-to-talk: speaks to hearth like the terminal chat, with the voice.

use std::error::Error;
use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;

use hearth_chat::client::{ChatClient, ChatError};
use hearth_chat::config::ChatConfig;
use hearth_config::Environment;
use hearth_talk::clips;
use hearth_talk::microphone::Microphone;
use hearth_talk::speech::Recognizer;
use tokio::runtime::Runtime;

const MODEL: &str = "data/models/sherpa-onnx-nemo-parakeet-unified-en-0.6b-int8-non-streaming";
const CLIPS: &str = "data/speech";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("hearth-talk: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Nothing here handles Ctrl-C, so it ends the program at once and drops a recording.
fn run() -> Result<(), Box<dyn Error>> {
    let environment = Environment::read(Path::new(".env"))?;
    let config = ChatConfig::load(Path::new("config/chat.yaml"), &environment)?;
    // A missing microphone ends the program now, not at the first Enter.
    Microphone::find()?;
    let recognizer = Recognizer::load(Path::new(MODEL))?;
    let runtime = Runtime::new()?;
    let result = talk(&runtime, &config, &recognizer);
    // A plain drop waits for a name lookup that still runs.
    runtime.shutdown_background();
    result
}

fn talk(
    runtime: &Runtime,
    config: &ChatConfig,
    recognizer: &Recognizer,
) -> Result<(), Box<dyn Error>> {
    let connecting = ChatClient::connect(&config.backend_url, &config.device_id, &config.token);
    let mut client = runtime.block_on(connecting)?;
    while wait_for_enter("Press Enter and speak.")? {
        // The default of the system can change between two recordings.
        let microphone = Microphone::find()?;
        let recording = microphone.record()?;
        if !wait_for_enter("recording... Press Enter to send.")? {
            break;
        }
        let clip = recording.stop()?;
        // After an unplug, a sound server goes on with another source, also with the sound
        // of an output. Then the default is another microphone, or there is none.
        if Microphone::find()?.id()? != microphone.id()? {
            println!("The microphone changed. Please say it again.");
            continue;
        }
        let text = recognizer.text(&clip);
        if text.is_empty() {
            println!("I heard no words.");
            continue;
        }
        println!("> {text}");
        clips::save(Path::new(CLIPS), &clip, &text)?;

        let mut shown = Ok(());
        let result = runtime.block_on(client.ask(&text, |piece| {
            if shown.is_ok() {
                shown = show(piece);
            }
        }));
        shown?;
        match result {
            Ok(turn) => {
                show("\n")?;
                if let Some(error) = turn.error {
                    eprintln!("error [{}]: {}", error.code, error.message);
                }
            }
            Err(error @ ChatError::Closed { .. }) => {
                eprintln!("\nhearth-talk: {error}");
                break;
            }
            Err(error) => return Err(error.into()),
        }
    }
    runtime.block_on(client.close());
    Ok(())
}

/// Shows this text and waits for Enter. Gives false at the end of the input.
fn wait_for_enter(text: &str) -> io::Result<bool> {
    show(text)?;
    Ok(io::stdin().read_line(&mut String::new())? > 0)
}

/// Prints without a wait for the end of the line.
fn show(text: &str) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    stdout.write_all(text.as_bytes())?;
    stdout.flush()
}
