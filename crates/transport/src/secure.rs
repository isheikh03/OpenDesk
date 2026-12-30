//! An encrypted, passcode-authenticated connection over TCP.
//!
//! SPAKE2 turns the passcode into a strong shared key without either side sending
//! it. Someone watching the network learns nothing about the passcode and can't test
//! guesses offline, and someone pretending to be the host gets one guess per
//! connection, as does someone pretending to be the viewer. Each side then proves it
//! has the same key, and every message is sealed with ChaCha20-Poly1305 under a key
//! for its direction, with a counter as the nonce, so nothing can be read, altered,
//! replayed or reordered.
//!
//! ```text
//! host -> viewer:  "ODX1" | status u8
//! viewer -> host:  SPAKE2 message (u16 length, then bytes)
//! host -> viewer:  SPAKE2 message
//! viewer -> host:  32-byte proof of the key
//! host -> viewer:  32-byte proof of the key
//! then, each way:  length u32 | sealed message
//! ```

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{bail, Context};
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use hkdf::Hkdf;
use sha2::Sha256;
use spake2::{Ed25519Group, Identity, Password, Spake2};
use subtle::ConstantTimeEq;

use crate::session_code::normalize_passcode;
use crate::Transport;

const MAGIC: [u8; 4] = *b"ODX1";
const MAX_SPAKE_MESSAGE: usize = 256;
const KEY_LEN: usize = 32;
const VIEWER_IDENTITY: &[u8] = b"opendesk viewer";
const TAG_LEN: usize = 16;
/// Largest sealed message accepted from a viewer: its largest is a clipboard message.
pub const MAX_FROM_VIEWER: usize = crate::MAX_CLIPBOARD_BYTES + 64 * 1024;
/// Largest sealed message accepted from a host: any valid video frame.
pub const MAX_FROM_HOST: usize = crate::frame::MAX_PAYLOAD_LEN + crate::frame::HEADER_LEN;
/// A handshake stuck this long has been abandoned.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const SEND_STUCK_TIMEOUT: Duration = Duration::from_secs(60);

/// The host's state, sent before anything secret happens. It isn't authenticated, so
/// it can only ever prevent a connection, never allow one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum HostStatus {
    Ready = 0,
    /// Already in a session.
    Busy = 1,
    /// Too many wrong passcodes recently.
    LockedOut = 2,
}

/// Why a handshake failed, in terms a person can act on.
#[derive(Debug, thiserror::Error)]
pub enum HandshakeError {
    #[error("the passcode is incorrect")]
    WrongPasscode,
    #[error("that computer is already in a session")]
    Busy,
    #[error(
        "too many wrong passcodes were tried, so that computer is pausing connections for a moment"
    )]
    LockedOut,
    #[error("connection problem: {0:#}")]
    Other(#[from] anyhow::Error),
}

impl From<io::Error> for HandshakeError {
    fn from(e: io::Error) -> Self {
        HandshakeError::Other(e.into())
    }
}

fn write_spake_message(stream: &mut &TcpStream, message: &[u8]) -> io::Result<()> {
    let mut out = (message.len() as u16).to_be_bytes().to_vec();
    out.extend_from_slice(message);
    stream.write_all(&out)
}

fn read_spake_message(stream: &mut &TcpStream) -> anyhow::Result<Vec<u8>> {
    let mut len = [0; 2];
    stream.read_exact(&mut len)?;
    let len = usize::from(u16::from_be_bytes(len));
    if len > MAX_SPAKE_MESSAGE {
        bail!("oversized handshake message");
    }
    let mut message = vec![0; len];
    stream.read_exact(&mut message)?;
    Ok(message)
}

/// Everything derived from the shared key.
struct Keys {
    viewer_to_host: [u8; KEY_LEN],
    host_to_viewer: [u8; KEY_LEN],
    viewer_proof: [u8; KEY_LEN],
    host_proof: [u8; KEY_LEN],
}

