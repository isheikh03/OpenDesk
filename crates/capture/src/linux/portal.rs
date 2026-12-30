//! Wayland capture: the xdg-desktop-portal ScreenCast API asks the user what
//! to share, then hands us a PipeWire stream of that source.
//!
//! The portal session lives on one thread (tokio, for ashpd), the PipeWire
//! stream on another (its objects are `!Send`). The stream thread publishes the
//! newest frame into `Shared`, and `next_frame` picks it up; older frames that
//! were never picked up are simply dropped.

use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{anyhow, Context};
use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};
use ashpd::desktop::PersistMode;
use ashpd::zvariant::OwnedValue;
use futures_util::StreamExt;
use opendesk_input::DesktopRegion;
use pipewire as pw;
use pw::spa;
use spa::param::video::{VideoFormat, VideoInfoRaw};
use spa::pod::Pod;

use crate::{pack_bgra, Frame, ScreenCapturer};

/// How long `next_frame` waits on a static screen before repeating a frame.
const REPEAT_AFTER: Duration = Duration::from_secs(1);
/// The runtime for all portal work. It lives as long as the process because ashpd
/// keeps one global D-Bus connection, tied to the runtime that first used it. With a
/// runtime per share, the second share in a process would hang forever.
fn portal_runtime() -> anyhow::Result<&'static tokio::runtime::Runtime> {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    if let Some(runtime) = RUNTIME.get() {
        return Ok(runtime);
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()?;
    Ok(RUNTIME.get_or_init(|| runtime))
}

const STOP_CHECK_INTERVAL: Duration = Duration::from_millis(100);
/// How long to wait for the first frame after the stream is set up.
const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Default)]
struct State {
    latest: Option<Frame>,
    /// Set once the stream has ended; `next_frame` then returns this error.
    ended: Option<String>,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    /// Tells the stream thread to finish.
    stop: AtomicBool,
}

impl Shared {
    fn publish(&self, frame: Frame) {
        self.state.lock().unwrap().latest = Some(frame);
        self.changed.notify_all();
    }

    fn end(&self, reason: String) {
        self.state.lock().unwrap().ended.get_or_insert(reason);
        self.changed.notify_all();
    }

    /// Wait up to `timeout` for a new frame. `Ok(None)` means the wait timed out.
    fn wait(&self, timeout: Duration) -> anyhow::Result<Option<Frame>> {
        let state = self.state.lock().unwrap();
        let (mut state, _) = self
            .changed
            .wait_timeout_while(state, timeout, |s| s.latest.is_none() && s.ended.is_none())
            .unwrap();
        if let Some(reason) = &state.ended {
            return Err(anyhow!("{reason}"));
        }
        Ok(state.latest.take())
    }
}

pub struct PortalCapturer {
    shared: Arc<Shared>,
    last: Option<Frame>,
    region: Option<DesktopRegion>,
    stream_thread: Option<JoinHandle<()>>,
    /// Ends the portal session, and with it the desktop's "sharing" indicator.
    stop_portal: Option<tokio::sync::oneshot::Sender<()>>,
}

impl Drop for PortalCapturer {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(stop_portal) = self.stop_portal.take() {
            let _ = stop_portal.send(());
        }
        if let Some(thread) = self.stream_thread.take() {
            let _ = thread.join();
        }
    }
}

impl PortalCapturer {
    /// Blocks until the user answers the system's screen share prompt.
    pub fn new() -> anyhow::Result<Self> {
        let shared = Arc::new(Shared::default());
        let (tx, rx) = mpsc::channel();
        let portal_shared = shared.clone();
        let (stop_portal, stop_rx) = tokio::sync::oneshot::channel();
        portal_runtime()?.spawn(run_portal(tx, portal_shared, stop_rx));
        let opened = rx
            .recv()
            .context("screen share portal thread exited unexpectedly")??;
        let mut capturer = Self::with_stream(Some(opened.fd), opened.node, shared);
        capturer.region = opened.region;
        capturer.stop_portal = Some(stop_portal);
        Ok(capturer)
    }

