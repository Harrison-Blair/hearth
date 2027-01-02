//! The chat with pipes, and over an encrypted connection.

use std::fs;
use std::sync::Arc;

use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use rcgen::{CertifiedKey, generate_simple_self_signed};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::time::timeout;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::PrivateKeyDer;

use crate::support::{Model, SOON, command, finish, folder, piece, run, settings, start};

#[tokio::test]
async fn piped_lines_are_questions() {
    // The line editor would handle each of these terminals in another way.
    for terminal in ["xterm-256color", "dumb"] {
        let model = Model::replying(&["re", "ply"]).await;
        let folder = folder(&settings(&model.url));
        let mut chat = command(folder.path());
        // An empty line sends nothing. The last line has no end.
        let result = run(chat.env("TERM", terminal), "one\n\n  \ntwo").await;
        let output = "> reply\n> > > reply\n> ";
        assert_eq!(result, (Some(0), output.into(), String::new()));
        assert_eq!(model.questions(), ["one", "two"]);
    }
}

#[tokio::test]
async fn ctrl_c_ends_the_chat_while_the_pipe_is_open() {
    let (model, mut replies) = Model::by_hand().await;
    for question in ["", "hello\n"] {
        let folder = folder(&settings(&model.url));
        let mut chat = start(&mut command(folder.path()));
        // A wait closes the standard input if the chat still owns it.
        let mut input = chat.stdin.take().unwrap();
        input.write_all(question.as_bytes()).await.unwrap();
        let mut mark = [0; 2];
        let mut output = chat.stdout.take().unwrap();
        let prompt = timeout(SOON, output.read_exact(&mut mark)).await;
        prompt.expect("no prompt").unwrap();
        assert_eq!(&mark, b"> ");
        // The second time, the model is silent.
        let _reply = match question {
            "" => None,
            _ => Some(replies.next().await),
        };

        let id = chat.id().unwrap().try_into().unwrap();
        kill(Pid::from_raw(id), Signal::SIGINT).unwrap();

        let status = timeout(SOON, chat.wait()).await;
        let status = status.expect("the program still runs").unwrap();
        assert_eq!(status.code(), Some(0));
    }
}

/// A server with encryption, its URL, and the file with its own certificate.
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
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let url = format!("https://localhost:{port}/v1");
    (listener, TlsAcceptor::from(Arc::new(config)), url)
}

#[tokio::test]
async fn https_works_with_a_certificate_of_the_system() {
    let certificates = TempDir::new().unwrap();
    let (listener, tls, url) = listen_encrypted(&certificates).await;
    let folder = folder(&settings(&url));
    let mut chat = command(folder.path());
    // The variable replaces the certificates of the system.
    chat.env("SSL_CERT_FILE", certificates.path().join("certificate.pem"));

    let (result, ()) = tokio::join!(run(&mut chat, "hello\n"), async {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = tls.accept(stream).await.unwrap();
        let mut request = [0; 4096];
        assert!(stream.read(&mut request).await.unwrap() > 0);
        let head = "HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n";
        let reply = format!("{head}{}{}", piece("encrypted"), finish());
        stream.write_all(reply.as_bytes()).await.unwrap();
        stream.shutdown().await.unwrap();
    });

    assert_eq!(result, (Some(0), "> encrypted\n> ".into(), String::new()));
}

#[tokio::test]
async fn an_unknown_certificate_is_a_clear_error() {
    let certificates = TempDir::new().unwrap();
    let (listener, tls, url) = listen_encrypted(&certificates).await;
    let other = generate_simple_self_signed(["localhost".to_owned()]).unwrap();
    let trusted = certificates.path().join("other.pem");
    fs::write(&trusted, other.cert.pem()).unwrap();
    let folder = folder(&settings(&url));
    let mut chat = command(folder.path());
    chat.env("SSL_CERT_FILE", trusted);
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            assert!(tls.accept(stream).await.is_err());
        }
    });

    let (code, _, error) = run(&mut chat, "hello\n").await;

    assert_eq!(code, Some(0));
    assert!(error.contains("certificate"), "{error}");
    assert!(!error.contains("panicked"), "{error}");
}
