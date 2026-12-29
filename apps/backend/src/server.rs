//! The WebSocket server: connections, sign-in of devices, and turns.

use std::collections::BTreeSet;
use std::future::poll_fn;
use std::io;
use std::net::SocketAddr;
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use futures_util::stream::{FuturesUnordered, SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use hearth_protocol::{
    CLOSE_BAD_MESSAGE, CLOSE_UNAUTHORIZED, ClientMessage, DecodeError, PROTOCOL_VERSION,
    REASON_AUTHENTICATION_FAILED, REASON_EXPECTED_HELLO, REASON_UNSUPPORTED_VERSION, ServerMessage,
};
use socket2::SockRef;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpSocket, TcpStream, lookup_host};
use tokio::select;
use tokio::sync::{Mutex as AsyncMutex, Notify};
use tokio::time::{Instant, interval_at, sleep, timeout};
use tokio_tungstenite::tungstenite::error::{Error as WsError, ProtocolError};
use tokio_tungstenite::tungstenite::protocol::{
    CloseFrame, WebSocketConfig, frame::coding::CloseCode,
};
use tokio_tungstenite::tungstenite::{Bytes, Message};
use tokio_tungstenite::{WebSocketStream, accept_async_with_config};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::config::{BackendConfig, ServerConfig};
use crate::devices::DeviceStore;
use crate::events::{Event, EventLog};
use crate::history::{History, Turn};
use crate::llm::LlmClient;

/// Time for the opening handshake.
const OPEN_LIMIT: Duration = Duration::from_secs(10);
/// Time for the client to end the connection after a close message.
const CLOSE_LIMIT: Duration = Duration::from_secs(10);
/// Time between two pings, and also the time that a client has to answer one.
const PING_INTERVAL: Duration = Duration::from_secs(20);
const MAX_MESSAGE_SIZE: usize = 1 << 20;

/// A running server.
pub struct Server {
    address: SocketAddr,
    stop: CancellationToken,
    tasks: TaskTracker,
}

impl Server {
    /// Starts to listen. Port 0 in the settings picks a free port.
    pub async fn start(
        config: &BackendConfig,
        devices: DeviceStore,
        llm: LlmClient,
    ) -> io::Result<Self> {
        let listeners = listen(&config.server).await?;
        let address = listeners[0].local_addr()?;
        let stop = CancellationToken::new();
        let tasks = TaskTracker::new();
        let assistant = Arc::new(Assistant {
            devices,
            llm,
            events: EventLog::new(&config.events.dir),
            history: Mutex::new(History::new(&config.history)),
            stop: stop.clone(),
        });
        for listener in listeners {
            tasks.spawn(accept(listener, assistant.clone(), tasks.clone()));
        }
        Ok(Self {
            address,
            stop,
            tasks,
        })
    }

    /// The first address that the server listens on.
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// Closes each connection with code 1001 and waits for the end of all of them.
    pub async fn stop(self) {
        self.stop.cancel();
        self.tasks.close();
        self.tasks.wait().await;
    }
}

/// Listens on each address of the host. `localhost` has one for IPv4 and one for IPv6.
async fn listen(config: &ServerConfig) -> io::Result<Vec<TcpListener>> {
    let ServerConfig { host, port } = config;
    // The setting can hold a key in the wrong place, so no error shows its text.
    let failed = |place: &str, error: io::Error| {
        io::Error::new(error.kind(), format!("cannot listen on {place}: {error}"))
    };
    let addresses = lookup_host((host.as_str(), *port))
        .await
        .map_err(|error| failed("the address in server.host", error))?;
    let mut listeners = Vec::new();
    let mut unavailable = None;
    for address in addresses.collect::<BTreeSet<_>>() {
        match bind(address).map_err(|error| failed(&address.to_string(), error)) {
            Ok(listener) => listeners.push(listener),
            // The name can have an IPv6 address on a computer without IPv6.
            Err(error) if error.kind() == io::ErrorKind::AddrNotAvailable => {
                unavailable = Some(error);
            }
            Err(error) => return Err(error),
        }
    }
    match unavailable {
        Some(error) if listeners.is_empty() => Err(error),
        _ => Ok(listeners),
    }
}

