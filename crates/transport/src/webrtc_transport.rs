//! WebRTC transport, for connecting across networks. A signaling server introduces
//! the two sides, ICE finds a path between them, and DTLS encrypts it.
//!
//! Two reliable, ordered data channels carry the same messages as TCP: "video"
//! from agent to viewer and "input" from viewer to agent, so a video backlog can't
//! delay a click. A media track would suit lossy networks better, but needs its own
//! jitter and keyframe handling; this keeps every codec and the latency reports
//! working unchanged.
//!
//! The API is blocking, like the rest of the program, so this owns a small tokio
//! runtime and bridges to it.

use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, bail, ensure, Context};
use bytes::BytesMut;
use futures_util::{SinkExt, StreamExt};
use opendesk_signaling::{validate_code, ClientMessage, ServerMessage, MAX_MESSAGE_BYTES};
use rtc::ice::mdns::MulticastDnsMode;
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use webrtc::data_channel::{DataChannel, DataChannelEvent};
use webrtc::peer_connection::{
    PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler, RTCConfigurationBuilder,
    RTCIceCandidateInit, RTCIceServer, RTCPeerConnectionIceEvent, RTCPeerConnectionState,
    RTCSessionDescription, SettingEngineBuilder,
};
use webrtc::runtime::{
    AsyncInterval, AsyncTcpListener, AsyncTcpStream, AsyncUdpSocket, JoinHandle, Runtime,
    TokioRuntime,
};

use crate::Transport;

/// Public STUN server used unless told otherwise.
pub const DEFAULT_STUN_SERVER: &str = "stun:stun.l.google.com:19302";

const VIDEO_LABEL: &str = "video";
const INPUT_LABEL: &str = "input";

/// Data channel messages are kept to a size every WebRTC stack accepts. Larger
/// messages are split, and each piece starts with one of these.
const CHUNK_LEN: usize = 16 * 1024;
const CHUNK_MORE: u8 = 0;
const CHUNK_LAST: u8 = 1;
/// Refuse to reassemble anything larger than the largest valid frame message.
const MAX_REASSEMBLED: usize = crate::frame::MAX_PAYLOAD_LEN + crate::frame::HEADER_LEN;
/// Sends wait once this much is queued. The agent's flow control normally keeps
/// the queue far below it; this only bounds memory.
const SEND_BUFFER_LIMIT: usize = 4 * 1024 * 1024;

/// Requested size of each UDP socket's buffers. SCTP sends in unpaced bursts, and on
/// a long path those outgrow a default-sized receive buffer. Each lost packet then
/// costs dearly, as SCTP grows back by one packet per round trip. The OS may grant
/// less than this: see `net.core.rmem_max` on Linux.
const UDP_BUFFER_BYTES: usize = 4 * 1024 * 1024;

/// How long to wait for a direct connection once both sides are talking.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const SIGNALING_PING_INTERVAL: Duration = Duration::from_secs(30);
const ICE_DISCONNECTED_TIMEOUT: Duration = Duration::from_secs(5);
const ICE_FAILED_TIMEOUT: Duration = Duration::from_secs(10);
const ICE_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(2);

const NO_PATH_HELP: &str = "no direct connection could be made. Some networks block this, \
typically strict corporate firewalls or carrier-grade NAT. A relay for these cases isn't \
available yet.";

#[derive(Debug, Clone)]
pub struct SignalingConfig {
    /// `wss://host[:port][/path]`, or `ws://` for local testing.
    pub url: String,
    pub code: String,
    /// STUN server URLs, used to discover this machine's public address.
    pub ice_servers: Vec<String>,
}

impl SignalingConfig {
    fn validate(&self) -> anyhow::Result<()> {
        validate_code(&self.code).map_err(|why| anyhow!(why))?;
        let is_secure = self.url.starts_with("wss://");
        ensure!(
            is_secure || self.url.starts_with("ws://"),
            "the signaling address must start with wss:// or ws://"
        );
        Ok(())
    }

    /// Would this address send the session code and connection details unencrypted
    /// across a network?
    pub fn is_insecure_remote(&self) -> bool {
        let Some(rest) = self.url.strip_prefix("ws://") else {
            return false;
        };
        let host = rest.split(['/', '?']).next().unwrap_or(rest);
        let host = host.rsplit_once(':').map_or(host, |(host, _)| host);
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let is_loopback =
            host == "localhost" || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
        !is_loopback
    }
}

