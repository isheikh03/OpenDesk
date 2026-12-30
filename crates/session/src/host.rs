//! The host's side of a session: capture -> encode -> send, while a second thread
//! receives input and injects it. Runs on any `Transport`, from a blocking thread.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use opendesk_codec::{create_encoder, CodecKind, Encoder, EncoderSettings};
use opendesk_input::{InputEvent, InputInjector, PointerMap, PressTracker};
use opendesk_transport::{
    decode_viewer_message, encode_frame, Average, Fingerprint, FrameMessage, Transport,
    ViewerMessage, UNKNOWN_FINGERPRINT,
};

use crate::clipboard::ClipboardSync;
use crate::flow::FlowControl;

const STATS_INTERVAL: Duration = Duration::from_secs(5);
/// On an unchanged screen, still send this often, so a gone viewer gets noticed.
const MAX_SEND_GAP: Duration = Duration::from_secs(1);
/// Never hold frames back longer than this, in case confirmations have stopped.
const STALL_LIMIT: Duration = Duration::from_secs(1);

pub const SAME_MACHINE_NOTE: &str = "viewer is on this machine: input disabled, because injected \
keys and clicks would land back in the viewer and repeat forever";

/// How a session should run.
pub struct HostConfig {
    pub codec: CodecKind,
    pub fps: u32,
    pub bitrate_bps: Option<u32>,
    /// `None` shares the screen only.
    pub injector: Option<Box<dyn InputInjector>>,
    pub guard: InputGuard,
    /// Keep this computer's clipboard in step with the viewer's.
    pub share_clipboard: bool,
}

/// What a session reports while it runs.
#[derive(Debug, Clone, PartialEq)]
pub enum HostEvent {
    /// A line worth showing to whoever is running this.
    Status(String),
    /// The viewer turned out to be on this machine, so input is off.
    SameMachine,
    Stats(HostStats),
    /// A chat message from the viewer.
    Chat(String),
    /// Something from the viewer about a file on its way, in either direction.
    File(opendesk_transport::FileMessage),
}

#[derive(Debug, Clone, PartialEq)]
pub struct HostStats {
    pub size: (u32, u32),
    pub fps: f64,
    pub mbit_per_sec: f64,
    pub capture_ms: Option<f64>,
    pub encode_ms: Option<f64>,
    pub latency_ms: Option<f64>,
}

impl std::fmt::Display for HostStats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}x{} {:.1} fps, {:.1} Mbit/s, capture {} ms, encode {} ms, latency {} ms",
            self.size.0,
            self.size.1,
            self.fps,
            self.mbit_per_sec,
            format_ms(self.capture_ms),
            format_ms(self.encode_ms),
            format_ms(self.latency_ms),
        )
    }
}

