//! The "let others connect to this computer" side, running in the background for as
//! long as the app is open: answers discovery, checks passcodes, asks the person at
//! this computer, and runs sessions.

use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context;
use opendesk_codec::CodecKind;
use opendesk_input::InputInjector;
use opendesk_session::chat::Chat;
use opendesk_session::consent::{await_host_decision, read_request};
use opendesk_session::files::{default_save_dir, FileTransfers};
use opendesk_session::host::{run_host_session, HostConfig, HostEvent, InputGuard, LogInjector};
use opendesk_transport::discovery::{spawn_responder, Responder};
use opendesk_transport::machine_fingerprint;
use opendesk_transport::secure::{host_handshake, HandshakeError, HostStatus};
use opendesk_transport::session_code::generate_passcode;
use opendesk_transport::Transport;

/// Fixed so a firewall rule can name it. Falls back to any free port if it's taken.
const PREFERRED_PORT: u16 = 47100;
/// Wrong guesses before the passcode changes and connections pause.
const MAX_WRONG_PASSCODES: u32 = 5;
/// The first pause. Each further one doubles, up to the maximum, as a four-digit
/// passcode has to rely on guesses being slow.
const LOCKOUT: Duration = Duration::from_secs(30);
const MAX_LOCKOUT: Duration = Duration::from_secs(15 * 60);
/// An unanswered request counts as a refusal.
pub const DECISION_TIMEOUT: Duration = Duration::from_secs(60);
const STREAM_FPS: u32 = 30;

/// The answer to a connection request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decision {
    pub allow_control: bool,
    pub share_clipboard: bool,
    /// Let them look through this computer's folders and copy files either way.
    pub share_files: bool,
}

/// What the host side is doing, for the interface to show.
#[derive(Default)]
pub enum HostPhase {
    #[default]
    Idle,
    /// Someone with the right passcode is waiting for an answer.
    Incoming {
        name: String,
        address: String,
        since: Instant,
        answer: mpsc::Sender<Option<Decision>>,
    },
    /// Waiting for the system's own screen sharing prompt, then streaming.
    Sharing {
        name: String,
        control: ControlState,
        share_clipboard: bool,
        share_files: bool,
        started: Instant,
        chat: Arc<Chat>,
        files: Arc<FileTransfers>,
        stop: Arc<AtomicBool>,
        transport: Arc<dyn Transport>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlState {
    /// They can use the mouse and keyboard.
    Allowed,
    /// The person chose to share the screen only.
    ViewOnly,
    /// Input can't be injected on this computer, usually a permissions problem.
    Unavailable,
    /// Both ends are this computer, where input would feed back on itself.
    SameMachine,
}

pub struct HostShared {
    pub id: String,
    computer_name: String,
    pub passcode: Mutex<String>,
    pub phase: Mutex<HostPhase>,
    /// The latest thing worth telling the person, such as failed attempts.
    pub notice: Mutex<Option<String>>,
    /// Why others can't connect, if the service couldn't start.
    pub problem: Mutex<Option<String>>,
    wake: Box<dyn Fn() + Send + Sync>,
}

impl HostShared {
    fn set_phase(&self, phase: HostPhase) {
        *self.phase.lock().unwrap() = phase;
        (self.wake)();
    }

    fn set_notice(&self, notice: Option<String>) {
        *self.notice.lock().unwrap() = notice;
        (self.wake)();
    }

    /// Give up the current passcode and make a new one.
    pub fn new_passcode(&self) {
        *self.passcode.lock().unwrap() = generate_passcode();
        (self.wake)();
    }

    /// End the current session, or refuse a waiting request.
    pub fn disconnect(&self) {
        if let HostPhase::Sharing {
            stop, transport, ..
        } = &*self.phase.lock().unwrap()
        {
            stop.store(true, Ordering::Relaxed);
            transport.close();
        }
    }

    pub fn answer_request(&self, decision: Option<Decision>) {
        if let HostPhase::Incoming { answer, .. } = &*self.phase.lock().unwrap() {
            let _ = answer.send(decision);
        }
    }

    /// Who this computer is being shared with.
    pub fn sharing_with(&self) -> Option<String> {
        match &*self.phase.lock().unwrap() {
            HostPhase::Sharing { name, .. } => Some(name.clone()),
            _ => None,
        }
    }

    /// The files going to and from the session being shared, if there is one.
    pub fn files(&self) -> Option<Arc<FileTransfers>> {
        match &*self.phase.lock().unwrap() {
            HostPhase::Sharing { files, .. } => Some(files.clone()),
            _ => None,
        }
    }

    /// The conversation of the session being shared, if there is one.
    pub fn chat(&self) -> Option<Arc<Chat>> {
        match &*self.phase.lock().unwrap() {
            HostPhase::Sharing { chat, .. } => Some(chat.clone()),
            _ => None,
        }
    }

    fn is_occupied(&self) -> bool {
        !matches!(*self.phase.lock().unwrap(), HostPhase::Idle)
    }
}

/// Keeps track of wrong guesses. Pure logic, so it can be tested without a network.
#[derive(Debug, Default)]
struct GuessLimiter {
    wrong: u32,
    /// Pauses so far, since the last correct passcode.
    lockouts: u32,
    locked_until: Option<Instant>,
}

#[derive(Debug, PartialEq, Eq)]
enum GuessOutcome {
    /// Keep going, with this many so far.
    Counted(u32),
    /// That was too many: change the passcode and pause for this long.
    LockedOut(Duration),
}

impl GuessLimiter {
    fn is_locked(&mut self, now: Instant) -> bool {
        match self.locked_until {
            Some(until) if now < until => true,
            Some(_) => {
                self.locked_until = None;
                false
            }
            None => false,
        }
    }

    fn record_wrong(&mut self, now: Instant) -> GuessOutcome {
        self.wrong += 1;
        if self.wrong >= MAX_WRONG_PASSCODES {
            self.wrong = 0;
            let pause = LOCKOUT
                .saturating_mul(2u32.saturating_pow(self.lockouts))
                .min(MAX_LOCKOUT);
            self.lockouts = self.lockouts.saturating_add(1);
            self.locked_until = Some(now + pause);
            GuessOutcome::LockedOut(pause)
        } else {
            GuessOutcome::Counted(self.wrong)
        }
    }

    fn record_success(&mut self) {
        self.wrong = 0;
        self.lockouts = 0;
    }
}

fn bind_listener() -> anyhow::Result<TcpListener> {
    TcpListener::bind((Ipv4Addr::UNSPECIFIED, PREFERRED_PORT))
        .or_else(|_| TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)))
        .context("cannot open a network port")
}

