//! Wire format for video: a fixed header, then a payload for the named codec.
//!
//! ```text
//! magic "ODF2" | codec u8 | capture_us u64 | latency_us u32 | payload_len u32 | payload
//! ```
//! Integers are big-endian.
//!
//! `capture_us` is when the frame was captured, on the agent's clock. The viewer
//! echoes it once the frame is on screen, which gives the agent an end-to-end
//! latency without the two clocks having to agree. `latency_us` passes the most
//! recent result back, so the viewer can show it too (0 means none yet).

use std::io::{Read, Write};

use anyhow::{ensure, Context};
use opendesk_codec::CodecKind;

pub const MAGIC: [u8; 4] = [b'O', b'D', crate::KIND_FRAME, b'2'];
pub const HEADER_LEN: usize = 21;
/// Larger than any payload an honest agent sends, even uncompressible zlib at
/// the largest allowed frame size.
pub const MAX_PAYLOAD_LEN: usize = 1100 << 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameMessage {
    pub codec: CodecKind,
    pub capture_us: u64,
    pub latency_us: u32,
    pub payload: Vec<u8>,
}

struct Header {
    codec: CodecKind,
    capture_us: u64,
    latency_us: u32,
    payload_len: usize,
}

fn parse_header(bytes: &[u8; HEADER_LEN]) -> anyhow::Result<Header> {
    ensure!(bytes[..4] == MAGIC, "bad frame magic {:?}", &bytes[..4]);
    let codec =
        CodecKind::from_u8(bytes[4]).with_context(|| format!("unknown codec {}", bytes[4]))?;
    let payload_len = u32::from_be_bytes(bytes[17..21].try_into().unwrap()) as usize;
    ensure!(
        payload_len <= MAX_PAYLOAD_LEN,
        "frame payload of {payload_len} bytes is too large"
    );
    Ok(Header {
        codec,
        capture_us: u64::from_be_bytes(bytes[5..13].try_into().unwrap()),
        latency_us: u32::from_be_bytes(bytes[13..17].try_into().unwrap()),
        payload_len,
    })
}

/// Serialize a message into one buffer, ready for a single send.
pub fn encode_frame(message: &FrameMessage) -> anyhow::Result<Vec<u8>> {
    ensure!(
        message.payload.len() <= MAX_PAYLOAD_LEN,
        "frame payload of {} bytes is too large",
        message.payload.len()
    );
    let mut out = Vec::with_capacity(HEADER_LEN + message.payload.len());
    out.extend_from_slice(&MAGIC);
    out.push(message.codec as u8);
    out.extend_from_slice(&message.capture_us.to_be_bytes());
    out.extend_from_slice(&message.latency_us.to_be_bytes());
    out.extend_from_slice(&(message.payload.len() as u32).to_be_bytes());
    out.extend_from_slice(&message.payload);
    Ok(out)
}

/// Parse one complete message produced by [`encode_frame`].
pub fn decode_frame(bytes: &[u8]) -> anyhow::Result<FrameMessage> {
    let header_bytes = bytes
        .first_chunk::<HEADER_LEN>()
        .context("frame message is shorter than its header")?;
    let header = parse_header(header_bytes)?;
    let payload = &bytes[HEADER_LEN..];
    ensure!(
        payload.len() == header.payload_len,
        "frame payload is {} bytes, header says {}",
        payload.len(),
        header.payload_len
    );
    Ok(FrameMessage {
        codec: header.codec,
        capture_us: header.capture_us,
        latency_us: header.latency_us,
        payload: payload.to_vec(),
    })
}

