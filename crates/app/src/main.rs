//! OpenDesk: control another computer on your network using its ID and passcode.
//!
//! One window and one event loop. winit's raw events go both to egui, for the
//! interface, and to the session, which needs real physical keys. Decoded video goes
//! straight into a GPU texture that egui draws.

#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod client_service;
mod config;
mod desktop;
mod file_manager;
mod firewall;
mod host_service;
mod recent;
mod ui;
mod video;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use client_service::{ClientPhase, ClientShared};
use config::{Config, LoadError};
use egui_wgpu::winit::Painter;
use egui_wgpu::{RendererOptions, WgpuConfiguration};
use file_manager::FileManager;
use firewall::Firewall;
use host_service::{HostPhase, HostShared};
use opendesk_input::{InputEvent, PressTracker};
use opendesk_session::chat::Chat;
use opendesk_session::client::{
    scroll_units, spawn_receiver, to_protocol_button, window_to_remote, ClientEvent, Latest, Stats,
    ViewerStats,
};
use opendesk_session::clipboard::ClipboardSync;
use opendesk_session::files::{default_save_dir, FileTransfers};
use opendesk_session::keymap;
use opendesk_transport::{encode_frame_shown, encode_input, Transport};
use recent::RecentList;
use video::VideoTexture;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::PhysicalKey;
use winit::window::{Fullscreen, UserAttentionType, Window, WindowId};

const VIEWER_STATS_EVERY: Duration = Duration::from_secs(1);

/// A connection to another computer, while it's on screen here.
pub struct Session {
    transport: Arc<dyn Transport>,
    /// Keeps the clipboard in step for as long as the session is on screen.
    _clipboard: Arc<ClipboardSync>,
    /// Local copies only go to the other computer while this window has focus, so
    /// copying something in another app doesn't send it.
    window_focused: Arc<AtomicBool>,
    /// When the session began, for showing how long it's been connected.
    pub started: Instant,
    pub chat: Arc<Chat>,
    pub files: Arc<FileTransfers>,
    /// Show the two computers' folders in place of the picture.
    pub files_open: bool,
    pub file_manager: FileManager,
    pub host_name: String,
    pub chat_open: bool,
    pub chat_draft: String,
    /// Put the cursor in the chat box on the next draw.
    pub focus_chat: bool,
    /// Whether keys were going to the chat box, as of the last draw.
    was_typing_in_chat: bool,
    latest: Latest,
    ended: Arc<Mutex<Option<String>>>,
    video: Option<VideoTexture>,
    /// Stamp of the frame just uploaded, confirmed once it has been drawn.
    to_confirm: Option<(u64, Duration, u32)>,
    stats: Stats,
    pub last_stats: Option<ViewerStats>,
    held: PressTracker,
    /// Where the video may be drawn, in physical pixels, from the last layout.
    pub video_area: Option<egui::Rect>,
    pointer_inside: bool,
}

/// What's on screen besides a session.
pub struct Form {
    pub id: String,
    pub passcode: String,
    pub allow_control: bool,
    pub share_clipboard: bool,
    pub share_files: bool,
    pub saw_incoming: bool,
    /// `None` until the configuration has loaded.
    pub recent: Option<RecentList>,
    /// The recent entry being renamed: its ID and the text so far.
    pub renaming: Option<(String, String)>,
    /// Move the cursor to the passcode box on the next draw.
    pub focus_passcode: bool,
    /// Why the recent list couldn't be saved, if it couldn't.
    pub recent_error: Option<String>,
    /// The chat message being written while this computer is shared.
    pub chat_draft: String,
}

/// Actions the interface asks for, carried out once drawing is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiAction {
    ToggleFullscreen,
    Disconnect,
}

struct Running {
    window: Arc<Window>,
    painter: Painter,
    egui_state: egui_winit::State,
}

struct App {
    egui: egui::Context,
    config: Result<Config, String>,
    host: Option<Arc<HostShared>>,
    firewall: Arc<Firewall>,
    client: Arc<ClientShared>,
    session: Option<Session>,
    form: Form,
    running: Option<Running>,
    next_repaint: Option<Instant>,
    /// For testing: close as if the window's close button were pressed, at this time.
    close_at: Option<Instant>,
}