    /// Consume PipeWire node `node`, through `fd` if the portal gave us one.
    fn with_stream(fd: Option<OwnedFd>, node: u32, shared: Arc<Shared>) -> Self {
        let stream_shared = shared.clone();
        let stream_thread = std::thread::spawn(move || {
            let reason = match run_stream(fd, node, &stream_shared) {
                Ok(()) => "the screen share stream ended".to_string(),
                Err(e) => format!("the screen share stream failed: {e:#}"),
            };
            stream_shared.end(reason);
        });
        Self {
            shared,
            last: None,
            region: None,
            stream_thread: Some(stream_thread),
            stop_portal: None,
        }
    }
}

impl ScreenCapturer for PortalCapturer {
    fn next_frame(&mut self) -> anyhow::Result<Frame> {
        let timeout = if self.last.is_some() {
            REPEAT_AFTER
        } else {
            FIRST_FRAME_TIMEOUT
        };
        let frame = match self.shared.wait(timeout)? {
            Some(frame) => frame,
            None => self
                .last
                .clone()
                .context("no frames arrived from the screen share stream")?,
        };
        self.last = Some(frame.clone());
        Ok(frame)
    }

    fn desktop_region(&self) -> Option<DesktopRegion> {
        self.region
    }
}

/// What the portal gives us once the user has approved sharing.
struct OpenedStream {
    fd: OwnedFd,
    node: u32,
    region: Option<DesktopRegion>,
}

/// Thread body: open the portal session, report the stream, then hold the session
/// open. It ends when the user stops sharing from the desktop's UI, or when told to.
async fn run_portal(
    tx: mpsc::Sender<anyhow::Result<OpenedStream>>,
    shared: Arc<Shared>,
    mut stop: tokio::sync::oneshot::Receiver<()>,
) {
    let (proxy, session, opened) = match open_session().await {
        Ok(opened) => opened,
        Err(e) => {
            let _ = tx.send(Err(e));
            return;
        }
    };
    let _ = tx.send(Ok(opened));

    // Keep the proxy and session alive for as long as we're capturing.
    let _proxy = proxy;
    tokio::select! {
        closed = wait_for_close(&session) => {
            if closed {
                shared.end("screen sharing was stopped on this computer".to_string());
            }
            let _ = (&mut stop).await;
        }
        _ = &mut stop => {
            let _ = session.close().await;
        }
    }
}

/// Wait until the portal closes the session. `receive_closed` only subscribes to
/// the signal: it's the stream's first item that means the session has closed.
/// Returns false if that can't be watched, leaving the PipeWire stream's state
/// as the only sign that sharing ended.
async fn wait_for_close(session: &ashpd::desktop::Session<Screencast>) -> bool {
    let Ok(closed) = session.receive_closed().await else {
        return false;
    };
    std::pin::pin!(closed).next().await.is_some()
}

async fn open_session() -> anyhow::Result<(
    Screencast,
    ashpd::desktop::Session<Screencast>,
    OpenedStream,
)> {
    let proxy = Screencast::new()
        .await
        .context("screen share portal is not available (is xdg-desktop-portal running?)")?;
    let session = proxy.create_session(Default::default()).await?;
    proxy
        .select_sources(
            &session,
            SelectSourcesOptions::default()
                .set_sources(ashpd::enumflags2::BitFlags::from(SourceType::Monitor))
                .set_cursor_mode(CursorMode::Embedded)
                .set_multiple(false)
                .set_persist_mode(PersistMode::DoNot),
        )
        .await?
        .response()?;
    let response = proxy
        .start(&session, None, Default::default())
        .await?
        .response()
        .map_err(|e| match e {
            ashpd::Error::Response(ashpd::desktop::ResponseError::Cancelled) => {
                anyhow!("the screen share request was declined")
            }
            e => e.into(),
        })?;
    let stream = response
        .streams()
        .first()
        .context("the portal returned no streams")?;
    let node = stream.pipe_wire_node_id();
    let region = stream_region(stream.position(), stream.size()).await;
    let fd = proxy
        .open_pipe_wire_remote(&session, Default::default())
        .await?;
    Ok((proxy, session, OpenedStream { fd, node, region }))
}

