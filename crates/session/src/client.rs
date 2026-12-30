//! The viewer's side of a session, without any window: receive and decode on a
//! thread, and the conversions from local input to what the protocol carries.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use opendesk_capture::{Frame, PixelFormat};
use opendesk_codec::{create_decoder, CodecKind, Decoder};
use opendesk_input::SCROLL_NOTCH;
use opendesk_transport::{
    decode_chat, decode_clipboard, decode_file, decode_frame, is_chat_message,
    is_clipboard_message, is_file_message, Average, FileMessage, Transport,
};
use winit::event::MouseScrollDelta;

/// Trackpads scroll in pixels. This many of them count as one wheel notch.
const PIXELS_PER_NOTCH: f64 = 40.0;
const STATS_INTERVAL: Duration = Duration::from_secs(5);

/// What the receiver thread reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientEvent {
    FrameReady,
    /// Text copied on the other computer.
    Clipboard(String),
    /// A chat message from the other computer.
    Chat(String),
    /// Something about a file on its way, in either direction.
    File(FileMessage),
    Closed(String),
}

/// A decoded frame, waiting to be shown.
pub struct Decoded {
    pub frame: Frame,
    pub capture_us: u64,
    /// The agent's latest latency measurement, 0 if it has none yet.
    pub latency_us: u32,
    pub decode_time: Duration,
}

/// Newest decoded frame. If rendering falls behind, older frames are overwritten
/// rather than queued, so the picture never lags the stream. Dropping can only
/// happen here: H.264 frames depend on earlier ones, so all of them get decoded.
pub type Latest = Arc<Mutex<Option<Decoded>>>;

/// Receive and decode on a new thread until the connection ends. `on_event` returns
/// false once nobody is listening any more.
pub fn spawn_receiver(
    transport: Arc<dyn Transport>,
    latest: Latest,
    on_event: impl Fn(ClientEvent) -> bool + Send + 'static,
) {
    std::thread::spawn(move || {
        let mut decoder: Option<(CodecKind, Box<dyn Decoder>)> = None;
        loop {
            match receive_one(transport.as_ref(), &mut decoder) {
                Ok(Received::Nothing) => {}
                Ok(Received::Clipboard(text)) => {
                    if !on_event(ClientEvent::Clipboard(text)) {
                        return;
                    }
                }
                Ok(Received::Chat(text)) => {
                    if !on_event(ClientEvent::Chat(text)) {
                        return;
                    }
                }
                Ok(Received::File(message)) => {
                    if !on_event(ClientEvent::File(message)) {
                        return;
                    }
                }
                Ok(Received::Frame(decoded)) => {
                    *latest.lock().unwrap() = Some(decoded);
                    if !on_event(ClientEvent::FrameReady) {
                        return;
                    }
                }
                Err(e) => {
                    on_event(ClientEvent::Closed(describe_close(&e)));
                    return;
                }
            }
        }
    });
}

/// Why the stream ended, in words. A clean hang-up looks like a short read.
fn describe_close(error: &anyhow::Error) -> String {
    let hung_up = error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == std::io::ErrorKind::UnexpectedEof);
    if hung_up {
        "the other computer ended the session".to_string()
    } else {
        format!("{error:#}")
    }
}

enum Received {
    Nothing,
    Clipboard(String),
    Chat(String),
    File(FileMessage),
    Frame(Decoded),
}

/// Read one message, decoding video with whichever codec the agent uses.
fn receive_one(
    transport: &dyn Transport,
    decoder: &mut Option<(CodecKind, Box<dyn Decoder>)>,
) -> anyhow::Result<Received> {
    let bytes = transport.recv()?;
    if is_clipboard_message(&bytes) {
        return Ok(Received::Clipboard(decode_clipboard(&bytes)?));
    }
    if is_chat_message(&bytes) {
        return Ok(Received::Chat(decode_chat(&bytes)?));
    }
    if is_file_message(&bytes) {
        return Ok(Received::File(decode_file(&bytes)?));
    }
    let message = decode_frame(&bytes)?;
    if decoder.as_ref().map(|(kind, _)| *kind) != Some(message.codec) {
        *decoder = Some((message.codec, create_decoder(message.codec)?));
    }
    let (_, decoder) = decoder.as_mut().expect("just set");
    let started = Instant::now();
    let frame = decoder.decode(&message.payload)?;
    Ok(frame.map_or(Received::Nothing, |frame| {
        Received::Frame(Decoded {
            frame,
            capture_us: message.capture_us,
            latency_us: message.latency_us,
            decode_time: started.elapsed(),
        })
    }))
}