impl Keys {
    fn derive(shared: &[u8]) -> Self {
        let hkdf = Hkdf::<Sha256>::new(None, shared);
        let expand = |label: &[u8]| {
            let mut out = [0; KEY_LEN];
            hkdf.expand(label, &mut out)
                .expect("32 bytes is a valid length");
            out
        };
        Self {
            viewer_to_host: expand(b"opendesk v1 viewer to host key"),
            host_to_viewer: expand(b"opendesk v1 host to viewer key"),
            viewer_proof: expand(b"opendesk v1 viewer proof"),
            host_proof: expand(b"opendesk v1 host proof"),
        }
    }
}

fn spake_identities(host_id: &str) -> (Identity, Identity) {
    (
        Identity::new(VIEWER_IDENTITY),
        Identity::new(host_id.as_bytes()),
    )
}

/// The host's side. `status` is sent first; anything but `Ready` ends the handshake.
pub fn host_handshake(
    stream: TcpStream,
    host_id: &str,
    passcode: &str,
    status: HostStatus,
) -> Result<SecureTransport, HandshakeError> {
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;
    let mut io = &stream;
    let mut hello = MAGIC.to_vec();
    hello.push(status as u8);
    io.write_all(&hello)?;
    match status {
        HostStatus::Ready => {}
        HostStatus::Busy => return Err(HandshakeError::Busy),
        HostStatus::LockedOut => return Err(HandshakeError::LockedOut),
    }

    let (viewer, host) = spake_identities(host_id);
    let password = Password::new(normalize_passcode(passcode).into_bytes());
    let (spake, own_message) = Spake2::<Ed25519Group>::start_b(&password, &viewer, &host);
    let their_message = read_spake_message(&mut io)?;
    write_spake_message(&mut io, &own_message)?;
    let shared = spake
        .finish(&their_message)
        .map_err(|_| HandshakeError::WrongPasscode)?;
    let keys = Keys::derive(&shared);

    // The viewer proves first, so the host never reveals anything to a wrong guess.
    let mut proof = [0; KEY_LEN];
    match io.read_exact(&mut proof) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
            return Err(HandshakeError::Other(anyhow::anyhow!(
                "the other computer hung up during the handshake"
            )));
        }
        Err(e) => return Err(e.into()),
    }
    if !bool::from(proof.ct_eq(&keys.viewer_proof)) {
        return Err(HandshakeError::WrongPasscode);
    }
    io.write_all(&keys.host_proof)?;
    SecureTransport::new(
        stream,
        &keys.host_to_viewer,
        &keys.viewer_to_host,
        MAX_FROM_VIEWER,
    )
    .map_err(Into::into)
}

/// The viewer's side.
pub fn viewer_handshake(
    stream: TcpStream,
    host_id: &str,
    passcode: &str,
) -> Result<SecureTransport, HandshakeError> {
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;
    let mut io = &stream;
    let mut hello = [0; 5];
    io.read_exact(&mut hello)?;
    if hello[..4] != MAGIC {
        return Err(anyhow::anyhow!("that isn't an OpenDesk computer").into());
    }
    match hello[4] {
        s if s == HostStatus::Ready as u8 => {}
        s if s == HostStatus::Busy as u8 => return Err(HandshakeError::Busy),
        s if s == HostStatus::LockedOut as u8 => return Err(HandshakeError::LockedOut),
        s => return Err(anyhow::anyhow!("unknown host status {s}").into()),
    }

    let (viewer, host) = spake_identities(host_id);
    let password = Password::new(normalize_passcode(passcode).into_bytes());
    let (spake, own_message) = Spake2::<Ed25519Group>::start_a(&password, &viewer, &host);
    write_spake_message(&mut io, &own_message)?;
    let their_message = read_spake_message(&mut io)?;
    let shared = spake
        .finish(&their_message)
        .map_err(|_| HandshakeError::WrongPasscode)?;
    let keys = Keys::derive(&shared);

    io.write_all(&keys.viewer_proof)?;
    let mut proof = [0; KEY_LEN];
    // The host hangs up on a wrong proof, so that's what a wrong passcode looks like.
    if io.read_exact(&mut proof).is_err() || !bool::from(proof.ct_eq(&keys.host_proof)) {
        return Err(HandshakeError::WrongPasscode);
    }
    SecureTransport::new(
        stream,
        &keys.viewer_to_host,
        &keys.host_to_viewer,
        MAX_FROM_HOST,
    )
    .map_err(Into::into)
}

