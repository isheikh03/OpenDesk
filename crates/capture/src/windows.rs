//! Windows capture through DXGI Desktop Duplication on the primary monitor.
//!
//! The primary monitor isn't always on the default graphics adapter. On laptops with
//! two GPUs, the screen often belongs to the other one, so the adapter is found by
//! looking for the monitor, and the Direct3D device is created on that adapter.
//!
//! Each frame is copied from the GPU into a CPU-readable staging texture. Interruptions
//! are handled in `recovery`.

use std::mem::zeroed;
use std::time::Duration;

use anyhow::Context;
use windows::core::Interface;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Resource, ID3D11Texture2D,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_FLAG, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ,
    D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput, IDXGIOutput1,
    IDXGIOutputDuplication, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};
use windows::Win32::System::Power::{
    SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
};

use crate::recovery::{Acquired, CaptureError, Duplicator, RecoveringCapture};
use crate::{pack_bgra, Frame, ScreenCapturer};

/// DXGI only delivers changes, so repeat the last frame on a static screen.
const REPEAT_AFTER_MS: u32 = 1000;
/// How often to retry while capture is unavailable.
const RETRY_INTERVAL: Duration = Duration::from_millis(500);

/// The system's code for an error, wherever it came from.
fn capture_error(error: anyhow::Error) -> CaptureError {
    let code = error
        .downcast_ref::<windows::core::Error>()
        .map_or(0, |e| e.code().0 as u32);
    CaptureError { code, error }
}

/// The adapter and output of the primary monitor, which Windows always places at the
/// desktop's origin. Failing that, any monitor that's part of the desktop.
fn find_primary_output() -> anyhow::Result<(IDXGIAdapter1, IDXGIOutput)> {
    // SAFETY: plain COM calls on valid interfaces.
    unsafe {
        let factory: IDXGIFactory1 =
            CreateDXGIFactory1().context("cannot start DirectX Graphics Infrastructure")?;
        let mut fallback = None;
        let mut adapter_index = 0;
        while let Ok(adapter) = factory.EnumAdapters1(adapter_index) {
            adapter_index += 1;
            let mut output_index = 0;
            while let Ok(output) = adapter.EnumOutputs(output_index) {
                output_index += 1;
                let desc = output.GetDesc()?;
                if !desc.AttachedToDesktop.as_bool() {
                    continue;
                }
                if desc.DesktopCoordinates.left == 0 && desc.DesktopCoordinates.top == 0 {
                    return Ok((adapter, output));
                }
                fallback.get_or_insert((adapter.clone(), output));
            }
        }
        fallback.context("no display was found")
    }
}

/// A running duplication session and everything it needs. It's all rebuilt from nothing
/// after an interruption, as the monitor, its size or even the adapter may have changed.
struct Running {
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    staging: ID3D11Texture2D,
    width: u32,
    height: u32,
}

impl Running {
    fn start() -> anyhow::Result<Self> {
        let (adapter, output) = find_primary_output()?;
        let output: IDXGIOutput1 = output.cast()?;
        let mut device: Option<ID3D11Device> = None;
        let mut context = None;
        // SAFETY: plain COM calls on valid interfaces; every out-pointer refers to a
        // live local.
        unsafe {
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_FLAG(0),
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .context("cannot create a Direct3D 11 device")?;
            let device = device.context("no Direct3D device")?;
            let duplication = output
                .DuplicateOutput(&device)
                .context("cannot start desktop duplication")?;
            let mode = duplication.GetDesc().ModeDesc;

            let desc = D3D11_TEXTURE2D_DESC {
                Width: mode.Width,
                Height: mode.Height,
                MipLevels: 1,
                ArraySize: 1,
                // Desktop duplication always delivers this format.
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                ..zeroed()
            };
            let mut staging = None;
            device.CreateTexture2D(&desc, None, Some(&mut staging))?;
            Ok(Self {
                context: context.context("no Direct3D device context")?,
                duplication,
                staging: staging.context("CreateTexture2D returned no texture")?,
                width: mode.Width,
                height: mode.Height,
            })
        }
    }

