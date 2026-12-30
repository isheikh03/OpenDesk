//! Wire format for file transfer, which works the same in both directions:
//!
//! ```text
//! file: magic "ODL1" | length u32 | what u8 | id u32 | details
//! ```
//!
//! | what | meaning                     | details           | sent by  |
//! |------|-----------------------------|-------------------|----------|
//! | 0    | offer a file                | size u64, name    | sender   |
//! | 1    | yes, send it                |                   | receiver |
//! | 2    | no, or stop sending         |                   | receiver |
//! | 3    | part of the file            | data              | sender   |
//! | 4    | a part has been written     | bytes u32         | receiver |
//! | 5    | that was all of it          |                   | sender   |
//! | 6    | it has been saved           |                   | receiver |
//! | 7    | never mind                  |                   | sender   |
//!
//! Those need the receiver to agree to each file. The rest is for the file manager, used
//! by a viewer once the host has allowed it. Only the host can answer the requests:
//!
//! | what | meaning                          | details                  | sent by |
//! |------|----------------------------------|--------------------------|---------|
//! | 8    | what's in this folder?           | base, name               | viewer  |
//! | 9    | part of the answer               | last u8, path, parent, entries | host |
//! | 10   | no answer                        | refused u8, reason       | host    |
//! | 11   | here's a file for that folder    | batch u32, size u64, folder, relative | viewer |
//! | 12   | please send me this              | base, name               | viewer  |
//! | 13   | here's a file you asked for      | batch u32, size u64, relative | host |
//! | 14   | here's a folder you asked for    | relative                 | host    |
//! | 15   | nothing more of what you asked   | reason                   | host    |
//! | 16   | make this folder, then list base | base, relative           | viewer  |
//!
//! Text fields start with their length as a u16. A parent starts with a u8 saying if
//! there is one, and each entry is: kind u8, hidden u8, size u64, modified u64, name, target.
//!
//! Integers are big-endian. An `id` is chosen by the sender, so each direction has its
//! own set of them. Nothing here is trusted: see `opendesk_session::files`.

use anyhow::{bail, ensure, Context};

pub const FILE_MAGIC: [u8; 4] = [b'O', b'D', crate::KIND_FILE, b'1'];
/// The most file data in one message.
pub const MAX_FILE_CHUNK: usize = 64 * 1024;
/// Largest body of a file message: a chunk or a name, and the fields around it.
pub(crate) const MAX_FILE_BODY: usize = MAX_FILE_CHUNK + 1024;
const BODY_START: usize = 8;
const FIXED_LEN: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Folder,
    /// A handy starting place, with its path in `target`.
    Place,
}

/// One line of what's in a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub kind: EntryKind,
    pub size: u64,
    /// Seconds since 1970, or 0 if unknown.
    pub modified: u64,
    pub hidden: bool,
    pub target: String,
}

impl DirEntry {
    /// About how much room this takes in a message.
    pub fn wire_len(&self) -> usize {
        22 + self.name.len() + self.target.len()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileMessage {
    Offer {
        id: u32,
        size: u64,
        name: String,
    },
    Accept {
        id: u32,
    },
    Decline {
        id: u32,
    },
    Chunk {
        id: u32,
        data: Vec<u8>,
    },
    Ack {
        id: u32,
        bytes: u32,
    },
    Done {
        id: u32,
    },
    Saved {
        id: u32,
    },
    Cancel {
        id: u32,
    },
    List {
        id: u32,
        base: String,
        name: String,
    },
    Listing {
        id: u32,
        last: bool,
        path: String,
        parent: Option<String>,
        entries: Vec<DirEntry>,
    },
    ListFailed {
        id: u32,
        refused: bool,
        reason: String,
    },
    Push {
        id: u32,
        batch: u32,
        size: u64,
        folder: String,
        relative: String,
    },
    Pull {
        id: u32,
        base: String,
        name: String,
    },
    PullFile {
        id: u32,
        batch: u32,
        size: u64,
        relative: String,
    },
    PullFolder {
        id: u32,
        relative: String,
    },
    PullEnded {
        id: u32,
        reason: String,
    },
    MakeFolder {
        id: u32,
        base: String,
        relative: String,
    },
}

fn put_text(out: &mut Vec<u8>, text: &str) {
    // Paths are limited well below this before they get here.
    let length = text.len().min(usize::from(u16::MAX));
    out.extend_from_slice(&(length as u16).to_be_bytes());
    out.extend_from_slice(&text.as_bytes()[..length]);
}

/// Reads the fields of a message in order. Anything short or malformed is an error.
struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn take(&mut self, length: usize) -> anyhow::Result<&'a [u8]> {
        ensure!(self.0.len() >= length, "short file message");
        let (taken, rest) = self.0.split_at(length);
        self.0 = rest;
        Ok(taken)
    }

