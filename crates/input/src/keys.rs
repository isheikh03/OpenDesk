//! Platform-neutral key codes. These are the Linux evdev numbers: they are
//! stable, well documented, and describe a physical key position rather than a
//! character, so the host's keyboard layout decides what a key types.

macro_rules! keys {
    ($($name:ident = $code:literal,)*) => {
        $(pub const $name: u32 = $code;)*
        /// Every key the protocol can carry.
        pub const ALL_KEYS: &[u32] = &[$($code),*];
        /// The same keys with their evdev names, to check them against the kernel's.
        pub const NAMED_KEYS: &[(&str, u32)] = &[$((stringify!($name), $code)),*];
    };
}

keys! {
    KEY_ESC = 1,
    KEY_1 = 2, KEY_2 = 3, KEY_3 = 4, KEY_4 = 5, KEY_5 = 6,
    KEY_6 = 7, KEY_7 = 8, KEY_8 = 9, KEY_9 = 10, KEY_0 = 11,
    KEY_MINUS = 12, KEY_EQUAL = 13, KEY_BACKSPACE = 14, KEY_TAB = 15,
    KEY_Q = 16, KEY_W = 17, KEY_E = 18, KEY_R = 19, KEY_T = 20,
    KEY_Y = 21, KEY_U = 22, KEY_I = 23, KEY_O = 24, KEY_P = 25,
    KEY_LEFTBRACE = 26, KEY_RIGHTBRACE = 27, KEY_ENTER = 28, KEY_LEFTCTRL = 29,
    KEY_A = 30, KEY_S = 31, KEY_D = 32, KEY_F = 33, KEY_G = 34,
    KEY_H = 35, KEY_J = 36, KEY_K = 37, KEY_L = 38,
    KEY_SEMICOLON = 39, KEY_APOSTROPHE = 40, KEY_GRAVE = 41, KEY_LEFTSHIFT = 42,
    KEY_BACKSLASH = 43,
    KEY_Z = 44, KEY_X = 45, KEY_C = 46, KEY_V = 47, KEY_B = 48, KEY_N = 49, KEY_M = 50,
    KEY_COMMA = 51, KEY_DOT = 52, KEY_SLASH = 53, KEY_RIGHTSHIFT = 54,
    KEY_KPASTERISK = 55, KEY_LEFTALT = 56, KEY_SPACE = 57, KEY_CAPSLOCK = 58,
    KEY_F1 = 59, KEY_F2 = 60, KEY_F3 = 61, KEY_F4 = 62, KEY_F5 = 63,
    KEY_F6 = 64, KEY_F7 = 65, KEY_F8 = 66, KEY_F9 = 67, KEY_F10 = 68,
    KEY_NUMLOCK = 69, KEY_SCROLLLOCK = 70,
    KEY_KP7 = 71, KEY_KP8 = 72, KEY_KP9 = 73, KEY_KPMINUS = 74,
    KEY_KP4 = 75, KEY_KP5 = 76, KEY_KP6 = 77, KEY_KPPLUS = 78,
    KEY_KP1 = 79, KEY_KP2 = 80, KEY_KP3 = 81, KEY_KP0 = 82, KEY_KPDOT = 83,
    KEY_102ND = 86, KEY_F11 = 87, KEY_F12 = 88,
    KEY_KPENTER = 96, KEY_RIGHTCTRL = 97, KEY_KPSLASH = 98, KEY_SYSRQ = 99,
    KEY_RIGHTALT = 100,
    KEY_HOME = 102, KEY_UP = 103, KEY_PAGEUP = 104, KEY_LEFT = 105, KEY_RIGHT = 106,
    KEY_END = 107, KEY_DOWN = 108, KEY_PAGEDOWN = 109, KEY_INSERT = 110, KEY_DELETE = 111,
    KEY_MUTE = 113, KEY_VOLUMEDOWN = 114, KEY_VOLUMEUP = 115,
    KEY_PAUSE = 119,
    KEY_LEFTMETA = 125, KEY_RIGHTMETA = 126, KEY_COMPOSE = 127,
}

/// Is `code` a key the protocol can carry? Codes come from the network, so an
/// unknown one must never reach the OS.
pub fn is_known(code: u32) -> bool {
    ALL_KEYS.contains(&code)
}

/// PC set-1 scancode for `code` and whether it is an extended (E0-prefixed)
/// key, for Windows `SendInput`. Up to `KEY_KPDOT`, evdev numbers *are* set-1
/// scancodes.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn windows_scancode(code: u32) -> Option<(u16, bool)> {
    Some(match code {
        1..=83 => (code as u16, false),
        KEY_102ND => (0x56, false),
        KEY_F11 => (0x57, false),
        KEY_F12 => (0x58, false),
        KEY_KPENTER => (0x1c, true),
        KEY_RIGHTCTRL => (0x1d, true),
        KEY_KPSLASH => (0x35, true),
        KEY_SYSRQ => (0x37, true),
        KEY_RIGHTALT => (0x38, true),
        KEY_HOME => (0x47, true),
        KEY_UP => (0x48, true),
        KEY_PAGEUP => (0x49, true),
        KEY_LEFT => (0x4b, true),
        KEY_RIGHT => (0x4d, true),
        KEY_END => (0x4f, true),
        KEY_DOWN => (0x50, true),
        KEY_PAGEDOWN => (0x51, true),
        KEY_INSERT => (0x52, true),
        KEY_DELETE => (0x53, true),
        KEY_MUTE => (0x20, true),
        KEY_VOLUMEDOWN => (0x2e, true),
        KEY_VOLUMEUP => (0x30, true),
        KEY_LEFTMETA => (0x5b, true),
        KEY_RIGHTMETA => (0x5c, true),
        KEY_COMPOSE => (0x5d, true),
        // Pause has a multi-byte sequence that SendInput can't express this way.
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_unique() {
        let mut sorted = ALL_KEYS.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), ALL_KEYS.len());
    }

    #[test]
    fn unknown_codes_are_rejected() {
        assert!(is_known(KEY_A));
        assert!(!is_known(0));
        assert!(!is_known(84));
        assert!(!is_known(u32::MAX));
    }

    #[test]
    fn every_key_except_pause_has_a_windows_scancode() {
        for &(name, code) in NAMED_KEYS {
            assert_eq!(
                windows_scancode(code).is_none(),
                code == KEY_PAUSE,
                "{name}"
            );
        }
    }

    #[test]
    fn windows_scancodes_are_unique() {
        let mut seen: Vec<_> = ALL_KEYS
            .iter()
            .filter_map(|&c| windows_scancode(c))
            .collect();
        let total = seen.len();
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen.len(), total);
    }

    #[test]
    fn known_windows_scancodes() {
        assert_eq!(windows_scancode(KEY_ESC), Some((0x01, false)));
        assert_eq!(windows_scancode(KEY_A), Some((0x1e, false)));
        assert_eq!(windows_scancode(KEY_F12), Some((0x58, false)));
        // Same base scancode as Enter and left Ctrl, told apart by the E0 prefix.
        assert_eq!(windows_scancode(KEY_KPENTER), Some((0x1c, true)));
        assert_eq!(windows_scancode(KEY_RIGHTCTRL), Some((0x1d, true)));
    }
}
