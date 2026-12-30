//! Wire format for what the viewer sends. Sizes are fixed or tightly limited, so a
//! peer can't make the agent buffer much on this path:
//!
//! ```text
//! hello:       magic "ODH1" | machine fingerprint, 32 bytes
//! input:       magic "ODI1" | event u8 | a i32 | b i32
//! frame shown: magic "ODS1" | capture_us u64
//! clipboard:   magic "ODC1" | length u32 | UTF-8 text
//! chat:        magic "ODT1" | length u32 | UTF-8 text
//! ```
//! The clipboard and chat messages go in both directions.
//! Integers are big-endian. The hello comes first, and lets the agent spot a
//! viewer on its own machine. A frame-shown report echoes a frame's `capture_us`
//! once it is on screen. For input, `a` and `b` depend on the event:
//!
//! | event | meaning     | a       | b                |
//! |-------|-------------|---------|------------------|
//! | 0     | mouse move  | x       | y                |
//! | 1     | mouse button| button  | pressed (0 or 1) |
//! | 2     | scroll      | dx      | dy               |
//! | 3     | key         | code    | pressed (0 or 1) |

use std::io::{Read, Write};

use anyhow::{bail, ensure, Context};
use opendesk_input::{InputEvent, MouseButton};

use crate::Fingerprint;

pub const INPUT_MAGIC: [u8; 4] = [b'O', b'D', crate::KIND_INPUT, b'1'];
pub const INPUT_LEN: usize = 13;
pub const FRAME_SHOWN_MAGIC: [u8; 4] = [b'O', b'D', crate::KIND_FRAME_SHOWN, b'1'];
pub const FRAME_SHOWN_LEN: usize = 12;
pub const HELLO_MAGIC: [u8; 4] = [b'O', b'D', crate::KIND_HELLO, b'1'];
pub const HELLO_LEN: usize = 36;
pub const CLIPBOARD_MAGIC: [u8; 4] = [b'O', b'D', crate::KIND_CLIPBOARD, b'1'];
pub const CHAT_MAGIC: [u8; 4] = [b'O', b'D', crate::KIND_CHAT, b'1'];
/// Magic, then the length of the text.
const TEXT_HEADER_LEN: usize = 8;
/// The most clipboard text that's shared at once.
pub const MAX_CLIPBOARD_BYTES: usize = 1024 * 1024;
/// The longest chat message.
pub const MAX_CHAT_BYTES: usize = 8 * 1024;

/// Anything the viewer can send to the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewerMessage {
    Hello { fingerprint: Fingerprint },
    Input(InputEvent),
    FrameShown { capture_us: u64 },
    Clipboard(String),
    Chat(String),
    File(crate::FileMessage),
}

pub fn encode_input(event: &InputEvent) -> [u8; INPUT_LEN] {
    let (tag, a, b) = match *event {
        InputEvent::MouseMove { x, y } => (0, x, y),
        InputEvent::MouseButton { button, pressed } => (1, button as i32, i32::from(pressed)),
        InputEvent::Scroll { dx, dy } => (2, dx, dy),
        InputEvent::Key { code, pressed } => (3, code as i32, i32::from(pressed)),
    };
    let mut out = [0; INPUT_LEN];
    out[..4].copy_from_slice(&INPUT_MAGIC);
    out[4] = tag;
    out[5..9].copy_from_slice(&a.to_be_bytes());
    out[9..13].copy_from_slice(&b.to_be_bytes());
    out
}