    fn u8(&mut self) -> anyhow::Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> anyhow::Result<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into()?))
    }

    fn u64(&mut self) -> anyhow::Result<u64> {
        Ok(u64::from_be_bytes(self.take(8)?.try_into()?))
    }

    fn text(&mut self) -> anyhow::Result<String> {
        let length = u16::from_be_bytes(self.take(2)?.try_into()?);
        Ok(String::from_utf8(self.take(length.into())?.to_vec())?)
    }

    fn entry(&mut self) -> anyhow::Result<DirEntry> {
        let kind = match self.u8()? {
            0 => EntryKind::File,
            1 => EntryKind::Folder,
            2 => EntryKind::Place,
            kind => bail!("unknown kind of folder entry {kind}"),
        };
        Ok(DirEntry {
            kind,
            hidden: self.u8()? != 0,
            size: self.u64()?,
            modified: self.u64()?,
            name: self.text()?,
            target: self.text()?,
        })
    }

    fn finish<T>(&self, value: T) -> anyhow::Result<T> {
        ensure!(self.0.is_empty(), "unexpected data in a file message");
        Ok(value)
    }
}

pub fn encode_file(message: &FileMessage) -> Vec<u8> {
    let (what, id) = match message {
        FileMessage::Offer { id, .. } => (0, id),
        FileMessage::Accept { id } => (1, id),
        FileMessage::Decline { id } => (2, id),
        FileMessage::Chunk { id, .. } => (3, id),
        FileMessage::Ack { id, .. } => (4, id),
        FileMessage::Done { id } => (5, id),
        FileMessage::Saved { id } => (6, id),
        FileMessage::Cancel { id } => (7, id),
        FileMessage::List { id, .. } => (8, id),
        FileMessage::Listing { id, .. } => (9, id),
        FileMessage::ListFailed { id, .. } => (10, id),
        FileMessage::Push { id, .. } => (11, id),
        FileMessage::Pull { id, .. } => (12, id),
        FileMessage::PullFile { id, .. } => (13, id),
        FileMessage::PullFolder { id, .. } => (14, id),
        FileMessage::PullEnded { id, .. } => (15, id),
        FileMessage::MakeFolder { id, .. } => (16, id),
    };
    let mut body = Vec::with_capacity(FIXED_LEN + MAX_FILE_CHUNK);
    body.push(what);
    body.extend_from_slice(&id.to_be_bytes());
    match message {
        FileMessage::Offer { size, name, .. } => {
            body.extend_from_slice(&size.to_be_bytes());
            body.extend_from_slice(name.as_bytes());
        }
        FileMessage::Chunk { data, .. } => body.extend_from_slice(data),
        FileMessage::Ack { bytes, .. } => body.extend_from_slice(&bytes.to_be_bytes()),
        FileMessage::List { base, name, .. } | FileMessage::Pull { base, name, .. } => {
            put_text(&mut body, base);
            put_text(&mut body, name);
        }
        FileMessage::Listing {
            last,
            path,
            parent,
            entries,
            ..
        } => {
            body.push(u8::from(*last));
            put_text(&mut body, path);
            body.push(u8::from(parent.is_some()));
            put_text(&mut body, parent.as_deref().unwrap_or_default());
            for entry in entries {
                body.push(match entry.kind {
                    EntryKind::File => 0,
                    EntryKind::Folder => 1,
                    EntryKind::Place => 2,
                });
                body.push(u8::from(entry.hidden));
                body.extend_from_slice(&entry.size.to_be_bytes());
                body.extend_from_slice(&entry.modified.to_be_bytes());
                put_text(&mut body, &entry.name);
                put_text(&mut body, &entry.target);
            }
        }
        FileMessage::ListFailed {
            refused, reason, ..
        } => {
            body.push(u8::from(*refused));
            put_text(&mut body, reason);
        }
        FileMessage::Push {
            batch,
            size,
            folder,
            relative,
            ..
        } => {
            body.extend_from_slice(&batch.to_be_bytes());
            body.extend_from_slice(&size.to_be_bytes());
            put_text(&mut body, folder);
            put_text(&mut body, relative);
        }
        FileMessage::PullFile {
            batch,
            size,
            relative,
            ..
        } => {
            body.extend_from_slice(&batch.to_be_bytes());
            body.extend_from_slice(&size.to_be_bytes());
            put_text(&mut body, relative);
        }
        FileMessage::PullFolder { relative, .. } => put_text(&mut body, relative),
        FileMessage::PullEnded { reason, .. } => put_text(&mut body, reason),
        FileMessage::MakeFolder { base, relative, .. } => {
            put_text(&mut body, base);
            put_text(&mut body, relative);
        }
        _ => {}
    }
    let mut out = Vec::with_capacity(BODY_START + body.len());
    out.extend_from_slice(&FILE_MAGIC);
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(&body);
    out
}

