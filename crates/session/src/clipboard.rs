//! Keep the clipboards of the two computers in step while a session runs. Text only.
//!
//! Clipboards often hold passwords, so what's shared is limited: only copies made during
//! the session, never what was already there, and a side that isn't allowed to send
//! just holds its copies back.
//!
//! On Linux this goes through X11, even on Wayland. Wayland doesn't let a program use the
//! clipboard unless its window has focus, and on the shared computer OpenDesk's doesn't.
//! GNOME keeps the X11 clipboard and the Wayland one the same.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::Duration;

use opendesk_transport::{encode_clipboard, Transport, MAX_CLIPBOARD_BYTES};

const POLL_INTERVAL: Duration = Duration::from_millis(400);

/// Where clipboard text really lives. A trait so the logic can be tested without one.
pub trait ClipboardAccess {
    /// The current text, if the clipboard holds any.
    fn get(&mut self) -> Option<String>;
    fn set(&mut self, text: &str);
}

impl ClipboardAccess for arboard::Clipboard {
    fn get(&mut self) -> Option<String> {
        self.get_text().ok()
    }

    fn set(&mut self, text: &str) {
        // A clipboard that's briefly busy just misses this one copy.
        let _ = self.set_text(text);
    }
}

/// Windows and Linux end lines differently, and a clipboard can convert them. That
/// mustn't look like a new copy, or the two sides would keep sending it back and forth.
fn same_text(a: &str, b: &str) -> bool {
    a.replace("\r\n", "\n") == b.replace("\r\n", "\n")
}

/// Decides what needs sending. It remembers the last text seen on either side.
#[derive(Debug)]
struct Tracker {
    last: Option<String>,
}

impl Tracker {
    /// Starts from what's on the clipboard now, which therefore never gets sent.
    fn new(current: Option<String>) -> Self {
        Self { last: current }
    }

    fn is_new(&self, text: &str) -> bool {
        !text.is_empty()
            && self
                .last
                .as_deref()
                .is_none_or(|last| !same_text(last, text))
    }

    /// Text from the other computer has just been put on the clipboard.
    fn received(&mut self, text: String) {
        self.last = Some(text);
    }

    /// What to send, given what's on the clipboard now. Anything too large isn't sent,
    /// and isn't looked at again until it changes.
    fn next_to_send(&mut self, current: Option<String>, may_send: bool) -> Option<String> {
        let text = current?;
        if !may_send || !self.is_new(&text) {
            return None;
        }
        self.last = Some(text.clone());
        (text.len() <= MAX_CLIPBOARD_BYTES).then_some(text)
    }
}

/// One pass of the loop's work, separate so tests can drive it. False means stop.
fn sync_once(
    tracker: &mut Tracker,
    clipboard: &mut dyn ClipboardAccess,
    transport: &dyn Transport,
    may_send: bool,
) -> bool {
    let Some(text) = tracker.next_to_send(clipboard.get(), may_send) else {
        return true;
    };
    transport.send(&encode_clipboard(&text)).is_ok()
}