pub fn decode_input(message: &[u8]) -> anyhow::Result<InputEvent> {
    let bytes: &[u8; INPUT_LEN] = message
        .try_into()
        .with_context(|| format!("input message is {} bytes", message.len()))?;
    ensure!(
        bytes[..4] == INPUT_MAGIC,
        "bad input magic {:?}",
        &bytes[..4]
    );
    let a = i32::from_be_bytes(bytes[5..9].try_into().unwrap());
    let b = i32::from_be_bytes(bytes[9..13].try_into().unwrap());
    let pressed = || match b {
        0 => Ok(false),
        1 => Ok(true),
        _ => bail!("invalid pressed value {b}"),
    };
    Ok(match bytes[4] {
        0 => InputEvent::MouseMove { x: a, y: b },
        1 => InputEvent::MouseButton {
            button: u8::try_from(a)
                .ok()
                .and_then(MouseButton::from_u8)
                .with_context(|| format!("unknown mouse button {a}"))?,
            pressed: pressed()?,
        },
        2 => InputEvent::Scroll { dx: a, dy: b },
        3 => InputEvent::Key {
            code: a as u32,
            pressed: pressed()?,
        },
        tag => bail!("unknown input event {tag}"),
    })
}

pub(crate) fn is_viewer_magic(prefix: [u8; 4]) -> bool {
    text_limit(prefix).is_some() || viewer_message_len(prefix).is_some()
}

/// The most a message with this magic can carry, if its length comes after the magic.
fn text_limit(prefix: [u8; 4]) -> Option<usize> {
    if prefix == CLIPBOARD_MAGIC {
        Some(MAX_CLIPBOARD_BYTES)
    } else if prefix == CHAT_MAGIC {
        Some(MAX_CHAT_BYTES)
    } else if prefix == crate::file::FILE_MAGIC {
        Some(crate::file::MAX_FILE_BODY)
    } else {
        None
    }
}

fn encode_text(magic: [u8; 4], text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(TEXT_HEADER_LEN + text.len());
    out.extend_from_slice(&magic);
    out.extend_from_slice(&(text.len() as u32).to_be_bytes());
    out.extend_from_slice(text.as_bytes());
    out
}

fn decode_text(message: &[u8], magic: [u8; 4], limit: usize) -> anyhow::Result<String> {
    ensure!(
        message.len() >= TEXT_HEADER_LEN && message[..4] == magic,
        "not a {magic:?} message"
    );
    let len = u32::from_be_bytes(message[4..8].try_into()?) as usize;
    ensure!(
        len <= limit && message.len() == TEXT_HEADER_LEN + len,
        "invalid text message length {len}"
    );
    Ok(String::from_utf8(message[TEXT_HEADER_LEN..].to_vec())?)
}

pub fn encode_clipboard(text: &str) -> Vec<u8> {
    encode_text(CLIPBOARD_MAGIC, text)
}

/// The text of a complete clipboard message.
pub fn decode_clipboard(message: &[u8]) -> anyhow::Result<String> {
    decode_text(message, CLIPBOARD_MAGIC, MAX_CLIPBOARD_BYTES)
}

pub fn encode_chat(text: &str) -> Vec<u8> {
    encode_text(CHAT_MAGIC, text)
}

/// The text of a complete chat message.
pub fn decode_chat(message: &[u8]) -> anyhow::Result<String> {
    decode_text(message, CHAT_MAGIC, MAX_CHAT_BYTES)
}

pub fn is_chat_message(message: &[u8]) -> bool {
    message.len() >= 4 && message[..4] == CHAT_MAGIC
}

pub fn is_clipboard_message(message: &[u8]) -> bool {
    message.len() >= 4 && message[..4] == CLIPBOARD_MAGIC
}

/// Read the rest of a text message whose first four bytes have been read.
fn read_text_body(prefix: [u8; 4], limit: usize, r: &mut impl Read) -> std::io::Result<Vec<u8>> {
    let mut len = [0; 4];
    r.read_exact(&mut len)?;
    let text_len = u32::from_be_bytes(len) as usize;
    if text_len > limit {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("text message of {text_len} bytes is too large"),
        ));
    }
    let mut message = Vec::with_capacity(TEXT_HEADER_LEN + text_len);
    message.extend_from_slice(&prefix);
    message.extend_from_slice(&len);
    message.resize(TEXT_HEADER_LEN + text_len, 0);
    r.read_exact(&mut message[TEXT_HEADER_LEN..])?;
    Ok(message)
}

