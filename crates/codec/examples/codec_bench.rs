//! Compare the codecs on synthetic 1080p screens, with no display or network.
//!
//!   cargo run --release -p opendesk-codec --example codec_bench
//!   cargo run --release -p opendesk-codec --example codec_bench -- 1920 1080 30 90
//!
//! Arguments: width height fps frames. Numbers depend on the machine and on how
//! OpenH264 was built (see README about nasm).

use std::time::{Duration, Instant};

use opendesk_capture::{Frame, PixelFormat};
use opendesk_codec::{create_decoder, create_encoder, CodecKind, EncoderSettings};

/// Fill a rectangle of a BGRA buffer.
fn rect(data: &mut [u8], w: usize, x0: usize, y0: usize, rw: usize, rh: usize, c: [u8; 4]) {
    for y in y0..y0 + rh {
        let start = (y * w + x0) * 4;
        for px in data[start..start + rw * 4].as_chunks_mut::<4>().0 {
            *px = c;
        }
    }
}

/// A fake application window: a title bar, then lines of text-like marks that
/// scroll with `offset`.
fn text_window(data: &mut [u8], w: usize, h: usize, offset: usize) {
    rect(data, w, 0, 0, w, h, [235, 235, 235, 255]);
    rect(data, w, 0, 0, w, 32, [70, 50, 40, 255]);
    for line in 0..(h - 40) / 20 {
        let y = 40 + line * 20;
        let seed = (line + offset / 20) as u64;
        let mut x = 16;
        let mut word = seed.wrapping_mul(2654435761) | 1;
        while x + 8 < w - 16 {
            word ^= word << 13;
            word ^= word >> 7;
            word ^= word << 17;
            if !word.is_multiple_of(7) {
                let glyph = (word >> 8) as usize;
                for gy in 0..12 {
                    let bits = (glyph >> (gy % 16)) & 0x3f;
                    for gx in 0..6 {
                        if bits >> gx & 1 == 1 {
                            let i = ((y + gy) * w + x + gx) * 4;
                            data[i..i + 4].copy_from_slice(&[30, 30, 30, 255]);
                        }
                    }
                }
            }
            x += 8;
        }
    }
}

enum Scene {
    /// Nothing changes.
    Static,
    /// A cursor-sized change, as when typing or moving the mouse.
    Typing,
    /// The whole screen scrolls a line at a time: the hard case for text.
    Scrolling,
    /// The whole screen changes smoothly, like a full-screen video.
    Video,
}

impl Scene {
    fn name(&self) -> &'static str {
        match self {
            Scene::Static => "static desktop",
            Scene::Typing => "typing",
            Scene::Scrolling => "scrolling text",
            Scene::Video => "full-screen video",
        }
    }

    fn frame(&self, w: usize, h: usize, t: usize) -> Vec<u8> {
        let mut data = vec![0; w * h * 4];
        match self {
            Scene::Static => text_window(&mut data, w, h, 0),
            Scene::Typing => {
                text_window(&mut data, w, h, 0);
                rect(&mut data, w, 16 + t % 200 * 8, 44, 8, 14, [0, 0, 200, 255]);
            }
            Scene::Scrolling => text_window(&mut data, w, h, t * 20),
            Scene::Video => {
                for y in 0..h {
                    for x in 0..w {
                        let wave = ((x as f32 / 37.0 + t as f32 / 3.0).sin()
                            + (y as f32 / 23.0 - t as f32 / 5.0).cos())
                            * 60.0
                            + 128.0;
                        let i = (y * w + x) * 4;
                        let grain = ((x * 7 + y * 13 + t * 31) % 16) as u8;
                        data[i] = (wave as u8).wrapping_add(grain);
                        data[i + 1] = ((x + t * 4) / 8 % 256) as u8;
                        data[i + 2] = ((y + t * 2) / 6 % 256) as u8;
                        data[i + 3] = 255;
                    }
                }
            }
        }
        data
    }
}

