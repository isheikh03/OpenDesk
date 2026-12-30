//! Text chat between the two computers while a session runs. Nothing is saved: the
//! conversation ends with the session.

use std::collections::VecDeque;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard};

use opendesk_transport::{encode_chat, Transport};

/// The longest message. It always fits the protocol's limit, `MAX_CHAT_BYTES`.
pub const MAX_CHAT_CHARS: usize = 2000;
/// How much of a conversation is kept, so it can't use up memory.
const MAX_KEPT: usize = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Author {
    Me,
    Them,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub author: Author,
    pub text: String,
}

#[derive(Default)]
pub struct ChatLog {
    messages: VecDeque<ChatMessage>,
    unread: usize,
    /// A message has arrived that nobody has been alerted to yet.
    alert: bool,
}

impl ChatLog {
    pub fn messages(&self) -> impl Iterator<Item = &ChatMessage> {
        self.messages.iter()
    }

    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }

    fn push(&mut self, author: Author, text: String) {
        if self.messages.len() == MAX_KEPT {
            self.messages.pop_front();
        }
        self.messages.push_back(ChatMessage { author, text });
    }
}

/// Make text fit to send or show: the same line endings on every system, no control
/// characters, no space around it, and a limited length.
fn clean(raw: &str) -> String {
    let text: String = raw
        .replace("\r\n", "\n")
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .take(MAX_CHAT_CHARS)
        .collect();
    text.trim().to_string()
}

/// One session's conversation.
pub struct Chat {
    log: Mutex<ChatLog>,
    outgoing: Sender<String>,
}

impl Chat {
    /// Sends go through a thread of their own, as a busy network mustn't freeze the
    /// window. It ends along with this.
    pub fn start(transport: Arc<dyn Transport>) -> Arc<Self> {
        let (outgoing, messages) = mpsc::channel::<String>();
        std::thread::spawn(move || {
            for text in messages {
                // A failed send also shows up as the session ending.
                if transport.send(&encode_chat(&text)).is_err() {
                    return;
                }
            }
        });
        Arc::new(Self {
            log: Mutex::default(),
            outgoing,
        })
    }

    /// Send a message, returning false if there was nothing in it to send.
    pub fn send(&self, text: &str) -> bool {
        let text = clean(text);
        if text.is_empty() {
            return false;
        }
        let _ = self.outgoing.send(text.clone());
        self.log.lock().unwrap().push(Author::Me, text);
        true
    }

    /// A message arrived from the other computer.
    pub fn received(&self, text: &str) {
        let text = clean(text);
        if text.is_empty() {
            return;
        }
        let mut log = self.log.lock().unwrap();
        log.push(Author::Them, text);
        log.unread += 1;
        log.alert = true;
    }

    pub fn log(&self) -> MutexGuard<'_, ChatLog> {
        self.log.lock().unwrap()
    }

    pub fn unread(&self) -> usize {
        self.log.lock().unwrap().unread
    }

    pub fn mark_read(&self) {
        self.log.lock().unwrap().unread = 0;
    }

    /// Whether a message has arrived since this was last asked.
    pub fn take_alert(&self) -> bool {
        std::mem::take(&mut self.log.lock().unwrap().alert)
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use opendesk_transport::{decode_chat, LoopbackTransport, MAX_CHAT_BYTES};

    use super::*;

    fn chat() -> (Arc<Chat>, Arc<LoopbackTransport>) {
        let transport = Arc::new(LoopbackTransport::default());
        (Chat::start(transport.clone()), transport)
    }

    fn texts(chat: &Chat) -> Vec<(Author, String)> {
        chat.log()
            .messages()
            .map(|m| (m.author, m.text.clone()))
            .collect()
    }

    #[test]
    fn a_sent_message_goes_out_and_joins_the_conversation() {
        let (chat, transport) = chat();
        assert!(chat.send("  hello there\n"));
        assert_eq!(texts(&chat), [(Author::Me, "hello there".to_string())]);
        // It goes out from its own thread, so give it a moment.
        let deadline = Instant::now() + Duration::from_secs(5);
        let wire = loop {
            match transport.recv() {
                Ok(wire) => break wire,
                Err(_) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(e) => panic!("nothing was sent: {e:#}"),
            }
        };
        assert_eq!(decode_chat(&wire).unwrap(), "hello there");
        assert_eq!(chat.unread(), 0, "your own messages aren't unread");
    }

    #[test]
    fn empty_messages_go_nowhere() {
        let (chat, _transport) = chat();
        assert!(!chat.send(" \n\t "));
        chat.received("  \r\n ");
        assert!(chat.log().is_empty());
        assert_eq!(chat.unread(), 0);
    }

    #[test]
    fn received_messages_count_as_unread_until_read() {
        let (chat, _transport) = chat();
        chat.received("one");
        chat.received("two");
        assert_eq!(chat.unread(), 2);
        chat.mark_read();
        assert_eq!(chat.unread(), 0);
        assert_eq!(
            texts(&chat),
            [
                (Author::Them, "one".to_string()),
                (Author::Them, "two".to_string())
            ]
        );
    }

    #[test]
    fn each_arrival_alerts_once() {
        let (chat, _transport) = chat();
        assert!(!chat.take_alert());
        chat.received("one");
        chat.received("two");
        assert!(chat.take_alert());
        assert!(!chat.take_alert());
    }

    #[test]
    fn text_from_the_network_is_cleaned() {
        let (chat, _transport) = chat();
        chat.received("line one\r\nline\ttwo\u{7}\u{1b}[31m");
        assert_eq!(
            chat.log().messages().next().unwrap().text,
            "line one\nline\ttwo[31m"
        );
    }

    #[test]
    fn the_longest_message_of_the_widest_characters_fits_the_protocol() {
        let text = clean(&"😀".repeat(MAX_CHAT_CHARS + 50));
        assert_eq!(text.chars().count(), MAX_CHAT_CHARS);
        assert!(text.len() <= MAX_CHAT_BYTES);
        assert_eq!(decode_chat(&encode_chat(&text)).unwrap(), text);
    }

    #[test]
    fn only_the_latest_messages_are_kept() {
        let (chat, _transport) = chat();
        for n in 0..MAX_KEPT + 5 {
            chat.received(&n.to_string());
        }
        assert_eq!(chat.log().messages().count(), MAX_KEPT);
        assert_eq!(chat.log().messages().next().unwrap().text, "5");
    }
}