#[derive(Debug, Clone, PartialEq)]
pub struct ViewerStats {
    pub size: (u32, u32),
    pub fps: f64,
    pub decode_ms: Option<f64>,
    pub latency_ms: Option<f64>,
}

impl std::fmt::Display for ViewerStats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let ms = |value: Option<f64>| value.map_or_else(|| "-".to_string(), |v| format!("{v:.1}"));
        write!(
            f,
            "{}x{} {:.1} fps shown, decode {} ms, latency {} ms",
            self.size.0,
            self.size.1,
            self.fps,
            ms(self.decode_ms),
            ms(self.latency_ms),
        )
    }
}

/// Periodic numbers for what's actually reaching the screen.
pub struct Stats {
    since: Instant,
    shown: u32,
    decode: Average,
    latency: Average,
}

impl Default for Stats {
    fn default() -> Self {
        Self {
            since: Instant::now(),
            shown: 0,
            decode: Average::default(),
            latency: Average::default(),
        }
    }
}

impl Stats {
    pub fn record(&mut self, decoded_time: Duration, latency_us: u32) {
        self.shown += 1;
        self.decode.add(decoded_time);
        if latency_us > 0 {
            self.latency.add(Duration::from_micros(latency_us.into()));
        }
    }

    pub fn report_if_due(&mut self, size: (u32, u32)) -> Option<ViewerStats> {
        self.report_every(size, STATS_INTERVAL)
    }

    /// As `report_if_due`, but on a chosen schedule.
    pub fn report_every(&mut self, size: (u32, u32), every: Duration) -> Option<ViewerStats> {
        let elapsed = self.since.elapsed();
        if elapsed < every {
            return None;
        }
        let report = ViewerStats {
            size,
            fps: f64::from(self.shown) / elapsed.as_secs_f64(),
            decode_ms: self.decode.take_ms(),
            latency_ms: self.latency.take_ms(),
        };
        *self = Self::default();
        Some(report)
    }
}

/// Convert a window position to a remote pixel. This mirrors how `ScalingMode::Fill`
/// draws: scaled to fit keeping the aspect ratio, and centred. Positions on the
/// bars around the image clamp to its nearest edge.
pub fn window_to_remote(pos: (f64, f64), window: (u32, u32), remote: (u32, u32)) -> (i32, i32) {
    let scale =
        (f64::from(window.0) / f64::from(remote.0)).min(f64::from(window.1) / f64::from(remote.1));
    let axis = |pos: f64, window: u32, remote: u32| {
        let offset = (f64::from(window) - f64::from(remote) * scale) / 2.0;
        (((pos - offset) / scale).floor() as i64).clamp(0, i64::from(remote) - 1) as i32
    };
    (
        axis(pos.0, window.0, remote.0),
        axis(pos.1, window.1, remote.1),
    )
}

pub fn to_protocol_button(
    button: winit::event::MouseButton,
) -> Option<opendesk_input::MouseButton> {
    use opendesk_input::MouseButton as Remote;
    use winit::event::MouseButton as Local;
    match button {
        Local::Left => Some(Remote::Left),
        Local::Right => Some(Remote::Right),
        Local::Middle => Some(Remote::Middle),
        Local::Back => Some(Remote::Back),
        Local::Forward => Some(Remote::Forward),
        Local::Other(_) => None,
    }
}

/// Convert to protocol scroll units. winit's positive values mean the content
/// moves right and down, which is scrolling left and up, so only x flips.
pub fn scroll_units(delta: MouseScrollDelta) -> (i32, i32) {
    let notch = f64::from(SCROLL_NOTCH);
    let (x, y) = match delta {
        MouseScrollDelta::LineDelta(x, y) => (f64::from(x) * notch, f64::from(y) * notch),
        MouseScrollDelta::PixelDelta(p) => (
            p.x / PIXELS_PER_NOTCH * notch,
            p.y / PIXELS_PER_NOTCH * notch,
        ),
    };
    (-x.round() as i32, y.round() as i32)
}

