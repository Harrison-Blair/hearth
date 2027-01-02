//! The chat in a pseudo-terminal that gets the bytes of a keyboard.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::process::Stdio;
use std::thread;
use std::time::{Duration, Instant};

use axum::Json;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use nix::libc;
use nix::poll::{PollFd, PollFlags, poll};
use nix::pty::openpty;
use nix::sys::signal::{Signal, kill};
use nix::sys::termios::{Termios, tcgetattr};
use nix::unistd::{Pid, setsid, write};
use serde_json::json;
use tempfile::TempDir;
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio::time::{sleep, timeout};

use crate::support::{Model, SOON, command, finish, folder, piece, settings};

const LEFT: &str = "\x1b[D";
const RIGHT: &str = "\x1b[C";
const UP: &str = "\x1b[A";
const CTRL_C: &str = "\x03";
const CTRL_D: &str = "\x04";
const CTRL_U: &str = "\x15";

/// The program in a pseudo-terminal.
struct Terminal {
    chat: Child,
    folder: TempDir,
    keyboard: File,
    /// The side of the program. The test uses it to look at the settings and the input.
    inside: OwnedFd,
    settings_before: Termios,
    output: mpsc::UnboundedReceiver<Vec<u8>>,
    /// All text that came to the screen.
    screen: String,
    /// The end of the text that the test saw last.
    seen: usize,
}

impl Terminal {
    fn start(model: &Model) -> Self {
        Self::start_with(model, |_| {})
    }

    fn start_with(model: &Model, change: impl FnOnce(&mut Command)) -> Self {
        let folder = folder(&settings(&model.url));
        let terminal = openpty(None, None).unwrap();
        let inside = || terminal.slave.try_clone().unwrap();
        let mut command = command(folder.path());
        command.stdin(inside()).stdout(inside()).stderr(inside());
        change(&mut command);
        // Without a session of its own, the key Ctrl-C would send no signal.
        // SAFETY: both calls are allowed between a fork and the start of the program.
        unsafe {
            command.pre_exec(|| {
                setsid()?;
                match libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY, 0) {
                    0 => Ok(()),
                    _ => Err(io::Error::last_os_error()),
                }
            });
        }
        let settings_before = tcgetattr(&terminal.slave).unwrap();
        let chat = command.spawn().unwrap();

        let keyboard = File::from(terminal.master);
        let mut output = keyboard.try_clone().unwrap();
        let (sender, received) = mpsc::unbounded_channel();
        thread::spawn(move || {
            let mut bytes = [0; 1024];
            // The read fails when the test has ended.
            while let Ok(count) = output.read(&mut bytes) {
                if sender.send(bytes[..count].to_vec()).is_err() {
                    break;
                }
            }
        });
        Self {
            chat,
            folder,
            keyboard,
            inside: terminal.slave,
            settings_before,
            output: received,
            screen: String::new(),
            seen: 0,
        }
    }

    fn type_keys(&mut self, keys: &str) {
        self.keyboard.write_all(keys.as_bytes()).unwrap();
    }

    /// Waits until the screen gets this text after the text that the test saw last.
    async fn see(&mut self, text: &str) {
        let reading = async {
            loop {
                if let Some(start) = self.screen[self.seen..].find(text) {
                    self.seen += start + text.len();
                    return;
                }
                let bytes = self.output.recv().await.unwrap();
                self.screen.push_str(&String::from_utf8(bytes).unwrap());
            }
        };
        let result = timeout(SOON, reading).await;
        let unseen = &self.screen[self.seen..];
        assert!(result.is_ok(), "no {text:?} in {unseen:?}");
    }

    /// Waits until the terminal has a complete line or the end of the input for the program.
    async fn input_waits(&self) {
        let waits = async {
            loop {
                let mut input = [PollFd::new(self.inside.as_fd(), PollFlags::POLLIN)];
                if poll(&mut input, 0_u8).unwrap() > 0 {
                    return;
                }
                sleep(Duration::from_millis(5)).await;
            }
        };
        let result = timeout(SOON, waits).await;
        result.expect("the terminal has no input");
    }

    fn interrupt(&self) {
        let id = self.chat.id().unwrap().try_into().unwrap();
        kill(Pid::from_raw(id), Signal::SIGINT).unwrap();
    }

    /// Waits for the end of the program: code 0, and a terminal as before the start.
    async fn ends(&mut self) {
        let status = timeout(SOON, self.chat.wait()).await;
        let status = status.expect("the program still runs").unwrap();
        assert_eq!(status.code(), Some(0));
        assert_eq!(tcgetattr(&self.inside).unwrap(), self.settings_before);
        // The special paste mode of the editor is off.
        write(&self.inside, b"the end").unwrap();
        self.see("the end").await;
        let [on, off] = ["\x1b[?2004h", "\x1b[?2004l"].map(|code| self.screen.rfind(code));
        assert!(on <= off, "{:?}", self.screen);
    }
}

