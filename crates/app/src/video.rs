//! The remote screen as a GPU texture that egui can draw.

use egui_wgpu::RenderState;
use opendesk_capture::{Frame, PixelFormat};
use opendesk_session::client::copy_as_rgba;

pub struct VideoTexture {
    texture: wgpu::Texture,
    pub id: egui::TextureId,
    size: (u32, u32),
    /// Only needed for formats that aren't RGBA already.
    converted: Vec<u8>,
}

impl VideoTexture {
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    fn new(render_state: &RenderState, size: (u32, u32)) -> Self {
        let texture = render_state
            .device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("remote screen"),
                size: wgpu::Extent3d {
                    width: size.0,
                    height: size.1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                // Not an sRGB format: the pixels are drawn as they are, like the rest of
                // egui. The sRGB one decodes them, leaving the picture too dark.
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let id = render_state.renderer.write().register_native_texture(
            &render_state.device,
            &view,
            wgpu::FilterMode::Linear,
        );
        Self {
            texture,
            id,
            size,
            converted: Vec::new(),
        }
    }
}

/// Put a decoded frame in the texture, replacing the texture if the size changed.
pub fn upload(slot: &mut Option<VideoTexture>, render_state: &RenderState, frame: &Frame) {
    let size = (frame.width, frame.height);
    if slot.as_ref().map(VideoTexture::size) != Some(size) {
        if let Some(old) = slot.take() {
            render_state.renderer.write().free_texture(&old.id);
        }
        *slot = Some(VideoTexture::new(render_state, size));
    }
    let video = slot.as_mut().expect("just set");
    let pixels: &[u8] = match frame.format {
        PixelFormat::Rgba8 => &frame.data,
        PixelFormat::Bgra8 => {
            video.converted.resize(frame.data.len(), 0);
            copy_as_rgba(frame, &mut video.converted);
            &video.converted
        }
    };
    render_state.queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &video.texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        pixels,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(size.0 * 4),
            rows_per_image: Some(size.1),
        },
        wgpu::Extent3d {
            width: size.0,
            height: size.1,
            depth_or_array_layers: 1,
        },
    );
}
