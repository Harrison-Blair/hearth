//! The program with a microphone that needs no hardware.

#[allow(dead_code)]
mod common;
#[allow(dead_code)]
#[path = "../../chat/tests/common/mod.rs"]
mod server;

use std::fs;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use common::{Microphone, assert_words, isolate, kept, read_wav, test_clip, to_48_khz_stereo};
use futures_util::StreamExt;
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use server::{Peer, listen};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use tokio::time::timeout;

const SOON: Duration = Duration::from_secs(20);
const START: &str = "Press Enter and speak.";
const RECORDING: &str = "recording... Press Enter to send.";

/// A folder with these settings.
fn folder(url: &str, token: &str) -> TempDir {
    let folder = TempDir::new().unwrap();
    fs::create_dir(folder.path().join("config")).unwrap();
    let yaml = format!("backend_url: {url}\ndevice_id: desk\ntoken: {token}\n");
    fs::write(folder.path().join("config/chat.yaml"), yaml).unwrap();
    folder
}

fn command() -> Command {
    Command::new(env!("CARGO_BIN_EXE_hearth-talk"))
}

fn start(command: &mut Command) -> Child {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

async fn press_enter(talk: &mut Child) {
    let keyboard = talk.stdin.as_mut().unwrap();
    keyboard.write_all(b"\n").await.unwrap();
}

/// Reads the screen up to this text.
async fn see(talk: &mut Child, end: &str) -> String {
    let screen = talk.stdout.as_mut().unwrap();
    let mut text = Vec::new();
    let reading = async {
        while !text.ends_with(end.as_bytes()) {
            text.push(screen.read_u8().await.expect("the program ended"));
        }
    };
    let result = timeout(SOON, reading).await;
    let text = String::from_utf8(text).unwrap();
    assert!(result.is_ok(), "no {end:?} in {text:?}");
    text
}

/// Speaks the sound of the microphone, and gives what the program shows for it.
async fn speak(talk: &mut Child, microphone: &Microphone) -> String {
    see(talk, START).await;
    press_enter(talk).await;
    see(talk, RECORDING).await;
    microphone.wait();
    press_enter(talk).await;
    see(talk, "\n").await
}

/// Ends the input. Gives the exit code and the standard error.
async fn leave(talk: Child) -> (Option<i32>, String) {
    // This closes the standard input.
    let output = timeout(SOON, talk.wait_with_output()).await.unwrap();
    let output = output.unwrap();
    let errors = String::from_utf8(output.stderr).unwrap();
    (output.status.code(), errors)
}

/// Reads until the program closes the connection. It must not send another message.
async fn hear_nothing(mut peer: Peer) {
    while let Some(Ok(message)) = peer.0.next().await {
        assert!(message.is_close(), "{message:?}");
    }
}

#[tokio::test]
#[ignore = "needs the speech model"]
async fn spoken_words_are_shown_sent_and_kept() {
    let (listener, url) = listen().await;
    let folder = folder(&url, "wrong");
    let folder = folder.path();
    let sound = to_48_khz_stereo(&test_clip());
    let microphone = Microphone::new(folder, &sound);
    let mut command = command();
    microphone.connect(&mut command, folder);
    command.env("HEARTH_CHAT__TOKEN", "token");
    let mut talk = start(&mut command);
    let mut peer = Peer::accept(&listener).await;

    let shown = speak(&mut talk, &microphone).await;

    let words = shown.strip_prefix("> ").unwrap().trim_end();
    assert_words(words);
    let (turn_id, question) = peer.question().await;
    assert_eq!(question, words);
    // The next piece leaves only when the last one is on the screen.
    for piece in ["Hi ", "there", "."] {
        peer.piece(&turn_id, piece).await;
        assert_eq!(see(&mut talk, piece).await, piece);
    }
    peer.done(&turn_id).await;
    assert_eq!(see(&mut talk, START).await, format!("\n{START}"));

    let first = kept(folder);
    assert_eq!(first.len(), 2);
    assert_eq!(fs::read_to_string(&first[0]).unwrap(), words);
    let bytes = fs::read(&first[1]).unwrap();
    // The microphone goes on for a second, and hears a little more before the key.
    let seconds = read_wav(&first[1]).len() as f32 / 16_000.0;
    let spoken = test_clip().len() as f32 / 16_000.0;
    assert!((spoken..spoken + 3.0).contains(&seconds), "{seconds}");
    let (left, ()) = tokio::join!(leave(talk), hear_nothing(peer));
    assert_eq!(left, (Some(0), String::new()));

    // The next run gets its token from .env.
    fs::write(folder.join(".env"), "HEARTH_CHAT__TOKEN=token\n").unwrap();
    command.env_remove("HEARTH_CHAT__TOKEN");
    let mut talk = start(&mut command);
    let mut peer = Peer::accept(&listener).await;
    speak(&mut talk, &microphone).await;
    peer.question().await;

    let files = kept(folder);
    assert_eq!(files.len(), 4);
    assert_eq!(files[..2], first);
    assert_eq!(fs::read(&files[1]).unwrap(), bytes);
    assert_words(&fs::read_to_string(&files[2]).unwrap());
}

#[tokio::test]
#[ignore = "needs the speech model"]
async fn a_microphone_with_integers_is_heard() {
    let (listener, url) = listen().await;
    let folder = folder(&url, "token");
    let sound = to_48_khz_stereo(&test_clip());
    let microphone = Microphone::with_integers(folder.path(), &sound);
    let mut command = command();
    microphone.connect(&mut command, folder.path());
    let mut talk = start(&mut command);
    let mut peer = Peer::accept(&listener).await;

    speak(&mut talk, &microphone).await;

    assert_words(&peer.question().await.1);
}

#[tokio::test]
#[ignore = "needs the speech model"]
async fn a_new_default_microphone_is_heard() {
    let (listener, url) = listen().await;
    let folder = folder(&url, "token");
    let folder = folder.path();
    let sound = to_48_khz_stereo(&test_clip());
    let microphone = Microphone::with_integers(folder, &sound);
    let mut command = command();
    microphone.connect(&mut command, folder);
    // The program starts with another one, which takes every format.
    let (configuration, new) = (folder.join("alsa.conf"), folder.join("new.conf"));
    fs::rename(&configuration, &new).unwrap();
    fs::write(&configuration, "pcm.!default { type null }\n").unwrap();
    let mut talk = start(&mut command);
    let mut peer = Peer::accept(&listener).await;
    see(&mut talk, START).await;

    fs::rename(new, configuration).unwrap();

    press_enter(&mut talk).await;
    see(&mut talk, RECORDING).await;
    microphone.wait();
    press_enter(&mut talk).await;
    assert_words(&peer.question().await.1);
}

#[tokio::test]
#[ignore = "needs the speech model"]
async fn silence_is_not_sent_or_kept() {
    let (listener, url) = listen().await;
    let folder = folder(&url, "token");
    let microphone = Microphone::new(folder.path(), &[0.0; 48_000 * 2]);
    let mut command = command();
    microphone.connect(&mut command, folder.path());
    let mut talk = start(&mut command);
    let peer = Peer::accept(&listener).await;

    // Two seconds, and then two presses at once.
    assert_eq!(speak(&mut talk, &microphone).await, "I heard no words.\n");
    see(&mut talk, START).await;
    press_enter(&mut talk).await;
    press_enter(&mut talk).await;
    let shown = see(&mut talk, START).await;
    assert_eq!(shown, format!("{RECORDING}I heard no words.\n{START}"));

    let (left, ()) = tokio::join!(leave(talk), hear_nothing(peer));
    assert_eq!(left, (Some(0), String::new()));
    assert!(kept(folder.path()).is_empty());
}

#[tokio::test]
#[ignore = "needs the speech model"]
async fn ctrl_c_drops_the_recording() {
    let (listener, url) = listen().await;
    let folder = folder(&url, "token");
    let sound = to_48_khz_stereo(&test_clip());
    let microphone = Microphone::new(folder.path(), &sound);
    let mut command = command();
    microphone.connect(&mut command, folder.path());
    let mut talk = start(&mut command);
    let peer = Peer::accept(&listener).await;
    see(&mut talk, START).await;
    press_enter(&mut talk).await;
    see(&mut talk, RECORDING).await;
    microphone.wait();

    let id = talk.id().unwrap().try_into().unwrap();
    kill(Pid::from_raw(id), Signal::SIGINT).unwrap();

    let ended = timeout(Duration::from_secs(1), talk.wait()).await;
    let status = ended.expect("the program still runs").unwrap();
    assert_eq!(status.signal(), Some(Signal::SIGINT as i32));
    hear_nothing(peer).await;
    assert!(kept(folder.path()).is_empty());
}

#[tokio::test]
#[ignore = "needs the speech model"]
async fn a_microphone_that_goes_away_drops_the_recording() {
    let (listener, url) = listen().await;
    let folder = folder(&url, "token");
    let folder = folder.path();
    let sound = to_48_khz_stereo(&test_clip());
    let microphone = Microphone::new(folder, &sound);
    let mut command = command();
    microphone.connect(&mut command, folder);
    let mut talk = start(&mut command);
    let peer = Peer::accept(&listener).await;
    see(&mut talk, START).await;
    press_enter(&mut talk).await;
    see(&mut talk, RECORDING).await;
    microphone.wait();

    let none = folder.join("none.conf");
    fs::write(&none, "").unwrap();
    fs::rename(none, folder.join("alsa.conf")).unwrap();
    press_enter(&mut talk).await;

    let ((code, errors), ()) = tokio::join!(leave(talk), hear_nothing(peer));
    assert_eq!(code, Some(1), "{errors}");
    assert!(errors.contains("cannot use the microphone"), "{errors}");
    assert!(kept(folder).is_empty());
}

/// Runs the program with these settings of ALSA until it fails. Gives its last error.
async fn fail(alsa: &str) -> String {
    let folder = folder("ws://127.0.0.1:9", "token");
    let configuration = folder.path().join("alsa.conf");
    fs::write(&configuration, alsa).unwrap();
    let mut command = command();
    isolate(&mut command, folder.path(), &configuration);

    let (code, errors) = leave(start(&mut command)).await;

    assert_eq!(code, Some(1), "{errors}");
    // The libraries write lines of their own.
    errors.lines().last().unwrap().into()
}

#[tokio::test]
async fn a_missing_microphone_is_an_error() {
    let error = fail("").await;

    assert!(
        error.starts_with("hearth-talk: cannot use the microphone"),
        "{error}"
    );
}

#[tokio::test]
async fn a_missing_model_ends_the_program() {
    let error = fail("pcm.!default { type null }\n").await;

    assert!(
        error.starts_with("hearth-talk: cannot load the speech model"),
        "{error}"
    );
    assert!(Path::new(error.split_whitespace().nth(7).unwrap()).starts_with("data/models"));
}
