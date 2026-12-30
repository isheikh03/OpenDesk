//! Keep a session alive through interruptions to screen capture.
//!
//! On Windows, capture stops working whenever the secure desktop is up (the lock screen,
//! a UAC prompt, Ctrl+Alt+Del) and whenever the display setup changes, and restarting it
//! fails with "access denied" for as long as that lasts. None of this should end a
//! session, which has no time limit. So while capture is unavailable, this shows a dimmed
//! copy of the last picture, so the viewer can see it's paused, and keeps retrying.
//!
//! The logic is separate from the Windows calls so it can be tested anywhere.

use std::time::Duration;

use crate::{Frame, PixelFormat};

/// Shown if capture is unavailable before there's been any picture.
const PLACEHOLDER_SIZE: (u32, u32) = (1280, 720);

// Windows error codes that mean "not right now", as opposed to "not on this system".
const E_ACCESSDENIED: u32 = 0x8007_0005;
const DXGI_ERROR_DEVICE_REMOVED: u32 = 0x887A_0005;
const DXGI_ERROR_DEVICE_RESET: u32 = 0x887A_0007;
const DXGI_ERROR_NOT_CURRENTLY_AVAILABLE: u32 = 0x887A_0022;
const DXGI_ERROR_MODE_CHANGE_IN_PROGRESS: u32 = 0x887A_0025;
const DXGI_ERROR_ACCESS_LOST: u32 = 0x887A_0026;
const DXGI_ERROR_SESSION_DISCONNECTED: u32 = 0x887A_0028;
const DXGI_ERROR_ACCESS_DENIED: u32 = 0x887A_002B;

fn is_temporary(code: u32) -> bool {
    matches!(
        code,
        E_ACCESSDENIED
            | DXGI_ERROR_DEVICE_REMOVED
            | DXGI_ERROR_DEVICE_RESET
            | DXGI_ERROR_NOT_CURRENTLY_AVAILABLE
            | DXGI_ERROR_MODE_CHANGE_IN_PROGRESS
            | DXGI_ERROR_ACCESS_LOST
            | DXGI_ERROR_SESSION_DISCONNECTED
            | DXGI_ERROR_ACCESS_DENIED
    )
}

/// Once capture has worked, it can work again, whatever went wrong. Before that, only
/// errors known to be temporary are worth waiting for: others, like a system that
/// doesn't support capture at all, need reporting.
fn keep_trying(has_worked: bool, code: u32) -> bool {
    has_worked || is_temporary(code)
}

/// A failure, with the system's error code.
pub struct CaptureError {
    pub code: u32,
    pub error: anyhow::Error,
}

pub enum Acquired {
    Frame(Frame),
    /// Nothing on screen changed.
    NoChange,
    /// Capture stopped working and has to be started again.
    Lost(CaptureError),
}

/// The parts of screen capture that talk to the system.
pub trait Duplicator {
    /// (Re)start capture from nothing.
    fn start(&mut self) -> Result<(), CaptureError>;
    /// Wait a moment for the next picture.
    fn acquire(&mut self) -> Acquired;
}

/// A copy of a frame at 40% brightness.
fn dimmed(frame: &Frame) -> Frame {
    let mut dark = frame.clone();
    for px in dark.data.as_chunks_mut::<4>().0 {
        for channel in &mut px[..3] {
            *channel = (u16::from(*channel) * 2 / 5) as u8;
        }
    }
    dark
}

fn placeholder() -> Frame {
    let (width, height) = PLACEHOLDER_SIZE;
    let mut data = vec![0; width as usize * height as usize * 4];
    for px in data.as_chunks_mut::<4>().0 {
        px[3] = 0xff;
    }
    Frame {
        width,
        height,
        format: PixelFormat::Bgra8,
        data,
    }
}

pub struct RecoveringCapture<D> {
    duplicator: D,
    running: bool,
    has_worked: bool,
    last: Option<Frame>,
    /// The picture to show while unavailable, kept so it's only made once.
    paused: Option<Frame>,
    retry_interval: Duration,
}