/// Start the service. Problems are reported through `problem` rather than stopping
/// the app, which can still connect out to other computers.
pub fn start(
    id: String,
    computer_name: String,
    wake: Box<dyn Fn() + Send + Sync>,
) -> Arc<HostShared> {
    let shared = Arc::new(HostShared {
        id,
        computer_name,
        passcode: Mutex::new(generate_passcode()),
        phase: Mutex::default(),
        notice: Mutex::default(),
        problem: Mutex::default(),
        wake,
    });
    let service = shared.clone();
    std::thread::spawn(move || {
        if let Err(e) = run_listener(&service) {
            *service.problem.lock().unwrap() = Some(format!("{e:#}"));
            (service.wake)();
        }
    });
    shared
}

fn run_listener(shared: &Arc<HostShared>) -> anyhow::Result<()> {
    let listener = bind_listener()?;
    let port = listener.local_addr()?.port();
    let _responder: Responder = spawn_responder(shared.id.clone(), port)?;
    let mut limiter = GuessLimiter::default();
    for stream in listener.incoming() {
        let Ok(stream) = stream else {
            continue;
        };
        // One at a time, so that passcode guesses can't be made in parallel.
        handle_connection(shared, stream, &mut limiter);
    }
    Ok(())
}

fn handle_connection(shared: &Arc<HostShared>, stream: TcpStream, limiter: &mut GuessLimiter) {
    let peer = stream.peer_addr().ok();
    let now = Instant::now();
    let status = if limiter.is_locked(now) {
        HostStatus::LockedOut
    } else if shared.is_occupied() {
        HostStatus::Busy
    } else {
        HostStatus::Ready
    };
    let passcode = shared.passcode.lock().unwrap().clone();
    match host_handshake(stream, &shared.id, &passcode, status) {
        Ok(transport) => {
            limiter.record_success();
            let shared = shared.clone();
            std::thread::spawn(move || run_request(&shared, Arc::new(transport), peer));
        }
        Err(HandshakeError::WrongPasscode) => match limiter.record_wrong(Instant::now()) {
            GuessOutcome::Counted(count) => shared.set_notice(Some(format!(
                "Someone tried to connect with a wrong passcode ({count} of {MAX_WRONG_PASSCODES})."
            ))),
            GuessOutcome::LockedOut(pause) => {
                shared.new_passcode();
                shared.set_notice(Some(format!(
                    "Too many wrong passcodes, so the passcode has been changed and connections \
                     are paused for {} seconds.",
                    pause.as_secs()
                )));
            }
        },
        Err(_) => {}
    }
}