fn run(
    mut clipboard: impl ClipboardAccess,
    transport: Arc<dyn Transport>,
    incoming: Receiver<String>,
    may_send: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
) {
    let mut tracker = Tracker::new(clipboard.get());
    while !stop.load(Ordering::Relaxed) {
        match incoming.recv_timeout(POLL_INTERVAL) {
            Ok(text) => {
                clipboard.set(&text);
                tracker.received(text);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        let allowed = may_send.load(Ordering::Relaxed);
        if !sync_once(&mut tracker, &mut clipboard, transport.as_ref(), allowed) {
            return;
        }
    }
}

/// A running sync, which ends when this is dropped.
pub struct ClipboardSync {
    incoming: Sender<String>,
    stop: Arc<AtomicBool>,
}

impl ClipboardSync {
    /// Start syncing over `transport`. Local copies are only sent while `may_send` is
    /// true. If this computer has no usable clipboard, nothing happens.
    pub fn start(transport: Arc<dyn Transport>, may_send: Arc<AtomicBool>) -> Self {
        let (incoming, receiver) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        // The clipboard is made on its own thread, as it may not be usable from others.
        std::thread::spawn(move || match arboard::Clipboard::new() {
            Ok(clipboard) => run(clipboard, transport, receiver, may_send, thread_stop),
            Err(e) => eprintln!("the clipboard isn't available: {e}"),
        });
        Self { incoming, stop }
    }

    /// Text arrived from the other computer.
    pub fn deliver(&self, text: String) {
        let _ = self.incoming.send(text);
    }
}

impl Drop for ClipboardSync {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use opendesk_transport::{decode_clipboard, LoopbackTransport};

    use super::*;

    #[derive(Default)]
    struct FakeClipboard(Option<String>);

    impl ClipboardAccess for FakeClipboard {
        fn get(&mut self) -> Option<String> {
            self.0.clone()
        }

        fn set(&mut self, text: &str) {
            self.0 = Some(text.to_string());
        }
    }

    fn sent(transport: &LoopbackTransport) -> Vec<String> {
        std::iter::from_fn(|| transport.recv().ok())
            .map(|bytes| decode_clipboard(&bytes).unwrap())
            .collect()
    }

    fn some(text: &str) -> Option<String> {
        Some(text.to_string())
    }

    #[test]
    fn what_was_there_before_the_session_is_never_sent() {
        let mut tracker = Tracker::new(some("my old password"));
        assert_eq!(tracker.next_to_send(some("my old password"), true), None);
    }

    #[test]
    fn a_new_copy_is_sent_once() {
        let mut tracker = Tracker::new(some("old"));
        assert_eq!(tracker.next_to_send(some("new"), true), some("new"));
        assert_eq!(tracker.next_to_send(some("new"), true), None);
    }

    #[test]
    fn the_first_copy_on_an_empty_clipboard_is_sent() {
        let mut tracker = Tracker::new(None);
        assert_eq!(tracker.next_to_send(None, true), None);
        assert_eq!(tracker.next_to_send(some("first"), true), some("first"));
    }

    #[test]
    fn text_from_the_other_side_is_not_echoed_back() {
        let mut tracker = Tracker::new(None);
        tracker.received("from them".to_string());
        assert_eq!(tracker.next_to_send(some("from them"), true), None);
    }

    #[test]
    fn line_ending_conversion_does_not_cause_an_echo() {
        let mut tracker = Tracker::new(None);
        tracker.received("one\ntwo".to_string());
        assert_eq!(tracker.next_to_send(some("one\r\ntwo"), true), None);
        tracker.received("three\r\nfour".to_string());
        assert_eq!(tracker.next_to_send(some("three\nfour"), true), None);
    }

    #[test]
    fn copies_wait_while_sending_is_not_allowed() {
        let mut tracker = Tracker::new(None);
        assert_eq!(tracker.next_to_send(some("copied elsewhere"), false), None);
        // Back in the window, and it's still the latest copy: now it goes.
        assert_eq!(
            tracker.next_to_send(some("copied elsewhere"), true),
            some("copied elsewhere")
        );
    }

    #[test]
    fn a_copy_replaced_while_not_allowed_never_goes() {
        let mut tracker = Tracker::new(None);
        assert_eq!(tracker.next_to_send(some("a password"), false), None);
        assert_eq!(
            tracker.next_to_send(some("something else"), true),
            some("something else")
        );
    }

    #[test]
    fn empty_and_oversized_text_are_not_sent() {
        let mut tracker = Tracker::new(None);
        assert_eq!(tracker.next_to_send(some(""), true), None);
        let huge = "x".repeat(MAX_CLIPBOARD_BYTES + 1);
        assert_eq!(tracker.next_to_send(Some(huge.clone()), true), None);
        // And it isn't retried each time round.
        assert_eq!(tracker.last.as_deref(), Some(huge.as_str()));
        let largest = "y".repeat(MAX_CLIPBOARD_BYTES);
        assert_eq!(
            tracker.next_to_send(Some(largest.clone()), true),
            Some(largest)
        );
    }

    #[test]
    fn sync_once_sends_over_the_transport() {
        let mut tracker = Tracker::new(None);
        let mut clipboard = FakeClipboard(some("hello"));
        let transport = LoopbackTransport::default();
        assert!(sync_once(&mut tracker, &mut clipboard, &transport, true));
        assert!(sync_once(&mut tracker, &mut clipboard, &transport, true));
        assert_eq!(sent(&transport), ["hello"]);
    }

    /// A transport whose sends fail, like one that has hung up.
    struct Closed;

    impl Transport for Closed {
        fn send(&self, _: &[u8]) -> anyhow::Result<()> {
            anyhow::bail!("closed")
        }
        fn recv(&self) -> anyhow::Result<Vec<u8>> {
            anyhow::bail!("closed")
        }
        fn close(&self) {}
    }

    #[test]
    fn the_loop_ends_when_the_connection_has() {
        let mut tracker = Tracker::new(None);
        let mut clipboard = FakeClipboard(some("hello"));
        assert!(!sync_once(&mut tracker, &mut clipboard, &Closed, true));
    }

    #[test]
    fn the_whole_loop_applies_incoming_text_and_sends_local_copies() {
        #[derive(Clone, Default)]
        struct Shared(Arc<Mutex<Option<String>>>);
        impl ClipboardAccess for Shared {
            fn get(&mut self) -> Option<String> {
                self.0.lock().unwrap().clone()
            }
            fn set(&mut self, text: &str) {
                *self.0.lock().unwrap() = Some(text.to_string());
            }
        }

        let board = Shared::default();
        let transport: Arc<LoopbackTransport> = Arc::default();
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (board, transport, stop) = (board.clone(), transport.clone(), stop.clone());
            std::thread::spawn(move || {
                run(board, transport, rx, Arc::new(AtomicBool::new(true)), stop)
            })
        };

        tx.send("from them".to_string()).unwrap();
        std::thread::sleep(POLL_INTERVAL);
        assert_eq!(board.0.lock().unwrap().as_deref(), Some("from them"));
        *board.0.lock().unwrap() = some("from me");
        std::thread::sleep(POLL_INTERVAL * 3);
        stop.store(true, Ordering::Relaxed);
        drop(tx);
        thread.join().unwrap();
        assert_eq!(sent(&transport), ["from me"]);
    }
}
