//! A connection to the hearth server, for any program that sends text and reads the reply.

use std::future::pending;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use hearth_config::parse_url;
use hearth_protocol::{ClientMessage, DecodeError, PROTOCOL_VERSION, ServerMessage};
use thiserror::Error;
use tokio::net::TcpStream;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender, WeakUnboundedSender};
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior, interval_at, timeout};
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tokio_tungstenite::tungstenite::{self, Bytes, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async_with_config};
use uuid::Uuid;

const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
/// The time between two pings, and also the longest wait for the answer to one.
const PING_INTERVAL: Duration = Duration::from_secs(20);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_MESSAGE_SIZE: usize = 1 << 20;

#[derive(Debug, Error)]
pub enum ChatError {
    #[error("the server address must be a ws(s) URL with a host")]
    InvalidUrl,
    #[error("cannot connect to the server: {0}")]
    Connect(#[from] tungstenite::Error),
    #[error("cannot connect to the server: timed out during opening handshake")]
    OpenTimeout,
    /// The server sent something that is not a message of the protocol.
    #[error("the server sent a {0}")]
    Malformed(#[from] DecodeError),
    /// The connection ended. There is a code only if the server closed it.
    #[error("connection closed ({})", .code.map_or("unknown".into(), |code| code.to_string()))]
    Closed { code: Option<u16> },
}

/// The outcome of one question.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnResult {
    pub turn_id: String,
    /// The full reply, or the part before the error.
    pub text: String,
    pub error: Option<TurnError>,
}

/// The reason of the server for a reply that failed. The connection stays usable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnError {
    pub code: String,
    pub message: String,
}

/// Sends text to the server and streams the replies.
///
/// A task of its own holds the connection. It sends and answers pings also while
/// no reply is due.
pub struct ChatClient {
    to_send: UnboundedSender<Message>,
    received: UnboundedReceiver<Message>,
    close_code: Arc<OnceLock<u16>>,
    connection: JoinHandle<()>,
}

impl ChatClient {
    /// Opens the connection and signs in. The server does not confirm the sign-in:
    /// after a wrong token, the next [`ask`](Self::ask) gives [`ChatError::Closed`].
    pub async fn connect(url: &str, device_id: &str, token: &str) -> Result<Self, ChatError> {
        let url = parse_url(url, &["ws", "wss"]).ok_or(ChatError::InvalidUrl)?;
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE_SIZE))
            .max_frame_size(Some(MAX_MESSAGE_SIZE));
        // `true` sets TCP_NODELAY.
        let opening = connect_async_with_config(url.as_str(), Some(config), true);
        let (socket, _) = timeout(OPEN_TIMEOUT, opening)
            .await
            .map_err(|_| ChatError::OpenTimeout)??;

        let (to_send, outgoing) = mpsc::unbounded_channel();
        let (incoming, received) = mpsc::unbounded_channel();
        let close_code = Arc::new(OnceLock::new());
        let connection = tokio::spawn(run(
            socket,
            outgoing,
            to_send.downgrade(),
            incoming,
            close_code.clone(),
        ));
        let client = Self {
            to_send,
            received,
            close_code,
            connection,
        };
        client.send(&ClientMessage::Hello {
            device_id: device_id.into(),
            token: token.into(),
            protocol_version: PROTOCOL_VERSION,
        })?;
        Ok(client)
    }

    /// Sends one question and reads until its reply is complete or an error arrives.
    /// `on_delta` gets each piece of the reply as soon as it is there.
    pub async fn ask(
        &mut self,
        text: &str,
        mut on_delta: impl FnMut(&str),
    ) -> Result<TurnResult, ChatError> {
        let turn_id = Uuid::new_v4().simple().to_string();
        self.send(&ClientMessage::UserText {
            turn_id: turn_id.clone(),
            text: text.into(),
        })?;

        let mut reply = String::new();
        let error = loop {
            let Some(frame) = self.received.recv().await else {
                return Err(self.closed());
            };
            match ServerMessage::decode(frame.into_data())? {
                ServerMessage::ReplyDelta { turn_id: id, text } if id == turn_id => {
                    on_delta(&text);
                    reply.push_str(&text);
                }
                ServerMessage::ReplyDone { turn_id: id } if id == turn_id => break None,
                ServerMessage::Error {
                    turn_id: id,
                    code,
                    message,
                } if id.as_ref().is_none_or(|id| *id == turn_id) => {
                    break Some(TurnError { code, message });
                }
                // The rest of an earlier question that the caller stopped waiting for.
                _ => {}
            }
        };
        Ok(TurnResult {
            turn_id,
            text: reply,
            error,
        })
    }

    /// Closes the connection and waits until the server confirms it. Without this
    /// call, the same happens in the background after a drop.
    pub async fn close(self) {
        drop(self.to_send);
        // An error means that the task panicked. Then the connection is closed too.
        let _ = self.connection.await;
    }

    fn send(&self, message: &ClientMessage) -> Result<(), ChatError> {
        let frame = Message::text(message.encode());
        self.to_send.send(frame).map_err(|_| self.closed())
    }

    fn closed(&self) -> ChatError {
        ChatError::Closed {
            code: self.close_code.get().copied(),
        }
    }
}

