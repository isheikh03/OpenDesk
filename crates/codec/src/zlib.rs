//! Lossless codec: zlib over raw pixels. Simple, and pixel-perfect, but
//! bandwidth-hungry on busy screens.
//!
//! ```text
//! width u32 | height u32 | format u8 | zlib data
//! ```
//! Integers are big-endian. Payloads come from the network, so the size is
//! checked before allocating, and inflating stops at the size it promised.

use std::io::{Read, Write};

use anyhow::{bail, ensure, Context};
use flate2::Compression;
use opendesk_capture::{Frame, PixelFormat};

use crate::{Decoder, Encoder, MAX_DIMENSION};

const HEADER_LEN: usize = 9;

#[derive(Debug, Default)]
pub struct ZlibEncoder;

impl Encoder for ZlibEncoder {
    fn encode(&mut self, f: &Frame) -> anyhow::Result<Vec<u8>> {
        ensure!(
            f.data.len() == f.expected_len(),
            "frame data is {} bytes, expected {}",
            f.data.len(),
            f.expected_len()
        );
        ensure!(
            (1..=MAX_DIMENSION).contains(&f.width) && (1..=MAX_DIMENSION).contains(&f.height),
            "invalid frame size {}x{}",
            f.width,
            f.height
        );

        let mut out = Vec::with_capacity(HEADER_LEN + f.data.len() / 4);
        out.extend_from_slice(&f.width.to_be_bytes());
        out.extend_from_slice(&f.height.to_be_bytes());
        out.push(f.format as u8);
        // Fastest level: this runs per frame on the capture path.
        let mut encoder = flate2::write::ZlibEncoder::new(out, Compression::fast());
        encoder.write_all(&f.data)?;
        Ok(encoder.finish()?)
    }
}

#[derive(Debug, Default)]
pub struct ZlibDecoder;

impl Decoder for ZlibDecoder {
    fn decode(&mut self, bytes: &[u8]) -> anyhow::Result<Option<Frame>> {
        let header = bytes
            .first_chunk::<HEADER_LEN>()
            .context("zlib payload is shorter than its header")?;
        let width = u32::from_be_bytes(header[0..4].try_into()?);
        let height = u32::from_be_bytes(header[4..8].try_into()?);
        let format = PixelFormat::from_u8(header[8])
            .with_context(|| format!("unknown pixel format {}", header[8]))?;
        ensure!(
            (1..=MAX_DIMENSION).contains(&width) && (1..=MAX_DIMENSION).contains(&height),
            "invalid frame size {width}x{height}"
        );

        let raw_len = width as usize * height as usize * format.bytes_per_pixel();
        let compressed = &bytes[HEADER_LEN..];
        // Even a tiny payload can't claim a huge frame: deflate expands by at
        // most about 1032 times, so reject before allocating.
        ensure!(
            raw_len / 1032 <= compressed.len(),
            "{}-byte payload can't hold a {width}x{height} frame",
            compressed.len()
        );

        let mut data = Vec::with_capacity(raw_len);
        // One extra byte lets us detect a payload that inflates past the promise.
        flate2::read::ZlibDecoder::new(compressed)
            .take(raw_len as u64 + 1)
            .read_to_end(&mut data)
            .context("corrupt zlib payload")?;
        if data.len() != raw_len {
            bail!(
                "frame decompressed to {}{} bytes, expected {raw_len}",
                if data.len() > raw_len { "over " } else { "" },
                data.len().min(raw_len)
            );
        }
        Ok(Some(Frame {
            width,
            height,
            format,
            data,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(width: u32, height: u32) -> Frame {
        let len = width as usize * height as usize * 4;
        Frame {
            width,
            height,
            format: PixelFormat::Bgra8,
            data: (0..len).map(|i| (i % 251) as u8).collect(),
        }
    }

    fn payload(width: u32, height: u32, format: u8, raw: &[u8]) -> Vec<u8> {
        let mut out = width.to_be_bytes().to_vec();
        out.extend_from_slice(&height.to_be_bytes());
        out.push(format);
        let mut e = flate2::write::ZlibEncoder::new(out, Compression::fast());
        e.write_all(raw).unwrap();
        e.finish().unwrap()
    }

    #[test]
    fn round_trip_is_lossless() {
        let frame = sample(64, 48);
        let bytes = ZlibEncoder.encode(&frame).unwrap();
        assert!(bytes.len() < frame.data.len(), "should compress");
        assert_eq!(ZlibDecoder.decode(&bytes).unwrap().unwrap(), frame);
    }

    #[test]
    fn format_survives_the_round_trip() {
        let mut frame = sample(2, 2);
        frame.format = PixelFormat::Rgba8;
        let bytes = ZlibEncoder.encode(&frame).unwrap();
        let decoded = ZlibDecoder.decode(&bytes).unwrap().unwrap();
        assert_eq!(decoded.format, PixelFormat::Rgba8);
    }

    #[test]
    fn incompressible_data_round_trips() {
        let mut x = 1u32;
        let mut frame = sample(256, 256);
        for b in &mut frame.data {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            *b = (x >> 24) as u8;
        }
        let bytes = ZlibEncoder.encode(&frame).unwrap();
        assert_eq!(ZlibDecoder.decode(&bytes).unwrap().unwrap(), frame);
    }

    #[test]
    fn encode_rejects_wrong_data_length() {
        let mut frame = sample(2, 2);
        frame.data.pop();
        assert!(ZlibEncoder.encode(&frame).is_err());
    }

    #[test]
    fn rejects_bad_headers() {
        for bad in [
            payload(0, 1, 0, &[]),
            payload(1, 0, 0, &[]),
            payload(MAX_DIMENSION + 1, 1, 0, &[]),
            payload(1, 1, 200, &[0; 4]),
        ] {
            assert!(ZlibDecoder.decode(&bad).is_err(), "{bad:?}");
        }
        assert!(ZlibDecoder.decode(&[0; 3]).is_err());
    }

    #[test]
    fn rejects_a_tiny_payload_claiming_a_huge_frame() {
        // Would need a 1 GB allocation if the header were simply believed.
        let bad = payload(MAX_DIMENSION, MAX_DIMENSION, 0, &[0; 4]);
        let err = ZlibDecoder.decode(&bad).unwrap_err().to_string();
        assert!(err.contains("can't hold"), "{err}");
    }

    #[test]
    fn rejects_corrupt_data() {
        let mut bytes = ZlibEncoder.encode(&sample(4, 4)).unwrap();
        bytes[HEADER_LEN] ^= 0xff;
        assert!(ZlibDecoder.decode(&bytes).is_err());
    }

    #[test]
    fn rejects_inflating_past_the_promised_size() {
        let bad = payload(1, 1, 0, &[0; 64]);
        let err = ZlibDecoder.decode(&bad).unwrap_err().to_string();
        assert!(err.contains("decompressed to over 4"), "{err}");
    }

    #[test]
    fn rejects_inflating_short_of_the_promised_size() {
        assert!(ZlibDecoder.decode(&payload(2, 2, 0, &[0; 4])).is_err());
    }
}
