//! A minimal server on a free port, driven by each test.

use futures_util::{SinkExt, StreamExt};
use hearth_protocol::{ClientMessage, PROTOCOL_VERSION, ServerMessage};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::{WebSocketStream, accept_async};

pub async fn listen() -> (TcpListener, String) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    (listener, url)
}

/// The server side of one connection.
pub struct Peer<S = TcpStream>(pub WebSocketStream<S>);

impl Peer {
    /// Accepts a chat and its sign-in as "desk" with the token "token".
    pub async fn accept(listener: &TcpListener) -> Self {
        let (stream, _) = listener.accept().await.unwrap();
        Self::sign_in(stream).await
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> Peer<S> {
    pub async fn sign_in(stream: S) -> Self {
        let mut peer = Self(accept_async(stream).await.unwrap());
        let hello = ClientMessage::Hello {
            device_id: "desk".into(),
            token: "token".into(),
            protocol_version: PROTOCOL_VERSION,
        };
        assert_eq!(peer.receive().await, hello);
        peer
    }

    pub async fn receive(&mut self) -> ClientMessage {
        let frame = self.0.next().await.unwrap().unwrap();
        assert!(frame.is_text(), "{frame:?}");
        ClientMessage::decode(frame.into_data()).unwrap()
    }

    /// The turn id and the text of the next question.
    pub async fn question(&mut self) -> (String, String) {
        match self.receive().await {
            ClientMessage::UserText { turn_id, text } => (turn_id, text),
            other => panic!("not a question: {other:?}"),
        }
    }

    pub async fn send(&mut self, message: ServerMessage) {
        self.0.send(Message::text(message.encode())).await.unwrap();
    }

    pub async fn piece(&mut self, turn_id: &str, text: &str) {
        self.send(ServerMessage::ReplyDelta {
            turn_id: turn_id.into(),
            text: text.into(),
        })
        .await;
    }

    pub async fn done(&mut self, turn_id: &str) {
        self.send(ServerMessage::ReplyDone {
            turn_id: turn_id.into(),
        })
        .await;
    }

    pub async fn error(&mut self, turn_id: Option<&str>) {
        self.send(ServerMessage::Error {
            turn_id: turn_id.map(str::to_owned),
            code: "llm_unavailable".into(),
            message: "safe failure".into(),
        })
        .await;
    }

    /// Closes with this code and waits for the answer of the chat.
    pub async fn close(mut self, code: u16) {
        let frame = CloseFrame {
            code: code.into(),
            reason: "".into(),
        };
        self.0.close(Some(frame)).await.unwrap();
        self.closed().await;
    }

    /// Reads until the chat closes the connection, and gives its close code.
    pub async fn closed(mut self) -> Option<u16> {
        let mut code = None;
        while let Some(Ok(message)) = self.0.next().await {
            if let Message::Close(Some(frame)) = message {
                code = Some(frame.code.into());
            }
        }
        code
    }
}
