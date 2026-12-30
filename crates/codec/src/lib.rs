//! Video codecs. Each encoded payload stands alone as far as the transport is
//! concerned: it carries the payload and the codec's id, nothing else.
//!
//! Hardware encoders would plug in here as further `Encoder`/`Decoder`
//! implementations chosen in [`create_encoder`]: NVENC or VAAPI on Linux, Media
//! Foundation or NVENC on Windows. They'd also take over the pixel conversion,
//! since they usually want NV12 in a GPU surface instead of I420 in memory.

use std::fmt;
use std::str::FromStr;

use anyhow::bail;
use opendesk_capture::Frame;

mod h264;
mod zlib;

pub use h264::{H264Decoder, H264Encoder};
pub use zlib::{ZlibDecoder, ZlibEncoder};

/// Largest width or height accepted, well above any real desktop.
pub const MAX_DIMENSION: u32 = 16384;

pub trait Encoder {
    /// Encode one frame. An empty result means the encoder chose to skip this
    /// frame, and there is nothing to send.
    fn encode(&mut self, f: &Frame) -> anyhow::Result<Vec<u8>>;
}

pub trait Decoder {
    /// Decode one payload. Not every payload completes a picture, hence the `Option`.
    fn decode(&mut self, bytes: &[u8]) -> anyhow::Result<Option<Frame>>;
}

/// Identifies a codec on the wire and on the command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum CodecKind {
    Zlib = 0,
    H264 = 1,
}

impl CodecKind {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(CodecKind::Zlib),
            1 => Some(CodecKind::H264),
            _ => None,
        }
    }
}

impl fmt::Display for CodecKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            CodecKind::Zlib => "zlib",
            CodecKind::H264 => "h264",
        })
    }
}

impl FromStr for CodecKind {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> anyhow::Result<Self> {
        match s {
            "zlib" => Ok(CodecKind::Zlib),
            "h264" => Ok(CodecKind::H264),
            _ => bail!("unknown codec '{s}' (expected zlib or h264)"),
        }
    }
}

/// Settings for lossy codecs. Lossless ones ignore them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EncoderSettings {
    pub fps: u32,
    /// Target bitrate, or `None` to pick one from the resolution and frame rate.
    pub bitrate_bps: Option<u32>,
}

pub fn create_encoder(kind: CodecKind, settings: EncoderSettings) -> Box<dyn Encoder> {
    match kind {
        CodecKind::Zlib => Box::new(ZlibEncoder),
        CodecKind::H264 => Box::new(H264Encoder::new(settings)),
    }
}

pub fn create_decoder(kind: CodecKind) -> anyhow::Result<Box<dyn Decoder>> {
    Ok(match kind {
        CodecKind::Zlib => Box::new(ZlibDecoder),
        CodecKind::H264 => Box::new(H264Decoder::new()?),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_round_trips() {
        for kind in [CodecKind::Zlib, CodecKind::H264] {
            assert_eq!(CodecKind::from_u8(kind as u8), Some(kind));
            assert_eq!(kind.to_string().parse::<CodecKind>().unwrap(), kind);
        }
        assert_eq!(CodecKind::from_u8(200), None);
        assert!("vp9".parse::<CodecKind>().is_err());
    }
}
