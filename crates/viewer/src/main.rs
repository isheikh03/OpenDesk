//! opendesk-viewer: client side. Receive frames -> decode -> display in a window;
//! capture local mouse and keyboard -> send them to the agent.

use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context};
use clap::Parser;
use opendesk_input::{InputEvent, PressTracker};
use opendesk_session::client::{
    copy_as_rgba, scroll_units, spawn_receiver, to_protocol_button, window_to_remote, ClientEvent,
    Decoded, Latest, Stats,
};
use opendesk_session::keymap;
use opendesk_transport::{
    connect_viewer, encode_frame_shown, encode_hello, encode_input, machine_fingerprint, Incoming,
    SignalingConfig, TcpTransport, Transport, DEFAULT_STUN_SERVER, UNKNOWN_FINGERPRINT,
};
use pixels::{Pixels, ScalingMode, SurfaceTexture};
use winit::application::ApplicationHandler;
use winit::dpi::PhysicalSize;
use winit::event::{ElementState, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::PhysicalKey;
use winit::window::{Window, WindowId};

/// An input send stuck this long means the agent has gone.
const INPUT_WRITE_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Parser)]
#[command(version, about = "View the screen of a machine running opendesk-agent")]
struct Args {
    /// Connect directly over TCP to the agent at this IP:PORT.
    #[arg(
        long,
        required_unless_present = "signaling",
        conflicts_with = "signaling"
    )]
    connect: Option<String>,

    /// Connect through this signaling server (wss://host) instead, using WebRTC.
    #[arg(long, requires = "code")]
    signaling: Option<String>,

    /// Session code the agent registered with the signaling server.
    #[arg(long, requires = "signaling")]
    code: Option<String>,

    /// STUN server for finding a path across networks. Can be repeated.
    #[arg(long = "stun", default_value = DEFAULT_STUN_SERVER, conflicts_with = "no_stun")]
    stun: Vec<String>,

    /// Don't use a STUN server: only addresses this machine already has will work.
    #[arg(long)]
    no_stun: bool,
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();

    let (transport, salt) = connect(&args)?;
    let fingerprint = machine_fingerprint(&salt).unwrap_or(UNKNOWN_FINGERPRINT);
    transport.send(&encode_hello(&fingerprint))?;

    let event_loop = EventLoop::<ClientEvent>::with_user_event().build()?;
    // Leave through the event loop on Ctrl+C, so the agent gets told.
    let interrupt_proxy = event_loop.create_proxy();
    ctrlc::set_handler(move || {
        let _ = interrupt_proxy.send_event(ClientEvent::Closed("interrupted".to_string()));
    })
    .context("cannot set up the Ctrl+C handler")?;

    let latest = Latest::default();
    let proxy = event_loop.create_proxy();
    spawn_receiver(transport.clone(), latest.clone(), move |event| {
        proxy.send_event(event).is_ok()
    });

    let mut app = App {
        latest,
        window: None,
        pixels: None,
        buffer_size: (0, 0),
        transport: transport.clone(),
        remote_size: None,
        held: PressTracker::default(),
        stats: Stats::default(),
        result: Ok(()),
    };
    event_loop.run_app(&mut app)?;
    // Tells the agent right away, instead of it waiting for a timeout.
    transport.close();
    app.result
}

/// Connect over whichever transport was chosen. Returns the connection and the
/// salt for machine fingerprints, which both ends share.
fn connect(args: &Args) -> anyhow::Result<(Arc<dyn Transport>, String)> {
    if let (Some(url), Some(code)) = (&args.signaling, &args.code) {
        let config = SignalingConfig {
            url: url.clone(),
            code: code.clone(),
            ice_servers: if args.no_stun {
                Vec::new()
            } else {
                args.stun.clone()
            },
        };
        if config.is_insecure_remote() {
            eprintln!(
                "WARNING: {url} isn't encrypted, so the session code can be read on the \
                 network. Use wss:// for anything but local testing."
            );
        }
        let transport = connect_viewer(&config, &|status| println!("{status}"))?;
        println!("connected (encrypted peer-to-peer)");
        return Ok((Arc::new(transport), code.clone()));
    }

    let address = args.connect.as_deref().context("no address given")?;
    let stream =
        TcpStream::connect(address).with_context(|| format!("cannot connect to {address}"))?;
    println!("connected to {address}");
    let transport = TcpTransport::new(stream, Incoming::Video, INPUT_WRITE_TIMEOUT)?;
    Ok((Arc::new(transport), String::new()))
}

struct App {
    latest: Latest,
    window: Option<Arc<Window>>,
    pixels: Option<Pixels<'static>>,
    buffer_size: (u32, u32),
    transport: Arc<dyn Transport>,
    /// Size of the remote screen. Unknown (and input disabled) until the first frame.
    remote_size: Option<(u32, u32)>,
    held: PressTracker,
    stats: Stats,
    result: anyhow::Result<()>,
}

