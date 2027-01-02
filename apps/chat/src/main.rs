//! The prompt and the printing of the terminal chat.

mod terminal;

use std::error::Error;
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::process::{self, ExitCode};
use std::thread;

use hearth_chat::config::ChatConfig;
use hearth_chat::history::History;
use hearth_chat::llm::LlmClient;
use hearth_config::Environment;
use nix::sys::termios::{SetArg, tcgetattr, tcsetattr};
use nix::unistd::write;
use tokio::runtime::Runtime;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;

use terminal::Terminal;

/// Ends the mode in which a terminal marks a paste. The editor starts it.
const PASTE_MODE_OFF: &[u8] = b"\x1b[?2004l";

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
    let client = LlmClient::new(config)?;
    let runtime = Runtime::new()?;
    // The line editor writes to the standard output, so it must not run for a file.
    let edits = io::stdin().is_terminal() && io::stdout().is_terminal();
    exit_at_ctrl_c(&runtime, edits)?;
    let input = if edits {
        Input::Terminal(Box::new(Terminal::new()?))
    } else {
        Input::Lines(read_lines())
    };
    let result = chat(&runtime, &client, input);
    // A plain drop waits for a name lookup that still runs.
    runtime.shutdown_background();
    result
}

/// Ends the program at Ctrl-C, also while the line editor runs.
fn exit_at_ctrl_c(runtime: &Runtime, edits: bool) -> Result<(), Box<dyn Error>> {
    let _context = runtime.enter();
    let mut ctrl_c = signal(SignalKind::interrupt())?;
    let settings = edits.then(|| tcgetattr(io::stdin())).transpose()?;
    runtime.spawn(async move {
        ctrl_c.recv().await;
        // The editor has changed the terminal if it still runs.
        if let Some(settings) = settings {
            let _ = tcsetattr(io::stdin(), SetArg::TCSANOW, &settings);
            let _ = write(io::stdout(), PASTE_MODE_OFF);
        }
        process::exit(0);
    });
    Ok(())
}

enum Input {
    Terminal(Box<Terminal>),
    Lines(mpsc::Receiver<String>),
}

impl Input {
    /// Shows the prompt and waits for a line. `None` is the end of the chat.
    fn next(&mut self) -> Result<Option<String>, Box<dyn Error>> {
        match self {
            Self::Terminal(terminal) => terminal.next(),
            Self::Lines(lines) => {
                show("> ")?;
                Ok(lines.blocking_recv())
            }
        }
    }
}

fn chat(runtime: &Runtime, client: &LlmClient, mut input: Input) -> Result<(), Box<dyn Error>> {
    let mut history = History::default();
    while let Some(line) = input.next()? {
        if line.trim().is_empty() {
            continue;
        }
        // In a terminal, Enter has ended the line of the prompt.
        let mut line_is_open = matches!(input, Input::Lines(_));
        let mut shown = Ok(());
        let reply = runtime.block_on(client.ask(&history.messages(&line), |piece| {
            line_is_open = true;
            if shown.is_ok() {
                shown = show(piece);
            }
        }));
        shown?;
        if line_is_open {
            show("\n")?;
        }
        match reply {
            Ok(reply) => history.add(&line, reply),
            Err(cause) => {
                eprintln!(
                    "error [llm_unavailable]: The assistant is unavailable. Try again.\n  {}",
                    printable(cause.trim()).replace('\n', "\n  ")
                );
            }
        }
    }
    Ok(())
}

/// Prints without a wait for the end of the line.
fn show(text: &str) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    stdout.write_all(text.as_bytes())?;
    stdout.flush()
}

/// Replaces the characters that control a terminal, except the ends of lines.
fn printable(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace(|c: char| c.is_control() && c != '\n', " ")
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