enum End {
    /// This side closes the connection with this code.
    Close(CloseCode),
    /// The server closed the connection, or it broke.
    Closed,
    /// The server does not answer.
    Silent,
}

/// Moves messages in both directions until the connection ends or the client is dropped.
async fn run(
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    mut outgoing: UnboundedReceiver<Message>,
    // Weak, so that `outgoing` ends when the client is dropped.
    pings: WeakUnboundedSender<Message>,
    incoming: UnboundedSender<Message>,
    close_code: Arc<OnceLock<u16>>,
) {
    let (mut sink, mut stream) = socket.split();

    let send = async {
        while let Some(message) = outgoing.recv().await {
            if sink.send(message).await.is_err() {
                // `receive` sees the end too, and can still read the close code.
                return pending().await;
            }
        }
    };
    // Runs beside `send`, so that a blocked send cannot stop the pings.
    let receive = async {
        let mut ticks = interval_at(Instant::now() + PING_INTERVAL, PING_INTERVAL);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut waits_for_pong = false;
        loop {
            tokio::select! {
                message = stream.next() => match message {
                    Some(Ok(message @ (Message::Text(_) | Message::Binary(_)))) => {
                        // This fails only when the client is dropped, and then `send` ends.
                        let _ = incoming.send(message);
                    }
                    Some(Ok(Message::Pong(_))) => waits_for_pong = false,
                    Some(Ok(Message::Close(frame))) => {
                        let code = frame.map_or(CloseCode::Status, |frame| frame.code);
                        let _ = close_code.set(code.into());
                        return End::Closed;
                    }
                    // The library answers a ping with the next read.
                    Some(Ok(_)) => {}
                    Some(Err(tungstenite::Error::Capacity(_))) => {
                        return End::Close(CloseCode::Size);
                    }
                    Some(Err(_)) | None => return End::Closed,
                },
                _ = ticks.tick() => {
                    if waits_for_pong {
                        return End::Silent;
                    }
                    waits_for_pong = true;
                    if let Some(pings) = pings.upgrade() {
                        let _ = pings.send(Message::Ping(Bytes::new()));
                    }
                }
            }
        }
    };
    let end = tokio::select! {
        () = send => End::Close(CloseCode::Normal),
        end = receive => end,
    };

    // The client learns now that the connection is closed, not after the handshake.
    drop(outgoing);
    drop(incoming);
    let handshake = async {
        if let End::Close(code) = end {
            let frame = CloseFrame {
                code,
                reason: "".into(),
            };
            let _ = sink.send(Message::Close(Some(frame))).await;
        }
        // Reading also sends the answer to the close message of the server.
        while let Some(Ok(_)) = stream.next().await {}
    };
    if !matches!(end, End::Silent) {
        let _ = timeout(CLOSE_TIMEOUT, handshake).await;
    }
}
