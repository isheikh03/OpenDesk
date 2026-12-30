//! Linux capture. X11 can't read a Wayland desktop (and Wayland compositors
//! deliberately don't let clients read the screen directly), so each session
//! type gets its own backend.

mod portal;
mod x11;

use crate::ScreenCapturer;

pub fn create() -> anyhow::Result<Box<dyn ScreenCapturer>> {
    if is_wayland(
        std::env::var_os("WAYLAND_DISPLAY").is_some(),
        std::env::var("XDG_SESSION_TYPE").ok().as_deref(),
    ) {
        Ok(Box::new(portal::PortalCapturer::new()?))
    } else {
        Ok(Box::new(x11::X11Capturer::new()?))
    }
}

fn is_wayland(wayland_display: bool, session_type: Option<&str>) -> bool {
    wayland_display || session_type == Some("wayland")
}

#[cfg(test)]
mod tests {
    use super::is_wayland;

    #[test]
    fn picks_backend_from_session() {
        assert!(is_wayland(true, None));
        assert!(is_wayland(true, Some("x11")));
        assert!(is_wayland(false, Some("wayland")));
        assert!(!is_wayland(false, Some("x11")));
        assert!(!is_wayland(false, None));
    }
}