fn viewer_message_len(prefix: [u8; 4]) -> Option<usize> {
    if prefix == INPUT_MAGIC {
        Some(INPUT_LEN)
    } else if prefix == FRAME_SHOWN_MAGIC {
        Some(FRAME_SHOWN_LEN)
    } else if prefix == HELLO_MAGIC {
        Some(HELLO_LEN)
    } else {
        None
    }
}

/// Read the rest of a viewer message whose first four bytes have been read.
pub(crate) fn read_viewer_body(prefix: [u8; 4], r: &mut impl Read) -> std::io::Result<Vec<u8>> {
    if let Some(limit) = text_limit(prefix) {
        return read_text_body(prefix, limit, r);
    }
    let len = viewer_message_len(prefix).ok_or(std::io::ErrorKind::InvalidData)?;
    let mut message = vec![0; len];
    message[..4].copy_from_slice(&prefix);
    r.read_exact(&mut message[4..])?;
    Ok(message)
}

/// Read one raw viewer message. A video frame or anything else on this path is
/// an error, and is refused before any of its payload is read.
pub(crate) fn read_viewer_bytes(r: &mut impl Read) -> std::io::Result<Vec<u8>> {
    let mut prefix = [0; 4];
    r.read_exact(&mut prefix)?;
    if !is_viewer_magic(prefix) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("unexpected message type {prefix:?} from the viewer"),
        ));
    }
    read_viewer_body(prefix, r)
}

pub fn encode_frame_shown(capture_us: u64) -> [u8; FRAME_SHOWN_LEN] {
    let mut out = [0; FRAME_SHOWN_LEN];
    out[..4].copy_from_slice(&FRAME_SHOWN_MAGIC);
    out[4..].copy_from_slice(&capture_us.to_be_bytes());
    out
}

pub fn encode_hello(fingerprint: &Fingerprint) -> [u8; HELLO_LEN] {
    let mut out = [0; HELLO_LEN];
    out[..4].copy_from_slice(&HELLO_MAGIC);
    out[4..].copy_from_slice(fingerprint);
    out
}

pub fn write_input(w: &mut impl Write, event: &InputEvent) -> std::io::Result<()> {
    w.write_all(&encode_input(event))
}

/// Tell the agent that the frame captured at `capture_us` is now on screen.
pub fn write_frame_shown(w: &mut impl Write, capture_us: u64) -> std::io::Result<()> {
    w.write_all(&encode_frame_shown(capture_us))
}

/// Parse one complete message from the viewer.
pub fn decode_viewer_message(message: &[u8]) -> anyhow::Result<ViewerMessage> {
    let prefix = *message
        .first_chunk::<4>()
        .context("viewer message is too short")?;
    if prefix == CLIPBOARD_MAGIC {
        return Ok(ViewerMessage::Clipboard(decode_clipboard(message)?));
    }
    if prefix == CHAT_MAGIC {
        return Ok(ViewerMessage::Chat(decode_chat(message)?));
    }
    if prefix == crate::file::FILE_MAGIC {
        return Ok(ViewerMessage::File(crate::decode_file(message)?));
    }
    let expected = viewer_message_len(prefix)
        .with_context(|| format!("unexpected message type {prefix:?} from the viewer"))?;
    ensure!(
        message.len() == expected,
        "viewer message is {} bytes, expected {expected}",
        message.len()
    );
    Ok(if prefix == FRAME_SHOWN_MAGIC {
        ViewerMessage::FrameShown {
            capture_us: u64::from_be_bytes(message[4..].try_into()?),
        }
    } else if prefix == HELLO_MAGIC {
        ViewerMessage::Hello {
            fingerprint: message[4..].try_into()?,
        }
    } else {
        ViewerMessage::Input(decode_input(message)?)
    })
}

