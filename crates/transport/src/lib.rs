//! Transport abstraction: moves opaque, already-framed messages between
//! agent and viewer. TCP implementation here, WebRTC in M4.
//!
//! Every message starts with a 4-byte magic, `O D <kind> <version>`. The kind
//! byte says which message follows: video frames flow agent -> viewer, and the
//! hello, input events and "frame shown" reports flow viewer -> agent.

use std::io::Read;
use std::time::Duration;

pub mod discovery;
mod file;
mod frame;
mod input;
mod machine;
pub mod secure;
pub mod session_code;
mod tcp;
mod webrtc_transport;

pub use file::{
    decode_file, encode_file, is_file_message, DirEntry, EntryKind, FileMessage, MAX_FILE_CHUNK,
};
pub use frame::{decode_frame, encode_frame, read_frame, write_frame, FrameMessage};
pub use input::{
    decode_chat, decode_clipboard, decode_input, decode_viewer_message, encode_chat,
    encode_clipboard, encode_frame_shown, encode_hello, encode_input, is_chat_message,
    is_clipboard_message, read_viewer_message, write_frame_shown, write_input, ViewerMessage,
    MAX_CHAT_BYTES, MAX_CLIPBOARD_BYTES,
};
pub use machine::{machine_fingerprint, Fingerprint, UNKNOWN_FINGERPRINT};
pub use tcp::{Incoming, TcpTransport};
pub use webrtc_transport::{
    connect_agent, connect_viewer, SignalingConfig, WebRtcTransport, DEFAULT_STUN_SERVER,
};

pub const KIND_FRAME: u8 = b'F';
pub const KIND_INPUT: u8 = b'I';
pub const KIND_FRAME_SHOWN: u8 = b'S';
pub const KIND_HELLO: u8 = b'H';
pub const KIND_CLIPBOARD: u8 = b'C';
pub const KIND_CHAT: u8 = b'T';
pub const KIND_FILE: u8 = b'L';

/// Read one complete message of any kind, without decoding it further.
pub fn read_message(r: &mut impl Read) -> std::io::Result<Vec<u8>> {
    let mut prefix = [0; 4];
    r.read_exact(&mut prefix)?;
    if prefix == frame::MAGIC {
        frame::read_frame_body(prefix, r)
    } else if input::is_viewer_magic(prefix) {
        input::read_viewer_body(prefix, r)
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("unknown message type {prefix:?}"),
        ))
    }
}

/// Average of durations, for periodic stats. Taking the result starts a new window.
#[derive(Debug, Default, Clone, Copy)]
pub struct Average {
    total: Duration,
    count: u32,
}

impl Average {
    pub fn add(&mut self, value: Duration) {
        self.total += value;
        self.count += 1;
    }

    /// The average in milliseconds, or `None` if nothing was added.
    pub fn take_ms(&mut self) -> Option<f64> {
        let average =
            (self.count > 0).then(|| self.total.as_secs_f64() * 1000.0 / f64::from(self.count));
        *self = Self::default();
        average
    }
}

/// A connection carrying whole messages. It's shared between threads, as frames
/// go out on one while viewer messages come in on another.
pub trait Transport: Send + Sync {
    /// Send one complete message.
    fn send(&self, msg: &[u8]) -> anyhow::Result<()>;
    /// Receive one complete message (blocking).
    fn recv(&self) -> anyhow::Result<Vec<u8>>;
    /// End the connection, waking any blocked `recv`.
    fn close(&self);
}

/// In-memory loopback transport, useful for tests and pipeline wiring.
#[derive(Debug, Default)]
pub struct LoopbackTransport {
    queue: std::sync::Mutex<std::collections::VecDeque<Vec<u8>>>,
}

impl Transport for LoopbackTransport {
    fn send(&self, msg: &[u8]) -> anyhow::Result<()> {
        self.queue.lock().unwrap().push_back(msg.to_vec());
        Ok(())
    }

    fn recv(&self) -> anyhow::Result<Vec<u8>> {
        self.queue
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| anyhow::anyhow!("loopback queue empty"))
    }

    fn close(&self) {}
}

#[cfg(test)]
mod tests {
    use opendesk_codec::CodecKind;
    use opendesk_input::InputEvent;

    use super::*;

    fn frame() -> FrameMessage {
        FrameMessage {
            codec: CodecKind::H264,
            capture_us: 7,
            latency_us: 0,
            payload: vec![1, 2, 3],
        }
    }

    #[test]
    fn read_message_splits_a_mixed_stream() {
        let event = InputEvent::Scroll { dx: -1, dy: 120 };
        let mut wire = Vec::new();
        write_frame(&mut wire, &frame()).unwrap();
        write_input(&mut wire, &event).unwrap();
        write_frame_shown(&mut wire, 99).unwrap();
        write_frame(&mut wire, &frame()).unwrap();

        let mut r = wire.as_slice();
        assert_eq!(
            decode_frame(&read_message(&mut r).unwrap()).unwrap(),
            frame()
        );
        assert_eq!(decode_input(&read_message(&mut r).unwrap()).unwrap(), event);
        assert_eq!(read_message(&mut r).unwrap().len(), 12);
        assert_eq!(
            decode_frame(&read_message(&mut r).unwrap()).unwrap(),
            frame()
        );
        assert!(r.is_empty());
    }

    #[test]
    fn typed_readers_refuse_the_other_direction() {
        let mut wire = Vec::new();
        write_input(&mut wire, &InputEvent::MouseMove { x: 1, y: 2 }).unwrap();
        assert!(read_frame(&mut wire.as_slice()).is_err());

        let mut wire = Vec::new();
        write_frame(&mut wire, &frame()).unwrap();
        assert!(read_viewer_message(&mut wire.as_slice()).is_err());
    }

    #[test]
    fn unknown_kind_is_rejected() {
        assert!(read_message(&mut b"ODX1rest".as_slice()).is_err());
        assert!(read_message(&mut b"HTTP/1.1".as_slice()).is_err());
    }

    #[test]
    fn average_is_per_window() {
        let mut a = Average::default();
        assert_eq!(a.take_ms(), None);
        a.add(Duration::from_millis(10));
        a.add(Duration::from_millis(30));
        assert_eq!(a.take_ms(), Some(20.0));
        assert_eq!(a.take_ms(), None);
    }

    #[test]
    fn loopback_preserves_order() {
        let t = LoopbackTransport::default();
        t.send(b"a").unwrap();
        t.send(b"bc").unwrap();
        assert_eq!(t.recv().unwrap(), b"a");
        assert_eq!(t.recv().unwrap(), b"bc");
        assert!(t.recv().is_err());
    }
}