/// What the two sides exchange through the signaling server.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum PeerSignal {
    Description {
        description: Box<RTCSessionDescription>,
    },
    Candidate {
        candidate: RTCIceCandidateInit,
    },
}

/// Puts split messages back together.
#[derive(Debug, Default)]
struct Reassembler {
    buffer: Vec<u8>,
}

impl Reassembler {
    /// Add one chunk, returning the message if that completes one.
    fn push(&mut self, chunk: &[u8]) -> anyhow::Result<Option<Vec<u8>>> {
        let (&flag, body) = chunk.split_first().context("empty data channel message")?;
        ensure!(
            self.buffer.len() + body.len() <= MAX_REASSEMBLED,
            "message is too large"
        );
        self.buffer.extend_from_slice(body);
        match flag {
            CHUNK_MORE => Ok(None),
            CHUNK_LAST => Ok(Some(std::mem::take(&mut self.buffer))),
            _ => bail!("invalid chunk flag {flag}"),
        }
    }
}

fn split_into_chunks(message: &[u8]) -> impl Iterator<Item = BytesMut> + '_ {
    let count = message.len().div_ceil(CHUNK_LEN).max(1);
    (0..count).map(move |i| {
        let start = i * CHUNK_LEN;
        let end = (start + CHUNK_LEN).min(message.len());
        let mut chunk = BytesMut::with_capacity(end - start + 1);
        chunk.extend_from_slice(&[if i + 1 == count {
            CHUNK_LAST
        } else {
            CHUNK_MORE
        }]);
        chunk.extend_from_slice(&message[start..end]);
        chunk
    })
}

enum Incoming {
    Message(Vec<u8>),
    Closed(String),
}

/// Lets the async side reach the blocking `recv`.
#[derive(Clone)]
struct IncomingSender(std_mpsc::Sender<Incoming>);

impl IncomingSender {
    fn close(&self, reason: &str) {
        let _ = self.0.send(Incoming::Closed(reason.to_string()));
    }
}

/// Progress events during connection setup.
enum Event {
    ChannelOpen(String, Arc<dyn DataChannel>),
    Candidate(RTCIceCandidateInit),
    ConnectionFailed,
}

struct Handler {
    events: mpsc::UnboundedSender<Event>,
    incoming: IncomingSender,
    incoming_label: &'static str,
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Handler {
    async fn on_ice_candidate(&self, event: RTCPeerConnectionIceEvent) {
        if let Ok(candidate) = event.candidate.to_json() {
            let _ = self.events.send(Event::Candidate(candidate));
        }
    }

    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        match state {
            RTCPeerConnectionState::Failed => {
                let _ = self.events.send(Event::ConnectionFailed);
                self.incoming.close("the connection was lost");
            }
            RTCPeerConnectionState::Closed => self.incoming.close("the connection was closed"),
            _ => {}
        }
    }

    // On the answering side, channels arrive here.
    async fn on_data_channel(&self, channel: Arc<dyn DataChannel>) {
        spawn_channel_pump(
            channel,
            self.events.clone(),
            self.incoming.clone(),
            self.incoming_label,
        );
    }
}

/// Drive one data channel: report it open, and deliver what arrives on it.
fn spawn_channel_pump(
    channel: Arc<dyn DataChannel>,
    events: mpsc::UnboundedSender<Event>,
    incoming: IncomingSender,
    incoming_label: &'static str,
) {
    tokio::spawn(async move {
        let label = channel.label().await.unwrap_or_default();
        let is_incoming = label == incoming_label;
        let mut reassembler = Reassembler::default();
        while let Some(event) = channel.poll().await {
            match event {
                DataChannelEvent::OnOpen => {
                    let _ = events.send(Event::ChannelOpen(label.clone(), channel.clone()));
                }
                DataChannelEvent::OnMessage(message) if is_incoming => {
                    match reassembler.push(&message.data) {
                        Ok(Some(complete)) => {
                            if incoming.0.send(Incoming::Message(complete)).is_err() {
                                return;
                            }
                        }
                        Ok(None) => {}
                        Err(e) => {
                            incoming.close(&format!("{e:#}"));
                            return;
                        }
                    }
                }
                DataChannelEvent::OnClose => break,
                _ => {}
            }
        }
        incoming.close("the other side ended the session");
    });
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn connect_signaling(url: &str) -> anyhow::Result<Socket> {
    let limits = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE_BYTES))
        .max_frame_size(Some(MAX_MESSAGE_BYTES));
    let (socket, _) = tokio_tungstenite::connect_async_with_config(url, Some(limits), true)
        .await
        .with_context(|| format!("cannot reach the signaling server at {url}"))?;
    Ok(socket)
}