/// Tell the person something has stopped the app. A Windows app has no console, so
/// without a message box a failure would look like nothing happening at all.
fn show_fatal_error(message: &str) {
    eprintln!("{message}");
    #[cfg(target_os = "windows")]
    {
        use windows::core::HSTRING;
        use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
        // SAFETY: passes two valid strings, which outlive the call, and no owner window.
        unsafe {
            MessageBoxW(
                None,
                &HSTRING::from(message),
                &HSTRING::from("OpenDesk"),
                MB_OK | MB_ICONERROR,
            );
        }
    }
}

fn main() {
    std::panic::set_hook(Box::new(|info| {
        show_fatal_error(&format!(
            "OpenDesk stopped because of an internal error:\n\n{info}"
        ));
    }));
    if let Err(e) = run() {
        show_fatal_error(&format!("OpenDesk couldn't start:\n\n{e:#}"));
        std::process::exit(1);
    }
}

fn run() -> anyhow::Result<()> {
    let event_loop = EventLoop::<()>::with_user_event().build()?;
    let egui = egui::Context::default();
    ui::apply_theme(&egui);

    // Any thread can ask for a redraw through egui.
    let repaint_proxy = event_loop.create_proxy();
    egui.set_request_repaint_callback(move |_| {
        let _ = repaint_proxy.send_event(());
    });

    let wake = |context: &egui::Context| -> Box<dyn Fn() + Send + Sync> {
        let context = context.clone();
        Box::new(move || context.request_repaint())
    };
    let config = config::load().map_err(|e| match e {
        LoadError::AlreadyRunning => {
            "OpenDesk is already running. Look for its window.".to_string()
        }
        LoadError::Other(e) => format!("OpenDesk couldn't start: {e:#}"),
    });
    let host = config.as_ref().ok().map(|config| {
        host_service::start(config.id.clone(), config.computer_name.clone(), wake(&egui))
    });
    let recent = config
        .as_ref()
        .ok()
        .map(|config| RecentList::load(&config.dir));
    let firewall = Firewall::start(wake(&egui));
    let client = ClientShared::new(wake(&egui));

    let mut app = App {
        egui,
        config,
        host,
        firewall,
        client,
        session: None,
        form: Form {
            id: String::new(),
            passcode: String::new(),
            allow_control: true,
            share_clipboard: true,
            share_files: true,
            saw_incoming: false,
            recent,
            renaming: None,
            focus_passcode: false,
            recent_error: None,
            chat_draft: String::new(),
        },
        running: None,
        next_repaint: None,
        close_at: std::env::var("OPENDESK_TEST_CLOSE_AFTER_MS")
            .ok()
            .and_then(|ms| ms.parse().ok())
            .map(|ms| Instant::now() + Duration::from_millis(ms)),
    };
    event_loop.run_app(&mut app)?;
    if let Some(session) = &app.session {
        session.files.discard_partial_files();
        session.transport.close();
    }
    if let Some(host) = &app.host {
        if let Some(files) = host.files() {
            files.discard_partial_files();
        }
        host.disconnect();
    }
    Ok(())
}

/// The icon for the title bar and the taskbar. Windows also has it in the program file,
/// and Linux desktops find it from the menu entry, but not every desktop looks there.
fn window_icon() -> Option<winit::window::Icon> {
    const ICON: &[u8] = include_bytes!("../../../packaging/icons/opendesk-256.png");
    let mut decoder = png::Decoder::new(std::io::Cursor::new(ICON));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
    let mut reader = decoder.read_info().ok()?;
    let mut rgba = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut rgba).ok()?;
    rgba.truncate(info.buffer_size());
    winit::window::Icon::from_rgba(rgba, info.width, info.height).ok()
}

/// Linux desktops match a window to its menu entry, and so to its icon, by this name.
#[cfg(target_os = "linux")]
fn with_app_id(attrs: winit::window::WindowAttributes) -> winit::window::WindowAttributes {
    use winit::platform::wayland::WindowAttributesExtWayland;
    use winit::platform::x11::WindowAttributesExtX11;
    let attrs = WindowAttributesExtWayland::with_name(attrs, "opendesk", "opendesk");
    WindowAttributesExtX11::with_name(attrs, "opendesk", "opendesk")
}

