//! Remember what is held down, so it can be released if the normal release
//! never comes (focus moved away, connection dropped). Otherwise the host would
//! be left with, say, Ctrl stuck down and no way to fix it remotely.

use std::collections::BTreeSet;

use crate::{InputEvent, MouseButton};

#[derive(Debug, Default)]
pub struct PressTracker {
    keys: BTreeSet<u32>,
    buttons: BTreeSet<MouseButton>,
}

impl PressTracker {
    pub fn record(&mut self, event: &InputEvent) {
        match *event {
            InputEvent::Key {
                code,
                pressed: true,
            } => {
                self.keys.insert(code);
            }
            InputEvent::Key {
                code,
                pressed: false,
            } => {
                self.keys.remove(&code);
            }
            InputEvent::MouseButton {
                button,
                pressed: true,
            } => {
                self.buttons.insert(button);
            }
            InputEvent::MouseButton {
                button,
                pressed: false,
            } => {
                self.buttons.remove(&button);
            }
            InputEvent::MouseMove { .. } | InputEvent::Scroll { .. } => {}
        }
    }

    /// Release events for everything held, emptying the tracker.
    pub fn release_all(&mut self) -> Vec<InputEvent> {
        let keys = std::mem::take(&mut self.keys)
            .into_iter()
            .map(|code| InputEvent::Key {
                code,
                pressed: false,
            });
        let buttons =
            std::mem::take(&mut self.buttons)
                .into_iter()
                .map(|button| InputEvent::MouseButton {
                    button,
                    pressed: false,
                });
        keys.chain(buttons).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: u32, pressed: bool) -> InputEvent {
        InputEvent::Key { code, pressed }
    }

    #[test]
    fn releases_only_what_is_still_held() {
        let mut t = PressTracker::default();
        t.record(&key(1, true));
        t.record(&key(2, true));
        t.record(&key(1, false));
        t.record(&InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed: true,
        });
        t.record(&InputEvent::MouseMove { x: 1, y: 1 });
        assert_eq!(
            t.release_all(),
            [
                key(2, false),
                InputEvent::MouseButton {
                    button: MouseButton::Left,
                    pressed: false
                }
            ]
        );
    }

    #[test]
    fn release_all_empties_the_tracker() {
        let mut t = PressTracker::default();
        t.record(&key(1, true));
        assert_eq!(t.release_all().len(), 1);
        assert!(t.release_all().is_empty());
    }

    #[test]
    fn repeated_presses_need_one_release() {
        let mut t = PressTracker::default();
        t.record(&key(1, true));
        t.record(&key(1, true));
        assert_eq!(t.release_all(), [key(1, false)]);
    }
}