/// From a correct passcode to the end of the session.
fn run_request(shared: &Arc<HostShared>, transport: Arc<dyn Transport>, peer: Option<SocketAddr>) {
    let Ok(name) = read_request(transport.as_ref()) else {
        transport.close();
        return;
    };
    let (answer, decision) = mpsc::channel();
    shared.set_phase(HostPhase::Incoming {
        name: name.clone(),
        address: peer.map(|p| p.ip().to_string()).unwrap_or_default(),
        since: Instant::now(),
        answer,
    });

    let mut chosen = None;
    let allowed = await_host_decision(transport.as_ref(), &shared.computer_name, || {
        chosen = decision.recv_timeout(DECISION_TIMEOUT).ok().flatten();
        chosen.is_some()
    })
    .unwrap_or(false);

    if let (true, Some(decision)) = (allowed, chosen) {
        shared.set_notice(None);
        run_session(shared, transport.clone(), name, decision);
    }
    transport.close();
    // A passcode works for one session, however it went.
    shared.new_passcode();
    shared.set_phase(HostPhase::Idle);
}

/// The injector for a session, and what that means for the person's status display.
fn make_injector(decision: Decision) -> (Option<Box<dyn InputInjector>>, ControlState) {
    if !decision.allow_control {
        return (None, ControlState::ViewOnly);
    }
    // Shows what input arrives without touching the desktop, for testing.
    if std::env::var_os("OPENDESK_TEST_LOG_INPUT").is_some() {
        return (Some(Box::new(LogInjector)), ControlState::Allowed);
    }
    match opendesk_input::create_injector() {
        Ok(injector) => (Some(injector), ControlState::Allowed),
        Err(_) => (None, ControlState::Unavailable),
    }
}