/// Peak signal-to-noise ratio over the colour channels, in dB.
fn psnr(original: &Frame, decoded: &Frame) -> f64 {
    let rgb = |f: &Frame, px: &[u8]| match f.format {
        PixelFormat::Bgra8 => [px[2], px[1], px[0]],
        PixelFormat::Rgba8 => [px[0], px[1], px[2]],
    };
    let mut sum = 0u64;
    let mut count = 0u64;
    let row = original.width as usize * 4;
    let dec_row = decoded.width as usize * 4;
    for (ra, rb) in original
        .data
        .chunks_exact(row)
        .zip(decoded.data.chunks_exact(dec_row))
    {
        for (pa, pb) in ra.as_chunks::<4>().0.iter().zip(rb.as_chunks::<4>().0) {
            let (a, b) = (rgb(original, pa), rgb(decoded, pb));
            for i in 0..3 {
                let d = i64::from(a[i]) - i64::from(b[i]);
                sum += (d * d) as u64;
                count += 1;
            }
        }
    }
    if sum == 0 {
        return f64::INFINITY;
    }
    10.0 * (255.0f64 * 255.0 / (sum as f64 / count as f64)).log10()
}

fn run(kind: CodecKind, scene: &Scene, w: u32, h: u32, fps: u32, frames: usize) {
    let inputs: Vec<Frame> = (0..16)
        .map(|t| Frame {
            width: w,
            height: h,
            format: PixelFormat::Bgra8,
            data: scene.frame(w as usize, h as usize, t),
        })
        .collect();
    let settings = EncoderSettings {
        fps,
        bitrate_bps: None,
    };
    let mut encoder = create_encoder(kind, settings);
    let mut decoder = create_decoder(kind).unwrap();
    let (mut enc, mut dec, mut worst_enc) = (Duration::ZERO, Duration::ZERO, Duration::ZERO);
    let mut bytes = 0usize;
    let mut first = 0usize;
    let mut skipped = 0usize;
    let (mut quality, mut samples) = (0.0, 0);
    for n in 0..frames {
        let frame = &inputs[n % inputs.len()];
        let t = Instant::now();
        let payload = encoder.encode(frame).unwrap();
        let spent = t.elapsed();
        enc += spent;
        if payload.is_empty() {
            skipped += 1;
            continue;
        }
        if n > 0 {
            worst_enc = worst_enc.max(spent);
            bytes += payload.len();
        } else {
            first = payload.len();
        }
        let t = Instant::now();
        let decoded = decoder.decode(&payload).unwrap();
        dec += t.elapsed();
        if n >= frames / 2 && n % 10 == 0 {
            if let Some(decoded) = decoded {
                let p = psnr(frame, &decoded);
                if p.is_finite() {
                    quality += p;
                    samples += 1;
                }
            }
        }
    }
    let n = frames as f64;
    let mbps = bytes as f64 * 8.0 / (n - 1.0) * f64::from(fps) / 1e6;
    let quality = if kind == CodecKind::Zlib {
        "lossless".to_string()
    } else if samples == 0 {
        "-".to_string()
    } else {
        format!("{:.1} dB", quality / f64::from(samples))
    };
    println!(
        "{:<18} {:<5} {:>7.1} {:>7.1} {:>8.1} {:>9.2} {:>9} {:>9} {:>8}",
        scene.name(),
        kind.to_string(),
        enc.as_secs_f64() * 1000.0 / n,
        worst_enc.as_secs_f64() * 1000.0,
        dec.as_secs_f64() * 1000.0 / n,
        mbps,
        first / 1024,
        quality,
        skipped
    );
}

fn main() {
    let args: Vec<u32> = std::env::args()
        .skip(1)
        .map(|a| a.parse().unwrap())
        .collect();
    let arg = |i: usize, default: u32| args.get(i).copied().unwrap_or(default);
    let (w, h, fps, frames) = (arg(0, 1920), arg(1, 1080), arg(2, 30), arg(3, 60) as usize);
    println!("{w}x{h} at {fps} fps, {frames} frames per test");
    println!(
        "{:<18} {:<5} {:>7} {:>7} {:>8} {:>9} {:>9} {:>9} {:>8}",
        "scene", "codec", "enc ms", "max ms", "dec ms", "Mbit/s", "first KB", "quality", "skipped"
    );
    for scene in [Scene::Static, Scene::Typing, Scene::Scrolling, Scene::Video] {
        for kind in [CodecKind::H264, CodecKind::Zlib] {
            run(kind, &scene, w, h, fps, frames);
        }
    }
}