async fn send_message(socket: &mut Socket, message: &ClientMessage) -> anyhow::Result<()> {
    socket
        .send(Message::text(serde_json::to_string(message)?))
        .await
        .context("lost the signaling server")
}

async fn send_signal(socket: &mut Socket, signal: &PeerSignal) -> anyhow::Result<()> {
    let payload = serde_json::to_value(signal)?;
    send_message(socket, &ClientMessage::Signal { payload }).await
}

/// Read until the next server message, answering nothing else.
async fn next_server_message(socket: &mut Socket) -> anyhow::Result<ServerMessage> {
    loop {
        let message = socket
            .next()
            .await
            .context("the signaling server hung up")?
            .context("lost the signaling server")?;
        match message {
            Message::Text(text) => {
                return serde_json::from_str(&text).context("bad message from the signaling server")
            }
            Message::Close(_) => bail!("the signaling server hung up"),
            _ => {}
        }
    }
}

/// The server's error text, if this is one.
fn check_error(message: ServerMessage) -> anyhow::Result<ServerMessage> {
    match message {
        ServerMessage::Error { message } => bail!("signaling server: {message}"),
        other => Ok(other),
    }
}

async fn build_peer_connection(
    ice_servers: &[String],
    handler: Handler,
) -> anyhow::Result<Arc<dyn PeerConnection>> {
    let servers = if ice_servers.is_empty() {
        vec![]
    } else {
        vec![RTCIceServer {
            urls: ice_servers.to_vec(),
            ..Default::default()
        }]
    };
    let settings = SettingEngineBuilder::default()
        // Both peers are ours and never use `.local` names. Its multicast socket
        // also stops WebRTC starting at all on a machine with no default route.
        .with_multicast_dns_mode(MulticastDnsMode::Disabled)
        .with_ice_timeouts(
            Some(ICE_DISCONNECTED_TIMEOUT),
            Some(ICE_FAILED_TIMEOUT),
            Some(ICE_KEEPALIVE_INTERVAL),
        )
        .build();
    let connection = PeerConnectionBuilder::new()
        .with_configuration(
            RTCConfigurationBuilder::new()
                .with_ice_servers(servers)
                .build(),
        )
        .with_setting_engine(settings)
        .with_handler(Arc::new(handler))
        .with_runtime(Arc::new(LargeBufferRuntime(TokioRuntime)))
        .with_udp_addrs(vec!["0.0.0.0:0".to_string()])
        .with_data_channel_send_buffer_limit(SEND_BUFFER_LIMIT)
        .build()
        .await
        .context("cannot set up WebRTC")?;
    Ok(Arc::new(connection))
}

/// The standard runtime, but with larger UDP socket buffers.
#[derive(Debug)]
struct LargeBufferRuntime(TokioRuntime);

impl Runtime for LargeBufferRuntime {
    fn spawn(&self, future: Pin<Box<dyn Future<Output = ()> + Send>>) -> Box<dyn JoinHandle> {
        self.0.spawn(future)
    }

    fn spawn_reactor(
        &self,
        reactor_pool_size: usize,
        future: Pin<Box<dyn Future<Output = ()> + Send>>,
    ) -> Box<dyn JoinHandle> {
        self.0.spawn_reactor(reactor_pool_size, future)
    }

    fn wrap_udp_socket(&self, socket: std::net::UdpSocket) -> io::Result<Arc<dyn AsyncUdpSocket>> {
        let options = socket2::SockRef::from(&socket);
        // Best effort: a smaller buffer still works, just less well on long paths.
        let _ = options.set_recv_buffer_size(UDP_BUFFER_BYTES);
        let _ = options.set_send_buffer_size(UDP_BUFFER_BYTES);
        self.0.wrap_udp_socket(socket)
    }