    /// Copy the acquired desktop image out of the GPU.
    fn read_frame(&self, desktop: &ID3D11Resource) -> anyhow::Result<Frame> {
        // SAFETY: `map` stays valid until Unmap, and the stride and height it
        // describes bound the slice taken from `pData`.
        unsafe {
            let staging: ID3D11Resource = self.staging.cast()?;
            self.context.CopyResource(&staging, desktop);
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
            let stride = map.RowPitch as usize;
            let bytes =
                std::slice::from_raw_parts(map.pData as *const u8, stride * self.height as usize);
            let frame = pack_bgra(bytes, self.width, self.height, stride, false);
            self.context.Unmap(&staging, 0);
            frame.context("DXGI returned a short frame")
        }
    }

    fn acquire(&self) -> Acquired {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        // SAFETY: the out-pointers refer to live locals.
        let acquired = unsafe {
            self.duplication
                .AcquireNextFrame(REPEAT_AFTER_MS, &mut info, &mut resource)
        };
        match acquired {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Acquired::NoChange,
            Err(e) => {
                return Acquired::Lost(capture_error(
                    anyhow::Error::new(e).context("desktop duplication failed"),
                ))
            }
        }
        let frame = resource
            .context("DXGI returned no desktop image")
            .and_then(|resource| Ok(resource.cast::<ID3D11Resource>()?))
            .and_then(|desktop| self.read_frame(&desktop));
        // SAFETY: pairs with the successful AcquireNextFrame above.
        let released = unsafe { self.duplication.ReleaseFrame() };
        match (frame, released) {
            (Ok(frame), Ok(())) => Acquired::Frame(frame),
            (Err(error), _) => Acquired::Lost(capture_error(error)),
            (_, Err(e)) => Acquired::Lost(capture_error(e.into())),
        }
    }
}

#[derive(Default)]
struct Dxgi {
    running: Option<Running>,
}

impl Duplicator for Dxgi {
    fn start(&mut self) -> Result<(), CaptureError> {
        self.running = None;
        self.running = Some(Running::start().map_err(capture_error)?);
        Ok(())
    }

    fn acquire(&mut self) -> Acquired {
        match &self.running {
            Some(running) => running.acquire(),
            None => Acquired::NoChange,
        }
    }
}

pub struct WindowsCapturer {
    capture: RecoveringCapture<Dxgi>,
}

impl WindowsCapturer {
    pub fn new() -> anyhow::Result<Self> {
        let capture = RecoveringCapture::new(Dxgi::default(), RETRY_INTERVAL)?;
        // Don't let an idle timer turn off the screen, lock it or put the computer to
        // sleep during a session. This applies until the same thread clears it.
        // SAFETY: only sets a flag for this thread.
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED);
        }
        Ok(Self { capture })
    }
}

impl Drop for WindowsCapturer {
    fn drop(&mut self) {
        // SAFETY: only clears this thread's flag.
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS);
        }
    }
}

impl ScreenCapturer for WindowsCapturer {
    fn next_frame(&mut self) -> anyhow::Result<Frame> {
        self.capture.next_frame()
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::Foundation::E_ACCESSDENIED;

    use super::*;

    #[test]
    fn the_code_survives_the_added_context() {
        // Recovery from a lock depends on seeing this code.
        let denied = || -> windows::core::Result<()> { Err(E_ACCESSDENIED.into()) };
        let error = denied()
            .context("cannot start desktop duplication")
            .unwrap_err();
        assert_eq!(capture_error(error).code, 0x8007_0005);
        let plain = || -> anyhow::Result<()> { Ok(denied()?) };
        assert_eq!(capture_error(plain().unwrap_err()).code, 0x8007_0005);
    }
}
