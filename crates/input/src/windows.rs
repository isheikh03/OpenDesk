//! Windows injection through `SendInput`. Keys are sent as scancodes, so they
//! keep their physical position. Windows blocks injection into elevated apps
//! and the secure desktop (UAC, lock screen) from a normal process. Input is simply
//! lost while that lasts: it's no reason to end the session.

use std::mem::size_of;

use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOUSEEVENTF_ABSOLUTE,
    MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
    MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, MOUSE_EVENT_FLAGS,
};

use crate::{keys, InputEvent, InputInjector, MouseButton};

const XBUTTON1: u32 = 1;
const XBUTTON2: u32 = 2;

pub struct WindowsInjector;

fn send(input: INPUT) -> anyhow::Result<()> {
    // SAFETY: passes one valid INPUT with its correct size.
    unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
    Ok(())
}

fn mouse(dx: i32, dy: i32, data: u32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

impl InputInjector for WindowsInjector {
    fn inject(&mut self, e: InputEvent) -> anyhow::Result<()> {
        match e {
            // Absolute without VIRTUALDESK spans the primary monitor, the one
            // the DXGI capturer shares.
            InputEvent::MouseMove { x, y } => {
                send(mouse(x, y, 0, MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_MOVE))
            }
            InputEvent::MouseButton { button, pressed } => {
                let (flags, data) = match (button, pressed) {
                    (MouseButton::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
                    (MouseButton::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
                    (MouseButton::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
                    (MouseButton::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
                    (MouseButton::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
                    (MouseButton::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
                    (MouseButton::Back, true) => (MOUSEEVENTF_XDOWN, XBUTTON1),
                    (MouseButton::Back, false) => (MOUSEEVENTF_XUP, XBUTTON1),
                    (MouseButton::Forward, true) => (MOUSEEVENTF_XDOWN, XBUTTON2),
                    (MouseButton::Forward, false) => (MOUSEEVENTF_XUP, XBUTTON2),
                };
                send(mouse(0, 0, data, flags))
            }
            InputEvent::Scroll { dx, dy } => {
                // mouseData is declared unsigned, but holds a signed delta here.
                if dy != 0 {
                    send(mouse(0, 0, dy as u32, MOUSEEVENTF_WHEEL))?;
                }
                if dx != 0 {
                    send(mouse(0, 0, dx as u32, MOUSEEVENTF_HWHEEL))?;
                }
                Ok(())
            }
            InputEvent::Key { code, pressed } => {
                let Some((scancode, extended)) = keys::windows_scancode(code) else {
                    return Ok(());
                };
                let mut flags: KEYBD_EVENT_FLAGS = KEYEVENTF_SCANCODE;
                if extended {
                    flags |= KEYEVENTF_EXTENDEDKEY;
                }
                if !pressed {
                    flags |= KEYEVENTF_KEYUP;
                }
                send(INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: Default::default(),
                            wScan: scancode,
                            dwFlags: flags,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                })
            }
        }
    }
}
