//! Messages between the agent or viewer and the signaling server, as JSON text
//! over a WebSocket.
//!
//! The server pairs one agent with one viewer by session code, then relays each
//! `Signal` payload to the other side without looking inside. Video and input
//! never pass through it.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Until authentication arrives, the code is all that protects a session, so
/// short ones are refused.
pub const MIN_CODE_LEN: usize = 8;
pub const MAX_CODE_LEN: usize = 64;
/// Largest message either side may send. SDP and ICE candidates fit easily.
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    /// An agent offers a session under this code.
    Register { code: String },
    /// A viewer asks to connect to the session with this code.
    Join { code: String },
    /// Opaque data for the other side.
    Signal { payload: Value },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    /// To an agent: the code is now yours.
    Registered,
    /// To a viewer: you're paired with the agent.
    Joined,
    /// To an agent: a viewer has joined.
    PeerJoined,
    /// To either: the other side has gone.
    PeerLeft,
    /// Opaque data from the other side.
    Signal {
        payload: Value,
    },
    Error {
        message: String,
    },
}

/// Check a session code, returning why it's unacceptable.
pub fn validate_code(code: &str) -> Result<(), String> {
    if code.len() < MIN_CODE_LEN || code.len() > MAX_CODE_LEN {
        return Err(format!(
            "session code must be {MIN_CODE_LEN} to {MAX_CODE_LEN} characters"
        ));
    }
    if !code
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("session code may only use letters, digits, - and _".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_validated() {
        assert!(validate_code("abcd-1234_XY").is_ok());
        assert!(validate_code("short").is_err());
        assert!(validate_code(&"a".repeat(MAX_CODE_LEN + 1)).is_err());
        assert!(validate_code("has space in it").is_err());
        assert!(validate_code("ünicode-code").is_err());
    }

    #[test]
    fn wire_format_is_stable() {
        let m = ClientMessage::Register {
            code: "abc".to_string(),
        };
        assert_eq!(
            serde_json::to_string(&m).unwrap(),
            r#"{"type":"register","code":"abc"}"#
        );
        assert_eq!(
            serde_json::to_string(&ServerMessage::PeerJoined).unwrap(),
            r#"{"type":"peer_joined"}"#
        );
    }

    #[test]
    fn payload_passes_through_untouched() {
        let raw = r#"{"type":"signal","payload":{"any":["thing",1,null]}}"#;
        let m: ClientMessage = serde_json::from_str(raw).unwrap();
        assert_eq!(serde_json::to_string(&m).unwrap(), raw);
    }
}
