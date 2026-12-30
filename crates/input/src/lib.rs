//! Input injection abstraction.
//!
//! Coordinates travel in two forms. On the wire, `MouseMove` is in pixels of
//! the *remote frame*: the viewer scales from its window to the frame before
//! sending. The agent then converts to desktop-wide axis values with
//! [`PointerMap`], and that is what [`InputInjector::inject`] receives.

pub mod keys;
mod pointer;
mod tracker;

pub use pointer::{DesktopRegion, PointerMap, AXIS_MAX};
pub use tracker::PressTracker;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum MouseButton {
    Left = 0,
    Right = 1,
    Middle = 2,
    Back = 3,
    Forward = 4,
}

impl MouseButton {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(MouseButton::Left),
            1 => Some(MouseButton::Right),
            2 => Some(MouseButton::Middle),
            3 => Some(MouseButton::Back),
            4 => Some(MouseButton::Forward),
            _ => None,
        }
    }
}

/// Scroll units per wheel notch, as used by both Linux hi-res wheels and
/// Windows' `WHEEL_DELTA`.
pub const SCROLL_NOTCH: i32 = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputEvent {
    MouseMove {
        x: i32,
        y: i32,
    },
    MouseButton {
        button: MouseButton,
        pressed: bool,
    },
    /// In 1/[`SCROLL_NOTCH`]ths of a notch. Positive is right and up.
    Scroll {
        dx: i32,
        dy: i32,
    },
    /// `code` is a platform-neutral key code, one of [`keys::ALL_KEYS`].
    Key {
        code: u32,
        pressed: bool,
    },
}

pub trait InputInjector: Send {
    /// Inject one event. `MouseMove` is in axis units, 0..=[`AXIS_MAX`], over
    /// the whole desktop (see the module docs).
    fn inject(&mut self, e: InputEvent) -> anyhow::Result<()>;
}

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "windows")]
mod windows;

/// Return the injector for the current OS.
pub fn create_injector() -> anyhow::Result<Box<dyn InputInjector>> {
    #[cfg(target_os = "linux")]
    {
        Ok(Box::new(linux::LinuxInjector::new()?))
    }
    #[cfg(target_os = "windows")]
    {
        Ok(Box::new(windows::WindowsInjector))
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        anyhow::bail!("input injection is not supported on this OS yet")
    }
}
