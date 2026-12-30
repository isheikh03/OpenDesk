//! H.264 through OpenH264 (software). BGRA is converted to I420 and encoded,
//! and decoding returns RGBA.
//!
//! Tuned for interactive desktops: no B-frames, so no reordering delay, and
//! keyframes only when one is needed, as the transport is reliable.

use anyhow::{ensure, Context};
use opendesk_capture::{Frame, PixelFormat};
use openh264::decoder::Decoder as Oh264Decoder;
use openh264::encoder::{
    BitRate, Complexity, Encoder as Oh264Encoder, EncoderConfig, FrameRate, QpRange,
    RateControlMode, UsageType,
};
use openh264::formats::{BgraSliceU8, RgbaSliceU8, YUVBuffer, YUVSource};
use openh264::OpenH264API;

use crate::{Decoder, Encoder, EncoderSettings, MAX_DIMENSION};

/// Bits per pixel of each frame when choosing a bitrate automatically.
const AUTO_BITS_PER_PIXEL: f64 = 0.1;
const MIN_AUTO_BITRATE_BPS: u32 = 500_000;
/// Worst quantiser allowed. Without this cap, rate control leaves text soft, and
/// it stays soft: an unchanged screen is never re-encoded. See `codec_bench`.
const MAX_QP: u8 = 26;
/// OpenH264 refuses anything smaller.
const MIN_DIMENSION: u32 = 16;

pub struct H264Encoder {
    settings: EncoderSettings,
    /// Rebuilt when the frame size changes, which also starts with a keyframe.
    state: Option<EncoderState>,
}

struct EncoderState {
    encoder: Oh264Encoder,
    yuv: YUVBuffer,
    width: u32,
    height: u32,
}

impl H264Encoder {
    pub fn new(settings: EncoderSettings) -> Self {
        Self {
            settings,
            state: None,
        }
    }

    fn bitrate_bps(&self, width: u32, height: u32) -> u32 {
        self.settings.bitrate_bps.unwrap_or_else(|| {
            let bps = f64::from(width)
                * f64::from(height)
                * f64::from(self.settings.fps)
                * AUTO_BITS_PER_PIXEL;
            (bps as u32).max(MIN_AUTO_BITRATE_BPS)
        })
    }

    fn state_for(&mut self, width: u32, height: u32) -> anyhow::Result<&mut EncoderState> {
        let current = self
            .state
            .as_ref()
            .is_some_and(|s| (s.width, s.height) == (width, height));
        if !current {
            let config = EncoderConfig::new()
                .usage_type(UsageType::ScreenContentRealTime)
                .rate_control_mode(RateControlMode::Bitrate)
                .bitrate(BitRate::from_bps(self.bitrate_bps(width, height)))
                .max_frame_rate(FrameRate::from_hz(self.settings.fps as f32))
                .complexity(Complexity::Low)
                .qp(QpRange::new(10, MAX_QP))
                // Skipping frames would make the bitrate a hard limit, but it
                // drops most frames while scrolling. OpenH264 warns about this
                // choice once at startup.
                .skip_frames(false)
                // Neither is supported for screen content; asking only adds warnings.
                .adaptive_quantization(false)
                .background_detection(false)
                .num_threads(1);
            let encoder = Oh264Encoder::with_api_config(OpenH264API::from_source(), config)
                .context("cannot create the H.264 encoder")?;
            self.state = Some(EncoderState {
                encoder,
                yuv: YUVBuffer::new(width as usize, height as usize),
                width,
                height,
            });
        }
        Ok(self.state.as_mut().expect("just set"))
    }
}