    fn wrap_tcp_listener(
        &self,
        listener: std::net::TcpListener,
    ) -> io::Result<Arc<dyn AsyncTcpListener>> {
        self.0.wrap_tcp_listener(listener)
    }

    fn connect_tcp<'a>(
        &'a self,
        remote_addr: SocketAddr,
    ) -> Pin<Box<dyn Future<Output = io::Result<Arc<dyn AsyncTcpStream>>> + Send + 'a>> {
        self.0.connect_tcp(remote_addr)
    }

    fn resolve_host<'a>(
        &'a self,
        host: &'a str,
    ) -> Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send + 'a>> {
        self.0.resolve_host(host)
    }

    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        self.0.sleep(duration)
    }

    fn interval(&self, period: Duration) -> Box<dyn AsyncInterval> {
        self.0.interval(period)
    }

    fn block_on(&self, future: Pin<Box<dyn Future<Output = ()> + '_>>) {
        self.0.block_on(future)
    }
}

/// Why setting up a connection stopped short.
enum SetupEnd {
    /// The viewer left, so the agent should wait for another.
    PeerLeft,
    Failed(anyhow::Error),
}

impl From<anyhow::Error> for SetupEnd {
    fn from(e: anyhow::Error) -> Self {
        SetupEnd::Failed(e)
    }
}

struct Established {
    connection: Arc<dyn PeerConnection>,
    outgoing: Arc<dyn DataChannel>,
    incoming: std_mpsc::Receiver<Incoming>,
    incoming_tx: IncomingSender,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Agent,
    Viewer,
}