/// One direction of sealing or opening, with its message counter.
struct Direction {
    cipher: ChaCha20Poly1305,
    counter: u64,
}

impl Direction {
    fn new(key: &[u8; KEY_LEN]) -> anyhow::Result<Self> {
        Ok(Self {
            cipher: ChaCha20Poly1305::new_from_slice(key).context("bad key length")?,
            counter: 0,
        })
    }

    fn next_nonce(&mut self) -> Nonce {
        let mut nonce = [0; 12];
        nonce[4..].copy_from_slice(&self.counter.to_be_bytes());
        self.counter += 1;
        nonce.into()
    }
}

pub struct SecureTransport {
    stream: TcpStream,
    sending: Mutex<Direction>,
    receiving: Mutex<Direction>,
    max_incoming: usize,
}

impl SecureTransport {
    fn new(
        stream: TcpStream,
        send_key: &[u8; KEY_LEN],
        receive_key: &[u8; KEY_LEN],
        max_incoming: usize,
    ) -> anyhow::Result<Self> {
        // The handshake's short timeouts don't apply to a session, which can sit idle
        // for a long time and has to ride out network trouble. A send stuck this long
        // means the peer has gone.
        stream.set_read_timeout(None)?;
        stream.set_write_timeout(Some(SEND_STUCK_TIMEOUT))?;
        Ok(Self {
            stream,
            sending: Mutex::new(Direction::new(send_key)?),
            receiving: Mutex::new(Direction::new(receive_key)?),
            max_incoming,
        })
    }
}

impl Transport for SecureTransport {
    fn send(&self, msg: &[u8]) -> anyhow::Result<()> {
        let mut sending = self.sending.lock().unwrap();
        let nonce = sending.next_nonce();
        let sealed = sending
            .cipher
            .encrypt(&nonce, msg)
            .map_err(|_| anyhow::anyhow!("encryption failed"))?;
        let mut out = Vec::with_capacity(4 + sealed.len());
        out.extend_from_slice(&u32::try_from(sealed.len())?.to_be_bytes());
        out.extend_from_slice(&sealed);
        // Written while holding the lock, so that nonce order is wire order.
        (&self.stream).write_all(&out)?;
        Ok(())
    }

    fn recv(&self) -> anyhow::Result<Vec<u8>> {
        let mut receiving = self.receiving.lock().unwrap();
        let mut io = &self.stream;
        let mut len = [0; 4];
        io.read_exact(&mut len)?;
        let len = u32::from_be_bytes(len) as usize;
        if len < TAG_LEN || len - TAG_LEN > self.max_incoming {
            bail!("invalid message length {len}");
        }
        // Grows as data really arrives, so a lying length can't force a huge
        // allocation up front.
        let mut sealed = Vec::new();
        io.take(len as u64).read_to_end(&mut sealed)?;
        if sealed.len() != len {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
        }
        let nonce = receiving.next_nonce();
        receiving
            .cipher
            .decrypt(&nonce, sealed.as_slice())
            .map_err(|_| anyhow::anyhow!("a message failed its integrity check"))
    }

    fn close(&self) {
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::sync::Arc;

    use super::*;

    const ID: &str = "123456789";
    const CODE: &str = "K7QM-3XNP";

    fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let viewer = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (host, _) = listener.accept().unwrap();
        (host, viewer)
    }

    type Pair = (
        Result<SecureTransport, HandshakeError>,
        Result<SecureTransport, HandshakeError>,
    );