/// Run a session until the viewer leaves, `stop` is set or something fails. The
/// caller must have got the host's consent before calling this: capture and input
/// both start here.
pub fn run_host_session(
    transport: Arc<dyn Transport>,
    config: HostConfig,
    stop: Arc<AtomicBool>,
    on_event: Arc<dyn Fn(HostEvent) + Send + Sync>,
) -> anyhow::Result<()> {
    let HostConfig {
        codec,
        fps,
        bitrate_bps,
        injector,
        guard,
        share_clipboard,
    } = config;

    // Created only now, so nothing is captured (and on Wayland, no prompt
    // appears) until a viewer is actually connected.
    let mut capturer = opendesk_capture::create_capturer()?;
    let region = capturer.desktop_region();
    if let Some(r) = region {
        on_event(HostEvent::Status(format!(
            "sharing a {}x{} region at ({}, {}) of a {}x{} desktop",
            r.width, r.height, r.x, r.y, r.desktop_width, r.desktop_height
        )));
    }

    // Started only once capture is running: input must not work while the host
    // is still being asked for consent, or a viewer could click "Share" itself.
    let clipboard = share_clipboard
        .then(|| ClipboardSync::start(transport.clone(), Arc::new(AtomicBool::new(true))));
    let pointer_map: SharedPointerMap = Arc::default();
    let latency = Arc::new(Latency::default());
    let clock = Instant::now();
    let input_thread = {
        let pointer_map = pointer_map.clone();
        let latency = latency.clone();
        let transport = transport.clone();
        let on_event = on_event.clone();
        std::thread::spawn(move || {
            run_input(
                transport.as_ref(),
                injector,
                pointer_map,
                guard,
                &|event| on_event(event),
                |capture_us| latency.record(clock, capture_us),
                |text| {
                    if let Some(clipboard) = &clipboard {
                        clipboard.deliver(text);
                    }
                },
            )
        })
    };

    let settings = EncoderSettings { fps, bitrate_bps };
    on_event(HostEvent::Status(format!(
        "streaming with {codec} at up to {fps} fps"
    )));
    let mut encoder = create_encoder(codec, settings);
    let mut stream = FrameStream {
        capturer: capturer.as_mut(),
        encoder: encoder.as_mut(),
        codec,
        interval: Duration::from_secs_f64(1.0 / f64::from(fps)),
        clock,
        latency: &latency,
        stop: &stop,
        on_event: on_event.as_ref(),
    };
    let result = stream.run(transport.as_ref(), |width, height| {
        *pointer_map.lock().unwrap() = Some(PointerMap::new(width, height, region));
    });

    // Wakes the input thread, which releases anything still held before we return.
    transport.close();
    let _ = input_thread.join();
    result
}

/// Do these fingerprints show both ends are on one machine?
fn fingerprints_match(own: Option<Fingerprint>, theirs: Fingerprint) -> bool {
    theirs != UNKNOWN_FINGERPRINT && own == Some(theirs)
}

/// End-to-end latency, from capture to the viewer showing the frame. It's measured
/// on the agent's clock alone, so it includes the report's trip back, which on a
/// wide-area link can be a large part of the total.
#[derive(Default)]
struct Latency {
    last_us: AtomicU32,
    confirmed_us: AtomicU64,
    window: Mutex<Average>,
}

impl Latency {
    fn record(&self, clock: Instant, capture_us: u64) {
        let now_us = clock.elapsed().as_micros() as u64;
        // The value comes from the network. A stamp from the future is nonsense.
        let Some(latency_us) = now_us.checked_sub(capture_us) else {
            return;
        };
        self.confirmed_us.fetch_max(capture_us, Ordering::Relaxed);
        self.last_us.store(
            u32::try_from(latency_us).unwrap_or(u32::MAX),
            Ordering::Relaxed,
        );
        self.window
            .lock()
            .unwrap()
            .add(Duration::from_micros(latency_us));
    }
}

struct FrameStream<'a> {
    capturer: &'a mut dyn opendesk_capture::ScreenCapturer,
    encoder: &'a mut dyn Encoder,
    codec: CodecKind,
    interval: Duration,
    clock: Instant,
    latency: &'a Latency,
    stop: &'a AtomicBool,
    on_event: &'a (dyn Fn(HostEvent) + Sync),
}

