//! The prompt and the printing of the terminal chat.

use std::error::Error;
use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;
use std::thread;

use hearth_chat::client::{ChatClient, ChatError};
use hearth_chat::config::ChatConfig;
use hearth_config::Environment;
use tokio::runtime::Runtime;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("hearth-chat: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let environment = Environment::read(Path::new(".env"))?;
    let config = ChatConfig::load(Path::new("config/chat.yaml"), &environment)?;
    let runtime = Runtime::new()?;
    let result = runtime.block_on(async {
        // Before the chat starts, so that Ctrl-C has the same effect from the beginning.
        let mut ctrl_c = signal(SignalKind::interrupt())?;
        tokio::select! {
            result = chat(&config) => result,
            _ = ctrl_c.recv() => Ok(()),
        }
    });
    // A plain drop waits for a name lookup that still runs.
    runtime.shutdown_background();
    result
}

async fn chat(config: &ChatConfig) -> Result<(), Box<dyn Error>> {
    let mut client =
        ChatClient::connect(&config.backend_url, &config.device_id, &config.token).await?;
    let mut lines = read_lines();
    loop {
        show("> ")?;
        let Some(line) = lines.recv().await else {
            break;
        };
        if line.trim().is_empty() {
            continue;
        }
        let mut shown = Ok(());
        let result = client
            .ask(&line, |piece| {
                if shown.is_ok() {
                    shown = show(piece);
                }
            })
            .await;
        shown?;
        match result {
            Ok(turn) => {
                show("\n")?;
                if let Some(error) = turn.error {
                    eprintln!("error [{}]: {}", error.code, error.message);
                }
            }
            Err(error @ ChatError::Closed { .. }) => {
                eprintln!("\nhearth-chat: {error}");
                break;
            }
            Err(error) => return Err(error.into()),
        }
    }
    client.close().await;
    Ok(())
}

/// Prints without a wait for the end of the line.
fn show(text: &str) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    stdout.write_all(text.as_bytes())?;
    stdout.flush()
}

/// Reads the standard input on a thread of its own, because nothing can stop a
/// blocked read. The end of the program does not wait for this thread.
fn read_lines() -> mpsc::Receiver<String> {
    let (sender, receiver) = mpsc::channel(1);
    thread::spawn(move || {
        for line in io::stdin().lines().map_while(Result::ok) {
            if sender.blocking_send(line).is_err() {
                break;
            }
        }
    });
    receiver
}