fn run_session(
    shared: &Arc<HostShared>,
    transport: Arc<dyn Transport>,
    name: String,
    decision: Decision,
) {
    let (injector, control) = make_injector(decision);
    let stop = Arc::new(AtomicBool::new(false));
    let chat = Chat::start(transport.clone());
    let waker = shared.clone();
    let files = FileTransfers::start(
        transport.clone(),
        default_save_dir(),
        decision.share_files,
        Box::new(move || (waker.wake)()),
    );
    shared.set_phase(HostPhase::Sharing {
        name,
        control,
        share_clipboard: decision.share_clipboard,
        share_files: decision.share_files,
        started: Instant::now(),
        chat: chat.clone(),
        files: files.clone(),
        stop: stop.clone(),
        transport: transport.clone(),
    });
    let on_event: Arc<dyn Fn(HostEvent) + Send + Sync> = {
        let shared = shared.clone();
        Arc::new(move |event| match event {
            HostEvent::SameMachine => {
                if let HostPhase::Sharing { control, .. } = &mut *shared.phase.lock().unwrap() {
                    *control = ControlState::SameMachine;
                }
                (shared.wake)();
            }
            HostEvent::Chat(text) => {
                chat.received(&text);
                (shared.wake)();
            }
            HostEvent::File(message) => files.handle(message),
            HostEvent::Status(_) | HostEvent::Stats(_) => {}
        })
    };
    let result = run_host_session(
        transport,
        HostConfig {
            codec: CodecKind::H264,
            fps: STREAM_FPS,
            bitrate_bps: None,
            injector,
            guard: InputGuard {
                own_fingerprint: machine_fingerprint(&shared.id),
                keep_input_on_same_machine: false,
            },
            share_clipboard: decision.share_clipboard,
        },
        stop,
        on_event,
    );
    if let Err(e) = result {
        shared.set_notice(Some(format!("The session stopped: {e:#}")));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrong_guesses_count_up_then_lock() {
        let mut limiter = GuessLimiter::default();
        let now = Instant::now();
        for count in 1..MAX_WRONG_PASSCODES {
            assert_eq!(limiter.record_wrong(now), GuessOutcome::Counted(count));
            assert!(!limiter.is_locked(now));
        }
        assert_eq!(limiter.record_wrong(now), GuessOutcome::LockedOut(LOCKOUT));
        assert!(limiter.is_locked(now));
    }

    #[test]
    fn the_lockout_ends_and_starts_a_fresh_count() {
        let mut limiter = GuessLimiter::default();
        let now = Instant::now();
        for _ in 0..MAX_WRONG_PASSCODES {
            limiter.record_wrong(now);
        }
        assert!(limiter.is_locked(now + LOCKOUT - Duration::from_millis(1)));
        assert!(!limiter.is_locked(now + LOCKOUT));
        assert_eq!(
            limiter.record_wrong(now + LOCKOUT),
            GuessOutcome::Counted(1)
        );
    }

    /// Runs enough wrong guesses to cause one pause, and returns its length.
    fn next_pause(limiter: &mut GuessLimiter, now: Instant) -> Duration {
        for _ in 1..MAX_WRONG_PASSCODES {
            limiter.record_wrong(now);
        }
        match limiter.record_wrong(now) {
            GuessOutcome::LockedOut(pause) => pause,
            other => panic!("expected a pause, got {other:?}"),
        }
    }

    #[test]
    fn each_pause_doubles_up_to_the_maximum() {
        let mut limiter = GuessLimiter::default();
        let now = Instant::now();
        let pauses: Vec<u64> = (0..8)
            .map(|_| next_pause(&mut limiter, now).as_secs())
            .collect();
        assert_eq!(pauses, [30, 60, 120, 240, 480, 900, 900, 900]);
        // And it can't overflow, however long someone keeps going.
        for _ in 0..100 {
            assert_eq!(next_pause(&mut limiter, now), MAX_LOCKOUT);
        }
    }

    #[test]
    fn a_correct_passcode_resets_the_pauses_too() {
        let mut limiter = GuessLimiter::default();
        let now = Instant::now();
        next_pause(&mut limiter, now);
        next_pause(&mut limiter, now);
        limiter.record_success();
        assert_eq!(next_pause(&mut limiter, now), LOCKOUT);
    }

    #[test]
    fn a_correct_passcode_resets_the_count() {
        let mut limiter = GuessLimiter::default();
        let now = Instant::now();
        limiter.record_wrong(now);
        limiter.record_wrong(now);
        limiter.record_success();
        assert_eq!(limiter.record_wrong(now), GuessOutcome::Counted(1));
    }

    fn free_service() -> Arc<HostShared> {
        Arc::new(HostShared {
            id: "123456789".to_string(),
            computer_name: "Office".to_string(),
            passcode: Mutex::new("AAAA-BBBB".to_string()),
            phase: Mutex::default(),
            notice: Mutex::default(),
            problem: Mutex::default(),
            wake: Box::new(|| {}),
        })
    }

    fn connect_viewer(
        shared: &Arc<HostShared>,
        limiter: &mut GuessLimiter,
        passcode: &str,
    ) -> Result<opendesk_transport::secure::SecureTransport, HandshakeError> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let viewer = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (host, _) = listener.accept().unwrap();
        let id = shared.id.clone();
        let passcode = passcode.to_string();
        let thread = std::thread::spawn(move || {
            opendesk_transport::secure::viewer_handshake(viewer, &id, &passcode)
        });
        handle_connection(shared, host, limiter);
        thread.join().unwrap()
    }

    #[test]
    fn five_wrong_passcodes_change_it_and_block_even_the_right_one() {
        let shared = free_service();
        let mut limiter = GuessLimiter::default();
        let original = shared.passcode.lock().unwrap().clone();
        for _ in 0..MAX_WRONG_PASSCODES {
            let result = connect_viewer(&shared, &mut limiter, "WRONG-PASS");
            assert!(matches!(result, Err(HandshakeError::WrongPasscode)));
        }
        assert_ne!(*shared.passcode.lock().unwrap(), original);
        assert!(shared.notice.lock().unwrap().is_some());

        let current = shared.passcode.lock().unwrap().clone();
        let result = connect_viewer(&shared, &mut limiter, &current);
        assert!(matches!(result, Err(HandshakeError::LockedOut)));
    }

    #[test]
    fn a_busy_host_refuses_even_the_right_passcode() {
        let shared = free_service();
        let (answer, _keep) = mpsc::channel();
        shared.set_phase(HostPhase::Incoming {
            name: "someone".to_string(),
            address: String::new(),
            since: Instant::now(),
            answer,
        });
        let mut limiter = GuessLimiter::default();
        let result = connect_viewer(&shared, &mut limiter, "AAAA-BBBB");
        assert!(matches!(result, Err(HandshakeError::Busy)));
    }

    #[test]
    fn rejecting_ends_it_without_a_session_and_changes_the_passcode() {
        let shared = free_service();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let viewer_stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (host_stream, _) = listener.accept().unwrap();
        let viewer_thread = std::thread::spawn(move || {
            let transport = opendesk_transport::secure::viewer_handshake(
                viewer_stream,
                "123456789",
                "AAAA-BBBB",
            )
            .unwrap();
            opendesk_session::consent::request_access(&transport, "Laptop")
        });
        let mut limiter = GuessLimiter::default();
        handle_connection(&shared, host_stream, &mut limiter);

        // Wait for the request to show up, then refuse it.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if matches!(*shared.phase.lock().unwrap(), HostPhase::Incoming { .. }) {
                break;
            }
            assert!(Instant::now() < deadline, "the request never arrived");
            std::thread::sleep(Duration::from_millis(5));
        }
        shared.answer_request(None);
        assert_eq!(viewer_thread.join().unwrap().unwrap(), None);

        let deadline = Instant::now() + Duration::from_secs(5);
        while shared.is_occupied() {
            assert!(Instant::now() < deadline, "never returned to idle");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_ne!(*shared.passcode.lock().unwrap(), "AAAA-BBBB");
    }
}
