//! Map a pixel in the remote frame to an absolute position on the desktop.
//!
//! An absolute pointer device spans the whole desktop, which may be several
//! monitors, while the frame shows just one of them, usually at a different
//! scale. For example, a 1920x1200 panel at 125% is a 1536x960 region of the
//! desktop. Axis values are what uinput and `SendInput` both consume.

/// Largest axis value; axes run 0..=AXIS_MAX across the desktop.
pub const AXIS_MAX: i32 = 65535;
const AXIS_STEPS: f64 = AXIS_MAX as f64 + 1.0;

/// Where the captured image sits on the desktop, in desktop units (logical
/// pixels on a scaled Wayland desktop).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DesktopRegion {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub desktop_width: u32,
    pub desktop_height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PointerMap {
    frame_width: u32,
    frame_height: u32,
    region: Option<DesktopRegion>,
}

impl PointerMap {
    /// `region` of `None` means the frame shows the entire desktop.
    pub fn new(frame_width: u32, frame_height: u32, region: Option<DesktopRegion>) -> Self {
        Self {
            frame_width,
            frame_height,
            region,
        }
    }

    /// Convert a frame pixel to axis values. Out-of-range input (it comes from
    /// the network) is clamped to the frame, so it can't reach another monitor.
    pub fn to_axes(&self, x: i32, y: i32) -> (i32, i32) {
        let (rx, ry, rw, rh, dw, dh) = match self.region {
            Some(r) => (
                f64::from(r.x),
                f64::from(r.y),
                f64::from(r.width),
                f64::from(r.height),
                f64::from(r.desktop_width),
                f64::from(r.desktop_height),
            ),
            None => {
                let (w, h) = (f64::from(self.frame_width), f64::from(self.frame_height));
                (0.0, 0.0, w, h, w, h)
            }
        };
        (
            to_axis(x, self.frame_width, rx, rw, dw),
            to_axis(y, self.frame_height, ry, rh, dh),
        )
    }
}

fn to_axis(pixel: i32, frame_size: u32, region_start: f64, region_size: f64, desktop: f64) -> i32 {
    let max_pixel = i64::from(frame_size) - 1;
    let pixel = i64::from(pixel).clamp(0, max_pixel.max(0)) as f64;
    // Aim for the centre of the pixel, so rounding on the far side lands on it.
    let on_desktop = region_start + (pixel + 0.5) / f64::from(frame_size) * region_size;
    ((on_desktop / desktop * AXIS_STEPS) as i32).clamp(0, AXIS_MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What an OS does with an axis value: scale it back to a desktop position.
    fn to_desktop(axis: i32, desktop: u32) -> f64 {
        f64::from(axis) / AXIS_STEPS * f64::from(desktop)
    }

    // A real two-monitor layout: a 1920x1200 panel at 125% (1536x960 logical),
    // with a 1920x1080 monitor at 100% to its right.
    const LAPTOP_PANEL: DesktopRegion = DesktopRegion {
        x: 0,
        y: 0,
        width: 1536,
        height: 960,
        desktop_width: 3456,
        desktop_height: 1080,
    };
    const EXTERNAL: DesktopRegion = DesktopRegion {
        x: 1536,
        y: 0,
        width: 1920,
        height: 1080,
        desktop_width: 3456,
        desktop_height: 1080,
    };

    #[test]
    fn whole_desktop_hits_every_pixel_exactly() {
        let map = PointerMap::new(1920, 1080, None);
        for x in 0..1920 {
            let (ax, _) = map.to_axes(x, 0);
            assert_eq!(to_desktop(ax, 1920) as i32, x);
        }
        for y in 0..1080 {
            let (_, ay) = map.to_axes(0, y);
            assert_eq!(to_desktop(ay, 1080) as i32, y);
        }
    }

    #[test]
    fn scaled_panel_stays_in_its_own_region() {
        let map = PointerMap::new(1920, 1200, Some(LAPTOP_PANEL));
        // The frame's far corner must be the panel's far corner on the desktop,
        // not the far corner of the whole desktop.
        let (ax, ay) = map.to_axes(1919, 1199);
        assert!((to_desktop(ax, 3456) - 1536.0).abs() < 1.0);
        assert!((to_desktop(ay, 1080) - 960.0).abs() < 1.0);
        // The frame's centre is the panel's centre.
        let (ax, ay) = map.to_axes(960, 600);
        assert!((to_desktop(ax, 3456) - 768.0).abs() < 1.0);
        assert!((to_desktop(ay, 1080) - 480.0).abs() < 1.0);
    }

    #[test]
    fn second_monitor_is_offset() {
        let map = PointerMap::new(1920, 1080, Some(EXTERNAL));
        let (ax, _) = map.to_axes(0, 0);
        assert!((to_desktop(ax, 3456) - 1536.0).abs() < 1.0);
        let (ax, ay) = map.to_axes(1919, 1079);
        assert!((to_desktop(ax, 3456) - 3456.0).abs() < 1.0);
        assert!((to_desktop(ay, 1080) - 1080.0).abs() < 1.0);
    }

    #[test]
    fn out_of_range_input_stays_on_the_captured_monitor() {
        let map = PointerMap::new(1920, 1200, Some(LAPTOP_PANEL));
        assert_eq!(map.to_axes(i32::MAX, i32::MAX), map.to_axes(1919, 1199));
        assert_eq!(map.to_axes(i32::MIN, i32::MIN), map.to_axes(0, 0));
        // And never leaves the axis range, whatever the region claims.
        let map = PointerMap::new(
            10,
            10,
            Some(DesktopRegion {
                x: 5000,
                ..EXTERNAL
            }),
        );
        let (ax, ay) = map.to_axes(9, 9);
        assert!((0..=AXIS_MAX).contains(&ax) && (0..=AXIS_MAX).contains(&ay));
    }
}