#[tokio::test]
async fn the_pieces_of_a_reply_appear_at_once() {
    let (model, mut replies) = Model::by_hand().await;
    let mut terminal = Terminal::start(&model);
    terminal.see("> ").await;
    terminal.type_keys("hello\r");
    let reply = replies.next().await;

    // The next piece leaves only when the last one is on the screen.
    for text in ["Hi ", "there", "."] {
        reply.send(piece(text)).unwrap();
        terminal.see(text).await;
    }
    reply.send(finish()).unwrap();
    drop(reply);

    terminal.see("\r\n").await;
    terminal.see("> ").await;
    assert_eq!(model.questions(), ["hello"]);
}

#[tokio::test]
async fn a_failure_shows_its_cause_below_the_question() {
    let model = Model::start(|_| async {
        let body = json!({"error": {"message": "model 'gemma5' not found"}});
        (StatusCode::NOT_FOUND, Json(body)).into_response()
    })
    .await;
    let mut terminal = Terminal::start(&model);
    terminal.see("> ").await;
    terminal.type_keys("hello\r");
    // The code in the first line ends the special paste mode of the editor.
    let screen = "hello\x1b[?2004l\r\n\
                  error [llm_unavailable]: The assistant is unavailable. Try again.\r\n  \
                  Error code: 404 - model 'gemma5' not found\r\n";
    terminal.see(screen).await;
    terminal.see("> ").await;
}

#[tokio::test]
async fn arrow_keys_move_the_cursor_and_bring_lines_back() {
    let model = Model::replying(&["ok"]).await;
    let mut terminal = Terminal::start(&model);
    terminal.see("> ").await;
    terminal.type_keys(&format!("helo{LEFT}{LEFT}{RIGHT}l\r"));
    terminal.see("ok\r\n").await;
    terminal.see("> ").await;
    terminal.type_keys("other\r");
    terminal.see("ok\r\n").await;
    terminal.see("> ").await;
    terminal.type_keys(&format!("{UP}{UP}\r"));
    terminal.see("ok\r\n").await;
    terminal.see("> ").await;
    terminal.type_keys(CTRL_D);
    terminal.ends().await;
    assert_eq!(model.questions(), ["hello", "other", "hello"]);

    // No file keeps the lines.
    let names = |folder| {
        let files = fs::read_dir(folder).unwrap();
        files
            .map(|file| file.unwrap().file_name())
            .collect::<Vec<_>>()
    };
    let folder = terminal.folder.path();
    assert_eq!(names(folder.to_owned()), ["config"]);
    assert_eq!(names(folder.join("config")), ["chat.yaml"]);
}

#[tokio::test]
async fn two_pasted_lines_are_one_question() {
    let model = Model::replying(&["ok"]).await;
    let mut terminal = Terminal::start(&model);
    terminal.see("> ").await;
    // The terminal puts these codes around a paste.
    terminal.type_keys("\x1b[200~one\rtwo\x1b[201~");
    terminal.see("two").await;
    assert!(model.requests().is_empty());
    terminal.type_keys("\r");
    terminal.see("ok\r\n").await;
    assert_eq!(model.questions(), ["one\ntwo"]);
}