/// Work out where a stream's monitor sits on the desktop. The portal says where
/// the monitor is, but not how big the desktop is, so that comes from the
/// compositor. If this returns `None`, input assumes one monitor.
async fn stream_region(
    position: Option<(i32, i32)>,
    size: Option<(i32, i32)>,
) -> Option<DesktopRegion> {
    let warn = |why: &str| {
        eprintln!(
            "note: {why}. Remote pointer positions will only be right with a single monitor."
        );
    };
    let (Some((x, y)), Some((width, height))) = (position, size) else {
        warn("the screen share portal did not report the monitor's position");
        return None;
    };
    let Some((desktop_width, desktop_height)) = gnome_desktop_size().await else {
        warn("could not read the monitor layout from GNOME");
        return None;
    };
    Some(DesktopRegion {
        x,
        y,
        width: width.try_into().ok()?,
        height: height.try_into().ok()?,
        desktop_width,
        desktop_height,
    })
}

type MonitorSpec = (String, String, String, String);
type Props = HashMap<String, OwnedValue>;
type DisplayMode = (String, i32, i32, f64, f64, Vec<f64>, Props);
type DisplayMonitor = (MonitorSpec, Vec<DisplayMode>, Props);
type LogicalMonitor = (i32, i32, f64, u32, bool, Vec<MonitorSpec>, Props);
type DisplayState = (u32, Vec<DisplayMonitor>, Vec<LogicalMonitor>, Props);

/// Ask GNOME for the desktop's size. Note that X11 can't answer this: under
/// fractional scaling, XWayland's sizes are in different units from the portal's.
async fn gnome_desktop_size() -> Option<(u32, u32)> {
    let connection = ashpd::zbus::Connection::session().await.ok()?;
    let reply = connection
        .call_method(
            Some("org.gnome.Mutter.DisplayConfig"),
            "/org/gnome/Mutter/DisplayConfig",
            Some("org.gnome.Mutter.DisplayConfig"),
            "GetCurrentState",
            &(),
        )
        .await
        .ok()?;
    let state: DisplayState = reply.body().deserialize().ok()?;
    desktop_size(&state)
}

/// The desktop's size in logical pixels: the box around all logical monitors.
fn desktop_size((_, monitors, logical_monitors, props): &DisplayState) -> Option<(u32, u32)> {
    // Layout mode 1 sizes monitors in logical pixels; 2 uses physical ones.
    let layout_mode = props
        .get("layout-mode")
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(1);
    let (mut right, mut bottom) = (0i32, 0i32);
    for (x, y, scale, transform, _, specs, _) in logical_monitors {
        let spec = specs.first()?;
        let (spec_monitor, modes, _) = monitors.iter().find(|(s, _, _)| s == spec)?;
        debug_assert_eq!(spec_monitor, spec);
        let (_, mode_w, mode_h, ..) = modes.iter().find(|(.., props)| {
            props
                .get("is-current")
                .and_then(|v| bool::try_from(v).ok())
                .unwrap_or(false)
        })?;
        let divisor = if layout_mode == 1 { *scale } else { 1.0 };
        let width = (f64::from(*mode_w) / divisor).round() as i32;
        let height = (f64::from(*mode_h) / divisor).round() as i32;
        // Odd transforms are the 90 and 270 degree rotations.
        let (width, height) = if transform % 2 == 1 {
            (height, width)
        } else {
            (width, height)
        };
        right = right.max(x + width);
        bottom = bottom.max(y + height);
    }
    Some((right.try_into().ok()?, bottom.try_into().ok()?))
}

/// Pixel layouts we accept; all map onto [`pack_bgra`].
fn is_rgb_order(format: VideoFormat) -> Option<bool> {
    match format {
        VideoFormat::BGRx | VideoFormat::BGRA => Some(false),
        VideoFormat::RGBx | VideoFormat::RGBA => Some(true),
        _ => None,
    }
}