/// Copy a frame into the display buffer, which is always RGBA.
pub fn copy_as_rgba(frame: &Frame, out: &mut [u8]) {
    match frame.format {
        PixelFormat::Rgba8 => out.copy_from_slice(&frame.data),
        PixelFormat::Bgra8 => {
            let dst = out.as_chunks_mut::<4>().0;
            let src = frame.data.as_chunks::<4>().0;
            for (dst, src) in dst.iter_mut().zip(src) {
                *dst = [src[2], src[1], src[0], src[3]];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hang_up_is_described_in_words() {
        let mut empty: &[u8] = &[];
        let error = opendesk_transport::read_frame(&mut empty).unwrap_err();
        assert!(describe_close(&error).contains("other computer ended"));
        let other = anyhow::anyhow!("bad frame magic");
        assert_eq!(describe_close(&other), "bad frame magic");
    }

    #[test]
    fn same_size_window_maps_one_to_one() {
        let (w, r) = ((1280, 720), (1280, 720));
        assert_eq!(window_to_remote((0.0, 0.0), w, r), (0, 0));
        assert_eq!(window_to_remote((640.5, 360.5), w, r), (640, 360));
        assert_eq!(window_to_remote((1279.9, 719.9), w, r), (1279, 719));
    }

    #[test]
    fn smaller_window_scales_up_to_remote_pixels() {
        let (w, r) = ((960, 540), (1920, 1080));
        assert_eq!(window_to_remote((480.0, 270.0), w, r), (960, 540));
        assert_eq!(window_to_remote((959.9, 539.9), w, r), (1919, 1079));
    }

    #[test]
    fn larger_window_scales_down_to_remote_pixels() {
        let (w, r) = ((1920, 1080), (960, 540));
        assert_eq!(window_to_remote((960.0, 540.0), w, r), (480, 270));
    }

    #[test]
    fn taller_window_letterboxes_top_and_bottom() {
        // 16:9 in 640x480: drawn 640x360, with 60px bars above and below.
        let (w, r) = ((640, 480), (1920, 1080));
        assert_eq!(window_to_remote((0.0, 60.0), w, r), (0, 0));
        assert_eq!(window_to_remote((320.0, 240.0), w, r), (960, 540));
        assert_eq!(window_to_remote((639.9, 419.9), w, r), (1919, 1079));
    }

    #[test]
    fn wider_window_letterboxes_left_and_right() {
        // 16:10 in 1000x400: drawn 640x400, with 180px bars at the sides.
        let (w, r) = ((1000, 400), (1920, 1200));
        assert_eq!(window_to_remote((180.0, 0.0), w, r), (0, 0));
        assert_eq!(window_to_remote((500.0, 200.0), w, r), (960, 600));
    }

    #[test]
    fn positions_on_the_bars_clamp_to_the_image() {
        let (w, r) = ((640, 480), (1920, 1080));
        assert_eq!(window_to_remote((320.0, 10.0), w, r), (960, 0));
        assert_eq!(window_to_remote((320.0, 470.0), w, r), (960, 1079));
        assert_eq!(window_to_remote((-50.0, 240.0), w, r), (0, 540));
    }

    #[test]
    fn wheel_notch_up_and_right() {
        // A notch of wheel-up reports y = 1: content moves down.
        assert_eq!(
            scroll_units(MouseScrollDelta::LineDelta(0.0, 1.0)),
            (0, 120)
        );
        assert_eq!(
            scroll_units(MouseScrollDelta::LineDelta(0.0, -1.0)),
            (0, -120)
        );
        // Scrolling right reports x = -1: content moves left.
        assert_eq!(
            scroll_units(MouseScrollDelta::LineDelta(-1.0, 0.0)),
            (120, 0)
        );
    }

    #[test]
    fn trackpad_pixels_become_partial_notches() {
        let delta = MouseScrollDelta::PixelDelta(winit::dpi::PhysicalPosition::new(0.0, 20.0));
        assert_eq!(scroll_units(delta), (0, 60));
    }

    #[test]
    fn bgra_is_converted_to_rgba() {
        let frame = Frame {
            width: 2,
            height: 1,
            format: PixelFormat::Bgra8,
            data: vec![1, 2, 3, 4, 5, 6, 7, 8],
        };
        let mut out = [0; 8];
        copy_as_rgba(&frame, &mut out);
        assert_eq!(out, [3, 2, 1, 4, 7, 6, 5, 8]);
    }

    #[test]
    fn rgba_is_copied_unchanged() {
        let frame = Frame {
            width: 1,
            height: 1,
            format: PixelFormat::Rgba8,
            data: vec![1, 2, 3, 4],
        };
        let mut out = [0; 4];
        copy_as_rgba(&frame, &mut out);
        assert_eq!(out, [1, 2, 3, 4]);
    }
}
