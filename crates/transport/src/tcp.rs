//! TCP transport. Messages are self-delimiting.

use std::io::Write;
use std::net::{Shutdown, TcpStream};
use std::time::Duration;

use crate::input::read_viewer_bytes;
use crate::{read_message, Transport};

/// What this end expects to receive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Incoming {
    /// The viewer's end: video frames, which can be large.
    Video,
    /// The agent's end: small fixed-size viewer messages. A large frame is
    /// refused before any of it is read.
    ViewerMessages,
}

pub struct TcpTransport {
    stream: TcpStream,
    incoming: Incoming,
}

impl TcpTransport {
    /// `write_timeout`: a send stuck this long means the peer has stopped reading.
    pub fn new(
        stream: TcpStream,
        incoming: Incoming,
        write_timeout: Duration,
    ) -> anyhow::Result<Self> {
        // Frames should leave right away rather than wait to fill a packet.
        stream.set_nodelay(true)?;
        stream.set_write_timeout(Some(write_timeout))?;
        Ok(Self { stream, incoming })
    }
}

impl Transport for TcpTransport {
    fn send(&self, msg: &[u8]) -> anyhow::Result<()> {
        (&self.stream).write_all(msg)?;
        Ok(())
    }

    fn recv(&self) -> anyhow::Result<Vec<u8>> {
        let mut stream = &self.stream;
        Ok(match self.incoming {
            Incoming::Video => read_message(&mut stream)?,
            Incoming::ViewerMessages => read_viewer_bytes(&mut stream)?,
        })
    }

    fn close(&self) {
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use opendesk_codec::CodecKind;

    use super::*;
    use crate::{decode_frame, encode_frame, FrameMessage};

    const TIMEOUT: Duration = Duration::from_secs(5);

    fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, _) = listener.accept().unwrap();
        (server, client)
    }

    fn frame() -> FrameMessage {
        FrameMessage {
            codec: CodecKind::Zlib,
            capture_us: 1,
            latency_us: 2,
            payload: vec![1, 2, 3, 4],
        }
    }

    #[test]
    fn frames_cross_a_real_socket() {
        let (server, client) = pair();
        let agent = TcpTransport::new(server, Incoming::ViewerMessages, TIMEOUT).unwrap();
        let viewer = TcpTransport::new(client, Incoming::Video, TIMEOUT).unwrap();
        agent.send(&encode_frame(&frame()).unwrap()).unwrap();
        assert_eq!(decode_frame(&viewer.recv().unwrap()).unwrap(), frame());
        agent.close();
        // The peer has hung up, so the next receive reports it.
        assert!(viewer.recv().is_err());
    }

    #[test]
    fn the_agent_refuses_frames_from_a_viewer() {
        let (server, client) = pair();
        let agent = TcpTransport::new(server, Incoming::ViewerMessages, TIMEOUT).unwrap();
        let viewer = TcpTransport::new(client, Incoming::Video, TIMEOUT).unwrap();
        viewer.send(&encode_frame(&frame()).unwrap()).unwrap();
        assert!(agent.recv().is_err());
    }

    #[test]
    fn close_wakes_a_blocked_receive() {
        let (server, _client) = pair();
        let transport = std::sync::Arc::new(
            TcpTransport::new(server, Incoming::ViewerMessages, TIMEOUT).unwrap(),
        );
        let waiter = {
            let transport = transport.clone();
            std::thread::spawn(move || transport.recv().is_err())
        };
        std::thread::sleep(Duration::from_millis(50));
        transport.close();
        assert!(waiter.join().unwrap());
    }
}
