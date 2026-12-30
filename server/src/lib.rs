//! The signaling server. See the `opendesk-signaling` crate for the protocol.
//!
//! Session codes are secrets, so they are never logged.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use opendesk_signaling::{validate_code, ClientMessage, ServerMessage, MAX_MESSAGE_BYTES};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;

/// Time allowed for a new connection to say whether it's an agent or a viewer.
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
/// Clients ping well within this, so silence means they've gone.
const IDLE_TIMEOUT: Duration = Duration::from_secs(90);
/// Messages queued for a client before it's considered stuck and dropped.
const OUTBOX_CAPACITY: usize = 64;

#[derive(Debug, Clone)]
pub struct Config {
    pub behind_proxy: bool,
    pub max_sessions: usize,
    /// Failed joins allowed per address, per `join_window`. This is what makes
    /// guessing session codes impractical.
    pub max_failed_joins: u32,
    pub join_window: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            behind_proxy: false,
            max_sessions: 10_000,
            max_failed_joins: 10,
            join_window: Duration::from_secs(60),
        }
    }
}

type Outbox = mpsc::Sender<ServerMessage>;

struct Session {
    agent: Outbox,
    viewer: Option<Outbox>,
}

#[derive(Default)]
struct State {
    sessions: HashMap<String, Session>,
    failed_joins: HashMap<IpAddr, (u32, Instant)>,
}

impl State {
    /// Has this address used up its failed joins? Also forgets expired entries.
    fn is_limited(&mut self, ip: IpAddr, config: &Config) -> bool {
        let now = Instant::now();
        self.failed_joins
            .retain(|_, (_, since)| now.duration_since(*since) < config.join_window);
        self.failed_joins
            .get(&ip)
            .is_some_and(|(count, _)| *count >= config.max_failed_joins)
    }

    fn record_failed_join(&mut self, ip: IpAddr) {
        self.failed_joins.entry(ip).or_insert((0, Instant::now())).0 += 1;
    }
}

/// Accept connections forever.
pub async fn run(listener: TcpListener, config: Config) -> anyhow::Result<()> {
    let state = Arc::new(Mutex::new(State::default()));
    let config = Arc::new(config);
    loop {
        let (stream, addr) = listener.accept().await?;
        let (state, config) = (state.clone(), config.clone());
        tokio::spawn(async move {
            let _ = handle_connection(stream, addr, state, config).await;
        });
    }
}

/// The last X-Forwarded-For entry is the one added by our own proxy; anything
/// before it is whatever the client claimed.
fn forwarded_ip(header: &str) -> Option<IpAddr> {
    header.rsplit(',').next()?.trim().parse().ok()
}

fn to_message(message: &ServerMessage) -> Message {
    Message::text(serde_json::to_string(message).expect("server messages serialize"))
}

async fn handle_connection(
    stream: TcpStream,
    addr: SocketAddr,
    state: Arc<Mutex<State>>,
    config: Arc<Config>,
) -> anyhow::Result<()> {
    let mut client_ip = addr.ip();
    let behind_proxy = config.behind_proxy;
    // This signature, large error and all, is the one tungstenite calls.
    #[allow(clippy::result_large_err)]
    let capture_ip = |request: &Request, response: Response| -> Result<Response, ErrorResponse> {
        if behind_proxy {
            if let Some(ip) = request
                .headers()
                .get("x-forwarded-for")
                .and_then(|v| v.to_str().ok())
                .and_then(forwarded_ip)
            {
                client_ip = ip;
            }
        }
        Ok(response)
    };
    let limits = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE_BYTES))
        .max_frame_size(Some(MAX_MESSAGE_BYTES));
    let ws = tokio::time::timeout(
        HELLO_TIMEOUT,
        tokio_tungstenite::accept_hdr_async_with_config(stream, capture_ip, Some(limits)),
    )
    .await??;
    let (mut sink, mut source) = ws.split();

    let (outbox, mut inbox) = mpsc::channel(OUTBOX_CAPACITY);
    let Some(role) = read_hello(&mut source, &outbox, &state, &config, client_ip).await else {
        // Deliver the error, if there is one, before hanging up.
        inbox.close();
        while let Some(message) = inbox.recv().await {
            sink.send(to_message(&message)).await?;
        }
        return Ok(());
    };

    let result = relay(&mut sink, &mut source, &mut inbox, &role, &state).await;
    role.leave(&state);
    result
}

