//! The program with a microphone and speakers that need no hardware.

mod common;

use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use common::{Devices, calcifer_at};

const LISTENING: &str = "Listening with Default Audio Device. Say \"calcifer\". Ctrl-C ends it.";

/// The program while it runs. A drop ends it.
struct Running {
    child: Child,
    lines: Receiver<String>,
}

impl Running {
    fn start(devices: &Devices) -> Self {
        let mut child = devices
            .command()
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (sender, lines) = mpsc::channel();
        let screen = BufReader::new(child.stdout.take().unwrap());
        thread::spawn(move || {
            for line in screen.lines() {
                let _ = sender.send(line.unwrap());
            }
        });
        Self { child, lines }
    }

    /// Waits for the next line of the program.
    fn line(&self) -> String {
        let line = self.lines.recv_timeout(Duration::from_secs(20));
        line.expect("the program shows no line")
    }

    /// Ends the program. Gives the lines that were not read, and its errors.
    fn end(mut self) -> (Vec<String>, String) {
        self.child.kill().unwrap();
        let mut errors = String::new();
        let stderr = self.child.stderr.as_mut().unwrap();
        stderr.read_to_string(&mut errors).unwrap();
        (self.lines.iter().collect(), errors)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A line such as "20:14:03 calcifer".
fn assert_wake(line: &str) {
    let time = line.strip_suffix(" calcifer").expect(line);
    let parts: Vec<&str> = time.split(':').collect();
    assert!(parts.len() == 3, "{line}");
    assert!(parts.iter().all(|part| part.len() == 2), "{line}");
    assert!(
        parts.iter().all(|part| part.parse::<u8>().is_ok()),
        "{line}"
    );
}

#[test]
fn the_word_gives_a_line_and_a_tone() {
    let folder = tempfile::tempdir().unwrap();
    let devices = Devices::new(folder.path(), calcifer_at(&[0.5], 1.5));
    let program = Running::start(&devices);

    assert_eq!(program.line(), LISTENING);
    assert_wake(&program.line());

    thread::sleep(Duration::from_secs(1));
    let (lines, errors) = program.end();
    assert_eq!(lines, [""; 0]);
    assert_eq!(errors, "");
    let played = devices.played();
    assert_eq!(played.len(), 1);
    let loudest = played[0]
        .iter()
        .fold(0.0, |loudest: f32, part| loudest.max(part.abs()));
    assert!((0.2..0.4).contains(&loudest), "{loudest}");
}

#[test]
fn without_speakers_the_line_and_a_message_show() {
    let folder = tempfile::tempdir().unwrap();
    let devices = Devices::without_speakers(folder.path(), calcifer_at(&[0.5, 4.5], 5.5));
    let program = Running::start(&devices);

    assert_eq!(program.line(), LISTENING);
    assert_wake(&program.line());
    assert_wake(&program.line());

    thread::sleep(Duration::from_secs(1));
    let (lines, errors) = program.end();
    assert_eq!(lines, [""; 0]);
    let message = "hearth-wake: cannot play the tone: ";
    let messages = errors.lines().filter(|line| line.starts_with(message));
    assert_eq!(messages.count(), 2, "{errors}");
}
