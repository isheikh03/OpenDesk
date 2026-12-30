//! Screen capture abstraction.
//!
//! `ScreenCapturer` is implemented once per OS behind `#[cfg(target_os)]`.
//! Callers use [`create_capturer`] and never name a concrete type.

pub use opendesk_input::DesktopRegion;

/// Pixel layout of `Frame::data`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PixelFormat {
    /// 4 bytes per pixel, B,G,R,A order (native for X11 and DXGI).
    Bgra8 = 0,
    /// 4 bytes per pixel, R,G,B,A order (what `pixels` wants for display).
    Rgba8 = 1,
}

impl PixelFormat {
    pub fn bytes_per_pixel(self) -> usize {
        match self {
            PixelFormat::Bgra8 | PixelFormat::Rgba8 => 4,
        }
    }

    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(PixelFormat::Bgra8),
            1 => Some(PixelFormat::Rgba8),
            _ => None,
        }
    }
}

/// One captured screen image, tightly packed (stride == width * bpp).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub data: Vec<u8>,
}

impl Frame {
    /// Expected `data.len()` for this frame's dimensions and format.
    pub fn expected_len(&self) -> usize {
        self.width as usize * self.height as usize * self.format.bytes_per_pixel()
    }
}

pub trait ScreenCapturer {
    /// Block until the next frame is available and return it.
    ///
    /// Backends that only produce frames on screen damage repeat the last
    /// frame about once a second, so a static screen never blocks forever and
    /// the caller still notices a dropped connection.
    fn next_frame(&mut self) -> anyhow::Result<Frame>;

    /// Where the frames sit on the desktop, if they show only part of it. Input
    /// injection needs this to aim the pointer. `None` means the whole desktop.
    fn desktop_region(&self) -> Option<DesktopRegion> {
        None
    }
}

/// Copy `h` rows of 4-byte pixels into a tightly packed, opaque BGRA frame.
/// `rgb_order` says the source is R,G,B,x rather than B,G,R,x. Returns `None`
/// if `src` is too short for the given dimensions and stride.
pub(crate) fn pack_bgra(
    src: &[u8],
    width: u32,
    height: u32,
    stride: usize,
    rgb_order: bool,
) -> Option<Frame> {
    let row_len = width as usize * 4;
    let rows = height as usize;
    if width == 0 || height == 0 || stride < row_len {
        return None;
    }
    if src.len() < stride.checked_mul(rows - 1)?.checked_add(row_len)? {
        return None;
    }
    let mut data = Vec::with_capacity(row_len * rows);
    for row in src.chunks(stride).take(rows) {
        data.extend_from_slice(&row[..row_len]);
    }
    for px in data.as_chunks_mut::<4>().0 {
        if rgb_order {
            px.swap(0, 2);
        }
        px[3] = 0xff;
    }
    Some(Frame {
        width,
        height,
        format: PixelFormat::Bgra8,
        data,
    })
}

#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(target_os = "windows", test))]
mod recovery;
#[cfg(target_os = "windows")]
mod windows;

/// Return the capturer for the current OS.
pub fn create_capturer() -> anyhow::Result<Box<dyn ScreenCapturer>> {
    #[cfg(target_os = "linux")]
    {
        linux::create()
    }
    #[cfg(target_os = "windows")]
    {
        Ok(Box::new(windows::WindowsCapturer::new()?))
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        anyhow::bail!("screen capture is not supported on this OS yet")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_removes_stride_padding_and_forces_alpha() {
        // 1x2 image, stride 8: the second 4 bytes of each row are padding.
        let src = [1, 2, 3, 0, 99, 99, 99, 99, 5, 6, 7, 0, 99, 99, 99, 99];
        let f = pack_bgra(&src, 1, 2, 8, false).unwrap();
        assert_eq!(f.data, [1, 2, 3, 0xff, 5, 6, 7, 0xff]);
        assert_eq!(f.data.len(), f.expected_len());
    }

    #[test]
    fn pack_swaps_rgb_order() {
        let f = pack_bgra(&[10, 20, 30, 40], 1, 1, 4, true).unwrap();
        assert_eq!(f.data, [30, 20, 10, 0xff]);
    }

    #[test]
    fn pack_allows_last_row_without_padding() {
        // Some producers do not pad the final row.
        let src = [1, 2, 3, 4, 99, 99, 99, 99, 5, 6, 7, 8];
        assert!(pack_bgra(&src, 1, 2, 8, false).is_some());
    }

    #[test]
    fn pack_rejects_bad_input() {
        assert!(pack_bgra(&[0; 7], 2, 1, 8, false).is_none());
        assert!(pack_bgra(&[0; 8], 2, 1, 4, false).is_none());
        assert!(pack_bgra(&[], 0, 0, 0, false).is_none());
    }
}