#[cfg(not(target_os = "linux"))]
fn with_app_id(attrs: winit::window::WindowAttributes) -> winit::window::WindowAttributes {
    attrs
}

impl App {
    fn create_window(&mut self, event_loop: &ActiveEventLoop) -> anyhow::Result<()> {
        let attrs = Window::default_attributes()
            .with_title("OpenDesk")
            .with_window_icon(window_icon())
            .with_inner_size(LogicalSize::new(880.0, 700.0))
            .with_min_inner_size(LogicalSize::new(720.0, 640.0));
        let attrs = with_app_id(attrs);
        let window = Arc::new(event_loop.create_window(attrs)?);

        let painter = match self.create_painter(&window) {
            Ok(painter) => painter,
            // Some graphics drivers can't do the preferred API. OpenGL works more widely.
            Err(_) => {
                // The graphics library reads this as the painter below is created.
                std::env::set_var("WGPU_BACKEND", "gl");
                self.create_painter(&window)?
            }
        };
        let egui_state = egui_winit::State::new(
            self.egui.clone(),
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            None,
            painter.max_texture_side(),
        );
        window.request_redraw();
        self.running = Some(Running {
            window,
            painter,
            egui_state,
        });
        Ok(())
    }

    fn create_painter(&self, window: &Arc<Window>) -> anyhow::Result<Painter> {
        let mut painter = pollster::block_on(Painter::new(
            self.egui.clone(),
            WgpuConfiguration::default(),
            false,
            RendererOptions::default(),
        ));
        pollster::block_on(painter.set_window(egui::ViewportId::ROOT, Some(window.clone())))?;
        Ok(painter)
    }

    /// Send an input event to the other computer, keeping track of what's held.
    fn send_input(&mut self, event: InputEvent) {
        if let Some(session) = &mut self.session {
            session.held.record(&event);
            // A failed send also shows up as the session ending, which is handled there.
            let _ = session.transport.send(&encode_input(&event));
        }
    }