/// Read one message from the viewer.
pub fn read_viewer_message(r: &mut impl Read) -> anyhow::Result<ViewerMessage> {
    decode_viewer_message(&read_viewer_bytes(r)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_event_round_trips() {
        let mut events = vec![
            InputEvent::MouseMove { x: 1919, y: 0 },
            InputEvent::MouseMove { x: -5, y: i32::MAX },
            InputEvent::Scroll { dx: -120, dy: 60 },
            InputEvent::Key {
                code: 30,
                pressed: true,
            },
            InputEvent::Key {
                code: u32::MAX,
                pressed: false,
            },
        ];
        for button in [
            MouseButton::Left,
            MouseButton::Right,
            MouseButton::Middle,
            MouseButton::Back,
            MouseButton::Forward,
        ] {
            events.push(InputEvent::MouseButton {
                button,
                pressed: true,
            });
            events.push(InputEvent::MouseButton {
                button,
                pressed: false,
            });
        }
        for event in events {
            let mut wire = Vec::new();
            write_input(&mut wire, &event).unwrap();
            assert_eq!(wire.len(), INPUT_LEN);
            assert_eq!(
                read_viewer_message(&mut wire.as_slice()).unwrap(),
                ViewerMessage::Input(event),
                "{wire:?}"
            );
        }
    }

    #[test]
    fn layout_is_stable() {
        let bytes = encode_input(&InputEvent::Key {
            code: 30,
            pressed: true,
        });
        assert_eq!(bytes, [b'O', b'D', b'I', b'1', 3, 0, 0, 0, 30, 0, 0, 0, 1]);
    }

    fn message(tag: u8, a: i32, b: i32) -> Vec<u8> {
        let mut m = INPUT_MAGIC.to_vec();
        m.push(tag);
        m.extend_from_slice(&a.to_be_bytes());
        m.extend_from_slice(&b.to_be_bytes());
        m
    }

    #[test]
    fn rejects_malformed_messages() {
        for bad in [
            message(9, 0, 0),   // unknown event
            message(1, 5, 1),   // unknown button
            message(1, 256, 1), // button that only looks valid when truncated
            message(1, -1, 1),  // negative button
            message(1, 0, 2),   // pressed must be 0 or 1
            message(3, 30, -1), // pressed must be 0 or 1
        ] {
            assert!(decode_input(&bad).is_err(), "{bad:?}");
        }
        let mut bad_magic = message(0, 0, 0);
        bad_magic[0] = b'X';
        assert!(decode_input(&bad_magic).is_err());
        assert!(decode_input(&message(0, 0, 0)[..12]).is_err());
    }

    #[test]
    fn truncated_stream_is_an_error() {
        let wire = encode_input(&InputEvent::MouseMove { x: 1, y: 2 });
        assert!(read_viewer_message(&mut &wire[..7]).is_err());
        let mut shown = Vec::new();
        write_frame_shown(&mut shown, 5).unwrap();
        assert!(read_viewer_message(&mut &shown[..7]).is_err());
    }

    #[test]
    fn clipboard_text_round_trips() {
        for text in ["", "hello", "two\nlines", "unicode: مرحبا 你好 🎉"] {
            let wire = encode_clipboard(text);
            assert_eq!(&wire[..4], b"ODC1");
            assert_eq!(decode_clipboard(&wire).unwrap(), text);
            assert_eq!(
                read_viewer_message(&mut wire.as_slice()).unwrap(),
                ViewerMessage::Clipboard(text.to_string())
            );
        }
    }

    #[test]
    fn clipboard_messages_mix_with_the_others_in_a_stream() {
        let mut wire = encode_clipboard("copied");
        write_frame_shown(&mut wire, 7).unwrap();
        let mut r = wire.as_slice();
        assert_eq!(
            read_viewer_message(&mut r).unwrap(),
            ViewerMessage::Clipboard("copied".to_string())
        );
        assert_eq!(
            read_viewer_message(&mut r).unwrap(),
            ViewerMessage::FrameShown { capture_us: 7 }
        );
    }

    #[test]
    fn bad_clipboard_messages_are_refused() {
        // Claims more than is allowed, without having to send it.
        let mut huge = CLIPBOARD_MAGIC.to_vec();
        huge.extend_from_slice(&u32::MAX.to_be_bytes());
        assert!(read_viewer_message(&mut huge.as_slice()).is_err());
        // Length doesn't match what's there.
        let mut short = encode_clipboard("hello");
        short.pop();
        assert!(decode_clipboard(&short).is_err());
        assert!(read_viewer_message(&mut short.as_slice()).is_err());
        // Not text.
        let mut bad = CLIPBOARD_MAGIC.to_vec();
        bad.extend_from_slice(&2u32.to_be_bytes());
        bad.extend_from_slice(&[0xff, 0xfe]);
        assert!(decode_clipboard(&bad).is_err());
        assert!(decode_clipboard(b"ODC").is_err());
    }

    #[test]
    fn chat_text_round_trips() {
        let wire = encode_chat("héllo 😀\nthere");
        assert!(is_chat_message(&wire));
        assert!(!is_clipboard_message(&wire));
        assert_eq!(decode_chat(&wire).unwrap(), "héllo 😀\nthere");
        assert_eq!(
            decode_viewer_message(&wire).unwrap(),
            ViewerMessage::Chat("héllo 😀\nthere".to_string())
        );
    }

    #[test]
    fn chat_messages_mix_with_the_others_in_a_stream() {
        let mut wire = encode_chat("hi");
        wire.extend_from_slice(&encode_clipboard("copied"));
        let mut reader = wire.as_slice();
        assert_eq!(
            read_viewer_message(&mut reader).unwrap(),
            ViewerMessage::Chat("hi".to_string())
        );
        assert_eq!(
            read_viewer_message(&mut reader).unwrap(),
            ViewerMessage::Clipboard("copied".to_string())
        );
    }

    #[test]
    fn a_chat_message_can_be_no_longer_than_its_own_limit() {
        // Larger than a chat message may be, though fine for a clipboard.
        let oversized = encode_chat(&"x".repeat(MAX_CHAT_BYTES + 1));
        assert!(decode_chat(&oversized).is_err());
        assert!(read_viewer_message(&mut oversized.as_slice()).is_err());
        assert!(decode_chat(&encode_clipboard("hi")).is_err());
    }

    #[test]
    fn the_largest_allowed_clipboard_fits_what_a_host_accepts_from_a_viewer() {
        let wire = encode_clipboard(&"x".repeat(MAX_CLIPBOARD_BYTES));
        assert!(wire.len() <= crate::secure::MAX_FROM_VIEWER);
        assert!(decode_clipboard(&wire).is_ok());
    }

    #[test]
    fn hello_round_trips() {
        let wire = encode_hello(&[7; 32]);
        assert_eq!(&wire[..4], b"ODH1");
        assert_eq!(
            decode_viewer_message(&wire).unwrap(),
            ViewerMessage::Hello {
                fingerprint: [7; 32]
            }
        );
        assert!(decode_viewer_message(&wire[..20]).is_err());
    }

    #[test]
    fn a_frame_is_refused_before_its_payload_is_read() {
        // Only the prefix is here: the refusal mustn't need any more.
        let mut r: &[u8] = b"ODF2";
        let err = read_viewer_bytes(&mut r).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn frame_shown_round_trips() {
        let mut wire = Vec::new();
        write_frame_shown(&mut wire, u64::MAX - 1).unwrap();
        assert_eq!(wire.len(), FRAME_SHOWN_LEN);
        assert_eq!(&wire[..4], b"ODS1");
        assert_eq!(
            read_viewer_message(&mut wire.as_slice()).unwrap(),
            ViewerMessage::FrameShown {
                capture_us: u64::MAX - 1
            }
        );
    }

    #[test]
    fn a_stream_mixes_input_and_reports() {
        let event = InputEvent::Key {
            code: 30,
            pressed: true,
        };
        let mut wire = Vec::new();
        write_input(&mut wire, &event).unwrap();
        write_frame_shown(&mut wire, 1).unwrap();
        write_input(&mut wire, &event).unwrap();
        let mut r = wire.as_slice();
        assert_eq!(
            read_viewer_message(&mut r).unwrap(),
            ViewerMessage::Input(event)
        );
        assert_eq!(
            read_viewer_message(&mut r).unwrap(),
            ViewerMessage::FrameShown { capture_us: 1 }
        );
        assert_eq!(
            read_viewer_message(&mut r).unwrap(),
            ViewerMessage::Input(event)
        );
    }
}