/// Thread body: run a PipeWire stream, publishing frames until it ends.
fn run_stream(fd: Option<OwnedFd>, node: u32, shared: &Arc<Shared>) -> anyhow::Result<()> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = match fd {
        Some(fd) => context.connect_fd_rc(fd, None)?,
        None => context.connect_rc(None)?,
    };

    let stream = pw::stream::StreamBox::new(
        &core,
        "opendesk-capture",
        pw::properties::properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
        },
    )?;

    let on_state = mainloop.clone();
    let on_frame = shared.clone();
    let _listener = stream
        .add_local_listener_with_user_data(VideoInfoRaw::default())
        .state_changed(move |_, _, _, new| {
            if matches!(
                new,
                pw::stream::StreamState::Error(_) | pw::stream::StreamState::Unconnected
            ) {
                on_state.quit();
            }
        })
        .param_changed(|_, info, id, param| {
            if id == spa::param::ParamType::Format.as_raw() {
                if let Some(param) = param {
                    let _ = info.parse(param);
                }
            }
        })
        .process(move |stream, info| {
            if let Some(frame) = stream.dequeue_buffer().and_then(|mut buffer| {
                let data = buffer.datas_mut().first_mut()?;
                frame_from_buffer(data, info)
            }) {
                on_frame.publish(frame);
            }
        })
        .register()?;

    // Wake regularly to see whether the capturer has been dropped.
    let on_timer = mainloop.clone();
    let timer_shared = shared.clone();
    let timer = mainloop.loop_().add_timer(move |_| {
        if timer_shared.stop.load(Ordering::Relaxed) {
            on_timer.quit();
        }
    });
    timer
        .update_timer(Some(STOP_CHECK_INTERVAL), Some(STOP_CHECK_INTERVAL))
        .into_result()?;

    let format = format_pod()?;
    let mut params = [Pod::from_bytes(&format).context("invalid PipeWire format pod")?];
    stream.connect(
        spa::utils::Direction::Input,
        Some(node),
        pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
        &mut params,
    )?;

    mainloop.run();
    Ok(())
}

fn frame_from_buffer(data: &mut spa::buffer::Data, info: &VideoInfoRaw) -> Option<Frame> {
    let (size, offset, stride) = {
        let chunk = data.chunk();
        (
            chunk.size() as usize,
            chunk.offset() as usize,
            chunk.stride(),
        )
    };
    // Compositors send empty buffers for updates that have no new image.
    if size == 0 {
        return None;
    }
    let rgb_order = is_rgb_order(info.format())?;
    let bytes = data.data()?.get(offset..)?;
    let bytes = &bytes[..size.min(bytes.len())];
    let dims = info.size();
    let stride = usize::try_from(stride).ok()?;
    pack_bgra(bytes, dims.width, dims.height, stride, rgb_order)
}