    /// Forward a window event to the session, if there is one with video on screen.
    fn forward_to_session(&mut self, event: &WindowEvent) {
        let Some(session) = &self.session else {
            return;
        };
        if let WindowEvent::Focused(focused) = event {
            session.window_focused.store(*focused, Ordering::Relaxed);
        }
        // While looking at folders, the mouse and keyboard are for those.
        if session.files_open {
            return;
        }
        // A message being written isn't meant for the other computer.
        if matches!(event, WindowEvent::KeyboardInput { .. }) && ui::typing_in_chat(&self.egui) {
            return;
        }
        let Some(remote) = session.video.as_ref().map(VideoTexture::size) else {
            return; // Nothing goes out before the first frame: nothing to act on yet.
        };
        match event {
            WindowEvent::Focused(false) => self.release_held(),
            WindowEvent::CursorMoved { position, .. } => self.pointer_moved(*position, remote),
            WindowEvent::CursorLeft { .. } => {
                if let Some(session) = &mut self.session {
                    session.pointer_inside = false;
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let pressed = *state == ElementState::Pressed;
                // Presses on the toolbar are for the toolbar. Releases always go, so
                // nothing stays held if the pointer has moved off the picture.
                if let (Some(button), true) = (
                    to_protocol_button(*button),
                    session.pointer_inside || !pressed,
                ) {
                    self.send_input(InputEvent::MouseButton { button, pressed });
                }
            }
            WindowEvent::MouseWheel { delta, .. } if session.pointer_inside => {
                let (dx, dy) = scroll_units(*delta);
                if dx != 0 || dy != 0 {
                    self.send_input(InputEvent::Scroll { dx, dy });
                }
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: false,
                ..
            } if !event.repeat => {
                // The other computer's own key repeat takes over while a key is held.
                if let PhysicalKey::Code(key) = event.physical_key {
                    if let Some(code) = keymap::to_protocol(key) {
                        let pressed = event.state == ElementState::Pressed;
                        self.send_input(InputEvent::Key { code, pressed });
                    }
                }
            }
            _ => {}
        }
    }

    fn pointer_moved(&mut self, position: PhysicalPosition<f64>, remote: (u32, u32)) {
        let Some(session) = &mut self.session else {
            return;
        };
        let Some(area) = session.video_area else {
            return;
        };
        let inside = area.contains(egui::pos2(position.x as f32, position.y as f32));
        session.pointer_inside = inside;
        if inside {
            let (x, y) = window_to_remote(
                (
                    position.x - f64::from(area.min.x),
                    position.y - f64::from(area.min.y),
                ),
                (area.width() as u32, area.height() as u32),
                remote,
            );
            self.send_input(InputEvent::MouseMove { x, y });
        }
    }

    /// Keys held when the window loses focus (think Alt+Tab) will never report their
    /// release here, so release them now or they'd stay stuck on the other computer.
    fn release_held(&mut self) {
        let Some(session) = &mut self.session else {
            return;
        };
        for release in session.held.release_all() {
            let _ = session.transport.send(&encode_input(&release));
        }
    }

    /// Files dragged onto the window go to whoever this computer is in a session with.
    fn file_dropped(&self, path: std::path::PathBuf) {
        if let Some(session) = &self.session {
            if session.files_open {
                session.file_manager.file_dropped(path, &session.files);
            } else {
                session.files.send_paths(vec![path]);
            }
        } else if let Some(files) = self.host.as_ref().and_then(|host| host.files()) {
            files.send_paths(vec![path]);
        }
    }

    /// Start showing a session once a connection attempt has succeeded.
    fn pick_up_new_session(&mut self, window: &Window) {
        let mut phase = self.client.phase.lock().unwrap();
        if !matches!(*phase, ClientPhase::Connected(_)) {
            return;
        }
        let ClientPhase::Connected(connection) = std::mem::take(&mut *phase) else {
            return;
        };
        drop(phase);
        let transport = connection.transport;
        if let Some(recent) = &mut self.form.recent {
            let saved = recent.record(
                &connection.id,
                Some(connection.host_name.clone()),
                recent::now_seconds(),
            );
            self.form.recent_error = saved.err().map(|e| format!("{e:#}"));
        }

        let latest = Latest::default();
        let ended: Arc<Mutex<Option<String>>> = Arc::default();
        let receiver_ended = ended.clone();
        let context = self.egui.clone();
        let window_focused = Arc::new(AtomicBool::new(window.has_focus()));
        let clipboard = Arc::new(ClipboardSync::start(
            transport.clone(),
            window_focused.clone(),
        ));
        let receiver_clipboard = clipboard.clone();
        let chat = Chat::start(transport.clone());
        let receiver_chat = chat.clone();
        let waker = self.egui.clone();
        let files = FileTransfers::start(
            transport.clone(),
            default_save_dir(),
            // The other computer can never look through this one's files.
            false,
            Box::new(move || waker.request_repaint()),
        );
        let receiver_files = files.clone();
        spawn_receiver(transport.clone(), latest.clone(), move |event| {
            match event {
                ClientEvent::Closed(reason) => *receiver_ended.lock().unwrap() = Some(reason),
                ClientEvent::Clipboard(text) => receiver_clipboard.deliver(text),
                ClientEvent::Chat(text) => receiver_chat.received(&text),
                ClientEvent::File(message) => {
                    // It asks for a redraw when there's something new to show, which
                    // isn't with every part of a file.
                    receiver_files.handle(message);
                    return true;
                }
                ClientEvent::FrameReady => {}
            }
            context.request_repaint();
            true
        });
        self.session = Some(Session {
            transport,
            _clipboard: clipboard,
            window_focused,
            started: Instant::now(),
            chat,
            files,
            files_open: false,
            file_manager: FileManager::default(),
            host_name: connection.host_name,
            chat_open: false,
            chat_draft: String::new(),
            focus_chat: false,
            was_typing_in_chat: false,
            latest,
            ended,
            video: None,
            to_confirm: None,
            stats: Stats::default(),
            last_stats: None,
            held: PressTracker::default(),
            video_area: None,
            pointer_inside: false,
        });
        self.form.passcode.clear();
        window.set_maximized(true);
    }

    /// Go back to the home screen, saying why if the other side ended it.
    fn end_session(&mut self, window: &Window, message: Option<String>) {
        if let Some(session) = self.session.take() {
            session.transport.close();
        }
        window.set_fullscreen(None);
        window.set_maximized(false);
        match message {
            Some(message) => self.client.fail(message),
            None => self.client.reset(),
        }
    }

    fn redraw(&mut self) {
        let Some(mut running) = self.running.take() else {
            return;
        };
        self.draw_frame(&mut running);
        self.running = Some(running);
    }

    fn draw_frame(&mut self, running: &mut Running) {
        let window = running.window.clone();
        self.pick_up_new_session(&window);

        // A session that ended goes back to the home screen.
        let ended = self
            .session
            .as_ref()
            .and_then(|s| s.ended.lock().unwrap().take());
        if let Some(reason) = ended {
            self.end_session(&window, Some(format!("Disconnected: {reason}.")));
        }

        // Get the person's attention when someone asks to connect.
        if let Some(host) = &self.host {
            let incoming = matches!(*host.phase.lock().unwrap(), HostPhase::Incoming { .. });
            if incoming && !self.form.saw_incoming {
                window.focus_window();
                window.request_user_attention(Some(UserAttentionType::Critical));
                self.form.allow_control = true;
                self.form.share_clipboard = true;
                self.form.share_files = true;
            }
            self.form.saw_incoming = incoming;
        }

        if let (Some(session), Some(render_state)) =
            (&mut self.session, running.painter.render_state())
        {
            if let Some(decoded) = session.latest.lock().unwrap().take() {
                video::upload(&mut session.video, &render_state, &decoded.frame);
                session.to_confirm =
                    Some((decoded.capture_us, decoded.decode_time, decoded.latency_us));
            }
        }

        // Flash the taskbar for a new message, but never take the focus. On a shared
        // computer, what the other person is typing would end up in the chat box.
        let session_chat = self.session.as_ref().map(|s| s.chat.clone());
        let host_chat = self.host.as_ref().and_then(|host| host.chat());
        let session_files = self.session.as_ref().map(|s| s.files.clone());
        let host_files = self.host.as_ref().and_then(|host| host.files());
        let new_message = [session_chat, host_chat]
            .into_iter()
            .flatten()
            .any(|chat| chat.take_alert());
        let new_file = [session_files, host_files]
            .into_iter()
            .flatten()
            .any(|files| files.take_alert());
        if (new_message || new_file) && !window.has_focus() {
            window.request_user_attention(Some(UserAttentionType::Informational));
        }

        // Keys held down as the chat box takes over would never report their release.
        let typing = ui::typing_in_chat(&self.egui);
        let keys_stay_here = typing
            || self
                .session
                .as_ref()
                .is_some_and(|session| session.files_open);
        if let Some(session) = &mut self.session {
            let started_typing = keys_stay_here && !session.was_typing_in_chat;
            session.was_typing_in_chat = keys_stay_here;
            if started_typing {
                session.pointer_inside = false;
                self.release_held();
            }
        }

        let mut raw_input = running.egui_state.take_egui_input(&window);
        // During a session, keys are for the other computer unless they're for the chat
        // box. Otherwise Tab and Space here would work this window's buttons as well.
        if self.session.is_some() && !keys_stay_here {
            raw_input.events.retain(|event| {
                !matches!(
                    event,
                    egui::Event::Key { .. }
                        | egui::Event::Text(_)
                        | egui::Event::Paste(_)
                        | egui::Event::Cut
                        | egui::Event::Ime(_)
                )
            });
        }
        let mut action = None;
        let output = self.egui.run_ui(raw_input, |ui| {
            action = ui::draw(
                ui,
                self.config.as_ref(),
                &ui::Services {
                    host: self.host.as_deref(),
                    firewall: &self.firewall,
                    client: &self.client,
                },
                self.session.as_mut(),
                &mut self.form,
                window.fullscreen().is_some(),
            );
        });
        running
            .egui_state
            .handle_platform_output(&window, output.platform_output);

        let pixels_per_point = output.pixels_per_point;
        let primitives = self.egui.tessellate(output.shapes, pixels_per_point);
        let mut textures = output.textures_delta;
        running.painter.paint_and_update_textures(
            egui::ViewportId::ROOT,
            pixels_per_point,
            ui::CLEAR_COLOR,
            &primitives,
            &mut textures,
            Vec::new(),
            &window,
        );

        // Confirmed once it has been handed over for display.
        if let Some(session) = &mut self.session {
            if let Some((capture_us, decode_time, latency_us)) = session.to_confirm.take() {
                let _ = session.transport.send(&encode_frame_shown(capture_us));
                session.stats.record(decode_time, latency_us);
                let size = session.video.as_ref().map_or((0, 0), VideoTexture::size);
                if let Some(report) = session.stats.report_every(size, VIEWER_STATS_EVERY) {
                    session.last_stats = Some(report);
                }
            }
        }

        match action {
            Some(UiAction::ToggleFullscreen) => {
                let next = window
                    .fullscreen()
                    .is_none()
                    .then_some(Fullscreen::Borderless(None));
                window.set_fullscreen(next);
            }
            Some(UiAction::Disconnect) => self.end_session(&window, None),
            None => {}
        }

        let delay = output
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .map_or(Duration::MAX, |viewport| viewport.repaint_delay);
        self.next_repaint = Instant::now().checked_add(delay);
    }
}

impl ApplicationHandler<()> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.running.is_none() {
            if let Err(e) = self.create_window(event_loop) {
                show_fatal_error(&format!("OpenDesk couldn't open its window:\n\n{e:#}"));
                event_loop.exit();
            }
        }
    }

    /// The event loop is about to close its connection to the display, so everything still
    /// using that connection has to go first. On Wayland, the text boxes' clipboard runs on a
    /// thread of its own, and when it outlived the connection, closing the window crashed.
    fn exiting(&mut self, _: &ActiveEventLoop) {
        if let Some(Running {
            window,
            painter,
            egui_state,
        }) = self.running.take()
        {
            // Stops the clipboard's thread, and waits for it.
            drop(egui_state);
            // The painter draws into the window, so it goes before it.
            drop(painter);
            drop(window);
        }
    }

    fn new_events(&mut self, _: &ActiveEventLoop, cause: StartCause) {
        if matches!(cause, StartCause::ResumeTimeReached { .. }) {
            if let Some(running) = &self.running {
                running.window.request_redraw();
            }
        }
    }

    fn user_event(&mut self, _: &ActiveEventLoop, (): ()) {
        if let Some(running) = &self.running {
            running.window.request_redraw();
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.close_at.is_some_and(|at| at <= Instant::now()) {
            event_loop.exit();
            return;
        }
        if let Some(at) = self.close_at {
            event_loop.set_control_flow(ControlFlow::WaitUntil(at));
            return;
        }
        match self.next_repaint {
            Some(when) if when <= Instant::now() => {
                self.next_repaint = None;
                if let Some(running) = &self.running {
                    running.window.request_redraw();
                }
                event_loop.set_control_flow(ControlFlow::Wait);
            }
            Some(when) => event_loop.set_control_flow(ControlFlow::WaitUntil(when)),
            None => event_loop.set_control_flow(ControlFlow::Wait),
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        self.forward_to_session(&event);
        let Some(running) = &mut self.running else {
            return;
        };
        let response = running.egui_state.on_window_event(&running.window, &event);
        if response.repaint {
            running.window.request_redraw();
        }
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(PhysicalSize { width, height }) => {
                if let (Some(width), Some(height)) = (width.try_into().ok(), height.try_into().ok())
                {
                    running
                        .painter
                        .on_window_resized(egui::ViewportId::ROOT, width, height);
                }
            }
            WindowEvent::RedrawRequested => self.redraw(),
            WindowEvent::DroppedFile(path) => self.file_dropped(path),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_window_icon_loads_at_full_size() {
        assert!(
            super::window_icon().is_some(),
            "the embedded icon couldn't be read"
        );
        let decoder = png::Decoder::new(std::io::Cursor::new(include_bytes!(
            "../../../packaging/icons/opendesk-256.png"
        )));
        let info = decoder.read_info().unwrap();
        assert_eq!((info.info().width, info.info().height), (256, 256));
    }
}