/// Parse one complete file message.
pub fn decode_file(message: &[u8]) -> anyhow::Result<FileMessage> {
    ensure!(
        message.len() >= BODY_START && message[..4] == FILE_MAGIC,
        "not a file message"
    );
    let len = u32::from_be_bytes(message[4..8].try_into()?) as usize;
    ensure!(
        (FIXED_LEN..=MAX_FILE_BODY).contains(&len) && message.len() == BODY_START + len,
        "invalid file message length {len}"
    );
    let body = &message[BODY_START..];
    let id = u32::from_be_bytes(body[1..FIXED_LEN].try_into()?);
    let rest = &body[FIXED_LEN..];
    let no_details = |message: FileMessage| {
        ensure!(rest.is_empty(), "unexpected data in a file message");
        Ok(message)
    };
    match body[0] {
        0 => {
            let size = rest.first_chunk::<8>().context("short file offer")?;
            Ok(FileMessage::Offer {
                id,
                size: u64::from_be_bytes(*size),
                name: String::from_utf8(rest[8..].to_vec())?,
            })
        }
        1 => no_details(FileMessage::Accept { id }),
        2 => no_details(FileMessage::Decline { id }),
        3 => {
            ensure!(rest.len() <= MAX_FILE_CHUNK, "file chunk is too large");
            Ok(FileMessage::Chunk {
                id,
                data: rest.to_vec(),
            })
        }
        4 => {
            let bytes: [u8; 4] = rest.try_into().context("bad file acknowledgement")?;
            Ok(FileMessage::Ack {
                id,
                bytes: u32::from_be_bytes(bytes),
            })
        }
        5 => no_details(FileMessage::Done { id }),
        6 => no_details(FileMessage::Saved { id }),
        7 => no_details(FileMessage::Cancel { id }),
        8 | 12 | 16 => {
            let mut fields = Fields(rest);
            let (first, second) = (fields.text()?, fields.text()?);
            fields.finish(match body[0] {
                8 => FileMessage::List {
                    id,
                    base: first,
                    name: second,
                },
                12 => FileMessage::Pull {
                    id,
                    base: first,
                    name: second,
                },
                _ => FileMessage::MakeFolder {
                    id,
                    base: first,
                    relative: second,
                },
            })
        }
        9 => {
            let mut fields = Fields(rest);
            let last = fields.u8()? != 0;
            let path = fields.text()?;
            let has_parent = fields.u8()? != 0;
            let parent = fields.text()?;
            let mut entries = Vec::new();
            while !fields.0.is_empty() {
                entries.push(fields.entry()?);
            }
            Ok(FileMessage::Listing {
                id,
                last,
                path,
                parent: has_parent.then_some(parent),
                entries,
            })
        }
        10 => {
            let mut fields = Fields(rest);
            let refused = fields.u8()? != 0;
            let reason = fields.text()?;
            fields.finish(FileMessage::ListFailed {
                id,
                refused,
                reason,
            })
        }
        11 => {
            let mut fields = Fields(rest);
            let (batch, size) = (fields.u32()?, fields.u64()?);
            let (folder, relative) = (fields.text()?, fields.text()?);
            fields.finish(FileMessage::Push {
                id,
                batch,
                size,
                folder,
                relative,
            })
        }
        13 => {
            let mut fields = Fields(rest);
            let (batch, size) = (fields.u32()?, fields.u64()?);
            let relative = fields.text()?;
            fields.finish(FileMessage::PullFile {
                id,
                batch,
                size,
                relative,
            })
        }
        14 | 15 => {
            let mut fields = Fields(rest);
            let text = fields.text()?;
            fields.finish(if body[0] == 14 {
                FileMessage::PullFolder { id, relative: text }
            } else {
                FileMessage::PullEnded { id, reason: text }
            })
        }
        what => bail!("unknown file message {what}"),
    }
}