/// Ask for 4-byte RGB in shared memory (no DMA-BUF modifiers, so the buffers
/// can be mapped and read directly), at any size, ideally at the agent's rate.
fn format_pod() -> anyhow::Result<Vec<u8>> {
    use spa::param::format::{FormatProperties, MediaSubtype, MediaType};
    use spa::utils::{Fraction, Rectangle, SpaTypes};

    let object = spa::pod::object!(
        SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        spa::pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
        spa::pod::property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        spa::pod::property!(
            FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            VideoFormat::BGRx,
            VideoFormat::BGRx,
            VideoFormat::BGRA,
            VideoFormat::RGBx,
            VideoFormat::RGBA
        ),
        spa::pod::property!(
            FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            Rectangle {
                width: 1920,
                height: 1080
            },
            Rectangle {
                width: 1,
                height: 1
            },
            Rectangle {
                width: 16384,
                height: 16384
            }
        ),
        spa::pod::property!(
            FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            Fraction { num: 15, denom: 1 },
            Fraction { num: 0, denom: 1 },
            Fraction { num: 240, denom: 1 }
        ),
    );
    let bytes = spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(object),
    )
    .map_err(|e| anyhow!("cannot build PipeWire format: {e:?}"))?
    .0
    .into_inner();
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads from a live PipeWire node without going through the portal:
    ///
    ///   gst-launch-1.0 videotestsrc is-live=true \
    ///     ! video/x-raw,format=BGRx,width=640,height=360 ! pipewiresink &
    ///   OPENDESK_TEST_PW_NODE=<node id> cargo test -p opendesk-capture -- --ignored
    #[test]
    #[ignore = "needs a running PipeWire daemon and a video source node"]
    fn reads_frames_from_pipewire_node() {
        let node = std::env::var("OPENDESK_TEST_PW_NODE")
            .expect("set OPENDESK_TEST_PW_NODE")
            .parse()
            .unwrap();
        let mut capturer = PortalCapturer::with_stream(None, node, Arc::default());
        for _ in 0..5 {
            let frame = capturer.next_frame().unwrap();
            assert_eq!(frame.data.len(), frame.expected_len());
            assert!(frame.width > 0 && frame.height > 0);
            println!(
                "{}x{} first pixel {:?}",
                frame.width,
                frame.height,
                &frame.data[..4]
            );
        }
    }

    /// As above, but stop the source a few seconds in: the capturer must report
    /// it rather than keep repeating the last frame forever.
    #[test]
    #[ignore = "needs a running PipeWire daemon and a video source that gets stopped"]
    fn reports_when_the_source_goes_away() {
        let node = std::env::var("OPENDESK_TEST_PW_NODE")
            .expect("set OPENDESK_TEST_PW_NODE")
            .parse()
            .unwrap();
        let mut capturer = PortalCapturer::with_stream(None, node, Arc::default());
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while std::time::Instant::now() < deadline {
            if let Err(e) = capturer.next_frame() {
                println!("{e}");
                return;
            }
        }
        panic!("still producing frames after the source should have stopped");
    }

    fn state(layout_mode: u32, monitors: &[(&str, i32, i32, f64, i32, i32, u32)]) -> DisplayState {
        let props = |entries: Vec<(&str, OwnedValue)>| -> Props {
            entries
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect()
        };
        let spec = |name: &str| {
            (
                name.to_string(),
                String::new(),
                String::new(),
                String::new(),
            )
        };
        let mode = |w, h, current: bool| -> DisplayMode {
            let value = ashpd::zvariant::Value::from(current);
            let value = OwnedValue::try_from(value).unwrap();
            (
                "m".to_string(),
                w,
                h,
                60.0,
                1.0,
                vec![],
                props(vec![("is-current", value)]),
            )
        };
        let physical = monitors
            .iter()
            .map(|&(name, w, h, ..)| {
                // A larger, non-current mode first: it must not be picked.
                (
                    spec(name),
                    vec![mode(9999, 9999, false), mode(w, h, true)],
                    Props::new(),
                )
            })
            .collect();
        let logical = monitors
            .iter()
            .map(|&(name, _, _, scale, x, y, transform)| {
                (
                    x,
                    y,
                    scale,
                    transform,
                    false,
                    vec![spec(name)],
                    Props::new(),
                )
            })
            .collect();
        let layout = OwnedValue::try_from(ashpd::zvariant::Value::from(layout_mode)).unwrap();
        (1, physical, logical, props(vec![("layout-mode", layout)]))
    }

    #[test]
    fn desktop_size_of_a_scaled_two_monitor_layout() {
        // eDP-1 1920x1200 at 125%, HDMI-1 1920x1080 at 100% to its right.
        let s = state(
            1,
            &[
                ("eDP-1", 1920, 1200, 1.25, 0, 0, 0),
                ("HDMI-1", 1920, 1080, 1.0, 1536, 0, 0),
            ],
        );
        assert_eq!(desktop_size(&s), Some((3456, 1080)));
    }

    #[test]
    fn desktop_size_with_physical_layout_ignores_scale() {
        let s = state(2, &[("a", 1920, 1200, 2.0, 0, 0, 0)]);
        assert_eq!(desktop_size(&s), Some((1920, 1200)));
    }

    #[test]
    fn desktop_size_handles_rotation_and_stacking() {
        let s = state(
            1,
            &[
                ("a", 1920, 1080, 1.0, 0, 0, 1),
                ("b", 1000, 500, 1.0, 0, 1920, 0),
            ],
        );
        assert_eq!(desktop_size(&s), Some((1080, 2420)));
    }

    /// Uses the real portal. Creating a session shows no prompt and captures
    /// nothing: that only happens at `start`.
    #[test]
    #[ignore = "needs a running desktop session with xdg-desktop-portal"]
    fn close_watcher_waits_for_the_session_to_close() {
        portal_runtime().unwrap().block_on(async {
            let proxy = Screencast::new().await.unwrap();
            let session = proxy.create_session(Default::default()).await.unwrap();
            let waited =
                tokio::time::timeout(Duration::from_secs(2), wait_for_close(&session)).await;
            assert!(waited.is_err(), "reported closed on an open session");
        });
    }

    /// A long-running app shares repeatedly, and each share must get a working portal
    /// connection. This failed when each share had its own runtime.
    #[test]
    #[ignore = "needs a running desktop session with xdg-desktop-portal"]
    fn repeated_portal_sessions_keep_working() {
        for _ in 0..3 {
            let result = portal_runtime().unwrap().block_on(async {
                tokio::time::timeout(Duration::from_secs(5), async {
                    let proxy = Screencast::new().await.unwrap();
                    let session = proxy.create_session(Default::default()).await.unwrap();
                    session.close().await.unwrap();
                })
                .await
            });
            assert!(result.is_ok(), "the portal connection stopped working");
        }
    }

    /// Prints what the running desktop reports. Read-only.
    #[test]
    #[ignore = "needs a running GNOME session"]
    fn reads_the_live_gnome_layout() {
        let size = portal_runtime()
            .unwrap()
            .block_on(gnome_desktop_size())
            .expect("no layout");
        println!("desktop size: {size:?}");
        assert!(size.0 > 0 && size.1 > 0);
    }

    /// Dropping must end the stream thread, or a finished share would stay live.
    #[test]
    #[ignore = "needs a running PipeWire daemon and a video source node"]
    fn dropping_the_capturer_stops_the_stream() {
        let node = std::env::var("OPENDESK_TEST_PW_NODE")
            .expect("set OPENDESK_TEST_PW_NODE")
            .parse()
            .unwrap();
        let mut capturer = PortalCapturer::with_stream(None, node, Arc::default());
        capturer.next_frame().unwrap();
        let started = std::time::Instant::now();
        drop(capturer);
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    /// Uses the real portal, without a prompt: see below.
    #[test]
    #[ignore = "needs a running desktop session with xdg-desktop-portal"]
    fn a_portal_session_can_be_closed() {
        portal_runtime().unwrap().block_on(async {
            let proxy = Screencast::new().await.unwrap();
            let session = proxy.create_session(Default::default()).await.unwrap();
            session.close().await.unwrap();
        });
    }

    #[test]
    fn stream_end_surfaces_as_error() {
        let shared = Shared::default();
        shared.end("stopped".to_string());
        shared.end("later reason is ignored".to_string());
        let err = shared.wait(Duration::from_secs(1)).unwrap_err();
        assert_eq!(err.to_string(), "stopped");
    }

    #[test]
    fn wait_returns_only_new_frames() {
        let shared = Shared::default();
        assert!(shared.wait(Duration::ZERO).unwrap().is_none());
        shared.publish(pack_bgra(&[0; 4], 1, 1, 4, false).unwrap());
        assert!(shared.wait(Duration::ZERO).unwrap().is_some());
        assert!(shared.wait(Duration::ZERO).unwrap().is_none());
    }

    #[test]
    fn only_rgb_formats_are_accepted() {
        assert_eq!(is_rgb_order(VideoFormat::BGRx), Some(false));
        assert_eq!(is_rgb_order(VideoFormat::RGBA), Some(true));
        assert_eq!(is_rgb_order(VideoFormat::I420), None);
    }

    #[test]
    fn format_pod_parses() {
        let bytes = format_pod().unwrap();
        assert!(Pod::from_bytes(&bytes).is_some());
    }
}