    fn handshake(host_code: &str, viewer_code: &str, status: HostStatus) -> Pair {
        let (host_stream, viewer_stream) = pair();
        let host_code = host_code.to_string();
        let host = std::thread::spawn(move || host_handshake(host_stream, ID, &host_code, status));
        let viewer = viewer_handshake(viewer_stream, ID, viewer_code);
        (host.join().unwrap(), viewer)
    }

    #[test]
    fn matching_passcodes_connect_and_messages_flow_both_ways() {
        let (host, viewer) = handshake(CODE, CODE, HostStatus::Ready);
        let (host, viewer) = (host.unwrap(), viewer.unwrap());
        let frame = vec![7; 2_000_000];
        host.send(&frame).unwrap();
        assert_eq!(viewer.recv().unwrap(), frame);
        viewer.send(b"click").unwrap();
        assert_eq!(host.recv().unwrap(), b"click");
    }

    #[test]
    fn passcode_typing_differences_do_not_matter() {
        let (host, viewer) = handshake(CODE, " k7qm 3xnp ", HostStatus::Ready);
        assert!(host.is_ok() && viewer.is_ok());
    }

    #[test]
    fn a_wrong_passcode_fails_on_both_sides() {
        let (host, viewer) = handshake(CODE, "AAAA-BBBB", HostStatus::Ready);
        assert!(matches!(host, Err(HandshakeError::WrongPasscode)));
        assert!(matches!(viewer, Err(HandshakeError::WrongPasscode)));
    }

    #[test]
    fn a_different_host_id_fails() {
        let (host_stream, viewer_stream) = pair();
        let host = std::thread::spawn(move || {
            host_handshake(host_stream, "111111111", CODE, HostStatus::Ready)
        });
        let viewer = viewer_handshake(viewer_stream, "222222222", CODE);
        assert!(host.join().unwrap().is_err());
        assert!(matches!(viewer, Err(HandshakeError::WrongPasscode)));
    }

    #[test]
    fn busy_and_locked_hosts_refuse_before_any_key_exchange() {
        let (host, viewer) = handshake(CODE, CODE, HostStatus::Busy);
        assert!(matches!(host, Err(HandshakeError::Busy)));
        assert!(matches!(viewer, Err(HandshakeError::Busy)));
        let (host, viewer) = handshake(CODE, CODE, HostStatus::LockedOut);
        assert!(matches!(host, Err(HandshakeError::LockedOut)));
        assert!(matches!(viewer, Err(HandshakeError::LockedOut)));
    }

