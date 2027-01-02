//! The input of a person at a terminal.

use std::error::Error;
use std::io;
use std::os::fd::AsFd;

use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::unistd::read;
use rustyline::DefaultEditor;
use rustyline::error::ReadlineError;

use crate::{printable, show};

/// The line editor, and the input that came while it did not run.
///
/// The editor runs only at the prompt. During a reply, the terminal is in its normal mode
/// and keeps what the user types.
pub struct Terminal {
    editor: DefaultEditor,
    /// Input that was typed during a reply and is not used yet.
    typed: Vec<u8>,
    /// The user pressed Ctrl-D during a reply.
    ended: bool,
}

impl Terminal {
    pub fn new() -> Result<Self, ReadlineError> {
        Ok(Self {
            editor: DefaultEditor::new()?,
            typed: Vec::new(),
            ended: false,
        })
    }

    /// The next line that the user typed during a reply, or else a line from the prompt.
    /// `None` is the end of the chat.
    pub fn next(&mut self) -> Result<Option<String>, Box<dyn Error>> {
        self.read_typed()?;
        let line = if let Some(line) = self.typed_line() {
            show(&format!("> {}\n", printable(&line)))?;
            line
        } else if self.ended {
            return Ok(None);
        } else {
            let start = String::from_utf8_lossy(&self.typed).into_owned();
            self.typed.clear();
            match self.editor.readline_with_initial("> ", (&start, "")) {
                Ok(line) => line,
                Err(ReadlineError::Eof | ReadlineError::Interrupted) => return Ok(None),
                Err(error) => return Err(error.into()),
            }
        };
        if !line.trim().is_empty() {
            self.editor.add_history_entry(&line)?;
        }
        Ok(Some(line))
    }

    /// Takes the complete lines and the end of the input from the terminal, without a wait.
    /// A line without its end stays in the terminal, and the editor gets it from there.
    fn read_typed(&mut self) -> nix::Result<()> {
        let stdin = io::stdin();
        while !self.ended {
            let mut input = [PollFd::new(stdin.as_fd(), PollFlags::POLLIN)];
            if poll(&mut input, PollTimeout::ZERO)? == 0 {
                break;
            }
            let mut bytes = [0; 4096];
            let count = read(&stdin, &mut bytes)?;
            self.typed.extend_from_slice(&bytes[..count]);
            self.ended = count == 0;
        }
        Ok(())
    }

    /// Takes the first line from the typed input.
    fn typed_line(&mut self) -> Option<String> {
        // Enter gives `\r` if the editor still ran.
        let end = self.typed.iter().position(|byte| b"\r\n".contains(byte));
        let line: Vec<u8> = match end {
            Some(end) => self.typed.drain(..=end).collect(),
            // As in a file, the last line can have no end.
            None if self.ended && !self.typed.is_empty() => std::mem::take(&mut self.typed),
            None => return None,
        };
        let line = String::from_utf8_lossy(&line);
        Some(line.trim_end_matches(['\r', '\n']).to_owned())
    }
}