fn bind(address: SocketAddr) -> io::Result<TcpListener> {
    let socket = if address.is_ipv6() {
        let socket = TcpSocket::new_v6()?;
        // Without this, the address `::` also accepts IPv4.
        SockRef::from(&socket).set_only_v6(true)?;
        socket
    } else {
        TcpSocket::new_v4()?
    };
    // A restart does not have to wait for the old connections.
    socket.set_reuseaddr(true)?;
    socket.bind(address)?;
    socket.listen(1024)
}

async fn accept(listener: TcpListener, assistant: Arc<Assistant>, tasks: TaskTracker) {
    loop {
        let accepted = select! {
            accepted = listener.accept() => accepted,
            () = assistant.stop.cancelled() => return,
        };
        match accepted {
            Ok((socket, _)) => {
                let assistant = assistant.clone();
                tasks.spawn(async move { assistant.serve(socket).await });
            }
            // For example, too many open files. Without a pause this would repeat at once.
            Err(error) => {
                eprintln!("hearth-backend: cannot accept a connection: {error}");
                sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

/// How the server ends a connection. `None` means that the client is already gone.
type End = Option<CloseFrame>;

fn close(code: impl Into<CloseCode>, reason: &'static str) -> End {
    Some(CloseFrame {
        code: code.into(),
        reason: reason.into(),
    })
}

/// What all connections share.
struct Assistant {
    devices: DeviceStore,
    llm: LlmClient,
    events: EventLog,
    history: Mutex<History>,
    stop: CancellationToken,
}

impl Assistant {
    async fn serve(&self, socket: TcpStream) {
        // Without this, each piece of a reply can wait 40 ms for the one before it.
        if socket.set_nodelay(true).is_err() {
            return;
        }
        let limits = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE_SIZE))
            .max_frame_size(Some(MAX_MESSAGE_SIZE));
        let opening = timeout(OPEN_LIMIT, accept_async_with_config(socket, Some(limits)));
        let websocket = select! {
            opened = opening => match opened {
                Ok(Ok(websocket)) => websocket,
                _ => return,
            },
            () = self.stop.cancelled() => return,
        };

        let (sink, mut frames) = websocket.split();
        let client = Client {
            sink: AsyncMutex::new(sink),
            pong: Notify::new(),
        };
        let end = self.talk(&client, &mut frames).await;
        if let Some(frame) = end {
            let websocket = client.sink.into_inner().reunite(frames);
            let websocket = websocket.expect("both halves are from the same connection");
            // A client that does not answer the close message changes nothing.
            let _ = timeout(CLOSE_LIMIT, say_goodbye(websocket, frame)).await;
        }
    }

    /// Runs the connection until one side ends it. This also stops its turns.
    async fn talk(&self, client: &Client, frames: &mut Frames) -> End {
        let mut interrupted = pin!(async {
            select! {
                () = client.stops_answering() => close(CloseCode::Error, "keepalive ping timeout"),
                () = self.stop.cancelled() => close(CloseCode::Away, ""),
            }
        });
        let device_id = select! {
            signed_in = self.sign_in(client, frames) => match signed_in {
                Ok(device_id) => device_id,
                Err(end) => return end,
            },
            end = &mut interrupted => return end,
        };
        let end = select! {
            end = self.converse(client, frames, &device_id) => end,
            end = &mut interrupted => end,
        };
        let device_id = &device_id;
        self.log(Event::Disconnected { device_id })
            .err()
            .unwrap_or(end)
    }

    /// Waits for the hello and returns the name of the device.
    async fn sign_in(&self, client: &Client, frames: &mut Frames) -> Result<String, End> {
        let (device_id, reason, end) = match ClientMessage::decode(client.next(frames).await?) {
            Err(DecodeError) => (
                None,
                "malformed",
                close(CLOSE_BAD_MESSAGE, REASON_EXPECTED_HELLO),
            ),
            Ok(ClientMessage::UserText { .. }) => (
                None,
                "expected hello",
                close(CLOSE_BAD_MESSAGE, REASON_EXPECTED_HELLO),
            ),
            Ok(ClientMessage::Hello {
                device_id,
                token,
                protocol_version,
            }) => {
                if protocol_version != PROTOCOL_VERSION {
                    (
                        Some(device_id),
                        "protocol_version",
                        close(CLOSE_BAD_MESSAGE, REASON_UNSUPPORTED_VERSION),
                    )
                } else if self.devices.verify(&device_id, &token).unwrap_or(false) {
                    let device = &device_id;
                    self.log(Event::Connected { device_id: device })?;
                    return Ok(device_id);
                } else {
                    (
                        Some(device_id),
                        "invalid_credentials",
                        close(CLOSE_UNAUTHORIZED, REASON_AUTHENTICATION_FAILED),
                    )
                }
            }
        };
        // An unknown name can be a token in the wrong place, so the log does not show it.
        let device_id = device_id
            .as_deref()
            .filter(|name| self.devices.contains(name).unwrap_or(false));
        self.log(Event::AuthRejected { device_id, reason })?;
        Err(end)
    }

    /// Answers the messages of a device. Several turns can run at the same time.
    async fn converse(&self, client: &Client, frames: &mut Frames, device_id: &str) -> End {
        let mut answers = FuturesUnordered::new();
        loop {
            // No branch may wait for anything itself: the answers would stand still, and
            // one of them can hold the connection.
            select! {
                frame = client.next(frames) => {
                    let frame = match frame {
                        Ok(frame) => frame,
                        Err(end) => return end,
                    };
                    let message = ClientMessage::decode(frame);
                    if let Ok(ClientMessage::UserText { turn_id, text }) = &message
                        && let Err(end) = self.log(Event::UserText { device_id, turn_id, text })
                    {
                        return end;
                    }
                    answers.push(self.answer(client, device_id, message));
                }
                Some(()) = answers.next() => {}
            }
        }
    }

    async fn answer(
        &self,
        client: &Client,
        device_id: &str,
        message: Result<ClientMessage, DecodeError>,
    ) {
        let problem = match message {
            Ok(ClientMessage::UserText { turn_id, text }) => {
                return self.run_turn(client, device_id, turn_id, text).await;
            }
            Ok(ClientMessage::Hello { .. }) => "Unexpected message.",
            Err(DecodeError) => "Malformed message.",
        };
        // If this fails, the client is gone, and its next frame says so.
        let _ = client.send_error(None, "bad_message", problem).await;
    }

    async fn run_turn(&self, client: &Client, device_id: &str, turn_id: String, text: String) {
        let started_at = Utc::now();
        let messages = self
            .history
            .lock()
            .unwrap()
            .messages(started_at, device_id, &text);
        let mut reply = String::new();
        let mut pieces = pin!(self.llm.stream(messages));
        while let Some(piece) = pieces.next().await {
            let sent = match piece {
                Ok(text) => {
                    reply.push_str(&text);
                    let turn_id = turn_id.clone();
                    client
                        .send(ServerMessage::ReplyDelta { turn_id, text })
                        .await
                }
                Err(error) => {
                    // The user gets the message also when the log fails.
                    let _ = self.log(Event::LlmError {
                        device_id,
                        turn_id: &turn_id,
                        error: &error.detail,
                    });
                    let _ = client
                        .send_error(Some(turn_id), error.code, error.message)
                        .await;
                    return;
                }
            };
            if sent.is_err() {
                return;
            }
        }
        let turn = Turn {
            device_id: device_id.to_owned(),
            user_text: text,
            reply_text: reply.clone(),
            started_at,
        };
        let done = ServerMessage::ReplyDone {
            turn_id: turn_id.clone(),
        };
        // The next question can come right after `reply_done`, before this task goes on. So
        // the history is locked during each try to send, but not during a wait between them.
        let mut send = pin!(client.send(done));
        let sent = poll_fn(|context| {
            let history = self.history.lock().unwrap();
            send.as_mut().poll(context).map_ok(|()| history)
        });
        match sent.await {
            Ok(mut history) => history.add(Utc::now(), turn),
            Err(_) => return,
        }
        let _ = self.log(Event::Reply {
            device_id,
            turn_id: &turn_id,
            text: &reply,
        });
    }

    /// Writes to the event log. A failure ends the connection, except during a turn.
    fn log(&self, event: Event<'_>) -> Result<(), End> {
        self.events.write(Utc::now(), event).map_err(|error| {
            eprintln!("hearth-backend: cannot write the event log: {error}");
            close(CloseCode::Error, "")
        })
    }
}

type Frames = SplitStream<WebSocketStream<TcpStream>>;

/// The sending half of a connection. Turns share it.
struct Client {
    sink: AsyncMutex<SplitSink<WebSocketStream<TcpStream>, Message>>,
    pong: Notify,
}

impl Client {
    /// The content of the next text or binary frame. The library answers a ping and a
    /// close message by itself.
    async fn next(&self, frames: &mut Frames) -> Result<Bytes, End> {
        loop {
            match frames.next().await {
                Some(Ok(message @ (Message::Text(_) | Message::Binary(_)))) => {
                    return Ok(message.into_data());
                }
                Some(Ok(Message::Pong(_))) => self.pong.notify_waiters(),
                Some(Ok(_)) => {}
                Some(Err(WsError::Capacity(_))) => return Err(close(CloseCode::Size, "")),
                Some(Err(WsError::Utf8(_))) => return Err(close(CloseCode::Invalid, "")),
                Some(Err(WsError::Protocol(error)))
                    if error != ProtocolError::ResetWithoutClosingHandshake =>
                {
                    return Err(close(CloseCode::Protocol, ""));
                }
                Some(Err(_)) | None => return Err(None),
            }
        }
    }

    /// Returns when the message has left for the network, so a slow client slows down
    /// only its own turns.
    async fn send(&self, message: ServerMessage) -> Result<(), WsError> {
        let frame = Message::text(message.encode());
        self.sink.lock().await.send(frame).await
    }

    async fn send_error(
        &self,
        turn_id: Option<String>,
        code: &str,
        message: &str,
    ) -> Result<(), WsError> {
        self.send(ServerMessage::Error {
            turn_id,
            code: code.to_owned(),
            message: message.to_owned(),
        })
        .await
    }

    /// Sends pings and returns when an answer is missing.
    async fn stops_answering(&self) {
        let mut ticks = interval_at(Instant::now() + PING_INTERVAL, PING_INTERVAL);
        loop {
            ticks.tick().await;
            let pong = self.pong.notified();
            let ping = async {
                self.sink
                    .lock()
                    .await
                    .send(Message::Ping(Bytes::new()))
                    .await?;
                pong.await;
                Ok::<_, WsError>(())
            };
            if !matches!(timeout(PING_INTERVAL, ping).await, Ok(Ok(()))) {
                return;
            }
        }
    }
}

/// Sends the close message and waits for the answer of the client. Without the wait,
/// unread data from the client could destroy the message on its way.
async fn say_goodbye(
    mut websocket: WebSocketStream<TcpStream>,
    frame: CloseFrame,
) -> Result<(), WsError> {
    websocket.close(Some(frame)).await?;
    while let Some(Ok(message)) = websocket.next().await {
        if message.is_close() {
            return Ok(());
        }
    }
    // After an invalid message the library cannot read the answer.
    let mut socket = websocket.into_inner();
    socket.shutdown().await?;
    tokio::io::copy(&mut socket, &mut tokio::io::sink()).await?;
    Ok(())
}
