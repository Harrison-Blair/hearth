//! The program with a microphone and speakers that need no hardware.

mod common;

use std::f32::consts::TAU;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::os::unix::process::ExitStatusExt;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use common::{Devices, calcifer_at, command, word};
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;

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

/// How strong a note of this pitch is in the sound.
fn strength(sound: &[f32], hertz: f32) -> f32 {
    let (mut sine, mut cosine) = (0.0, 0.0);
    for (index, part) in sound.iter().enumerate() {
        let angle = TAU * hertz * index as f32 / 48_000.0;
        sine += part * angle.sin();
        cosine += part * angle.cos();
    }
    sine.hypot(cosine)
}

/// Two short notes at a moderate volume: first E5, then the higher B5.
fn assert_tone(sound: &[f32]) {
    let is_loud = |part: &f32| part.abs() > 0.01;
    let start = sound.iter().position(is_loud).unwrap();
    let end = sound.iter().rposition(is_loud).unwrap();
    assert!((14_400..19_200).contains(&(end - start)), "{}", end - start);
    let loudest = sound
        .iter()
        .fold(0.0_f32, |loudest, part| loudest.max(part.abs()));
    assert!((0.25..0.35).contains(&loudest), "{loudest}");
    let (first, second) = sound[start..end].split_at(5_760);
    assert!(strength(first, 659.0) > 5.0 * strength(first, 988.0));
    assert!(strength(second, 988.0) > 5.0 * strength(second, 659.0));
}

#[test]
fn each_wake_gives_a_line_and_a_tone() {
    let folder = tempfile::tempdir().unwrap();
    let sound = calcifer_at(&[0.5, 2.0, 3.5], 4.5);
    let devices = Devices::new(folder.path(), sound);
    let program = Running::start(&devices);

    assert_eq!(program.line(), LISTENING);
    for _ in 0..3 {
        assert_wake(&program.line());
    }

    thread::sleep(Duration::from_secs(1));
    let (lines, errors) = program.end();
    assert_eq!((lines, errors), (Vec::new(), String::new()));
    let played = devices.played();
    assert_eq!(played.len(), 3);
    played.iter().for_each(|sound| assert_tone(sound));
    // The program saves nothing.
    let files = fs::read_dir(folder.path()).unwrap();
    let mut files: Vec<_> = files.map(|file| file.unwrap().file_name()).collect();
    files.sort();
    let devices = [
        "alsa.conf",
        "microphone",
        "models",
        "speakers",
        "speakers.0001",
        "speakers.0002",
    ];
    assert_eq!(files, devices);
}

#[test]
fn a_slow_word_gives_one_line_and_one_tone() {
    let folder = tempfile::tempdir().unwrap();
    let mut sound = vec![0; 8_000];
    sound.extend(word("calcifer-slow"));
    sound.extend([0; 16_000]);
    let devices = Devices::new(folder.path(), sound);
    let program = Running::start(&devices);
    assert_eq!(program.line(), LISTENING);

    assert_wake(&program.line());

    thread::sleep(Duration::from_secs(2));
    assert_eq!(program.end(), (Vec::new(), String::new()));
    assert_eq!(devices.played().len(), 1);
}

#[test]
fn other_words_give_nothing() {
    let folder = tempfile::tempdir().unwrap();
    let mut sound = vec![0; 8_000];
    for other in ["calcium", "conifer", "golfer"] {
        sound.extend(word(other));
        sound.extend([0; 8_000]);
    }
    // The line of this word shows that the program heard the others.
    sound.extend(calcifer_at(&[0.0], 1.0));
    let devices = Devices::new(folder.path(), sound);
    let program = Running::start(&devices);
    assert_eq!(program.line(), LISTENING);
    let start = Instant::now();

    assert_wake(&program.line());

    assert!(start.elapsed() > Duration::from_secs(4));
    thread::sleep(Duration::from_secs(1));
    assert_eq!(program.end(), (Vec::new(), String::new()));
    assert_eq!(devices.played().len(), 1);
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

#[test]
fn ctrl_c_ends_the_program_and_the_tone() {
    let folder = tempfile::tempdir().unwrap();
    let devices = Devices::new(folder.path(), calcifer_at(&[0.5], 1.5));
    let mut program = Running::start(&devices);
    assert_eq!(program.line(), LISTENING);
    assert_wake(&program.line());

    let id = program.child.id().try_into().unwrap();
    kill(Pid::from_raw(id), Signal::SIGINT).unwrap();

    let status = program.child.wait().unwrap();
    assert_eq!(status.signal(), Some(Signal::SIGINT as i32));
}

/// The last error of a program that ends by itself.
fn failure(mut command: Command) -> String {
    let output = command.output().unwrap();
    let errors = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(1), "{errors}");
    assert!(output.stdout.is_empty());
    // The libraries write lines of their own.
    errors.lines().last().unwrap().into()
}

#[test]
fn a_missing_model_ends_the_program() {
    let folder = tempfile::tempdir().unwrap();

    let error = failure(command(folder.path()));

    assert!(error.starts_with("hearth-wake: "), "{error}");
    assert!(
        error.ends_with("not found: models/calcifer.onnx"),
        "{error}"
    );
}

#[test]
fn a_missing_microphone_ends_the_program() {
    let folder = tempfile::tempdir().unwrap();
    let devices = Devices::new(folder.path(), Vec::new());
    let command = devices.command();
    fs::write(folder.path().join("alsa.conf"), "").unwrap();

    let error = failure(command);

    let message = "hearth-wake: cannot use the microphone: ";
    assert!(error.starts_with(message), "{error}");
}
