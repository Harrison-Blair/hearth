//! The input of a person at a terminal.

use std::error::Error;

use rustyline::error::ReadlineError;
use rustyline::{Cmd, Config, DefaultEditor, KeyCode, KeyEvent, Modifiers};

/// The line editor.
///
/// It runs only at the prompt. During a reply, the terminal is in its normal mode and
/// keeps what the user types. Only the editor reads it, so the input keeps its order.
pub struct Terminal {
    editor: DefaultEditor,
}

impl Terminal {
    pub fn new() -> Result<Self, ReadlineError> {
        // With signals, Ctrl-C does not wait until the editor reads the next key.
        let config = Config::builder().enable_signals(true).build();
        let mut editor = DefaultEditor::with_config(config)?;
        let tab = KeyEvent(KeyCode::Tab, Modifiers::NONE);
        editor.bind_sequence(tab, Cmd::Insert(1, "\t".into()));
        // The terminal keeps a Ctrl-D that comes during a reply as a zero byte.
        editor.bind_sequence(KeyEvent::ctrl('@'), Cmd::EndOfFile);
        Ok(Self { editor })
    }

    /// The next line. `None` is the end of the chat.
    pub fn next(&mut self) -> Result<Option<String>, Box<dyn Error>> {
        let line = match self.editor.readline("> ") {
            Ok(line) => line,
            Err(ReadlineError::Eof | ReadlineError::Interrupted) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if !line.trim().is_empty() {
            self.editor.add_history_entry(&line)?;
        }
        Ok(Some(line))
    }
}
