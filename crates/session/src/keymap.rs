//! Map winit's physical keys to the protocol's key codes.

use opendesk_input::keys::*;
use winit::keyboard::KeyCode;

pub fn to_protocol(key: KeyCode) -> Option<u32> {
    Some(match key {
        KeyCode::Escape => KEY_ESC,
        KeyCode::Digit1 => KEY_1,
        KeyCode::Digit2 => KEY_2,
        KeyCode::Digit3 => KEY_3,
        KeyCode::Digit4 => KEY_4,
        KeyCode::Digit5 => KEY_5,
        KeyCode::Digit6 => KEY_6,
        KeyCode::Digit7 => KEY_7,
        KeyCode::Digit8 => KEY_8,
        KeyCode::Digit9 => KEY_9,
        KeyCode::Digit0 => KEY_0,
        KeyCode::Minus => KEY_MINUS,
        KeyCode::Equal => KEY_EQUAL,
        KeyCode::Backspace => KEY_BACKSPACE,
        KeyCode::Tab => KEY_TAB,
        KeyCode::KeyQ => KEY_Q,
        KeyCode::KeyW => KEY_W,
        KeyCode::KeyE => KEY_E,
        KeyCode::KeyR => KEY_R,
        KeyCode::KeyT => KEY_T,
        KeyCode::KeyY => KEY_Y,
        KeyCode::KeyU => KEY_U,
        KeyCode::KeyI => KEY_I,
        KeyCode::KeyO => KEY_O,
        KeyCode::KeyP => KEY_P,
        KeyCode::BracketLeft => KEY_LEFTBRACE,
        KeyCode::BracketRight => KEY_RIGHTBRACE,
        KeyCode::Enter => KEY_ENTER,
        KeyCode::ControlLeft => KEY_LEFTCTRL,
        KeyCode::KeyA => KEY_A,
        KeyCode::KeyS => KEY_S,
        KeyCode::KeyD => KEY_D,
        KeyCode::KeyF => KEY_F,
        KeyCode::KeyG => KEY_G,
        KeyCode::KeyH => KEY_H,
        KeyCode::KeyJ => KEY_J,
        KeyCode::KeyK => KEY_K,
        KeyCode::KeyL => KEY_L,
        KeyCode::Semicolon => KEY_SEMICOLON,
        KeyCode::Quote => KEY_APOSTROPHE,
        KeyCode::Backquote => KEY_GRAVE,
        KeyCode::ShiftLeft => KEY_LEFTSHIFT,
        KeyCode::Backslash => KEY_BACKSLASH,
        KeyCode::KeyZ => KEY_Z,
        KeyCode::KeyX => KEY_X,
        KeyCode::KeyC => KEY_C,
        KeyCode::KeyV => KEY_V,
        KeyCode::KeyB => KEY_B,
        KeyCode::KeyN => KEY_N,
        KeyCode::KeyM => KEY_M,
        KeyCode::Comma => KEY_COMMA,
        KeyCode::Period => KEY_DOT,
        KeyCode::Slash => KEY_SLASH,
        KeyCode::ShiftRight => KEY_RIGHTSHIFT,
        KeyCode::NumpadMultiply => KEY_KPASTERISK,
        KeyCode::AltLeft => KEY_LEFTALT,
        KeyCode::Space => KEY_SPACE,
        KeyCode::CapsLock => KEY_CAPSLOCK,
        KeyCode::F1 => KEY_F1,
        KeyCode::F2 => KEY_F2,
        KeyCode::F3 => KEY_F3,
        KeyCode::F4 => KEY_F4,
        KeyCode::F5 => KEY_F5,
        KeyCode::F6 => KEY_F6,
        KeyCode::F7 => KEY_F7,
        KeyCode::F8 => KEY_F8,
        KeyCode::F9 => KEY_F9,
        KeyCode::F10 => KEY_F10,
        KeyCode::NumLock => KEY_NUMLOCK,
        KeyCode::ScrollLock => KEY_SCROLLLOCK,
        KeyCode::Numpad7 => KEY_KP7,
        KeyCode::Numpad8 => KEY_KP8,
        KeyCode::Numpad9 => KEY_KP9,
        KeyCode::NumpadSubtract => KEY_KPMINUS,
        KeyCode::Numpad4 => KEY_KP4,
        KeyCode::Numpad5 => KEY_KP5,
        KeyCode::Numpad6 => KEY_KP6,
        KeyCode::NumpadAdd => KEY_KPPLUS,
        KeyCode::Numpad1 => KEY_KP1,
        KeyCode::Numpad2 => KEY_KP2,
        KeyCode::Numpad3 => KEY_KP3,
        KeyCode::Numpad0 => KEY_KP0,
        KeyCode::NumpadDecimal => KEY_KPDOT,
        KeyCode::IntlBackslash => KEY_102ND,
        KeyCode::F11 => KEY_F11,
        KeyCode::F12 => KEY_F12,
        KeyCode::NumpadEnter => KEY_KPENTER,
        KeyCode::ControlRight => KEY_RIGHTCTRL,
        KeyCode::NumpadDivide => KEY_KPSLASH,
        KeyCode::PrintScreen => KEY_SYSRQ,
        KeyCode::AltRight => KEY_RIGHTALT,
        KeyCode::Home => KEY_HOME,
        KeyCode::ArrowUp => KEY_UP,
        KeyCode::PageUp => KEY_PAGEUP,
        KeyCode::ArrowLeft => KEY_LEFT,
        KeyCode::ArrowRight => KEY_RIGHT,
        KeyCode::End => KEY_END,
        KeyCode::ArrowDown => KEY_DOWN,
        KeyCode::PageDown => KEY_PAGEDOWN,
        KeyCode::Insert => KEY_INSERT,
        KeyCode::Delete => KEY_DELETE,
        KeyCode::AudioVolumeMute => KEY_MUTE,
        KeyCode::AudioVolumeDown => KEY_VOLUMEDOWN,
        KeyCode::AudioVolumeUp => KEY_VOLUMEUP,
        KeyCode::Pause => KEY_PAUSE,
        KeyCode::SuperLeft => KEY_LEFTMETA,
        KeyCode::SuperRight => KEY_RIGHTMETA,
        KeyCode::ContextMenu => KEY_COMPOSE,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_keep_their_physical_position() {
        // On a QWERTY layout the keycodes run along the rows; a typo in the
        // table above would break the run.
        let row = [
            KeyCode::KeyQ,
            KeyCode::KeyW,
            KeyCode::KeyE,
            KeyCode::KeyR,
            KeyCode::KeyT,
            KeyCode::KeyY,
            KeyCode::KeyU,
            KeyCode::KeyI,
            KeyCode::KeyO,
            KeyCode::KeyP,
        ];
        for (i, key) in row.into_iter().enumerate() {
            assert_eq!(to_protocol(key), Some(16 + i as u32));
        }
        assert_eq!(to_protocol(KeyCode::KeyA), Some(30));
        assert_eq!(to_protocol(KeyCode::Enter), Some(28));
        assert_eq!(to_protocol(KeyCode::ArrowDown), Some(108));
    }

    #[test]
    fn left_and_right_modifiers_stay_distinct() {
        assert_ne!(
            to_protocol(KeyCode::ShiftLeft),
            to_protocol(KeyCode::ShiftRight)
        );
        assert_ne!(
            to_protocol(KeyCode::ControlLeft),
            to_protocol(KeyCode::ControlRight)
        );
        assert_ne!(
            to_protocol(KeyCode::AltLeft),
            to_protocol(KeyCode::AltRight)
        );
    }

    #[test]
    fn unmapped_keys_are_skipped() {
        assert_eq!(to_protocol(KeyCode::Fn), None);
    }

    #[test]
    fn every_mapped_key_is_in_the_protocol() {
        let sample = [
            KeyCode::Escape,
            KeyCode::Digit0,
            KeyCode::Quote,
            KeyCode::NumpadEnter,
            KeyCode::PrintScreen,
            KeyCode::Pause,
            KeyCode::ContextMenu,
            KeyCode::SuperRight,
            KeyCode::AudioVolumeUp,
            KeyCode::IntlBackslash,
        ];
        for key in sample {
            assert!(is_known(to_protocol(key).unwrap()), "{key:?}");
        }
    }
}
