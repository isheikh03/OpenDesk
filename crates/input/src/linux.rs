//! Linux injection through /dev/uinput: the kernel sees two new input devices,
//! so this works under both X11 and Wayland. They disappear when the process
//! exits, and the kernel releases anything they still held.

use std::io::ErrorKind;

use anyhow::Context;
use evdev::uinput::VirtualDevice;
use evdev::{
    AbsInfo, AbsoluteAxisCode, AttributeSet, BusType, EventType, InputId, KeyCode,
    RelativeAxisCode, UinputAbsSetup,
};

use crate::{keys, InputEvent, InputInjector, MouseButton, AXIS_MAX, SCROLL_NOTCH};

const PERMISSION_HELP: &str = "cannot open /dev/uinput, which is needed to control this computer.
Grant your desktop session access with a udev rule (see README, \"Input permissions\"),
or pass --view-only to share the screen without remote control.";

const BUTTONS: [KeyCode; 5] = [
    KeyCode::BTN_LEFT,
    KeyCode::BTN_RIGHT,
    KeyCode::BTN_MIDDLE,
    KeyCode::BTN_SIDE,
    KeyCode::BTN_EXTRA,
];

fn button_code(button: MouseButton) -> KeyCode {
    match button {
        MouseButton::Left => KeyCode::BTN_LEFT,
        MouseButton::Right => KeyCode::BTN_RIGHT,
        MouseButton::Middle => KeyCode::BTN_MIDDLE,
        MouseButton::Back => KeyCode::BTN_SIDE,
        MouseButton::Forward => KeyCode::BTN_EXTRA,
    }
}

/// Turns hi-res wheel units into whole notches. The kernel convention is to
/// send both, for software that only understands the older notch events.
#[derive(Debug, Default)]
struct WheelAccumulator {
    remainder: i32,
}

impl WheelAccumulator {
    fn add(&mut self, delta: i32) -> i32 {
        self.remainder = self.remainder.saturating_add(delta);
        let notches = self.remainder / SCROLL_NOTCH;
        self.remainder -= notches * SCROLL_NOTCH;
        notches
    }
}

pub struct LinuxInjector {
    pointer: VirtualDevice,
    keyboard: VirtualDevice,
    wheel_x: WheelAccumulator,
    wheel_y: WheelAccumulator,
}

impl LinuxInjector {
    pub fn new() -> anyhow::Result<Self> {
        let open_error = |e: std::io::Error| {
            let help = matches!(e.kind(), ErrorKind::PermissionDenied | ErrorKind::NotFound);
            anyhow::Error::new(e).context(if help {
                PERMISSION_HELP
            } else {
                "cannot create virtual input devices"
            })
        };

        // Absolute X/Y plus buttons and no touch tool is what udev and libinput
        // classify as an absolute mouse, like the "USB tablet" in a VM.
        let axis = AbsInfo::new(0, 0, AXIS_MAX, 0, 0, 0);
        let pointer = VirtualDevice::builder()
            .map_err(open_error)?
            .name("OpenDesk Virtual Pointer")
            .input_id(InputId::new(BusType::BUS_VIRTUAL, 0x4f44, 0x0001, 1))
            .with_keys(&BUTTONS.iter().collect::<AttributeSet<_>>())?
            .with_absolute_axis(&UinputAbsSetup::new(AbsoluteAxisCode::ABS_X, axis))?
            .with_absolute_axis(&UinputAbsSetup::new(AbsoluteAxisCode::ABS_Y, axis))?
            .with_relative_axes(&AttributeSet::from_iter([
                RelativeAxisCode::REL_WHEEL,
                RelativeAxisCode::REL_HWHEEL,
                RelativeAxisCode::REL_WHEEL_HI_RES,
                RelativeAxisCode::REL_HWHEEL_HI_RES,
            ]))?
            .build()
            .context("cannot create the virtual pointer")?;

        let key_set: AttributeSet<KeyCode> = keys::ALL_KEYS
            .iter()
            .map(|&c| KeyCode::new(c as u16))
            .collect();
        let keyboard = VirtualDevice::builder()
            .map_err(open_error)?
            .name("OpenDesk Virtual Keyboard")
            .input_id(InputId::new(BusType::BUS_VIRTUAL, 0x4f44, 0x0002, 1))
            .with_keys(&key_set)?
            .build()
            .context("cannot create the virtual keyboard")?;

        Ok(Self {
            pointer,
            keyboard,
            wheel_x: WheelAccumulator::default(),
            wheel_y: WheelAccumulator::default(),
        })
    }
}

fn key_event(code: u16, pressed: bool) -> evdev::InputEvent {
    evdev::InputEvent::new(EventType::KEY.0, code, i32::from(pressed))
}

fn rel_event(axis: RelativeAxisCode, value: i32) -> evdev::InputEvent {
    evdev::InputEvent::new(EventType::RELATIVE.0, axis.0, value)
}

impl InputInjector for LinuxInjector {
    fn inject(&mut self, e: InputEvent) -> anyhow::Result<()> {
        match e {
            InputEvent::MouseMove { x, y } => self.pointer.emit(&[
                evdev::InputEvent::new(EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_X.0, x),
                evdev::InputEvent::new(EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_Y.0, y),
            ])?,
            InputEvent::MouseButton { button, pressed } => self
                .pointer
                .emit(&[key_event(button_code(button).0, pressed)])?,
            InputEvent::Scroll { dx, dy } => {
                let mut events = Vec::with_capacity(4);
                if dx != 0 {
                    events.push(rel_event(RelativeAxisCode::REL_HWHEEL_HI_RES, dx));
                    let notches = self.wheel_x.add(dx);
                    if notches != 0 {
                        events.push(rel_event(RelativeAxisCode::REL_HWHEEL, notches));
                    }
                }
                if dy != 0 {
                    events.push(rel_event(RelativeAxisCode::REL_WHEEL_HI_RES, dy));
                    let notches = self.wheel_y.add(dy);
                    if notches != 0 {
                        events.push(rel_event(RelativeAxisCode::REL_WHEEL, notches));
                    }
                }
                if !events.is_empty() {
                    self.pointer.emit(&events)?;
                }
            }
            InputEvent::Key { code, pressed } => {
                if keys::is_known(code) {
                    self.keyboard.emit(&[key_event(code as u16, pressed)])?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_codes_match_the_kernel() {
        for &(name, code) in keys::NAMED_KEYS {
            assert_eq!(format!("{:?}", KeyCode::new(code as u16)), name);
        }
    }

    #[test]
    fn wheel_accumulates_partial_notches() {
        let mut w = WheelAccumulator::default();
        assert_eq!(w.add(60), 0);
        assert_eq!(w.add(60), 1);
        assert_eq!(w.add(-30), 0);
        assert_eq!(w.add(-90), -1);
        assert_eq!(w.add(360), 3);
    }
}