impl FrameStream<'_> {
    /// Send frames until the viewer goes away. `on_resize` runs when the size changes.
    fn run(
        &mut self,
        transport: &dyn Transport,
        mut on_resize: impl FnMut(u32, u32),
    ) -> anyhow::Result<()> {
        let mut size = (0, 0);
        let mut previous: Option<Vec<u8>> = None;
        let mut last_send = Instant::now();
        let mut stats = Stats::new();
        let mut flow = FlowControl::default();
        loop {
            if self.stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            self.hold_back_if_behind(&mut flow);
            let started = Instant::now();
            let frame = self.capturer.next_frame()?;
            let capture_us = self.clock.elapsed().as_micros() as u64;
            stats.capture.add(started.elapsed());
            if (frame.width, frame.height) != size {
                size = (frame.width, frame.height);
                on_resize(frame.width, frame.height);
                previous = None;
            }

            // Encoding an unchanged screen would only burn CPU.
            let unchanged = previous.as_deref() == Some(frame.data.as_slice());
            if !unchanged || last_send.elapsed() >= MAX_SEND_GAP {
                let encode_started = Instant::now();
                let payload = self.encoder.encode(&frame)?;
                stats.encode.add(encode_started.elapsed());
                if !payload.is_empty() {
                    let message = encode_frame(&FrameMessage {
                        codec: self.codec,
                        capture_us,
                        latency_us: self.latency.last_us.load(Ordering::Relaxed),
                        payload,
                    })?;
                    if let Err(e) = transport.send(&message) {
                        (self.on_event)(HostEvent::Status(format!("viewer disconnected ({e})")));
                        return Ok(());
                    }
                    stats.frames += 1;
                    stats.bytes += message.len() as u64;
                    last_send = Instant::now();
                    flow.on_sent(capture_us, message.len() as u64);
                }
            }
            previous = Some(frame.data);

            if let Some(report) = stats.report_if_due(size, self.latency) {
                (self.on_event)(HostEvent::Stats(report));
            }
            if let Some(rest) = self.interval.checked_sub(started.elapsed()) {
                std::thread::sleep(rest);
            }
        }
    }

    /// Wait while the network has too much of ours to carry already.
    fn hold_back_if_behind(&self, flow: &mut FlowControl) {
        let started = Instant::now();
        loop {
            let now_us = self.clock.elapsed().as_micros() as u64;
            flow.on_confirmed(self.latency.confirmed_us.load(Ordering::Relaxed), now_us);
            if !flow.should_hold_back(now_us) || started.elapsed() >= STALL_LIMIT {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

struct Stats {
    since: Instant,
    frames: u32,
    bytes: u64,
    capture: Average,
    encode: Average,
}

impl Stats {
    fn new() -> Self {
        Self {
            since: Instant::now(),
            frames: 0,
            bytes: 0,
            capture: Average::default(),
            encode: Average::default(),
        }
    }

    fn report_if_due(&mut self, size: (u32, u32), latency: &Latency) -> Option<HostStats> {
        let elapsed = self.since.elapsed();
        if elapsed < STATS_INTERVAL {
            return None;
        }
        let secs = elapsed.as_secs_f64();
        let report = HostStats {
            size,
            fps: f64::from(self.frames) / secs,
            mbit_per_sec: self.bytes as f64 * 8.0 / secs / 1e6,
            capture_ms: self.capture.take_ms(),
            encode_ms: self.encode.take_ms(),
            latency_ms: latency.window.lock().unwrap().take_ms(),
        };
        *self = Self::new();
        Some(report)
    }
}

fn format_ms(value: Option<f64>) -> String {
    value.map_or_else(|| "-".to_string(), |ms| format!("{ms:.1}"))
}

type SharedPointerMap = Arc<Mutex<Option<PointerMap>>>;

/// How to treat a viewer that turns out to be on this machine.
#[derive(Clone, Copy)]
pub struct InputGuard {
    pub own_fingerprint: Option<Fingerprint>,
    pub keep_input_on_same_machine: bool,
}

/// Thread body: read from the viewer until the connection ends, then release
/// what's held. With no injector, input is still read and dropped, so the viewer's
/// sends can't back up and stall it. `on_frame_shown` gets each echoed stamp.
///
/// Input counts only after the viewer's hello, which may reveal that it's on this
/// machine (see `opendesk_transport::machine_fingerprint`).
fn run_input(
    transport: &dyn Transport,
    mut injector: Option<Box<dyn InputInjector>>,
    pointer_map: SharedPointerMap,
    guard: InputGuard,
    on_event: &dyn Fn(HostEvent),
    mut on_frame_shown: impl FnMut(u64),
    mut on_clipboard: impl FnMut(String),
) {
    let mut held = PressTracker::default();
    let mut greeted = false;
    let map = move || *pointer_map.lock().unwrap();
    let ended = loop {
        let message = transport
            .recv()
            .and_then(|bytes| decode_viewer_message(&bytes));
        let event = match message {
            Ok(ViewerMessage::Input(event)) => event,
            Ok(ViewerMessage::FrameShown { capture_us }) => {
                on_frame_shown(capture_us);
                continue;
            }
            Ok(ViewerMessage::Clipboard(text)) => {
                if greeted {
                    on_clipboard(text);
                }
                continue;
            }
            Ok(ViewerMessage::Chat(text)) => {
                if greeted {
                    on_event(HostEvent::Chat(text));
                }
                continue;
            }
            Ok(ViewerMessage::File(message)) => {
                if greeted {
                    on_event(HostEvent::File(message));
                }
                continue;
            }
            Ok(ViewerMessage::Hello { fingerprint }) => {
                greeted = true;
                if fingerprints_match(guard.own_fingerprint, fingerprint) {
                    if guard.keep_input_on_same_machine {
                        on_event(HostEvent::Status(
                            "viewer is on this machine: real injection would be disabled"
                                .to_string(),
                        ));
                    } else if injector.take().is_some() {
                        on_event(HostEvent::SameMachine);
                    }
                }
                continue;
            }
            Err(e) => break e,
        };
        if !greeted {
            continue;
        }
        let Some(injector) = &mut injector else {
            continue;
        };
        if let Err(e) = apply_event(injector.as_mut(), &mut held, map(), event) {
            break e;
        }
    };

    if let Some(injector) = &mut injector {
        for release in held.release_all() {
            let _ = injector.inject(release);
        }
    }
    // A clean disconnect is not worth a message: the frame loop reports it.
    if !is_disconnect(&ended) {
        on_event(HostEvent::Status(format!("input stopped: {ended:#}")));
    }
    // Malformed input ends the session rather than guessing what it meant. And if
    // the connection failed, this also wakes a send waiting for buffer space.
    transport.close();
}

fn is_disconnect(error: &anyhow::Error) -> bool {
    use std::io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset, UnexpectedEof};
    error.downcast_ref::<std::io::Error>().is_some_and(|e| {
        matches!(
            e.kind(),
            UnexpectedEof | ConnectionReset | ConnectionAborted | BrokenPipe
        )
    })
}

/// Inject one event from the viewer. Pointer moves arriving before the first
/// frame are dropped, as there is nothing to aim at yet.
fn apply_event(
    injector: &mut dyn InputInjector,
    held: &mut PressTracker,
    map: Option<PointerMap>,
    event: InputEvent,
) -> anyhow::Result<()> {
    let event = match event {
        InputEvent::MouseMove { x, y } => {
            let Some(map) = map else {
                return Ok(());
            };
            let (x, y) = map.to_axes(x, y);
            InputEvent::MouseMove { x, y }
        }
        other => other,
    };
    held.record(&event);
    injector.inject(event)
}

/// Prints events instead of injecting them, for checking input without touching
/// the desktop.
pub struct LogInjector;

impl InputInjector for LogInjector {
    fn inject(&mut self, e: InputEvent) -> anyhow::Result<()> {
        println!("input: {e:?}");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use opendesk_input::{DesktopRegion, MouseButton, AXIS_MAX};
    use opendesk_transport::{Incoming, TcpTransport};

    use super::*;

    #[derive(Default)]
    struct Recorder(Vec<InputEvent>);

    impl InputInjector for Recorder {
        fn inject(&mut self, e: InputEvent) -> anyhow::Result<()> {
            self.0.push(e);
            Ok(())
        }
    }

    #[test]
    fn pointer_moves_are_converted_to_axes() {
        let mut rec = Recorder::default();
        let mut held = PressTracker::default();
        let map = PointerMap::new(100, 100, None);
        let e = InputEvent::MouseMove { x: 99, y: 0 };
        apply_event(&mut rec, &mut held, Some(map), e).unwrap();
        let InputEvent::MouseMove { x, y } = rec.0[0] else {
            panic!("expected a move");
        };
        assert!(x > AXIS_MAX - AXIS_MAX / 100);
        assert!(y < AXIS_MAX / 100);
    }

    #[test]
    fn pointer_moves_before_the_first_frame_are_dropped() {
        let mut rec = Recorder::default();
        let mut held = PressTracker::default();
        let e = InputEvent::MouseMove { x: 1, y: 1 };
        apply_event(&mut rec, &mut held, None, e).unwrap();
        assert!(rec.0.is_empty());
    }

    #[test]
    fn region_reaches_the_conversion() {
        let mut rec = Recorder::default();
        let mut held = PressTracker::default();
        let region = DesktopRegion {
            x: 1000,
            y: 0,
            width: 1000,
            height: 1000,
            desktop_width: 2000,
            desktop_height: 1000,
        };
        let map = PointerMap::new(100, 100, Some(region));
        let e = InputEvent::MouseMove { x: 0, y: 0 };
        apply_event(&mut rec, &mut held, Some(map), e).unwrap();
        let InputEvent::MouseMove { x, .. } = rec.0[0] else {
            panic!("expected a move");
        };
        // The right-hand half of the desktop.
        assert!(x >= AXIS_MAX / 2);
    }

    #[test]
    fn other_events_pass_through_and_are_tracked() {
        let mut rec = Recorder::default();
        let mut held = PressTracker::default();
        let press = InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed: true,
        };
        apply_event(&mut rec, &mut held, None, press).unwrap();
        assert_eq!(rec.0, [press]);
        assert_eq!(held.release_all().len(), 1);
    }

    struct Channel(std::sync::mpsc::Sender<InputEvent>);

    impl InputInjector for Channel {
        fn inject(&mut self, e: InputEvent) -> anyhow::Result<()> {
            self.0.send(e).unwrap();
            Ok(())
        }
    }

    const TIMEOUT: Duration = Duration::from_secs(5);

    fn guard(own: Option<Fingerprint>) -> InputGuard {
        InputGuard {
            own_fingerprint: own,
            keep_input_on_same_machine: false,
        }
    }

    /// The viewer's raw socket, and the agent's transport for the other end.
    fn socket_pair() -> (std::net::TcpStream, Arc<TcpTransport>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let viewer = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (agent_side, _) = listener.accept().unwrap();
        let transport = TcpTransport::new(agent_side, Incoming::ViewerMessages, TIMEOUT).unwrap();
        (viewer, Arc::new(transport))
    }

    fn write_hello(viewer: &mut std::net::TcpStream, fingerprint: Fingerprint) {
        use std::io::Write;
        viewer
            .write_all(&opendesk_transport::encode_hello(&fingerprint))
            .unwrap();
    }

    fn write_event(viewer: &mut std::net::TcpStream, event: &InputEvent) {
        opendesk_transport::write_input(viewer, event).unwrap();
    }

    const KEY: InputEvent = InputEvent::Key {
        code: 29,
        pressed: true,
    };
    const KEY_UP: InputEvent = InputEvent::Key {
        code: 29,
        pressed: false,
    };

    /// Start `run_input` with an injector that reports to the returned channel.
    fn spawn_input(
        transport: Arc<TcpTransport>,
        own: Option<Fingerprint>,
    ) -> (
        std::thread::JoinHandle<()>,
        std::sync::mpsc::Receiver<InputEvent>,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            run_input(
                transport.as_ref(),
                Some(Box::new(Channel(tx))),
                Arc::default(),
                guard(own),
                &|_| {},
                |_| {},
                |_| {},
            )
        });
        (thread, rx)
    }

    #[test]
    fn run_input_releases_held_keys_when_the_viewer_vanishes() {
        let (mut viewer, transport) = socket_pair();
        let (thread, rx) = spawn_input(transport, None);
        write_hello(&mut viewer, [1; 32]);
        write_event(&mut viewer, &KEY);
        assert_eq!(rx.recv().unwrap(), KEY);
        drop(viewer);
        thread.join().unwrap();
        assert_eq!(rx.recv().unwrap(), KEY_UP);
    }

    #[test]
    fn input_before_the_hello_is_ignored() {
        let (mut viewer, transport) = socket_pair();
        let (thread, rx) = spawn_input(transport, None);
        write_event(&mut viewer, &KEY);
        write_hello(&mut viewer, [1; 32]);
        write_event(&mut viewer, &KEY_UP);
        assert_eq!(rx.recv().unwrap(), KEY_UP);
        drop(viewer);
        thread.join().unwrap();
        assert!(rx.try_recv().is_err(), "the early press must not count");
    }

    #[test]
    fn a_viewer_on_this_machine_never_gets_to_inject() {
        let (mut viewer, transport) = socket_pair();
        let (thread, rx) = spawn_input(transport, Some([7; 32]));
        write_hello(&mut viewer, [7; 32]);
        write_event(&mut viewer, &KEY);
        drop(viewer);
        thread.join().unwrap();
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn a_viewer_on_another_machine_can_inject() {
        let (mut viewer, transport) = socket_pair();
        let (thread, rx) = spawn_input(transport, Some([7; 32]));
        write_hello(&mut viewer, [8; 32]);
        write_event(&mut viewer, &KEY);
        assert_eq!(rx.recv().unwrap(), KEY);
        drop(viewer);
        thread.join().unwrap();
    }

    #[test]
    fn unknown_fingerprints_never_count_as_a_match() {
        assert!(fingerprints_match(Some([7; 32]), [7; 32]));
        assert!(!fingerprints_match(Some([7; 32]), [8; 32]));
        assert!(!fingerprints_match(None, [7; 32]));
        assert!(!fingerprints_match(
            Some(UNKNOWN_FINGERPRINT),
            UNKNOWN_FINGERPRINT
        ));
    }

    #[test]
    fn frame_shown_reports_reach_the_callback() {
        let (mut viewer, transport) = socket_pair();
        let (tx, rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            run_input(
                transport.as_ref(),
                None,
                Arc::default(),
                guard(None),
                &|_| {},
                move |stamp| {
                    tx.send(stamp).unwrap();
                },
                |_| {},
            )
        });
        opendesk_transport::write_frame_shown(&mut viewer, 1234).unwrap();
        assert_eq!(rx.recv().unwrap(), 1234);
        drop(viewer);
        thread.join().unwrap();
    }

    #[test]
    fn latency_ignores_stamps_from_the_future() {
        let latency = Latency::default();
        let clock = Instant::now();
        latency.record(clock, u64::MAX);
        assert_eq!(latency.last_us.load(Ordering::Relaxed), 0);
        assert_eq!(latency.confirmed_us.load(Ordering::Relaxed), 0);
        assert_eq!(latency.window.lock().unwrap().take_ms(), None);
    }

    #[test]
    fn latency_measures_from_the_capture_stamp() {
        let latency = Latency::default();
        let clock = Instant::now() - Duration::from_millis(50);
        latency.record(clock, 10_000);
        let ms = latency.window.lock().unwrap().take_ms().unwrap();
        assert!((40.0..60.0).contains(&ms), "{ms}");
        assert!(latency.last_us.load(Ordering::Relaxed) >= 40_000);
    }

    #[derive(Default)]
    struct Script {
        frames: std::collections::VecDeque<opendesk_capture::Frame>,
    }

    impl opendesk_capture::ScreenCapturer for Script {
        fn next_frame(&mut self) -> anyhow::Result<opendesk_capture::Frame> {
            self.frames
                .pop_front()
                .ok_or_else(|| anyhow::anyhow!("script finished"))
        }
    }

    fn solid(value: u8) -> opendesk_capture::Frame {
        opendesk_capture::Frame {
            width: 2,
            height: 2,
            format: opendesk_capture::PixelFormat::Bgra8,
            data: vec![value; 16],
        }
    }

    static STOP: AtomicBool = AtomicBool::new(false);

    fn stream_over<'a>(
        capturer: &'a mut Script,
        encoder: &'a mut opendesk_codec::ZlibEncoder,
        latency: &'a Latency,
        clock: Instant,
    ) -> FrameStream<'a> {
        FrameStream {
            capturer,
            encoder,
            codec: CodecKind::Zlib,
            interval: Duration::ZERO,
            clock,
            latency,
            stop: &STOP,
            on_event: &|_| {},
        }
    }

    #[test]
    fn unchanged_frames_are_not_sent_and_frames_carry_their_codec() {
        let mut capturer = Script {
            frames: [solid(1), solid(1), solid(1), solid(2)].into(),
        };
        let mut encoder = opendesk_codec::ZlibEncoder;
        let latency = Latency::default();
        let mut stream = stream_over(&mut capturer, &mut encoder, &latency, Instant::now());
        let transport = opendesk_transport::LoopbackTransport::default();
        let mut resizes = 0;
        // Ends with an error when the script runs out of frames.
        assert!(stream.run(&transport, |_, _| resizes += 1).is_err());
        assert_eq!(resizes, 1);

        let first = opendesk_transport::decode_frame(&transport.recv().unwrap()).unwrap();
        let second = opendesk_transport::decode_frame(&transport.recv().unwrap()).unwrap();
        assert_eq!(first.codec, CodecKind::Zlib);
        assert!(second.capture_us >= first.capture_us);
        assert!(transport.recv().is_err(), "the repeats must not be sent");
    }

    #[test]
    fn holding_back_stops_when_the_viewer_confirms_or_after_the_stall_limit() {
        let mut capturer = Script::default();
        let mut encoder = opendesk_codec::ZlibEncoder;
        let latency = Latency::default();
        let clock = Instant::now() - Duration::from_secs(10);
        let stream = stream_over(&mut capturer, &mut encoder, &latency, clock);

        // Nothing in flight: no wait.
        let mut flow = FlowControl::default();
        let started = Instant::now();
        stream.hold_back_if_behind(&mut flow);
        assert!(started.elapsed() < Duration::from_millis(100));

        // An overdue frame, already confirmed: no wait.
        flow.on_sent(1000, 100);
        latency.confirmed_us.store(1000, Ordering::Relaxed);
        let started = Instant::now();
        stream.hold_back_if_behind(&mut flow);
        assert!(started.elapsed() < Duration::from_millis(100));

        // An overdue frame, never confirmed: waits, but only up to the limit.
        flow.on_sent(2000, 100);
        let started = Instant::now();
        stream.hold_back_if_behind(&mut flow);
        let waited = started.elapsed();
        assert!(
            waited >= STALL_LIMIT && waited < STALL_LIMIT * 2,
            "{waited:?}"
        );
    }

    #[test]
    fn the_input_thread_closes_the_transport_when_it_ends() {
        let (viewer, transport) = socket_pair();
        let agent_side = transport.clone();
        let thread = std::thread::spawn(move || {
            run_input(
                agent_side.as_ref(),
                None,
                Arc::default(),
                guard(None),
                &|_| {},
                |_| {},
                |_| {},
            )
        });
        drop(viewer);
        thread.join().unwrap();
        // A send blocked on this transport would have been woken by the close.
        let result = (0..100).try_for_each(|_| transport.send(&[0; 65536]));
        assert!(result.is_err());
    }

    #[test]
    fn setting_stop_ends_the_stream() {
        let mut capturer = Script {
            frames: [solid(1)].into(),
        };
        let mut encoder = opendesk_codec::ZlibEncoder;
        let latency = Latency::default();
        let stop = AtomicBool::new(true);
        let mut stream = stream_over(&mut capturer, &mut encoder, &latency, Instant::now());
        stream.stop = &stop;
        let transport = opendesk_transport::LoopbackTransport::default();
        assert!(stream.run(&transport, |_, _| {}).is_ok());
        assert!(transport.recv().is_err(), "nothing should have been sent");
    }

    fn run_collecting_clipboard(
        transport: Arc<TcpTransport>,
    ) -> (
        std::thread::JoinHandle<()>,
        std::sync::mpsc::Receiver<String>,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            run_input(
                transport.as_ref(),
                None,
                Arc::default(),
                guard(None),
                &|_| {},
                |_| {},
                |text| tx.send(text).unwrap(),
            )
        });
        (thread, rx)
    }

    #[test]
    fn clipboard_text_from_the_viewer_reaches_the_callback() {
        use std::io::Write;

        let (mut viewer, transport) = socket_pair();
        let (thread, rx) = run_collecting_clipboard(transport);
        write_hello(&mut viewer, [1; 32]);
        viewer
            .write_all(&opendesk_transport::encode_clipboard("pasted"))
            .unwrap();
        assert_eq!(rx.recv().unwrap(), "pasted");
        drop(viewer);
        thread.join().unwrap();
    }

    #[test]
    fn clipboard_text_before_the_hello_is_ignored() {
        use std::io::Write;

        let (mut viewer, transport) = socket_pair();
        let (thread, rx) = run_collecting_clipboard(transport);
        viewer
            .write_all(&opendesk_transport::encode_clipboard("too early"))
            .unwrap();
        write_hello(&mut viewer, [1; 32]);
        drop(viewer);
        thread.join().unwrap();
        assert!(rx.try_recv().is_err());
    }

    /// Runs a session with no way to control this computer, as when sharing view-only.
    fn chat_received_after(messages: &[Vec<u8>]) -> Vec<String> {
        use std::io::Write;

        let (mut viewer, transport) = socket_pair();
        let (tx, rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            run_input(
                transport.as_ref(),
                None,
                Arc::default(),
                guard(None),
                &|event| {
                    if let HostEvent::Chat(text) = event {
                        tx.send(text).unwrap();
                    }
                },
                |_| {},
                |_| {},
            )
        });
        for message in messages {
            viewer.write_all(message).unwrap();
        }
        drop(viewer);
        thread.join().unwrap();
        rx.try_iter().collect()
    }

    #[test]
    fn chat_from_the_viewer_arrives_even_when_view_only() {
        let hello = opendesk_transport::encode_hello(&[1; 32]).to_vec();
        let chat = opendesk_transport::encode_chat("hello");
        assert_eq!(chat_received_after(&[hello, chat]), ["hello"]);
    }

    #[test]
    fn chat_before_the_hello_is_ignored() {
        let hello = opendesk_transport::encode_hello(&[1; 32]).to_vec();
        let chat = opendesk_transport::encode_chat("too early");
        assert!(chat_received_after(&[chat, hello]).is_empty());
    }

    #[test]
    fn view_only_still_drains_input_so_the_viewer_cannot_stall() {
        let (mut viewer, transport) = socket_pair();
        let thread = std::thread::spawn(move || {
            run_input(
                transport.as_ref(),
                None,
                Arc::default(),
                guard(None),
                &|_| {},
                |_| {},
                |_| {},
            )
        });
        // Far more than the socket buffers hold, so this only finishes if read.
        viewer.set_write_timeout(Some(TIMEOUT)).unwrap();
        for _ in 0..500_000 {
            write_event(&mut viewer, &InputEvent::MouseMove { x: 1, y: 1 });
        }
        drop(viewer);
        thread.join().unwrap();
    }

    #[test]
    fn run_input_stops_on_malformed_input() {
        use std::io::Write;

        let (mut viewer, transport) = socket_pair();
        let thread = std::thread::spawn(move || {
            run_input(
                transport.as_ref(),
                Some(Box::new(Recorder::default())),
                Arc::default(),
                guard(None),
                &|_| {},
                |_| {},
                |_| {},
            )
        });
        viewer.write_all(b"this is not a message").unwrap();
        thread.join().unwrap();
    }
}
