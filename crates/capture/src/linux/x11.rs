//! X11 capture with core `GetImage` on the root window. Uses the pure-Rust
//! x11rb connection, so it needs no libxcb development packages. The cursor is
//! not part of the root window image and is not drawn.

use anyhow::{bail, Context};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{ConnectionExt, ImageFormat, ImageOrder, Window};
use x11rb::rust_connection::RustConnection;

use crate::{pack_bgra, Frame, ScreenCapturer};

pub struct X11Capturer {
    conn: RustConnection,
    root: Window,
}

impl X11Capturer {
    pub fn new() -> anyhow::Result<Self> {
        let (conn, screen_num) = x11rb::connect(None).context("cannot connect to X server")?;
        let setup = conn.setup();
        let screen = &setup.roots[screen_num];

        let bpp = setup
            .pixmap_formats
            .iter()
            .find(|f| f.depth == screen.root_depth)
            .map(|f| f.bits_per_pixel);
        let visual = screen
            .allowed_depths
            .iter()
            .flat_map(|d| &d.visuals)
            .find(|v| v.visual_id == screen.root_visual);
        let is_bgrx = bpp == Some(32)
            && setup.image_byte_order == ImageOrder::LSB_FIRST
            && visual.is_some_and(|v| v.red_mask == 0xff0000 && v.blue_mask == 0xff);
        if !is_bgrx {
            bail!(
                "unsupported X11 pixel layout (depth {}, {bpp:?} bits per pixel); need 32-bit BGRx",
                screen.root_depth
            );
        }

        let root = screen.root;
        Ok(Self { conn, root })
    }
}

impl ScreenCapturer for X11Capturer {
    fn next_frame(&mut self) -> anyhow::Result<Frame> {
        // Queried per frame so a resolution change is picked up.
        let geo = self.conn.get_geometry(self.root)?.reply()?;
        let (w, h) = (geo.width, geo.height);
        let image = self
            .conn
            .get_image(ImageFormat::Z_PIXMAP, self.root, 0, 0, w, h, !0)?
            .reply()
            .context("X11 GetImage failed")?;
        pack_bgra(&image.data, w.into(), h.into(), w as usize * 4, false)
            .context("X11 returned a short image")
    }
}
