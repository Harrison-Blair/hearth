//! The prompt and the printing of the terminal chat.

mod terminal;

use std::error::Error;
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::process::ExitCode;
use std::sync::OnceLock;
use std::thread;

use hearth_chat::config::ChatConfig;
use hearth_chat::history::History;
use hearth_chat::llm::LlmClient;
use hearth_config::Environment;
use nix::libc;
use nix::sys::signal::{SigHandler, Signal, signal};
use tokio::runtime::Runtime;
use tokio::sync::mpsc;

use terminal::Terminal;

static MAIN_THREAD: OnceLock<libc::pthread_t> = OnceLock::new();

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
    exit_at_signals()?;
    let runtime = Runtime::new()?;
    // The line editor writes to the standard output, so it must not run for a file.
    let edits = io::stdin().is_terminal() && io::stdout().is_terminal();
    let input = if edits {
        Input::Terminal(Box::new(Terminal::new()?))
    } else {
        Input::Lines(read_lines())
    };
    let result = chat(&runtime, &client, input);
    if result.is_err() {
        terminal::delete_input();
    }
    // A plain drop waits for a name lookup that still runs.
    runtime.shutdown_background();
    result
}

/// Ends the program at Ctrl-C and `kill`, also while the line editor runs.
fn exit_at_signals() -> nix::Result<()> {
    // SAFETY: this call has no conditions.
    MAIN_THREAD.get_or_init(|| unsafe { libc::pthread_self() });
    for name in [Signal::SIGINT, Signal::SIGTERM] {
        // SAFETY: `exit_at` does only what is safe in a signal handler.
        unsafe { signal(name, SigHandler::Handler(exit_at)) }?;
    }
    Ok(())
}

/// The signal handler. It works on the main thread, because only that thread starts the
/// editor. So nothing changes the terminal again before the program ends.
extern "C" fn exit_at(signal: libc::c_int) {
    // SAFETY: the main thread exists until the program ends. POSIX allows these calls in a
    // signal handler. `get` only reads, and both functions of `terminal` are made for it.
    unsafe {
        if let Some(&main) = MAIN_THREAD.get()
            && main != libc::pthread_self()
        {
            libc::pthread_kill(main, signal);
            return;
        }
        terminal::delete_input();
        terminal::restore();
        libc::_exit(if signal == libc::SIGINT {
            0
        } else {
            128 + signal
        });
    }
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
        if line.trim() == "/clear" {
            history = History::default();
            show("New conversation.\n")?;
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
            Ok(answer) => {
                if let Some(note) = history.add(&line, answer) {
                    eprintln!("note: {note}");
                }
            }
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
