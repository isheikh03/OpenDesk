//! The "connect to another computer" side: from a typed ID and passcode to a running
//! session, on a background thread.

use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use opendesk_session::consent::request_access;
use opendesk_transport::discovery::find_host;
use opendesk_transport::secure::{viewer_handshake, HandshakeError};
use opendesk_transport::session_code::normalize_id;
use opendesk_transport::{encode_hello, machine_fingerprint, Transport, UNKNOWN_FINGERPRINT};

const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(4);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// A connection that was accepted, and who it's to.
pub struct Connection {
    pub transport: Arc<dyn Transport>,
    pub id: String,
    pub host_name: String,
}

/// How far a connection attempt has got.
#[derive(Default)]
pub enum ClientPhase {
    #[default]
    Idle,
    Searching,
    Authenticating,
    /// The passcode was right; the other person hasn't answered yet.
    WaitingForAcceptance,
    Connected(Connection),
    Failed(String),
}

pub struct ClientShared {
    pub phase: Mutex<ClientPhase>,
    /// Set when the person cancels, so a finishing attempt knows to back out.
    cancelled: Mutex<Arc<AtomicBool>>,
    /// The attempt's connection, once there is one, so cancelling can end it.
    active: Mutex<Option<Arc<dyn Transport>>>,
    wake: Box<dyn Fn() + Send + Sync>,
}

impl ClientShared {
    pub fn new(wake: Box<dyn Fn() + Send + Sync>) -> Arc<Self> {
        Arc::new(Self {
            phase: Mutex::default(),
            cancelled: Mutex::default(),
            active: Mutex::default(),
            wake,
        })
    }

    fn set(&self, phase: ClientPhase) {
        *self.phase.lock().unwrap() = phase;
        (self.wake)();
    }

    pub fn is_idle_or_failed(&self) -> bool {
        matches!(
            *self.phase.lock().unwrap(),
            ClientPhase::Idle | ClientPhase::Failed(_)
        )
    }

    pub fn reset(&self) {
        self.set(ClientPhase::Idle);
    }

    pub fn fail(&self, message: String) {
        self.set(ClientPhase::Failed(message));
    }

    pub fn cancel(&self) {
        self.cancelled.lock().unwrap().store(true, Ordering::SeqCst);
        if let Some(active) = self.active.lock().unwrap().take() {
            active.close();
        }
        self.set(ClientPhase::Idle);
    }
}

pub const NOT_FOUND_HELP: &str =
    "No computer with that ID answered. Check the ID and the network. \
On a Windows computer, press \"Allow through firewall\" in OpenDesk.";

/// Start connecting. `own_id` catches someone typing this computer's own ID.
pub fn connect(
    shared: &Arc<ClientShared>,
    typed_id: &str,
    passcode: String,
    own_id: &str,
    own_name: String,
) {
    let Some(id) = normalize_id(typed_id) else {
        shared.fail("An ID has 9 digits.".to_string());
        return;
    };
    if id == own_id {
        shared.fail(
            "That's this computer's own ID. Enter the ID shown on the other computer.".to_string(),
        );
        return;
    }
    if passcode.trim().is_empty() {
        shared.fail("Enter the passcode shown on the other computer.".to_string());
        return;
    }

    let cancelled = Arc::new(AtomicBool::new(false));
    *shared.cancelled.lock().unwrap() = cancelled.clone();
    shared.set(ClientPhase::Searching);
    let shared = shared.clone();
    std::thread::spawn(move || {
        let result = attempt(&shared, &id, &passcode, &own_name, &cancelled);
        *shared.active.lock().unwrap() = None;
        if cancelled.load(Ordering::SeqCst) {
            if let Ok(connection) = result {
                connection.transport.close();
            }
            return;
        }
        match result {
            Ok(connection) => shared.set(ClientPhase::Connected(connection)),
            Err(message) => shared.fail(message),
        }
    });
}

fn describe(error: HandshakeError) -> String {
    match error {
        HandshakeError::WrongPasscode => {
            "That passcode isn't right. Check it on the other computer, as it changes after every session.".to_string()
        }
        HandshakeError::Busy => "That computer is already in a session.".to_string(),
        HandshakeError::LockedOut => {
            "Too many wrong passcodes were tried, so that computer has paused connections. Wait a few minutes and use its new passcode.".to_string()
        }
        HandshakeError::Other(e) => format!("Couldn't connect: {e:#}"),
    }
}

fn attempt(
    shared: &Arc<ClientShared>,
    id: &str,
    passcode: &str,
    own_name: &str,
    cancelled: &AtomicBool,
) -> Result<Connection, String> {
    let address: SocketAddr = find_host(id, DISCOVERY_TIMEOUT)
        .map_err(|e| format!("Couldn't search the network: {e:#}"))?
        .ok_or_else(|| NOT_FOUND_HELP.to_string())?;
    if cancelled.load(Ordering::SeqCst) {
        return Err("cancelled".to_string());
    }

    shared.set(ClientPhase::Authenticating);
    let stream = TcpStream::connect_timeout(&address, CONNECT_TIMEOUT).map_err(|e| {
        format!(
            "Found that computer, but couldn't connect to it: {e}. A firewall may be blocking it."
        )
    })?;
    let transport: Arc<dyn Transport> =
        Arc::new(viewer_handshake(stream, id, passcode).map_err(describe)?);
    *shared.active.lock().unwrap() = Some(transport.clone());

    if cancelled.load(Ordering::SeqCst) {
        return Err("cancelled".to_string());
    }
    shared.set(ClientPhase::WaitingForAcceptance);
    let answer = request_access(transport.as_ref(), own_name)
        .map_err(|e| format!("The connection ended before the other computer answered: {e:#}"))?;
    let Some(host_name) = answer else {
        transport.close();
        return Err("The other computer declined the connection.".to_string());
    };

    let fingerprint = machine_fingerprint(id).unwrap_or(UNKNOWN_FINGERPRINT);
    transport
        .send(&encode_hello(&fingerprint))
        .map_err(|e| format!("The connection was lost: {e:#}"))?;
    Ok(Connection {
        transport,
        id: id.to_string(),
        host_name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared() -> Arc<ClientShared> {
        ClientShared::new(Box::new(|| {}))
    }

    fn failure(shared: &ClientShared) -> String {
        match &*shared.phase.lock().unwrap() {
            ClientPhase::Failed(message) => message.clone(),
            _ => panic!("expected a failure"),
        }
    }

    #[test]
    fn bad_ids_are_caught_before_touching_the_network() {
        let s = shared();
        connect(
            &s,
            "12345",
            "code".to_string(),
            "999999999",
            "me".to_string(),
        );
        assert!(failure(&s).contains("9 digits"));
    }

    #[test]
    fn connecting_to_yourself_is_explained() {
        let s = shared();
        connect(
            &s,
            "999 999 999",
            "code".to_string(),
            "999999999",
            "me".to_string(),
        );
        assert!(failure(&s).contains("own ID"));
    }

    #[test]
    fn a_missing_passcode_is_caught() {
        let s = shared();
        connect(
            &s,
            "123456789",
            "  ".to_string(),
            "999999999",
            "me".to_string(),
        );
        assert!(failure(&s).contains("passcode"));
    }

    #[test]
    fn errors_are_put_in_plain_words() {
        assert!(describe(HandshakeError::WrongPasscode).contains("passcode"));
        assert!(describe(HandshakeError::Busy).contains("already"));
        assert!(describe(HandshakeError::LockedOut).contains("new passcode"));
    }
}