/// Which side of which session a connection is.
enum Role {
    Agent(String),
    Viewer(String),
}

impl Role {
    /// The other side's outbox, if it's connected.
    fn peer(&self, state: &Mutex<State>) -> Option<Outbox> {
        let state = state.lock().unwrap();
        match self {
            Role::Agent(code) => state.sessions.get(code)?.viewer.clone(),
            Role::Viewer(code) => Some(state.sessions.get(code)?.agent.clone()),
        }
    }

    fn leave(&self, state: &Mutex<State>) {
        let mut state = state.lock().unwrap();
        match self {
            Role::Agent(code) => {
                if let Some(session) = state.sessions.remove(code) {
                    if let Some(viewer) = session.viewer {
                        let _ = viewer.try_send(ServerMessage::PeerLeft);
                    }
                }
            }
            Role::Viewer(code) => {
                if let Some(session) = state.sessions.get_mut(code) {
                    session.viewer = None;
                    let _ = session.agent.try_send(ServerMessage::PeerLeft);
                }
            }
        }
    }
}

fn parse(message: &Message) -> Option<ClientMessage> {
    match message {
        Message::Text(text) => serde_json::from_str(text).ok(),
        _ => None,
    }
}

fn error(message: &str) -> ServerMessage {
    ServerMessage::Error {
        message: message.to_string(),
    }
}

/// Handle a connection's first message. `None` means it isn't staying.
async fn read_hello<S>(
    source: &mut S,
    outbox: &Outbox,
    state: &Mutex<State>,
    config: &Config,
    ip: IpAddr,
) -> Option<Role>
where
    S: StreamExt<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    let first = tokio::time::timeout(HELLO_TIMEOUT, source.next())
        .await
        .ok()??
        .ok()?;
    let reply = |message| {
        let _ = outbox.try_send(message);
    };
    match parse(&first) {
        Some(ClientMessage::Register { code }) => {
            if let Err(why) = validate_code(&code) {
                reply(error(&why));
                return None;
            }
            let mut state = state.lock().unwrap();
            if state.sessions.len() >= config.max_sessions {
                reply(error("the server is full, try again later"));
                return None;
            }
            if state.sessions.contains_key(&code) {
                reply(error("that session code is already in use"));
                return None;
            }
            state.sessions.insert(
                code.clone(),
                Session {
                    agent: outbox.clone(),
                    viewer: None,
                },
            );
            reply(ServerMessage::Registered);
            Some(Role::Agent(code))
        }
        Some(ClientMessage::Join { code }) => {
            let mut state = state.lock().unwrap();
            if state.is_limited(ip, config) {
                reply(error("too many failed attempts, try again later"));
                return None;
            }
            let session = state.sessions.get_mut(&code);
            let Some(session) = session.filter(|s| s.viewer.is_none()) else {
                state.record_failed_join(ip);
                // The same reply either way, so a code in use can't be told
                // apart from one that doesn't exist.
                reply(error("no session with that code is available"));
                return None;
            };
            session.viewer = Some(outbox.clone());
            let _ = session.agent.try_send(ServerMessage::PeerJoined);
            reply(ServerMessage::Joined);
            Some(Role::Viewer(code))
        }
        _ => {
            reply(error("expected register or join"));
            None
        }
    }
}