    /// Runs a tap between the two sides that can read and alter what passes.
    fn with_tap(
        alter: impl Fn(usize, &mut Vec<u8>) + Send + Sync + 'static,
    ) -> (SecureTransport, SecureTransport) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let host_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let tap_addr = listener.local_addr().unwrap();
        let host_addr = host_listener.local_addr().unwrap();
        let alter = Arc::new(alter);
        std::thread::spawn(move || {
            let (from_viewer, _) = listener.accept().unwrap();
            let to_host = TcpStream::connect(host_addr).unwrap();
            let (a, b) = (
                from_viewer.try_clone().unwrap(),
                to_host.try_clone().unwrap(),
            );
            std::thread::spawn(move || {
                let _ = std::io::copy(&mut &b, &mut &a);
            });
            let mut buffer = [0; 65536];
            let mut seen = 0;
            let mut io = &from_viewer;
            while let Ok(n) = io.read(&mut buffer) {
                if n == 0 {
                    break;
                }
                let mut chunk = buffer[..n].to_vec();
                alter(seen, &mut chunk);
                seen += n;
                if (&to_host).write_all(&chunk).is_err() {
                    break;
                }
            }
        });
        let host = std::thread::spawn(move || {
            let (stream, _) = host_listener.accept().unwrap();
            host_handshake(stream, ID, CODE, HostStatus::Ready).unwrap()
        });
        let viewer = viewer_handshake(TcpStream::connect(tap_addr).unwrap(), ID, CODE).unwrap();
        (host.join().unwrap(), viewer)
    }

    #[test]
    fn altering_a_sealed_message_is_detected() {
        // Viewer -> host: SPAKE2 is 2 + 33 bytes, the proof 32, then the message:
        // a 4-byte length, then sealed bytes. Flip one of those.
        let (host, viewer) = with_tap(|seen, chunk| {
            let target = 2 + 33 + 32 + 4;
            if (seen..seen + chunk.len()).contains(&target) {
                chunk[target - seen] ^= 1;
            }
        });
        viewer.send(b"press a key").unwrap();
        let error = host.recv().unwrap_err().to_string();
        assert!(error.contains("integrity"), "{error}");
    }

    #[test]
    fn the_passcode_and_message_never_appear_on_the_wire() {
        let captured = Arc::new(Mutex::new(Vec::new()));
        let copy = captured.clone();
        let (host, viewer) = with_tap(move |_, chunk| {
            copy.lock().unwrap().extend_from_slice(chunk);
        });
        viewer.send(b"SECRET-MESSAGE").unwrap();
        assert_eq!(host.recv().unwrap(), b"SECRET-MESSAGE");
        let wire = captured.lock().unwrap();
        for needle in [b"SECRET-MESSAGE".as_slice(), b"K7QM3XNP", CODE.as_bytes()] {
            assert!(!wire.windows(needle.len()).any(|w| w == needle));
        }
    }

    #[test]
    fn a_replayed_message_is_rejected() {
        // Capture one sealed message as sent, then deliver it twice.
        let (host_stream, viewer_stream) = pair();
        let raw_to_host = viewer_stream.try_clone().unwrap();
        let host_thread =
            std::thread::spawn(move || host_handshake(host_stream, ID, CODE, HostStatus::Ready));
        let viewer = viewer_handshake(viewer_stream, ID, CODE).unwrap();
        let host = host_thread.join().unwrap().unwrap();

        // Seal with the viewer's own cipher at counter 0, twice over the raw socket.
        let sealed = {
            let mut sending = viewer.sending.lock().unwrap();
            let nonce = sending.next_nonce();
            sending.cipher.encrypt(&nonce, b"once".as_slice()).unwrap()
        };
        let mut framed = (sealed.len() as u32).to_be_bytes().to_vec();
        framed.extend_from_slice(&sealed);
        (&raw_to_host).write_all(&framed).unwrap();
        (&raw_to_host).write_all(&framed).unwrap();
        assert_eq!(host.recv().unwrap(), b"once");
        assert!(host.recv().is_err(), "the replay must not be accepted");
    }

    #[test]
    fn oversized_and_undersized_lengths_are_refused() {
        let (host, viewer) = handshake(CODE, CODE, HostStatus::Ready);
        let (host, viewer) = (host.unwrap(), viewer.unwrap());
        (&viewer.stream).write_all(&u32::MAX.to_be_bytes()).unwrap();
        assert!(host.recv().is_err());

        let (host, viewer) = handshake(CODE, CODE, HostStatus::Ready);
        let (host, viewer) = (host.unwrap(), viewer.unwrap());
        (&viewer.stream).write_all(&1u32.to_be_bytes()).unwrap();
        assert!(host.recv().is_err());
    }

    #[test]
    fn a_hang_up_reads_as_a_disconnect() {
        let (host, viewer) = handshake(CODE, CODE, HostStatus::Ready);
        let (host, viewer) = (host.unwrap(), viewer.unwrap());
        viewer.close();
        let error = host.recv().unwrap_err();
        let kind = error.downcast_ref::<io::Error>().map(io::Error::kind);
        assert_eq!(kind, Some(io::ErrorKind::UnexpectedEof));
    }

    #[test]
    fn something_that_is_not_opendesk_is_refused() {
        let (host_stream, viewer_stream) = pair();
        (&host_stream).write_all(b"HTTP/").unwrap();
        let error = viewer_handshake(viewer_stream, ID, CODE).err().unwrap();
        assert!(error.to_string().contains("isn't an OpenDesk"), "{error}");
    }
}