impl App {
    fn create_window(&mut self, event_loop: &ActiveEventLoop) -> anyhow::Result<()> {
        let attrs = Window::default_attributes()
            .with_title("OpenDesk Viewer")
            .with_inner_size(PhysicalSize::new(640, 480));
        let window = Arc::new(event_loop.create_window(attrs)?);
        let size = window.inner_size();
        let surface = SurfaceTexture::new(size.width.max(1), size.height.max(1), window.clone());
        let mut pixels = Pixels::new(640, 480, surface)?;
        // Keep the aspect ratio and scale both up and down, so a window smaller
        // than the remote screen shows all of it instead of cropping.
        pixels.set_scaling_mode(ScalingMode::Fill);
        window.request_redraw();
        self.buffer_size = (640, 480);
        self.pixels = Some(pixels);
        self.window = Some(window);
        Ok(())
    }

    fn redraw(&mut self) -> anyhow::Result<()> {
        let (Some(pixels), Some(window)) = (&mut self.pixels, &self.window) else {
            return Ok(());
        };
        let decoded = self.latest.lock().unwrap().take();
        if let Some(Decoded { frame, .. }) = &decoded {
            let size = (frame.width, frame.height);
            if size != self.buffer_size {
                pixels
                    .resize_buffer(size.0, size.1)
                    .map_err(|e| anyhow!("remote size {}x{}: {e}", size.0, size.1))?;
                // The compositor may give us less than this if it won't fit.
                let _ = window.request_inner_size(PhysicalSize::new(size.0, size.1));
                self.buffer_size = size;
            }
            self.remote_size = Some(size);
            copy_as_rgba(frame, pixels.frame_mut());
        }
        pixels.render()?;

        // Measured once the frame is submitted for display.
        if let Some(decoded) = decoded {
            self.transport
                .send(&encode_frame_shown(decoded.capture_us))?;
            self.stats.record(decoded.decode_time, decoded.latency_us);
            if let Some(report) = self.stats.report_if_due(self.buffer_size) {
                println!("{report}");
            }
        }
        Ok(())
    }

    /// Send an event to the agent. Nothing goes out before the first frame, as
    /// the user can't see what they would be acting on.
    fn send_input(&mut self, event_loop: &ActiveEventLoop, event: InputEvent) {
        if self.remote_size.is_none() {
            return;
        }
        self.held.record(&event);
        if let Err(e) = self.transport.send(&encode_input(&event)) {
            println!("connection closed: {e}");
            event_loop.exit();
        }
    }

    /// Keys held when the window loses focus (think Alt+Tab) will never report
    /// their release here, so release them now or they'd stay stuck on the host.
    fn release_held(&mut self, event_loop: &ActiveEventLoop) {
        for release in self.held.release_all() {
            self.send_input(event_loop, release);
        }
    }

    fn window_size(&self) -> Option<(u32, u32)> {
        let size = self.window.as_ref()?.inner_size();
        Some((size.width, size.height))
    }

    fn fail(&mut self, event_loop: &ActiveEventLoop, error: anyhow::Error) {
        self.result = Err(error);
        event_loop.exit();
    }
}

impl ApplicationHandler<ClientEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_none() {
            if let Err(e) = self.create_window(event_loop) {
                self.fail(event_loop, e);
            }
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: ClientEvent) {
        match event {
            // This tool never asks for clipboard sharing, but a host could still send it.
            ClientEvent::Clipboard(_) => {}
            ClientEvent::Chat(_) | ClientEvent::File(_) => {}
            ClientEvent::FrameReady => {
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            ClientEvent::Closed(reason) => {
                println!("connection closed: {reason}");
                event_loop.exit();
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) if size.width > 0 && size.height > 0 => {
                if let Some(pixels) = &mut self.pixels {
                    if let Err(e) = pixels.resize_surface(size.width, size.height) {
                        self.fail(event_loop, e.into());
                    }
                }
            }
            WindowEvent::RedrawRequested => {
                if let Err(e) = self.redraw() {
                    self.fail(event_loop, e);
                }
            }
            WindowEvent::Focused(false) => self.release_held(event_loop),
            WindowEvent::CursorMoved { position, .. } => {
                if let (Some(window), Some(remote)) = (self.window_size(), self.remote_size) {
                    let (x, y) = window_to_remote((position.x, position.y), window, remote);
                    self.send_input(event_loop, InputEvent::MouseMove { x, y });
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if let Some(button) = to_protocol_button(button) {
                    let pressed = state == ElementState::Pressed;
                    self.send_input(event_loop, InputEvent::MouseButton { button, pressed });
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let (dx, dy) = scroll_units(delta);
                if dx != 0 || dy != 0 {
                    self.send_input(event_loop, InputEvent::Scroll { dx, dy });
                }
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: false,
                ..
            } if !event.repeat => {
                // The host's own key repeat takes over while a key is held.
                if let PhysicalKey::Code(key) = event.physical_key {
                    if let Some(code) = keymap::to_protocol(key) {
                        let pressed = event.state == ElementState::Pressed;
                        self.send_input(event_loop, InputEvent::Key { code, pressed });
                    }
                }
            }
            _ => {}
        }
    }
}