/// Read the rest of a frame message whose first four bytes have been read.
pub(crate) fn read_frame_body(prefix: [u8; 4], r: &mut impl Read) -> std::io::Result<Vec<u8>> {
    let mut header_bytes = [0; HEADER_LEN];
    header_bytes[..4].copy_from_slice(&prefix);
    r.read_exact(&mut header_bytes[4..])?;
    let header = parse_header(&header_bytes)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{e:#}")))?;

    // Grows as data really arrives, so a lying header can't force a huge
    // allocation up front.
    let mut message = header_bytes.to_vec();
    r.take(header.payload_len as u64)
        .read_to_end(&mut message)?;
    if message.len() != HEADER_LEN + header.payload_len {
        return Err(std::io::ErrorKind::UnexpectedEof.into());
    }
    Ok(message)
}

pub fn write_frame(w: &mut impl Write, message: &FrameMessage) -> anyhow::Result<()> {
    w.write_all(&encode_frame(message)?)?;
    Ok(())
}

/// Read one frame message from `r`.
pub fn read_frame(r: &mut impl Read) -> anyhow::Result<FrameMessage> {
    let mut prefix = [0; 4];
    r.read_exact(&mut prefix)?;
    if prefix != MAGIC {
        anyhow::bail!("expected a video frame, got message type {prefix:?}");
    }
    decode_frame(&read_frame_body(prefix, r)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(codec: CodecKind) -> FrameMessage {
        FrameMessage {
            codec,
            capture_us: 1_234_567_890_123,
            latency_us: 42_000,
            payload: vec![1, 2, 3, 4, 5],
        }
    }

    #[test]
    fn layout_is_stable() {
        let bytes = encode_frame(&sample(CodecKind::H264)).unwrap();
        assert_eq!(&bytes[..4], b"ODF2");
        assert_eq!(bytes[4], 1);
        assert_eq!(&bytes[5..13], &1_234_567_890_123u64.to_be_bytes());
        assert_eq!(&bytes[13..17], &42_000u32.to_be_bytes());
        assert_eq!(&bytes[17..21], &5u32.to_be_bytes());
        assert_eq!(&bytes[21..], &[1, 2, 3, 4, 5]);
    }

    #[test]
    fn codec_id_survives_the_round_trip() {
        for codec in [CodecKind::Zlib, CodecKind::H264] {
            let message = sample(codec);
            let mut wire = Vec::new();
            write_frame(&mut wire, &message).unwrap();
            assert_eq!(read_frame(&mut wire.as_slice()).unwrap(), message);
        }
    }

    #[test]
    fn consecutive_frames_stay_in_sync() {
        let (a, mut b) = (sample(CodecKind::Zlib), sample(CodecKind::H264));
        b.payload = vec![9; 300];
        let mut wire = Vec::new();
        write_frame(&mut wire, &a).unwrap();
        write_frame(&mut wire, &b).unwrap();
        let mut r = wire.as_slice();
        assert_eq!(read_frame(&mut r).unwrap(), a);
        assert_eq!(read_frame(&mut r).unwrap(), b);
        assert!(r.is_empty());
    }

    #[test]
    fn empty_payload_is_allowed() {
        let mut message = sample(CodecKind::H264);
        message.payload.clear();
        let bytes = encode_frame(&message).unwrap();
        assert_eq!(decode_frame(&bytes).unwrap(), message);
    }

    fn header(codec: u8, payload_len: u32) -> Vec<u8> {
        let mut m = MAGIC.to_vec();
        m.push(codec);
        m.extend_from_slice(&[0; 12]);
        m.extend_from_slice(&payload_len.to_be_bytes());
        m
    }

    #[test]
    fn rejects_bad_headers() {
        let mut old_version = header(0, 0);
        old_version[3] = b'1';
        for wire in [old_version, header(200, 0), header(0, u32::MAX)] {
            assert!(read_frame(&mut wire.as_slice()).is_err(), "{wire:?}");
        }
    }

    #[test]
    fn lying_length_does_not_preallocate() {
        // Claims nearly the maximum, sends nothing: must fail at once, cleanly.
        let wire = header(0, MAX_PAYLOAD_LEN as u32);
        assert!(read_frame(&mut wire.as_slice()).is_err());
    }

    #[test]
    fn rejects_truncated_stream() {
        let bytes = encode_frame(&sample(CodecKind::Zlib)).unwrap();
        for cut in [0, 3, HEADER_LEN - 1, HEADER_LEN, bytes.len() - 1] {
            assert!(read_frame(&mut &bytes[..cut]).is_err(), "cut at {cut}");
        }
    }

    #[test]
    fn decode_rejects_wrong_payload_length() {
        let mut bytes = encode_frame(&sample(CodecKind::Zlib)).unwrap();
        bytes.pop();
        assert!(decode_frame(&bytes).is_err());
        assert!(decode_frame(&bytes[..4]).is_err());
    }
}