/// Pass signals between the two sides until this one disconnects.
async fn relay<Si, So>(
    sink: &mut Si,
    source: &mut So,
    inbox: &mut mpsc::Receiver<ServerMessage>,
    role: &Role,
    state: &Mutex<State>,
) -> anyhow::Result<()>
where
    Si: SinkExt<Message> + Unpin,
    Si::Error: std::error::Error + Send + Sync + 'static,
    So: StreamExt<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    loop {
        tokio::select! {
            outgoing = inbox.recv() => {
                let Some(message) = outgoing else { return Ok(()) };
                sink.send(to_message(&message)).await?;
            }
            incoming = tokio::time::timeout(IDLE_TIMEOUT, source.next()) => {
                let Ok(Some(Ok(message))) = incoming else { return Ok(()) };
                match &message {
                    Message::Ping(_) | Message::Pong(_) => continue,
                    Message::Close(_) => return Ok(()),
                    _ => {}
                }
                match parse(&message) {
                    Some(ClientMessage::Signal { payload }) => {
                        if let Some(peer) = role.peer(state) {
                            // A peer this far behind is stuck, and will time out.
                            let _ = peer.try_send(ServerMessage::Signal { payload });
                        }
                    }
                    _ => {
                        sink.send(to_message(&error("expected signal"))).await?;
                        return Ok(());
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

    use super::*;

    type Client = WebSocketStream<MaybeTlsStream<TcpStream>>;

    async fn start(config: Config) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        tokio::spawn(run(listener, config));
        url
    }

    async fn client(url: &str) -> Client {
        connect_async(url).await.unwrap().0
    }

    async fn send(c: &mut Client, m: &ClientMessage) {
        c.send(Message::text(serde_json::to_string(m).unwrap()))
            .await
            .unwrap();
    }

    async fn recv(c: &mut Client) -> ServerMessage {
        loop {
            let m = tokio::time::timeout(Duration::from_secs(5), c.next())
                .await
                .expect("timed out")
                .expect("closed")
                .unwrap();
            if let Message::Text(text) = m {
                return serde_json::from_str(&text).unwrap();
            }
        }
    }

    async fn is_closed(c: &mut Client) -> bool {
        matches!(
            tokio::time::timeout(Duration::from_secs(5), c.next()).await,
            Ok(None | Some(Err(_)) | Some(Ok(Message::Close(_))))
        )
    }

    fn register(code: &str) -> ClientMessage {
        ClientMessage::Register {
            code: code.to_string(),
        }
    }

    fn join(code: &str) -> ClientMessage {
        ClientMessage::Join {
            code: code.to_string(),
        }
    }

    const CODE: &str = "test-code-123";

    async fn paired(url: &str) -> (Client, Client) {
        let mut agent = client(url).await;
        send(&mut agent, &register(CODE)).await;
        assert_eq!(recv(&mut agent).await, ServerMessage::Registered);
        let mut viewer = client(url).await;
        send(&mut viewer, &join(CODE)).await;
        assert_eq!(recv(&mut viewer).await, ServerMessage::Joined);
        assert_eq!(recv(&mut agent).await, ServerMessage::PeerJoined);
        (agent, viewer)
    }

    #[tokio::test]
    async fn signals_are_relayed_both_ways_untouched() {
        let url = start(Config::default()).await;
        let (mut agent, mut viewer) = paired(&url).await;
        let offer = json!({"sdp": "v=0...", "nested": [1, 2, {"x": null}]});
        send(
            &mut agent,
            &ClientMessage::Signal {
                payload: offer.clone(),
            },
        )
        .await;
        assert_eq!(
            recv(&mut viewer).await,
            ServerMessage::Signal { payload: offer }
        );
        let answer = json!("answer");
        send(
            &mut viewer,
            &ClientMessage::Signal {
                payload: answer.clone(),
            },
        )
        .await;
        assert_eq!(
            recv(&mut agent).await,
            ServerMessage::Signal { payload: answer }
        );
    }

    #[tokio::test]
    async fn unknown_code_is_refused() {
        let url = start(Config::default()).await;
        let mut viewer = client(&url).await;
        send(&mut viewer, &join("no-such-code")).await;
        assert!(matches!(
            recv(&mut viewer).await,
            ServerMessage::Error { .. }
        ));
        assert!(is_closed(&mut viewer).await);
    }

    #[tokio::test]
    async fn a_second_viewer_gets_the_same_reply_as_a_wrong_code() {
        let url = start(Config::default()).await;
        let (_agent, _viewer) = paired(&url).await;
        let mut second = client(&url).await;
        send(&mut second, &join(CODE)).await;
        let busy = recv(&mut second).await;
        let mut wrong = client(&url).await;
        send(&mut wrong, &join("another-code")).await;
        assert_eq!(busy, recv(&mut wrong).await);
    }

    #[tokio::test]
    async fn duplicate_and_invalid_registrations_are_refused() {
        let url = start(Config::default()).await;
        let mut first = client(&url).await;
        send(&mut first, &register(CODE)).await;
        assert_eq!(recv(&mut first).await, ServerMessage::Registered);

        let mut second = client(&url).await;
        send(&mut second, &register(CODE)).await;
        assert!(matches!(
            recv(&mut second).await,
            ServerMessage::Error { .. }
        ));

        let mut short = client(&url).await;
        send(&mut short, &register("abc")).await;
        assert!(matches!(
            recv(&mut short).await,
            ServerMessage::Error { .. }
        ));
    }

    #[tokio::test]
    async fn the_code_frees_up_when_the_agent_leaves_and_the_viewer_is_told() {
        let url = start(Config::default()).await;
        let (mut agent, mut viewer) = paired(&url).await;
        agent.close(None).await.unwrap();
        assert_eq!(recv(&mut viewer).await, ServerMessage::PeerLeft);

        let mut again = client(&url).await;
        send(&mut again, &register(CODE)).await;
        assert_eq!(recv(&mut again).await, ServerMessage::Registered);
    }

    #[tokio::test]
    async fn a_new_viewer_can_join_after_the_first_one_leaves() {
        let url = start(Config::default()).await;
        let (mut agent, mut viewer) = paired(&url).await;
        viewer.close(None).await.unwrap();
        assert_eq!(recv(&mut agent).await, ServerMessage::PeerLeft);

        let mut next = client(&url).await;
        send(&mut next, &join(CODE)).await;
        assert_eq!(recv(&mut next).await, ServerMessage::Joined);
        assert_eq!(recv(&mut agent).await, ServerMessage::PeerJoined);
    }

    #[tokio::test]
    async fn guessing_codes_gets_rate_limited() {
        let url = start(Config {
            max_failed_joins: 3,
            ..Config::default()
        })
        .await;
        let mut agent = client(&url).await;
        send(&mut agent, &register(CODE)).await;
        assert_eq!(recv(&mut agent).await, ServerMessage::Registered);

        for _ in 0..3 {
            let mut guess = client(&url).await;
            send(&mut guess, &join("wrong-guess")).await;
            assert!(matches!(
                recv(&mut guess).await,
                ServerMessage::Error { .. }
            ));
        }
        // Now even the right code is refused from this address.
        let mut right = client(&url).await;
        send(&mut right, &join(CODE)).await;
        let ServerMessage::Error { message } = recv(&mut right).await else {
            panic!("expected refusal");
        };
        assert!(message.contains("too many"), "{message}");
    }

    #[tokio::test]
    async fn the_rate_limit_expires() {
        let url = start(Config {
            max_failed_joins: 1,
            join_window: Duration::from_millis(100),
            ..Config::default()
        })
        .await;
        let mut guess = client(&url).await;
        send(&mut guess, &join("wrong-guess")).await;
        recv(&mut guess).await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        let mut later = client(&url).await;
        send(&mut later, &join("wrong-guess")).await;
        let ServerMessage::Error { message } = recv(&mut later).await else {
            panic!("expected refusal");
        };
        assert!(message.contains("no session"), "{message}");
    }

    #[tokio::test]
    async fn the_session_limit_is_enforced() {
        let url = start(Config {
            max_sessions: 1,
            ..Config::default()
        })
        .await;
        let mut one = client(&url).await;
        send(&mut one, &register("first-code")).await;
        assert_eq!(recv(&mut one).await, ServerMessage::Registered);
        let mut two = client(&url).await;
        send(&mut two, &register("second-code")).await;
        assert!(matches!(recv(&mut two).await, ServerMessage::Error { .. }));
    }

    #[tokio::test]
    async fn garbage_and_oversized_messages_are_refused() {
        let url = start(Config::default()).await;
        let mut c = client(&url).await;
        c.send(Message::text("not json")).await.unwrap();
        assert!(matches!(recv(&mut c).await, ServerMessage::Error { .. }));

        let (mut agent, _viewer) = paired(&url).await;
        let huge = "x".repeat(MAX_MESSAGE_BYTES + 1);
        let _ = agent.send(Message::text(huge)).await;
        assert!(is_closed(&mut agent).await);
    }

    #[tokio::test]
    async fn signalling_before_pairing_is_refused() {
        let url = start(Config::default()).await;
        let mut c = client(&url).await;
        send(&mut c, &ClientMessage::Signal { payload: json!(1) }).await;
        assert!(matches!(recv(&mut c).await, ServerMessage::Error { .. }));
    }

    #[test]
    fn only_the_proxy_added_address_is_trusted() {
        assert_eq!(
            forwarded_ip("1.1.1.1, 2.2.2.2"),
            Some("2.2.2.2".parse().unwrap())
        );
        assert_eq!(forwarded_ip("3.3.3.3"), Some("3.3.3.3".parse().unwrap()));
        assert_eq!(forwarded_ip("nonsense"), None);
    }
}
