//! The host's approval, enforced by the order of the protocol rather than by the
//! interface: after the passcode handshake the viewer may only say who it is, and
//! nothing else happens until the host answers. Capture and input only start after
//! [`await_host_decision`] returns true, in code the viewer has no way of reaching.
//!
//! ```text
//! viewer -> host:  "ODJ1" | name, UTF-8
//! host -> viewer:  "ODD1" | 1 and the host's name to accept, or 0 to reject
//! ```
//! A computer that refuses gives nothing away, not even its name.

use anyhow::{bail, ensure, Context};
use opendesk_transport::Transport;

const REQUEST_MAGIC: &[u8; 4] = b"ODJ1";
const DECISION_MAGIC: &[u8; 4] = b"ODD1";
const MAX_NAME_CHARS: usize = 64;

/// Make a name from the network safe to show: no control characters, limited length.
fn clean_name(raw: &str) -> String {
    let name: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME_CHARS)
        .collect();
    let name = name.trim();
    if name.is_empty() {
        "Unnamed computer".to_string()
    } else {
        name.to_string()
    }
}

/// Viewer: ask to connect and wait for the host's answer. `Some` holds the host's name
/// if it accepted.
pub fn request_access(transport: &dyn Transport, own_name: &str) -> anyhow::Result<Option<String>> {
    let mut request = REQUEST_MAGIC.to_vec();
    request.extend_from_slice(clean_name(own_name).as_bytes());
    transport.send(&request)?;

    let reply = transport
        .recv()
        .context("the connection closed before the other computer answered")?;
    ensure!(
        reply.len() >= 5 && &reply[..4] == DECISION_MAGIC,
        "unexpected reply to a connection request"
    );
    match reply[4] {
        0 => Ok(None),
        1 => Ok(Some(clean_name(&String::from_utf8_lossy(&reply[5..])))),
        other => bail!("unknown decision {other}"),
    }
}

/// Host: read who is asking. Anything but a request ends the session.
pub fn read_request(transport: &dyn Transport) -> anyhow::Result<String> {
    let request = transport.recv()?;
    ensure!(
        request.len() >= 4 && &request[..4] == REQUEST_MAGIC,
        "expected a connection request"
    );
    Ok(clean_name(&String::from_utf8_lossy(&request[4..])))
}

/// Host: `decide` waits for the person's answer, and only a true from it lets the
/// session go ahead. The viewer is told either way.
pub fn await_host_decision(
    transport: &dyn Transport,
    own_name: &str,
    decide: impl FnOnce() -> bool,
) -> anyhow::Result<bool> {
    let accepted = decide();
    let mut reply = DECISION_MAGIC.to_vec();
    reply.push(u8::from(accepted));
    if accepted {
        reply.extend_from_slice(clean_name(own_name).as_bytes());
    }
    transport.send(&reply)?;
    Ok(accepted)
}

#[cfg(test)]
mod tests {
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use opendesk_transport::secure::{host_handshake, viewer_handshake, HostStatus};

    use super::*;

    const ID: &str = "123456789";
    const CODE: &str = "K7QM-3XNP";

    fn secure_pair() -> (
        Arc<opendesk_transport::secure::SecureTransport>,
        Arc<opendesk_transport::secure::SecureTransport>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let viewer = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (host, _) = listener.accept().unwrap();
        let host =
            std::thread::spawn(move || host_handshake(host, ID, CODE, HostStatus::Ready).unwrap());
        let viewer = viewer_handshake(viewer, ID, CODE).unwrap();
        (Arc::new(host.join().unwrap()), Arc::new(viewer))
    }

    #[test]
    fn accepting_tells_the_viewer() {
        let (host, viewer) = secure_pair();
        let asking = std::thread::spawn(move || request_access(viewer.as_ref(), "Laptop"));
        assert_eq!(read_request(host.as_ref()).unwrap(), "Laptop");
        assert!(await_host_decision(host.as_ref(), "Office", || true).unwrap());
        assert_eq!(asking.join().unwrap().unwrap().as_deref(), Some("Office"));
    }

    #[test]
    fn rejecting_tells_the_viewer() {
        let (host, viewer) = secure_pair();
        let asking = std::thread::spawn(move || request_access(viewer.as_ref(), "Laptop"));
        read_request(host.as_ref()).unwrap();
        assert!(!await_host_decision(host.as_ref(), "Office", || false).unwrap());
        assert_eq!(asking.join().unwrap().unwrap(), None);
    }

    #[test]
    fn the_viewer_gets_nothing_until_the_host_decides() {
        let (host, viewer) = secure_pair();
        let answered = Arc::new(AtomicBool::new(false));
        let answered_copy = answered.clone();
        let asking = std::thread::spawn(move || {
            let result = request_access(viewer.as_ref(), "Laptop");
            answered_copy.store(true, Ordering::SeqCst);
            result
        });
        read_request(host.as_ref()).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert!(
            !answered.load(Ordering::SeqCst),
            "answered before the host chose"
        );
        await_host_decision(host.as_ref(), "Office", || true).unwrap();
        assert!(asking.join().unwrap().unwrap().is_some());
    }

    #[test]
    fn a_refusal_does_not_reveal_the_hosts_name() {
        let (host, viewer) = secure_pair();
        let peek = std::thread::spawn(move || {
            viewer.send(b"ODJ1Laptop").unwrap();
            viewer.recv().unwrap()
        });
        read_request(host.as_ref()).unwrap();
        await_host_decision(host.as_ref(), "Secret-Name", || false).unwrap();
        assert_eq!(peek.join().unwrap(), b"ODD1\x00");
    }

    #[test]
    fn a_hostile_host_name_is_cleaned() {
        let (host, viewer) = secure_pair();
        let asking = std::thread::spawn(move || request_access(viewer.as_ref(), "Laptop"));
        read_request(host.as_ref()).unwrap();
        host.send(b"ODD1\x01bad\nname").unwrap();
        assert_eq!(asking.join().unwrap().unwrap().as_deref(), Some("badname"));
    }

    #[test]
    fn a_viewer_that_skips_the_request_is_refused() {
        let (host, viewer) = secure_pair();
        viewer.send(b"ODI1 pretending to be input").unwrap();
        assert!(read_request(host.as_ref()).is_err());
    }

    #[test]
    fn a_forged_decision_is_not_believed() {
        let (host, viewer) = secure_pair();
        let asking = std::thread::spawn(move || request_access(viewer.as_ref(), "Laptop"));
        read_request(host.as_ref()).unwrap();
        host.send(b"ODD1\x07").unwrap();
        assert!(asking.join().unwrap().is_err());
    }

    #[test]
    fn names_are_cleaned() {
        assert_eq!(clean_name("  Laptop  "), "Laptop");
        assert_eq!(clean_name("a\nb\x1b[31m"), "ab[31m");
        assert_eq!(clean_name(""), "Unnamed computer");
        assert_eq!(clean_name("\n\t"), "Unnamed computer");
        assert_eq!(clean_name(&"x".repeat(500)).chars().count(), MAX_NAME_CHARS);
    }
}