/// Exchange offers, answers and candidates until both data channels are open.
async fn negotiate(
    socket: &mut Socket,
    config: &SignalingConfig,
    side: Side,
) -> Result<Established, SetupEnd> {
    let (events_tx, mut events) = mpsc::unbounded_channel();
    let (incoming_tx, incoming) = std_mpsc::channel();
    let incoming_tx = IncomingSender(incoming_tx);
    let (outgoing_label, incoming_label) = match side {
        Side::Agent => (VIDEO_LABEL, INPUT_LABEL),
        Side::Viewer => (INPUT_LABEL, VIDEO_LABEL),
    };
    let connection = build_peer_connection(
        &config.ice_servers,
        Handler {
            events: events_tx.clone(),
            incoming: incoming_tx.clone(),
            incoming_label,
        },
    )
    .await?;

    let setup = async {
        // The agent, as the media sender, makes the offer and opens the channels.
        if side == Side::Agent {
            for label in [VIDEO_LABEL, INPUT_LABEL] {
                let channel = connection
                    .create_data_channel(label, None)
                    .await
                    .context("cannot open a data channel")?;
                spawn_channel_pump(
                    channel,
                    events_tx.clone(),
                    incoming_tx.clone(),
                    incoming_label,
                );
            }
            let offer = connection
                .create_offer(None)
                .await
                .context("cannot create an offer")?;
            connection
                .set_local_description(offer.clone())
                .await
                .context("cannot apply the offer")?;
            send_signal(
                socket,
                &PeerSignal::Description {
                    description: Box::new(offer),
                },
            )
            .await?;
        }

        let mut outgoing = None;
        let mut incoming_open = false;
        let mut have_remote = false;
        let mut early_candidates = Vec::new();
        loop {
            tokio::select! {
                event = events.recv() => match event.context("connection setup stopped")? {
                    Event::ChannelOpen(label, channel) => {
                        if label == outgoing_label {
                            outgoing = Some(channel);
                        } else if label == incoming_label {
                            incoming_open = true;
                        }
                        if incoming_open {
                            if let Some(outgoing) = outgoing.take() {
                                return Ok::<_, SetupEnd>(outgoing);
                            }
                        }
                    }
                    Event::Candidate(candidate) => {
                        send_signal(socket, &PeerSignal::Candidate { candidate }).await?;
                    }
                    Event::ConnectionFailed => return Err(anyhow!(NO_PATH_HELP).into()),
                },
                message = next_server_message(socket) => {
                    match check_error(message?)? {
                        ServerMessage::PeerLeft => return Err(SetupEnd::PeerLeft),
                        ServerMessage::Signal { payload } => {
                            let signal: PeerSignal = serde_json::from_value(payload)
                                .context("bad connection details from the other side")
                                .map_err(SetupEnd::Failed)?;
                            match signal {
                                PeerSignal::Description { description } => {
                                    apply_description(
                                        connection.as_ref(), socket, *description, side,
                                    )
                                    .await?;
                                    have_remote = true;
                                    for candidate in early_candidates.drain(..) {
                                        add_candidate(connection.as_ref(), candidate).await;
                                    }
                                }
                                // Candidates can overtake the description they belong to.
                                PeerSignal::Candidate { candidate } if !have_remote => {
                                    early_candidates.push(candidate);
                                }
                                PeerSignal::Candidate { candidate } => {
                                    add_candidate(connection.as_ref(), candidate).await;
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    };

    match tokio::time::timeout(CONNECT_TIMEOUT, setup).await {
        Ok(Ok(outgoing)) => Ok(Established {
            connection,
            outgoing,
            incoming,
            incoming_tx,
        }),
        Ok(Err(end)) => {
            let _ = connection.close().await;
            Err(end)
        }
        Err(_) => {
            let _ = connection.close().await;
            Err(anyhow!(NO_PATH_HELP).into())
        }
    }
}

async fn apply_description(
    connection: &dyn PeerConnection,
    socket: &mut Socket,
    description: RTCSessionDescription,
    side: Side,
) -> anyhow::Result<()> {
    connection
        .set_remote_description(description)
        .await
        .context("bad connection details from the other side")?;
    if side == Side::Viewer {
        let answer = connection
            .create_answer(None)
            .await
            .context("cannot create an answer")?;
        connection
            .set_local_description(answer.clone())
            .await
            .context("cannot apply the answer")?;
        send_signal(
            socket,
            &PeerSignal::Description {
                description: Box::new(answer),
            },
        )
        .await?;
    }
    Ok(())
}

/// A candidate that can't be used doesn't stop the others from working.
async fn add_candidate(connection: &dyn PeerConnection, candidate: RTCIceCandidateInit) {
    let _ = connection.add_ice_candidate(candidate).await;
}

/// Keep the idle signaling connection alive while waiting, returning what
/// arrives next.
async fn wait_for_message(socket: &mut Socket) -> anyhow::Result<ServerMessage> {
    let mut ping = tokio::time::interval(SIGNALING_PING_INTERVAL);
    ping.tick().await;
    loop {
        tokio::select! {
            _ = ping.tick() => {
                socket
                    .send(Message::Ping(Default::default()))
                    .await
                    .context("lost the signaling server")?;
            }
            message = next_server_message(socket) => return message,
        }
    }
}

/// Register a session and wait for a viewer to connect. `status` gets progress
/// messages for the user.
pub fn connect_agent(
    config: &SignalingConfig,
    status: &(dyn Fn(&str) + Sync),
) -> anyhow::Result<WebRtcTransport> {
    config.validate()?;
    let runtime = new_runtime()?;
    let established = runtime.block_on(async {
        let mut socket = connect_signaling(&config.url).await?;
        send_message(
            &mut socket,
            &ClientMessage::Register {
                code: config.code.clone(),
            },
        )
        .await?;
        match check_error(next_server_message(&mut socket).await?)? {
            ServerMessage::Registered => {}
            other => bail!("unexpected reply from the signaling server: {other:?}"),
        }
        status("registered with the signaling server, waiting for a viewer");
        loop {
            let message = check_error(wait_for_message(&mut socket).await?)?;
            if message != ServerMessage::PeerJoined {
                continue;
            }
            status("a viewer joined, connecting");
            match negotiate(&mut socket, config, Side::Agent).await {
                Ok(established) => {
                    // Done with the server, which also frees the code.
                    let _ = socket.close(None).await;
                    return Ok(established);
                }
                Err(SetupEnd::PeerLeft) => status("the viewer left, waiting for another"),
                Err(SetupEnd::Failed(e)) => return Err(e),
            }
        }
    })?;
    Ok(WebRtcTransport::new(runtime, established))
}

/// Join the session with this code.
pub fn connect_viewer(
    config: &SignalingConfig,
    status: &(dyn Fn(&str) + Sync),
) -> anyhow::Result<WebRtcTransport> {
    config.validate()?;
    let runtime = new_runtime()?;
    let established = runtime.block_on(async {
        let mut socket = connect_signaling(&config.url).await?;
        send_message(
            &mut socket,
            &ClientMessage::Join {
                code: config.code.clone(),
            },
        )
        .await?;
        match check_error(next_server_message(&mut socket).await?)? {
            ServerMessage::Joined => {}
            other => bail!("unexpected reply from the signaling server: {other:?}"),
        }
        status("joined the session, connecting");
        match negotiate(&mut socket, config, Side::Viewer).await {
            Ok(established) => {
                let _ = socket.close(None).await;
                Ok(established)
            }
            Err(SetupEnd::PeerLeft) => bail!("the agent left before connecting"),
            Err(SetupEnd::Failed(e)) => Err(e),
        }
    })?;
    Ok(WebRtcTransport::new(runtime, established))
}

fn new_runtime() -> anyhow::Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?)
}

pub struct WebRtcTransport {
    runtime: tokio::runtime::Runtime,
    connection: Arc<dyn PeerConnection>,
    outgoing: Arc<dyn DataChannel>,
    incoming: Mutex<std_mpsc::Receiver<Incoming>>,
    incoming_tx: IncomingSender,
    closed: Mutex<Option<String>>,
}

impl WebRtcTransport {
    fn new(runtime: tokio::runtime::Runtime, established: Established) -> Self {
        Self {
            runtime,
            connection: established.connection,
            outgoing: established.outgoing,
            incoming: Mutex::new(established.incoming),
            incoming_tx: established.incoming_tx,
            closed: Mutex::new(None),
        }
    }

    fn closed_error(reason: &str) -> anyhow::Error {
        // The same error kind as a TCP hang-up, so callers treat them alike.
        std::io::Error::new(std::io::ErrorKind::UnexpectedEof, reason.to_string()).into()
    }
}

impl Transport for WebRtcTransport {
    fn send(&self, msg: &[u8]) -> anyhow::Result<()> {
        if let Some(reason) = self.closed.lock().unwrap().as_deref() {
            return Err(Self::closed_error(reason));
        }
        self.runtime.block_on(async {
            for chunk in split_into_chunks(msg) {
                self.outgoing
                    .send(chunk)
                    .await
                    .map_err(|_| Self::closed_error("the connection was closed"))?;
            }
            Ok(())
        })
    }

    fn recv(&self) -> anyhow::Result<Vec<u8>> {
        if let Some(reason) = self.closed.lock().unwrap().as_deref() {
            return Err(Self::closed_error(reason));
        }
        let received = self.incoming.lock().unwrap().recv();
        let reason = match received {
            Ok(Incoming::Message(message)) => return Ok(message),
            Ok(Incoming::Closed(reason)) => reason,
            Err(_) => "the connection was closed".to_string(),
        };
        let error = Self::closed_error(&reason);
        *self.closed.lock().unwrap() = Some(reason);
        Err(error)
    }

    fn close(&self) {
        self.incoming_tx.close("the connection was closed");
        self.runtime.block_on(async {
            // Tells the other side right away, if the network allows.
            let _ = tokio::time::timeout(Duration::from_secs(2), self.connection.close()).await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_chunks(message: &[u8]) -> Vec<u8> {
        let mut r = Reassembler::default();
        let mut done = None;
        for chunk in split_into_chunks(message) {
            assert!(chunk.len() <= CHUNK_LEN + 1);
            assert!(done.is_none(), "a chunk arrived after the last one");
            done = r.push(&chunk).unwrap();
        }
        done.expect("message never completed")
    }

    #[test]
    fn chunking_round_trips_at_every_boundary() {
        for len in [
            0,
            1,
            CHUNK_LEN - 1,
            CHUNK_LEN,
            CHUNK_LEN + 1,
            CHUNK_LEN * 3,
            1_000_000,
        ] {
            let message: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            assert_eq!(run_chunks(&message), message, "length {len}");
        }
    }

    #[test]
    fn reassembler_rejects_bad_chunks() {
        let mut r = Reassembler::default();
        assert!(r.push(&[]).is_err());
        assert!(r.push(&[9, 1, 2]).is_err());
    }

    #[test]
    fn reassembler_keeps_messages_apart() {
        let mut r = Reassembler::default();
        assert_eq!(r.push(&[CHUNK_MORE, 1]).unwrap(), None);
        assert_eq!(r.push(&[CHUNK_LAST, 2]).unwrap(), Some(vec![1, 2]));
        assert_eq!(r.push(&[CHUNK_LAST, 3]).unwrap(), Some(vec![3]));
    }

    fn config(url: &str) -> SignalingConfig {
        SignalingConfig {
            url: url.to_string(),
            code: "test-code-123".to_string(),
            ice_servers: vec![],
        }
    }

    #[test]
    fn plain_websocket_is_flagged_unless_local() {
        for local in [
            "ws://localhost:8080",
            "ws://127.0.0.1:8080/x",
            "ws://[::1]:8080",
            "wss://example.com",
        ] {
            assert!(!config(local).is_insecure_remote(), "{local}");
        }
        for remote in ["ws://example.com", "ws://192.168.1.5:8080/x"] {
            assert!(config(remote).is_insecure_remote(), "{remote}");
        }
    }

    #[test]
    fn bad_configs_are_refused_before_connecting() {
        assert!(config("http://example.com").validate().is_err());
        let mut short = config("wss://example.com");
        short.code = "abc".to_string();
        assert!(short.validate().is_err());
    }

    /// A real server and two real peers in one process, over real sockets.
    fn with_server(test: impl FnOnce(String)) {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let listener = runtime
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        runtime.spawn(opendesk_server::run(listener, Default::default()));
        test(url);
    }

    #[test]
    fn peers_connect_and_exchange_messages_in_both_directions() {
        with_server(|url| {
            let config = config(&url);
            let agent_config = config.clone();
            let agent = std::thread::spawn(move || connect_agent(&agent_config, &|_| {}));
            std::thread::sleep(Duration::from_millis(200));
            let viewer = connect_viewer(&config, &|_| {}).unwrap();
            let agent = agent.join().unwrap().unwrap();

            // Larger than a chunk, and than any SCTP limit.
            let frame: Vec<u8> = (0..700_000).map(|i| (i % 253) as u8).collect();
            agent.send(&frame).unwrap();
            agent.send(b"second").unwrap();
            assert_eq!(viewer.recv().unwrap(), frame);
            assert_eq!(viewer.recv().unwrap(), b"second");

            viewer.send(b"click").unwrap();
            assert_eq!(agent.recv().unwrap(), b"click");

            viewer.close();
            let error = agent.recv().unwrap_err();
            let kind = error.downcast_ref::<std::io::Error>().map(|e| e.kind());
            assert_eq!(kind, Some(std::io::ErrorKind::UnexpectedEof));
            assert!(agent.send(b"late").is_err() || agent.recv().is_err());
        });
    }

    /// Asks a real STUN server for this machine's public address, which reveals
    /// that address to the server, just as any session with STUN does.
    #[test]
    #[ignore = "needs internet access"]
    fn stun_finds_a_public_candidate() {
        let runtime = new_runtime().unwrap();
        runtime.block_on(async {
            let (events_tx, mut events) = mpsc::unbounded_channel();
            let (incoming_tx, _incoming) = std_mpsc::channel();
            let connection = build_peer_connection(
                &[DEFAULT_STUN_SERVER.to_string()],
                Handler {
                    events: events_tx,
                    incoming: IncomingSender(incoming_tx),
                    incoming_label: INPUT_LABEL,
                },
            )
            .await
            .unwrap();
            let _channel = connection
                .create_data_channel(INPUT_LABEL, None)
                .await
                .unwrap();
            let offer = connection.create_offer(None).await.unwrap();
            connection.set_local_description(offer).await.unwrap();
            let found = tokio::time::timeout(Duration::from_secs(10), async {
                while let Some(event) = events.recv().await {
                    if let Event::Candidate(c) = event {
                        if c.candidate.contains("typ srflx") {
                            return;
                        }
                    }
                }
                panic!("gathering ended without one");
            })
            .await;
            assert!(found.is_ok(), "no server-reflexive candidate within 10s");
            let _ = connection.close().await;
        });
    }

    #[test]
    fn a_wrong_code_is_refused() {
        with_server(|url| {
            let error = connect_viewer(&config(&url), &|_| {}).err().unwrap();
            assert!(format!("{error:#}").contains("no session"), "{error:#}");
        });
    }

    #[test]
    fn an_unreachable_server_is_a_clear_error() {
        let error = connect_viewer(&config("ws://127.0.0.1:9"), &|_| {})
            .err()
            .unwrap();
        assert!(format!("{error:#}").contains("cannot reach"), "{error:#}");
    }
}