pub fn is_file_message(message: &[u8]) -> bool {
    message.len() >= 4 && message[..4] == FILE_MAGIC
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_kinds() -> Vec<FileMessage> {
        vec![
            FileMessage::Offer {
                id: 1,
                size: u64::MAX,
                name: "résumé 😀.pdf".to_string(),
            },
            FileMessage::Offer {
                id: 2,
                size: 0,
                name: String::new(),
            },
            FileMessage::Accept { id: 3 },
            FileMessage::Decline { id: 4 },
            FileMessage::Chunk {
                id: 5,
                data: vec![7; MAX_FILE_CHUNK],
            },
            FileMessage::Chunk {
                id: 6,
                data: Vec::new(),
            },
            FileMessage::Ack {
                id: 7,
                bytes: 65536,
            },
            FileMessage::Done { id: 8 },
            FileMessage::Saved { id: 9 },
            FileMessage::Cancel { id: u32::MAX },
            FileMessage::List {
                id: 10,
                base: "C:\\Users\\me".to_string(),
                name: "résumés".to_string(),
            },
            FileMessage::Listing {
                id: 11,
                last: true,
                path: "/home/me".to_string(),
                parent: Some("/home".to_string()),
                entries: vec![
                    DirEntry {
                        name: "a file 😀.txt".to_string(),
                        kind: EntryKind::File,
                        size: 5,
                        modified: 1_700_000_000,
                        hidden: true,
                        target: String::new(),
                    },
                    DirEntry {
                        name: "Home".to_string(),
                        kind: EntryKind::Place,
                        size: 0,
                        modified: 0,
                        hidden: false,
                        target: "/home/me".to_string(),
                    },
                ],
            },
            FileMessage::Listing {
                id: 12,
                last: false,
                path: "/".to_string(),
                parent: None,
                entries: Vec::new(),
            },
            FileMessage::ListFailed {
                id: 13,
                refused: true,
                reason: "no".to_string(),
            },
            FileMessage::Push {
                id: 14,
                batch: 2,
                size: 99,
                folder: "/tmp".to_string(),
                relative: "a/b.txt".to_string(),
            },
            FileMessage::Pull {
                id: 15,
                base: "/tmp".to_string(),
                name: "x".to_string(),
            },
            FileMessage::PullFile {
                id: 16,
                batch: 3,
                size: 1,
                relative: "x/y".to_string(),
            },
            FileMessage::PullFolder {
                id: 17,
                relative: "x/empty".to_string(),
            },
            FileMessage::PullEnded {
                id: 18,
                reason: String::new(),
            },
            FileMessage::MakeFolder {
                id: 19,
                base: "/tmp".to_string(),
                relative: "new".to_string(),
            },
        ]
    }

    #[test]
    fn every_message_round_trips() {
        for message in all_kinds() {
            let wire = encode_file(&message);
            assert!(is_file_message(&wire));
            assert_eq!(decode_file(&wire).unwrap(), message);
        }
    }

    #[test]
    fn every_message_fits_what_a_host_accepts_from_a_viewer() {
        for message in all_kinds() {
            assert!(encode_file(&message).len() <= crate::secure::MAX_FROM_VIEWER);
        }
    }

    #[test]
    fn every_message_passes_through_a_stream() {
        let mut wire = Vec::new();
        for message in all_kinds() {
            wire.extend_from_slice(&encode_file(&message));
        }
        let mut reader = wire.as_slice();
        for message in all_kinds() {
            let bytes = crate::read_message(&mut reader).unwrap();
            assert_eq!(decode_file(&bytes).unwrap(), message);
        }
    }

    #[test]
    fn truncated_messages_are_refused_at_every_length() {
        for message in all_kinds() {
            let wire = encode_file(&message);
            // Cutting a listing between two entries leaves a shorter valid-looking body,
            // but the length in front of it no longer agrees.
            for len in 0..wire.len().min(40) {
                assert!(decode_file(&wire[..len]).is_err(), "{message:?} at {len}");
            }
        }
    }

    #[test]
    fn bad_messages_are_refused() {
        let body = |body: &[u8]| {
            let mut wire = FILE_MAGIC.to_vec();
            wire.extend_from_slice(&(body.len() as u32).to_be_bytes());
            wire.extend_from_slice(body);
            wire
        };
        assert!(decode_file(&body(&[9, 0, 0, 0, 1])).is_err(), "unknown");
        assert!(decode_file(&body(&[1, 0, 0, 0, 1, 5])).is_err(), "extra");
        assert!(decode_file(&body(&[0, 0, 0, 0, 1, 2])).is_err(), "short");
        assert!(
            decode_file(&body(&[4, 0, 0, 0, 1, 2])).is_err(),
            "short ack"
        );
        let mut bad_name = vec![0, 0, 0, 0, 1];
        bad_name.extend_from_slice(&[0; 8]);
        bad_name.push(0xff);
        assert!(decode_file(&body(&bad_name)).is_err(), "not UTF-8");
        let mut huge = vec![3, 0, 0, 0, 1];
        huge.resize(FIXED_LEN + MAX_FILE_CHUNK + 1, 0);
        assert!(decode_file(&body(&huge)).is_err(), "oversized chunk");
    }

    #[test]
    fn an_oversized_message_is_refused_before_its_body_is_read() {
        let mut wire = FILE_MAGIC.to_vec();
        wire.extend_from_slice(&((MAX_FILE_BODY + 1) as u32).to_be_bytes());
        assert!(crate::read_message(&mut wire.as_slice()).is_err());
    }
}