impl<D: Duplicator> RecoveringCapture<D> {
    /// Fails only if capture can't work at all on this system.
    pub fn new(duplicator: D, retry_interval: Duration) -> anyhow::Result<Self> {
        let mut capture = Self {
            duplicator,
            running: false,
            has_worked: false,
            last: None,
            paused: None,
            retry_interval,
        };
        capture.try_start()?;
        Ok(capture)
    }

    /// Returns whether capture is running. An error means giving up is right.
    fn try_start(&mut self) -> anyhow::Result<bool> {
        match self.duplicator.start() {
            Ok(()) => {
                self.running = true;
                Ok(true)
            }
            Err(failure) if keep_trying(self.has_worked, failure.code) => Ok(false),
            Err(failure) => Err(failure.error),
        }
    }

    fn while_unavailable(&mut self) -> Frame {
        std::thread::sleep(self.retry_interval);
        let last = &self.last;
        self.paused
            .get_or_insert_with(|| last.as_ref().map_or_else(placeholder, dimmed))
            .clone()
    }

    pub fn next_frame(&mut self) -> anyhow::Result<Frame> {
        loop {
            if !self.running && !self.try_start()? {
                return Ok(self.while_unavailable());
            }
            match self.duplicator.acquire() {
                Acquired::Frame(frame) => {
                    self.has_worked = true;
                    self.paused = None;
                    self.last = Some(frame.clone());
                    return Ok(frame);
                }
                Acquired::NoChange => {
                    if let Some(paused) = &self.paused {
                        return Ok(paused.clone());
                    }
                    if let Some(last) = &self.last {
                        return Ok(last.clone());
                    }
                }
                Acquired::Lost(failure) => {
                    self.running = false;
                    if !keep_trying(self.has_worked, failure.code) {
                        return Err(failure.error);
                    }
                    // A restart that succeeds and is lost at once mustn't spin.
                    std::thread::sleep(self.retry_interval / 10);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;

    const E_NOTIMPL: u32 = 0x8000_4001;
    const UNKNOWN: u32 = 0x8007_0007;

    fn failure(code: u32) -> CaptureError {
        CaptureError {
            code,
            error: anyhow::anyhow!("failed with {code:#x}"),
        }
    }

    fn picture(value: u8) -> Frame {
        Frame {
            width: 1,
            height: 1,
            format: PixelFormat::Bgra8,
            data: vec![value, value, value, 0xff],
        }
    }

    /// Plays back a script of what the system does.
    #[derive(Default)]
    struct Script {
        starts: VecDeque<Result<(), u32>>,
        frames: VecDeque<Result<Option<u8>, u32>>,
    }

    impl Duplicator for Script {
        fn start(&mut self) -> Result<(), CaptureError> {
            self.starts.pop_front().unwrap_or(Ok(())).map_err(failure)
        }

        fn acquire(&mut self) -> Acquired {
            match self.frames.pop_front().unwrap_or(Ok(None)) {
                Ok(Some(value)) => Acquired::Frame(picture(value)),
                Ok(None) => Acquired::NoChange,
                Err(code) => Acquired::Lost(failure(code)),
            }
        }
    }

    fn capture(script: Script) -> anyhow::Result<RecoveringCapture<Script>> {
        RecoveringCapture::new(script, Duration::ZERO)
    }

    fn shown(capture: &mut RecoveringCapture<Script>) -> u8 {
        capture.next_frame().unwrap().data[0]
    }

    #[test]
    fn the_lock_screen_pauses_the_picture_and_unlocking_resumes_it() {
        let mut c = capture(Script {
            starts: [Ok(()), Err(E_ACCESSDENIED), Err(E_ACCESSDENIED), Ok(())].into(),
            frames: [
                Ok(Some(100)),
                Err(DXGI_ERROR_ACCESS_LOST), // the screen locks here
                Ok(Some(200)),               // and comes back here
            ]
            .into(),
        })
        .unwrap();
        assert_eq!(shown(&mut c), 100);
        assert_eq!(shown(&mut c), 40, "dimmed while locked");
        assert_eq!(shown(&mut c), 40, "still waiting, still alive");
        assert_eq!(shown(&mut c), 200, "back to live");
    }

    #[test]
    fn a_long_lock_never_ends_the_session() {
        let mut starts: VecDeque<_> = [Ok(())].into();
        starts.extend(std::iter::repeat_n(Err(E_ACCESSDENIED), 100_000));
        let mut c = capture(Script {
            starts,
            frames: [Ok(Some(100)), Err(DXGI_ERROR_ACCESS_LOST)].into(),
        })
        .unwrap();
        assert_eq!(shown(&mut c), 100);
        for _ in 0..100_000 {
            assert_eq!(shown(&mut c), 40);
        }
    }

    #[test]
    fn once_it_has_worked_even_unknown_errors_are_survived() {
        // Including the code from a real report of this problem.
        let mut c = capture(Script {
            starts: [Ok(()), Err(UNKNOWN), Err(E_NOTIMPL), Ok(())].into(),
            frames: [Ok(Some(100)), Err(UNKNOWN), Ok(Some(50))].into(),
        })
        .unwrap();
        assert_eq!(shown(&mut c), 100);
        assert_eq!(shown(&mut c), 40);
        assert_eq!(shown(&mut c), 40);
        assert_eq!(shown(&mut c), 50);
    }

    #[test]
    fn a_system_that_cannot_capture_at_all_is_reported_straight_away() {
        let result = capture(Script {
            starts: [Err(E_NOTIMPL)].into(),
            ..Script::default()
        });
        let error = result.err().expect("should fail").to_string();
        assert!(error.contains("80004001"), "{error}");
    }

    #[test]
    fn starting_during_a_lock_waits_with_a_black_picture() {
        let mut c = capture(Script {
            starts: [Err(E_ACCESSDENIED), Err(E_ACCESSDENIED), Ok(())].into(),
            frames: [Ok(Some(100))].into(),
        })
        .unwrap();
        let waiting = c.next_frame().unwrap();
        assert_eq!((waiting.width, waiting.height), PLACEHOLDER_SIZE);
        assert_eq!(&waiting.data[..4], &[0, 0, 0, 0xff]);
        assert_eq!(waiting.data.len(), waiting.expected_len());
        assert_eq!(shown(&mut c), 100);
    }

    #[test]
    fn an_unchanged_screen_keeps_showing_the_last_picture() {
        let mut c = capture(Script {
            frames: [Ok(Some(100)), Ok(None), Ok(None)].into(),
            ..Script::default()
        })
        .unwrap();
        assert_eq!(shown(&mut c), 100);
        assert_eq!(shown(&mut c), 100);
        assert_eq!(shown(&mut c), 100);
    }

    #[test]
    fn repeated_losses_right_after_restarting_keep_it_going() {
        let mut c = capture(Script {
            frames: [
                Ok(Some(100)),
                Err(DXGI_ERROR_ACCESS_LOST),
                Err(DXGI_ERROR_ACCESS_LOST),
                Err(DXGI_ERROR_DEVICE_REMOVED),
                Ok(Some(70)),
            ]
            .into(),
            ..Script::default()
        })
        .unwrap();
        assert_eq!(shown(&mut c), 100);
        assert_eq!(shown(&mut c), 70);
    }

    #[test]
    fn dimming_keeps_the_picture_opaque() {
        let dark = dimmed(&picture(250));
        assert_eq!(dark.data, [100, 100, 100, 0xff]);
    }

    #[test]
    fn all_the_lock_and_display_change_errors_count_as_temporary() {
        for code in [
            E_ACCESSDENIED,
            DXGI_ERROR_ACCESS_LOST,
            DXGI_ERROR_ACCESS_DENIED,
            DXGI_ERROR_DEVICE_REMOVED,
            DXGI_ERROR_DEVICE_RESET,
            DXGI_ERROR_SESSION_DISCONNECTED,
            DXGI_ERROR_NOT_CURRENTLY_AVAILABLE,
            DXGI_ERROR_MODE_CHANGE_IN_PROGRESS,
        ] {
            assert!(is_temporary(code), "{code:#x}");
        }
        assert!(!is_temporary(E_NOTIMPL));
    }
}