/// A slow connection can bring several keys at once.
#[tokio::test]
async fn keys_that_come_together_with_enter_are_not_lost() {
    let model = Model::replying(&["ok"]).await;
    let mut terminal = Terminal::start(&model);
    terminal.see("> ").await;
    terminal.type_keys("one\rtwo\rthr");
    terminal.see("ok\r\n").await;
    terminal.see("ok\r\n").await;
    terminal.see("> ").await;
    terminal.type_keys("ee\r");
    terminal.see("ok\r\n").await;
    assert_eq!(model.questions(), ["one", "two", "three"]);
}

#[tokio::test]
async fn lines_that_are_typed_during_a_reply_are_the_next_questions() {
    let (model, mut replies) = Model::by_hand().await;
    let mut terminal = Terminal::start(&model);
    terminal.see("> ").await;
    terminal.type_keys("one\r");
    let reply = replies.next().await;
    terminal.type_keys("two\rthree\rfo");
    terminal.see("three\r\nfo").await;
    reply.send(piece("first") + &finish()).unwrap();
    drop(reply);

    for (question, text) in [("two", "second"), ("three", "third")] {
        let reply = replies.next().await;
        terminal.see("> ").await;
        terminal.see(question).await;
        reply.send(piece(text) + &finish()).unwrap();
        drop(reply);
        terminal.see(text).await;
    }

    // The line without an end is at the prompt.
    terminal.see("> ").await;
    terminal.see("fo").await;
    terminal.type_keys("ur\r");
    replies.next().await;
    assert_eq!(model.questions(), ["one", "two", "three", "four"]);
}

#[tokio::test]
async fn a_tab_at_the_prompt_is_a_part_of_the_question() {
    let model = Model::replying(&["ok"]).await;
    let mut terminal = Terminal::start(&model);
    terminal.see("> ").await;
    terminal.type_keys("cost\tprice\r");
    terminal.see("ok\r\n").await;
    assert_eq!(model.questions(), ["cost\tprice"]);
}

/// A slow connection can bring Enter and the next keys at once, before the reply starts.
#[tokio::test]
async fn keys_before_and_during_a_reply_keep_their_order() {
    for (before, during, questions) in [
        ("one\rt", "wo\r", &["one", "two"][..]),
        ("one\rtwo\r", "three\r", &["one", "two", "three"]),
        ("one\rtwo\r", "", &["one", "two"]),
    ] {
        let (model, mut replies) = Model::by_hand().await;
        let mut terminal = Terminal::start(&model);
        terminal.see("> ").await;
        terminal.type_keys(before);
        let reply = replies.next().await;
        terminal.type_keys(&format!("{during}{CTRL_D}"));
        terminal.input_waits().await;
        reply.send(finish()).unwrap();
        drop(reply);
        for _ in 1..questions.len() {
            replies.next().await.send(finish()).unwrap();
        }
        terminal.ends().await;
        assert_eq!(model.questions(), questions);
    }
}

#[tokio::test]
async fn a_tab_that_is_typed_during_a_reply_is_a_part_of_the_question() {
    // Enter comes during the reply or after it.
    for (during, after) in [("cost\tprice\r", ""), ("cost\tprice", "\r")] {
        let (model, mut replies) = Model::by_hand().await;
        let mut terminal = Terminal::start(&model);
        terminal.see("> ").await;
        terminal.type_keys("one\r");
        let reply = replies.next().await;
        terminal.type_keys(during);
        terminal.see("price").await;
        reply.send(finish()).unwrap();
        drop(reply);
        terminal.see("> ").await;
        terminal.see("price").await;
        terminal.type_keys(after);
        replies.next().await;
        assert_eq!(model.questions(), ["one", "cost\tprice"]);
    }
}

#[tokio::test]
async fn ctrl_d_during_a_reply_ends_the_chat_after_it() {
    let (model, mut replies) = Model::by_hand().await;
    for (events, end) in [
        (piece("full") + &finish(), "full\r\n"),
        (String::new(), "without a completion signal\r\n"),
    ] {
        let mut terminal = Terminal::start(&model);
        terminal.see("> ").await;
        terminal.type_keys("hello\r");
        let reply = replies.next().await;
        terminal.type_keys(CTRL_D);
        terminal.input_waits().await;
        reply.send(events).unwrap();
        drop(reply);
        terminal.see(end).await;
        terminal.ends().await;
    }
}