impl Encoder for H264Encoder {
    fn encode(&mut self, f: &Frame) -> anyhow::Result<Vec<u8>> {
        ensure!(
            f.data.len() == f.expected_len(),
            "frame data is {} bytes, expected {}",
            f.data.len(),
            f.expected_len()
        );
        // I420 halves chroma in both directions, so dimensions must be even. On
        // the rare odd-sized frame, the last row or column isn't sent.
        let (width, height) = (f.width & !1, f.height & !1);
        ensure!(
            width >= MIN_DIMENSION && height >= MIN_DIMENSION,
            "H.264 needs at least {MIN_DIMENSION}x{MIN_DIMENSION}, got {}x{}",
            f.width,
            f.height
        );
        ensure!(
            width <= MAX_DIMENSION && height <= MAX_DIMENSION,
            "invalid frame size {}x{}",
            f.width,
            f.height
        );

        let cropped;
        let pixels: &[u8] = if (width, height) == (f.width, f.height) {
            &f.data
        } else {
            cropped = crop(f, width, height);
            &cropped
        };

        let state = self.state_for(width, height)?;
        let dimensions = (width as usize, height as usize);
        match f.format {
            PixelFormat::Bgra8 => state.yuv.read_bgra8(BgraSliceU8::new(pixels, dimensions)),
            PixelFormat::Rgba8 => state.yuv.read_rgba8(RgbaSliceU8::new(pixels, dimensions)),
        }
        let bitstream = state.encoder.encode(&state.yuv)?;
        Ok(bitstream.to_vec())
    }
}

fn crop(f: &Frame, width: u32, height: u32) -> Vec<u8> {
    let bpp = f.format.bytes_per_pixel();
    let row = width as usize * bpp;
    let stride = f.width as usize * bpp;
    let mut out = Vec::with_capacity(row * height as usize);
    for line in f.data.chunks_exact(stride).take(height as usize) {
        out.extend_from_slice(&line[..row]);
    }
    out
}

pub struct H264Decoder {
    decoder: Oh264Decoder,
}

impl H264Decoder {
    pub fn new() -> anyhow::Result<Self> {
        Ok(Self {
            decoder: Oh264Decoder::new().context("cannot create the H.264 decoder")?,
        })
    }
}

