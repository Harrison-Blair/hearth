//! The input of a person at a terminal.

use std::env;
use std::error::Error;
use std::io;
use std::sync::OnceLock;

use nix::libc;
use nix::sys::termios::{
    LocalFlags, SetArg, SpecialCharacterIndices, Termios, tcgetattr, tcsetattr,
};
use rustyline::error::ReadlineError;
use rustyline::{Cmd, Config, DefaultEditor, KeyCode, KeyEvent, Modifiers};

/// The values of `TERM` for which rustyline reads plain lines and edits nothing.
const WITHOUT_EDITOR: [&str; 3] = ["dumb", "cons25", "emacs"];
/// Ends the mode in which a terminal marks a paste. The editor starts it.
const PASTE_MODE_OFF: &[u8] = b"\x1b[?2004l";

/// The settings of the terminal before the chat changed them.
static FIRST_SETTINGS: OnceLock<libc::termios> = OnceLock::new();

/// The line editor.
///
/// It runs only at the prompt. During a reply, the terminal keeps each key and changes
/// nothing. Only the editor reads and edits the input, so the input keeps its order.
pub struct Terminal {
    editor: DefaultEditor,
}

impl Terminal {
    pub fn new() -> Result<Self, Box<dyn Error>> {
        // With signals, Ctrl-C does not wait until the editor reads the next key.
        let config = Config::builder().enable_signals(true).build();
        let mut editor = DefaultEditor::with_config(config)?;
        let tab = KeyEvent(KeyCode::Tab, Modifiers::NONE);
        editor.bind_sequence(tab, Cmd::Insert(1, "\t".into()));
        // The editor takes the key with the value 0 for a Ctrl-Z that is off.
        editor.bind_sequence(KeyEvent::ctrl('@'), Cmd::Noop);

        let name = env::var("TERM").unwrap_or_default();
        if !WITHOUT_EDITOR.contains(&name.to_ascii_lowercase().as_str()) {
            let settings = tcgetattr(io::stdin())?;
            FIRST_SETTINGS.get_or_init(|| settings.into());
        }
        Ok(Self { editor })
    }

    /// The next line. `None` is the end of the chat.
    pub fn next(&mut self) -> Result<Option<String>, Box<dyn Error>> {
        // After a stop, a shell changes the terminal while the editor keeps a half-typed
        // line, and USER could not delete that line. So Ctrl-Z does not stop the chat.
        // Another program still can, so this runs not only at the start.
        if let Some(&settings) = FIRST_SETTINGS.get() {
            let mut settings = Termios::from(settings);
            settings.local_flags.remove(LocalFlags::ICANON);
            settings.control_chars[SpecialCharacterIndices::VSUSP as usize] = libc::_POSIX_VDISABLE;
            tcsetattr(io::stdin(), SetArg::TCSANOW, &settings)?;
        }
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

impl Drop for Terminal {
    fn drop(&mut self) {
        restore();
    }
}

/// Deletes the input that waits. Otherwise a shell runs it as a command after the chat.
/// A signal handler can call it.
pub fn delete_input() {
    // SAFETY: POSIX allows these calls in a signal handler.
    unsafe {
        // In the background, the input belongs to the shell.
        if libc::tcgetpgrp(libc::STDIN_FILENO) == libc::getpgrp() {
            libc::tcflush(libc::STDIN_FILENO, libc::TCIFLUSH);
        }
    }
}

/// Gives the terminal its first settings again. A signal handler can call it.
pub fn restore() {
    let Some(settings) = FIRST_SETTINGS.get() else {
        return;
    };
    // SAFETY: both pointers are valid during the calls. POSIX allows all these calls in a
    // signal handler.
    unsafe {
        // In the background, the terminal belongs to the shell. A change would stop the
        // chat.
        if libc::tcgetpgrp(libc::STDIN_FILENO) != libc::getpgrp() {
            return;
        }
        libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, settings);
        // Ctrl-S blocks all output. Linux ends this only after a stop by the program.
        libc::tcflow(libc::STDOUT_FILENO, libc::TCOOFF);
        libc::tcflow(libc::STDOUT_FILENO, libc::TCOON);
        // Also during a reply: Ctrl-C can delete the same code of the editor.
        libc::write(
            libc::STDOUT_FILENO,
            PASTE_MODE_OFF.as_ptr().cast(),
            PASTE_MODE_OFF.len(),
        );
    }
}