#[tokio::test]
async fn ctrl_d_at_an_empty_prompt_ends_the_chat() {
    let model = Model::replying(&["ok"]).await;
    let mut terminal = Terminal::start(&model);
    terminal.see("> ").await;
    terminal.type_keys(CTRL_D);
    terminal.ends().await;
}

/// The places where USER can press Ctrl-C.
#[derive(Clone, Copy, Debug)]
enum Place {
    Prompt,
    HalfLine,
    SilentModel,
    Reply,
}

async fn ctrl_c_ends_the_chat(stop: impl Fn(&mut Terminal), name: &str) {
    use Place::{HalfLine, Prompt, Reply, SilentModel};
    for place in [Prompt, HalfLine, SilentModel, Reply] {
        let (model, mut replies) = Model::by_hand().await;
        let change = |command: &mut Command| {
            command.env("TERM", name);
        };
        let mut terminal = Terminal::start_with(&model, change);
        terminal.see("> ").await;
        let mut reply = None;
        match place {
            Prompt => {}
            HalfLine => {
                terminal.type_keys("hal");
                terminal.see("hal").await;
            }
            SilentModel | Reply => {
                terminal.type_keys("hello\r");
                reply = Some(replies.next().await);
            }
        }
        if let (Reply, Some(reply)) = (place, &reply) {
            reply.send(piece("partial")).unwrap();
            terminal.see("partial").await;
        }
        // The prompt is there shortly before the program waits for a key.
        sleep(Duration::from_millis(100)).await;
        stop(&mut terminal);
        println!("{place:?} in {name}");
        terminal.ends().await;
    }
}

#[tokio::test]
async fn the_key_ctrl_c_ends_the_chat() {
    for name in ["xterm-256color", "dumb"] {
        ctrl_c_ends_the_chat(|terminal| terminal.type_keys(CTRL_C), name).await;
    }
}

#[tokio::test]
async fn the_signal_of_ctrl_c_ends_the_chat() {
    for name in ["xterm-256color", "dumb"] {
        ctrl_c_ends_the_chat(|terminal| terminal.interrupt(), name).await;
    }
}

/// The model is silent, so the chat must not wait for the reply.
#[tokio::test]
async fn ctrl_c_together_with_enter_ends_the_chat() {
    let (model, _replies) = Model::by_hand().await;
    let mut terminal = Terminal::start(&model);
    terminal.see("> ").await;
    terminal.type_keys(&format!("one\r{CTRL_C}"));
    terminal.ends().await;
}

/// The signal can come while the editor still handles the key before it. One try shows a
/// lost signal only sometimes.
#[tokio::test]
async fn ctrl_c_shortly_after_enter_ends_the_chat() {
    for delay_us in (0..100).step_by(4) {
        let (model, _replies) = Model::by_hand().await;
        let mut terminal = Terminal::start(&model);
        terminal.see("> ").await;
        // The prompt is there shortly before the program waits for a key.
        sleep(Duration::from_millis(30)).await;
        terminal.type_keys("one\r");
        let typed = Instant::now();
        while typed.elapsed() < Duration::from_micros(delay_us) {}
        terminal.type_keys(CTRL_C);
        terminal.ends().await;
    }
}

#[tokio::test]
async fn a_file_gets_no_text_that_was_not_sent() {
    let model = Model::replying(&["reply"]).await;
    let answers = TempDir::new().unwrap();
    let path = answers.path().join("answers.txt");
    let file = File::create(&path).unwrap();
    let mut terminal = Terminal::start_with(&model, |command| {
        command.stdout(Stdio::from(file));
    });
    terminal.type_keys(&format!("discarded{CTRL_U}hello\r"));
    let replied = async {
        while fs::read_to_string(&path).unwrap() != "> reply\n> " {
            sleep(Duration::from_millis(5)).await;
        }
    };
    let result = timeout(SOON, replied).await;
    assert!(result.is_ok(), "{:?}", fs::read_to_string(&path));
    terminal.type_keys("abandoned");
    terminal.see("abandoned").await;
    terminal.type_keys(CTRL_C);
    terminal.ends().await;
    assert_eq!(fs::read_to_string(&path).unwrap(), "> reply\n> ");
    assert_eq!(model.questions(), ["hello"]);
}