impl Decoder for H264Decoder {
    fn decode(&mut self, bytes: &[u8]) -> anyhow::Result<Option<Frame>> {
        let Some(yuv) = self.decoder.decode(bytes).context("corrupt H.264 data")? else {
            return Ok(None);
        };
        let (width, height) = yuv.dimensions();
        let (w, h) = (u32::try_from(width)?, u32::try_from(height)?);
        ensure!(
            w <= MAX_DIMENSION && h <= MAX_DIMENSION,
            "invalid frame size {w}x{h}"
        );
        let mut data = vec![0; width * height * 4];
        yuv.write_rgba8(&mut data);
        Ok(Some(Frame {
            width: w,
            height: h,
            format: PixelFormat::Rgba8,
            data,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SETTINGS: EncoderSettings = EncoderSettings {
        fps: 30,
        bitrate_bps: Some(4_000_000),
    };

    /// Smooth colours that survive chroma subsampling, in the given byte order.
    fn gradient(width: u32, height: u32, tick: u32, format: PixelFormat) -> Frame {
        let mut data = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                let (r, g, b) = (
                    (x * 255 / width) as u8,
                    (y * 255 / height) as u8,
                    ((x + y + tick) / 8 % 256) as u8,
                );
                match format {
                    PixelFormat::Bgra8 => data.extend_from_slice(&[b, g, r, 0xff]),
                    PixelFormat::Rgba8 => data.extend_from_slice(&[r, g, b, 0xff]),
                }
            }
        }
        Frame {
            width,
            height,
            format,
            data,
        }
    }

    /// Mean per-channel error across a frame, after normalising to RGB order.
    fn mean_error(a: &Frame, b: &Frame) -> f64 {
        assert_eq!((a.width, a.height), (b.width, b.height));
        let rgb = |f: &Frame, px: &[u8]| match f.format {
            PixelFormat::Bgra8 => [px[2], px[1], px[0]],
            PixelFormat::Rgba8 => [px[0], px[1], px[2]],
        };
        let mut total = 0u64;
        for (pa, pb) in a
            .data
            .as_chunks::<4>()
            .0
            .iter()
            .zip(b.data.as_chunks::<4>().0)
        {
            let (ca, cb) = (rgb(a, pa), rgb(b, pb));
            for i in 0..3 {
                total += u64::from(ca[i].abs_diff(cb[i]));
            }
        }
        total as f64 / (a.data.len() / 4 * 3) as f64
    }

    fn round_trip(frames: &[Frame]) -> Vec<Frame> {
        let mut encoder = H264Encoder::new(SETTINGS);
        let mut decoder = H264Decoder::new().unwrap();
        let mut out = Vec::new();
        for frame in frames {
            let bytes = encoder.encode(frame).unwrap();
            assert!(!bytes.is_empty());
            if let Some(decoded) = decoder.decode(&bytes).unwrap() {
                out.push(decoded);
            }
        }
        out
    }

    #[test]
    fn round_trip_keeps_size_and_colour() {
        let frames: Vec<_> = (0..5)
            .map(|t| gradient(320, 240, t * 4, PixelFormat::Bgra8))
            .collect();
        let decoded = round_trip(&frames);
        // No reordering: every frame comes out, in step with what went in.
        assert_eq!(decoded.len(), frames.len());
        for (a, b) in frames.iter().zip(&decoded) {
            assert_eq!(b.format, PixelFormat::Rgba8);
            let error = mean_error(a, b);
            assert!(error < 6.0, "mean error {error}");
        }
    }

    #[test]
    fn red_and_blue_are_not_swapped() {
        let solid = |b: u8, g: u8, r: u8| Frame {
            width: 64,
            height: 64,
            format: PixelFormat::Bgra8,
            data: [b, g, r, 0xff].repeat(64 * 64),
        };
        let frames = [solid(30, 60, 220)];
        let decoded = round_trip(&frames);
        let px = &decoded[0].data[..3];
        assert!(px[0] > 190, "red channel was {px:?}");
        assert!(px[2] < 60, "blue channel was {px:?}");
    }

    #[test]
    fn rgba_input_is_honoured() {
        let frames = [gradient(64, 64, 0, PixelFormat::Rgba8)];
        let decoded = round_trip(&frames);
        let error = mean_error(&frames[0], &decoded[0]);
        assert!(error < 8.0, "mean error {error}");
    }

    #[test]
    fn size_changes_restart_cleanly() {
        let frames = [
            gradient(320, 240, 0, PixelFormat::Bgra8),
            gradient(320, 240, 4, PixelFormat::Bgra8),
            gradient(640, 360, 8, PixelFormat::Bgra8),
            gradient(640, 360, 12, PixelFormat::Bgra8),
        ];
        let decoded = round_trip(&frames);
        let sizes: Vec<_> = decoded.iter().map(|f| (f.width, f.height)).collect();
        assert_eq!(sizes, [(320, 240), (320, 240), (640, 360), (640, 360)]);
    }

    #[test]
    fn odd_sizes_are_cropped_to_even() {
        let frames = [gradient(321, 241, 0, PixelFormat::Bgra8)];
        let decoded = round_trip(&frames);
        assert_eq!((decoded[0].width, decoded[0].height), (320, 240));
    }

    #[test]
    fn too_small_and_malformed_frames_are_errors() {
        let mut encoder = H264Encoder::new(SETTINGS);
        assert!(encoder
            .encode(&gradient(8, 8, 0, PixelFormat::Bgra8))
            .is_err());
        let mut short = gradient(64, 64, 0, PixelFormat::Bgra8);
        short.data.pop();
        assert!(encoder.encode(&short).is_err());
    }

    #[test]
    fn garbage_input_does_not_panic_the_decoder() {
        let mut decoder = H264Decoder::new().unwrap();
        // An error or no picture are both fine. A crash isn't.
        let _ = decoder.decode(&[0xde, 0xad, 0xbe, 0xef]);
        let _ = decoder.decode(&[0, 0, 0, 1, 0x67, 0xff, 0xff, 0xff]);
        let _ = decoder.decode(&[]);
    }

    #[test]
    fn auto_bitrate_scales_with_resolution_and_rate() {
        let encoder = H264Encoder::new(EncoderSettings {
            fps: 30,
            bitrate_bps: None,
        });
        assert_eq!(encoder.bitrate_bps(1920, 1080), 6_220_800);
        assert_eq!(encoder.bitrate_bps(16, 16), MIN_AUTO_BITRATE_BPS);
        let fixed = H264Encoder::new(SETTINGS);
        assert_eq!(fixed.bitrate_bps(1920, 1080), 4_000_000);
    }
}
