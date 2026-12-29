//! The chat program in a pseudo-terminal and with pipes.

mod common;

use std::fs::{self, File};
use std::io::{Read, Write};
use std::process::Stdio;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use common::{Peer, listen};
use nix::pty::openpty;
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use rcgen::{CertifiedKey, generate_simple_self_signed};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::PrivateKeyDer;

/// Far below the 10 s and 20 s limits of the client.
const SOON: Duration = Duration::from_secs(5);

/// The program in a folder with these settings.
fn command(folder: &TempDir, yaml: &str) -> Command {
    fs::create_dir(folder.path().join("config")).unwrap();
    fs::write(folder.path().join("config/chat.yaml"), yaml).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_hearth-chat"));
    command.current_dir(folder.path()).kill_on_drop(true);
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().to_uppercase().starts_with("HEARTH_") {
            command.env_remove(name);
        }
    }
    command
}

fn settings(url: &str) -> String {
    format!("backend_url: {url}\ndevice_id: desk\ntoken: token\n")
}

/// Runs the program with this standard input and gives its exit code, its
/// standard output and its standard error.
async fn finish(command: &mut Command, input: &str) -> (Option<i32>, String, String) {
    let mut chat = start(command);
    let mut stdin = chat.stdin.take().unwrap();
    // A program that ends before it reads the input closes the pipe.
    let _ = stdin.write_all(input.as_bytes()).await;
    drop(stdin);
    let output = timeout(SOON, chat.wait_with_output()).await.unwrap();
    let output = output.unwrap();
    (
        output.status.code(),
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

fn start(command: &mut Command) -> Child {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

/// The program in a pseudo-terminal.
struct Terminal {
    chat: Child,
    keyboard: File,
    screen: mpsc::UnboundedReceiver<Vec<u8>>,
    seen: String,
}

impl Terminal {
    fn start(command: &mut Command) -> Self {
        let terminal = openpty(None, None).unwrap();
        let chat = command
            .stdin(terminal.slave.try_clone().unwrap())
            .stdout(terminal.slave.try_clone().unwrap())
            .stderr(terminal.slave)
            .spawn()
            .unwrap();
        // The command keeps its copies of the terminal until they are replaced.
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let keyboard = File::from(terminal.master);
        let mut output = keyboard.try_clone().unwrap();
        let (sender, screen) = mpsc::unbounded_channel();
        thread::spawn(move || {
            let mut bytes = [0; 1024];
            // The read fails when the program has ended.
            while let Ok(count) = output.read(&mut bytes) {
                if sender.send(bytes[..count].to_vec()).is_err() {
                    break;
                }
            }
        });
        Self {
            chat,
            keyboard,
            screen,
            seen: String::new(),
        }
    }

    fn type_keys(&mut self, keys: &str) {
        self.keyboard.write_all(keys.as_bytes()).unwrap();
    }

    /// Waits until the screen has this text.
    async fn see(&mut self, text: &str) {
        let reading = async {
            while !self.seen.contains(text) {
                let bytes = self.screen.recv().await.expect("the program ended");
                self.seen.push_str(&String::from_utf8(bytes).unwrap());
            }
        };
        let result = timeout(SOON, reading).await;
        assert!(result.is_ok(), "no {text:?} in {:?}", self.seen);
    }

    fn ctrl_c(&mut self) {
        let id = self.chat.id().unwrap().try_into().unwrap();
        kill(Pid::from_raw(id), Signal::SIGINT).unwrap();
    }

    async fn exit_code(&mut self) -> Option<i32> {
        let status = timeout(SOON, self.chat.wait()).await;
        status.expect("the program still runs").unwrap().code()
    }
}

#[tokio::test]
async fn ctrl_c_at_the_prompt_exits_without_another_line() {
    let folder = TempDir::new().unwrap();
    let (listener, url) = listen().await;
    let mut terminal = Terminal::start(&mut command(&folder, &settings(&url)));
    let _peer = Peer::accept(&listener).await;
    terminal.see("> ").await;

    terminal.ctrl_c();

    assert_eq!(terminal.exit_code().await, Some(0));
}

#[tokio::test]
async fn ctrl_c_during_a_reply_exits() {
    let folder = TempDir::new().unwrap();
    let (listener, url) = listen().await;
    let mut terminal = Terminal::start(&mut command(&folder, &settings(&url)));
    let mut peer = Peer::accept(&listener).await;
    terminal.see("> ").await;
    terminal.type_keys("hello\n");
    let (turn_id, _) = peer.question().await;
    peer.piece(&turn_id, "partial").await;
    terminal.see("partial").await;

    terminal.ctrl_c();

    assert_eq!(terminal.exit_code().await, Some(0));
}

#[tokio::test]
async fn ctrl_c_exits_while_the_server_does_not_answer() {
    let folder = TempDir::new().unwrap();
    let (listener, url) = listen().await;
    let mut terminal = Terminal::start(&mut command(&folder, &settings(&url)));
    let _silent = listener.accept().await.unwrap();

    terminal.ctrl_c();

    assert_eq!(terminal.exit_code().await, Some(0));
}

#[tokio::test]
async fn ctrl_d_at_the_prompt_closes_the_connection() {
    let folder = TempDir::new().unwrap();
    let (listener, url) = listen().await;
    let mut terminal = Terminal::start(&mut command(&folder, &settings(&url)));
    let peer = Peer::accept(&listener).await;
    terminal.see("> ").await;

    terminal.type_keys("\x04");

    assert_eq!(peer.closed().await, Some(1000));
    assert_eq!(terminal.exit_code().await, Some(0));
}

#[tokio::test]
async fn the_pieces_of_a_reply_appear_at_once() {
    let folder = TempDir::new().unwrap();
    let (listener, url) = listen().await;
    let mut terminal = Terminal::start(&mut command(&folder, &settings(&url)));
    let mut peer = Peer::accept(&listener).await;
    terminal.see("> ").await;
    terminal.type_keys("hello\n");
    let (turn_id, text) = peer.question().await;
    assert_eq!(text, "hello");

    // The next piece leaves only when the last one is on the screen.
    for piece in ["Hi ", "there", "."] {
        peer.piece(&turn_id, piece).await;
        terminal.see(piece).await;
    }
    peer.done(&turn_id).await;

    terminal.see("Hi there.\r\n> ").await;
}

#[tokio::test]
async fn piped_lines_are_questions() {
    let folder = TempDir::new().unwrap();
    let (listener, url) = listen().await;
    let mut chat = command(&folder, &settings(&url));

    // An empty line sends nothing. The last line has no end.
    let (result, questions) = tokio::join!(finish(&mut chat, "one\n\n  \ntwo"), async {
        let mut peer = Peer::accept(&listener).await;
        let mut questions = Vec::new();
        for reply in ["first", "second"] {
            let (turn_id, text) = peer.question().await;
            questions.push(text);
            peer.piece(&turn_id, reply).await;
            peer.done(&turn_id).await;
        }
        assert_eq!(peer.closed().await, Some(1000));
        questions
    });

    assert_eq!(questions, ["one", "two"]);
    let output = "> first\n> > > second\n> ";
    assert_eq!(result, (Some(0), output.into(), String::new()));
}

#[tokio::test]
async fn an_error_keeps_the_text_so_far_and_the_chat_continues() {
    let folder = TempDir::new().unwrap();
    let (listener, url) = listen().await;
    let mut chat = command(&folder, &settings(&url));

    let (result, ()) = tokio::join!(finish(&mut chat, "one\ntwo\n"), async {
        let mut peer = Peer::accept(&listener).await;
        let (turn_id, _) = peer.question().await;
        peer.piece(&turn_id, "partial").await;
        peer.error(Some(&turn_id)).await;
        let (turn_id, _) = peer.question().await;
        peer.piece(&turn_id, "full").await;
        peer.done(&turn_id).await;
        peer.closed().await;
    });

    let error = "error [llm_unavailable]: safe failure\n";
    assert_eq!(
        result,
        (Some(0), "> partial\n> full\n> ".into(), error.into())
    );
}

#[tokio::test]
async fn a_closed_connection_ends_the_chat_at_the_next_line() {
    let folder = TempDir::new().unwrap();
    let (listener, url) = listen().await;
    let mut chat = start(&mut command(&folder, &settings(&url)));
    // A wait closes the standard input if the chat still owns it.
    let mut stdin = chat.stdin.take().unwrap();
    let peer = Peer::accept(&listener).await;
    peer.close(4401).await;
    // Idle: the chat still waits for a line.
    assert!(
        timeout(Duration::from_millis(200), chat.wait())
            .await
            .is_err()
    );

    stdin.write_all(b"hello\n").await.unwrap();

    let status = timeout(SOON, chat.wait()).await.unwrap().unwrap();
    let mut output = String::new();
    chat.stdout
        .unwrap()
        .read_to_string(&mut output)
        .await
        .unwrap();
    let mut errors = String::new();
    chat.stderr
        .unwrap()
        .read_to_string(&mut errors)
        .await
        .unwrap();
    assert_eq!(status.code(), Some(0));
    assert_eq!(output, "> ");
    assert_eq!(errors, "\nhearth-chat: connection closed (4401)\n");
}

#[tokio::test]
async fn a_lost_connection_ends_the_chat_during_a_reply() {
    let folder = TempDir::new().unwrap();
    let (listener, url) = listen().await;
    let mut chat = command(&folder, &settings(&url));

    let (result, ()) = tokio::join!(finish(&mut chat, "hello\n"), async {
        let mut peer = Peer::accept(&listener).await;
        let (turn_id, _) = peer.question().await;
        peer.piece(&turn_id, "partial").await;
    });

    let error = "\nhearth-chat: connection closed (unknown)\n";
    assert_eq!(result, (Some(0), "> partial".into(), error.into()));
}

#[tokio::test]
async fn no_server_is_an_error() {
    let folder = TempDir::new().unwrap();
    let (listener, url) = listen().await;
    drop(listener);

    let (code, output, error) = finish(&mut command(&folder, &settings(&url)), "").await;

    assert_eq!((code, output.as_str()), (Some(1), ""));
    assert!(error.starts_with("hearth-chat: cannot connect"), "{error}");
}

#[tokio::test]
async fn wrong_settings_are_an_error_without_the_token() {
    let folder = TempDir::new().unwrap();
    let yaml = "backend_url: http://host\ndevice_id: desk\ntoken: secret-token\n";

    let (code, output, error) = finish(&mut command(&folder, yaml), "").await;

    assert_eq!((code, output.as_str()), (Some(1), ""));
    assert!(
        error.starts_with("hearth-chat: invalid config config/chat.yaml"),
        "{error}"
    );
    assert!(error.contains("backend_url"), "{error}");
    assert!(!error.contains("secret-token"), "{error}");
}

/// A server with encryption, and the file with its own certificate.
async fn listen_encrypted(folder: &TempDir) -> (TcpListener, TlsAcceptor, String) {
    let CertifiedKey { cert, signing_key } =
        generate_simple_self_signed(["localhost".to_owned()]).unwrap();
    fs::write(folder.path().join("certificate.pem"), cert.pem()).unwrap();
    let key = PrivateKeyDer::Pkcs8(signing_key.serialize_der().into());
    let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert.der().clone()], key)
        .unwrap();
    let (listener, url) = listen().await;
    let url = url.replace("ws://127.0.0.1", "wss://localhost");
    (listener, TlsAcceptor::from(Arc::new(config)), url)
}

#[tokio::test]
async fn wss_works_with_a_certificate_of_the_system() {
    let folder = TempDir::new().unwrap();
    let (listener, tls, url) = listen_encrypted(&folder).await;
    let mut chat = command(&folder, &settings(&url));
    // The variable replaces the certificates of the system.
    chat.env("SSL_CERT_FILE", folder.path().join("certificate.pem"));

    let (result, ()) = tokio::join!(finish(&mut chat, "hello\n"), async {
        let (stream, _) = listener.accept().await.unwrap();
        let mut peer = Peer::sign_in(tls.accept(stream).await.unwrap()).await;
        let (turn_id, _) = peer.question().await;
        peer.piece(&turn_id, "encrypted").await;
        peer.done(&turn_id).await;
        peer.closed().await;
    });

    assert_eq!(result, (Some(0), "> encrypted\n> ".into(), String::new()));
}

#[tokio::test]
async fn an_unknown_certificate_is_a_clear_error() {
    let folder = TempDir::new().unwrap();
    let (listener, tls, url) = listen_encrypted(&folder).await;
    let other = generate_simple_self_signed(["localhost".to_owned()]).unwrap();
    let trusted = folder.path().join("other.pem");
    fs::write(&trusted, other.cert.pem()).unwrap();
    let mut chat = command(&folder, &settings(&url));
    chat.env("SSL_CERT_FILE", trusted);

    let ((code, output, error), ()) = tokio::join!(finish(&mut chat, ""), async {
        let (stream, _) = listener.accept().await.unwrap();
        assert!(tls.accept(stream).await.is_err());
    });

    assert_eq!((code, output.as_str()), (Some(1), ""));
    assert!(error.contains("certificate"), "{error}");
    assert!(!error.contains("panicked"), "{error}");
}
