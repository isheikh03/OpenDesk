//! Send files between the two computers while a session runs, in either direction.
//!
//! Nothing arrives without the receiver's say-so: data for a file they haven't accepted
//! is thrown away, and the other side has no say in where a file goes. Its name is only
//! a suggestion, cleaned up by [`safe_file_name`], and a file is never opened or run.
//! It's written under a temporary name, which goes away if it doesn't all arrive.
//!
//! The file manager goes further: one person chooses what to copy and where, on both
//! computers, without being asked about each file. So only the computer being shared can
//! be looked into, and only if its owner allowed it when accepting: see `serve`. That is
//! checked here, by the computer with the files, whatever the other one's window shows.
//! Files arriving this way still never replace anything.
//!
//! The file shares its connection with the picture and the mouse, so only a small amount
//! can be on its way at any time, and more only goes once the receiver has written what
//! it had. How much depends on how long that takes: see [`Pacer`].

use std::collections::{HashMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use opendesk_transport::{encode_file, DirEntry, FileMessage, Transport, MAX_FILE_CHUNK};

use crate::browse::{self, Found, Listing, MAX_ENTRIES};

/// How many chunks can be unconfirmed: at first, and at most. See [`Pacer`].
const INITIAL_WINDOW: u32 = 4;
const MAX_WINDOW: u32 = 16;
/// How much longer than its best a confirmation may take before this is holding things up.
const QUEUE_TARGET: Duration = Duration::from_millis(30);
/// More than this waiting to be written means the other side is ignoring the window.
const MAX_QUEUED_CHUNKS: u32 = MAX_WINDOW * 2;
/// More offers than anyone could answer are declined without asking.
const MAX_WAITING_OFFERS: usize = 200;
const MAX_NAME_BYTES: usize = 200;
const PART_SUFFIX: &str = ".opendesk-part";
/// Progress is redrawn this often, not for every chunk.
const WAKE_INTERVAL: Duration = Duration::from_millis(100);
const WAIT_CHECK_INTERVAL: Duration = Duration::from_millis(250);
/// Room for the entries of a listing in one message, leaving plenty for its paths.
const LISTING_PART_BYTES: usize = 40 * 1024;
/// Requests being worked on at once. More means someone is asking far too quickly.
const MAX_SERVING: u32 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Direction {
    Sending,
    Receiving,
}

/// Which transfer. Each direction numbers its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TransferKey {
    pub direction: Direction,
    pub id: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferState {
    /// An offer, waiting for the person here to answer.
    WaitingForYou,
    /// An offer, waiting for the person there to answer.
    WaitingForThem,
    Running,
    /// All done. A received file says where it went.
    Finished {
        saved_as: Option<PathBuf>,
    },
    /// It ended early, for this reason.
    Stopped(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transfer {
    pub key: TransferKey,
    pub name: String,
    pub size: u64,
    pub done: u64,
    pub state: TransferState,
    /// What it's part of, if the file manager started it.
    pub batch: Option<u32>,
}

/// One press of a copy button, however many files that turned out to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Batch {
    pub key: TransferKey,
    pub files: usize,
    pub files_done: usize,
    pub files_failed: usize,
    pub bytes: u64,
    pub bytes_done: u64,
    /// The file on its way now.
    pub current: Option<String>,
    /// Still being gone through, so there may be more to come.
    pub still_looking: bool,
    pub cancelled: bool,
    pub problem: Option<String>,
    /// Where the first file went, on the computer receiving it.
    pub first_saved: Option<PathBuf>,
}

impl Batch {
    pub fn is_over(&self) -> bool {
        !self.still_looking && self.files_done + self.files_failed == self.files
    }
}

/// Why a folder couldn't be shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListFailure {
    /// The computer's owner didn't allow looking at its files.
    Refused,
    Problem(String),
}

impl Transfer {
    pub fn is_over(&self) -> bool {
        matches!(
            self.state,
            TransferState::Finished { .. } | TransferState::Stopped(_)
        )
    }
}

/// Make a name from the network safe to save under, on either system: no folders, nothing
/// that Windows refuses or treats specially, nothing that disguises what the name says.
pub fn safe_file_name(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or_default();
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && !is_invisible(*c) && !"<>:\"|?*".contains(*c))
        .collect();
    let trimmed = cleaned.trim_matches(|c: char| c == '.' || c.is_whitespace());
    if trimmed.is_empty() {
        return "file".to_string();
    }
    let stem = trimmed.split('.').next().unwrap_or_default().trim();
    let name = if is_windows_device(stem) {
        format!("_{trimmed}")
    } else {
        trimmed.to_string()
    };
    shorten(&name)
}

/// Characters that change how text looks without showing up themselves. One that reverses
/// the text can make "gpj.exe" read as "exe.jpg".
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{feff}'
            | '\u{ad}'
    )
}

fn is_windows_device(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    upper
        .strip_prefix("COM")
        .or_else(|| upper.strip_prefix("LPT"))
        .is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
}

/// Limit the length, keeping a normal-looking extension.
fn shorten(name: &str) -> String {
    if name.len() <= MAX_NAME_BYTES {
        return name.to_string();
    }
    let extension = name
        .rfind('.')
        .map(|dot| &name[dot..])
        .filter(|extension| extension.len() <= 16)
        .unwrap_or_default();
    let mut end = MAX_NAME_BYTES - extension.len();
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{extension}", name[..end].trim_end())
}

/// A path in `dir` for this name that doesn't exist yet: "a.txt", "a (1).txt", and so on.
fn unused_path(dir: &Path, name: &str) -> Option<PathBuf> {
    let (stem, extension) = match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    };
    std::iter::once(name.to_string())
        .chain((1..10_000).map(|n| format!("{stem} ({n}){extension}")))
        .map(|candidate| dir.join(candidate))
        .find(|path| !path.exists())
}

/// Where received files go.
pub fn default_save_dir() -> PathBuf {
    dirs::download_dir()
        .or_else(|| dirs::home_dir().map(|home| home.join("Downloads")))
        .unwrap_or_else(std::env::temp_dir)
}

/// Decides how much file data may be on its way. Whatever is queued in the network, the
/// mouse and the picture have to wait behind, so what matters is the time it adds, not the
/// amount: the same 1 MB is nothing on wired gigabit and a third of a second on 30 Mbit
/// Wi-Fi. A confirmation taking longer than the quickest seen means there's a queue, so
/// send less. If not, try a little more.
#[derive(Debug)]
struct Pacer {
    window: u32,
    quickest: Option<Duration>,
    /// Adjust once per window's worth of confirmations, when one has had time to tell.
    until_next_change: u32,
}

impl Default for Pacer {
    fn default() -> Self {
        Self {
            window: INITIAL_WINDOW,
            quickest: None,
            until_next_change: INITIAL_WINDOW,
        }
    }
}

impl Pacer {
    fn on_confirmed(&mut self, round_trip: Duration) {
        let quickest = self.quickest.map_or(round_trip, |q| q.min(round_trip));
        self.quickest = Some(quickest);
        self.until_next_change -= 1;
        if self.until_next_change > 0 {
            return;
        }
        self.window = if round_trip > quickest + QUEUE_TARGET {
            (self.window * 3 / 4).max(1)
        } else {
            (self.window + 1).min(MAX_WINDOW)
        };
        self.until_next_change = self.window;
    }
}

#[derive(Default)]
struct BatchInfo {
    still_looking: u32,
    cancelled: bool,
    problem: Option<String>,
}

/// A listing that's asked for, as its parts arrive.
#[derive(Default)]
struct PendingListing {
    listing: Listing,
    result: Option<Result<Listing, ListFailure>>,
}

struct Entry {
    transfer: Transfer,
    /// The file to send.
    path: Option<PathBuf>,
    /// When each unconfirmed chunk went.
    unconfirmed: VecDeque<Instant>,
    pacer: Pacer,
}

#[derive(Default)]
struct State {
    entries: Vec<Entry>,
    next_id: u32,
    queued_chunks: u32,
    /// Temporary files being written.
    partial: Vec<PathBuf>,
    alert: bool,
    closed: bool,
    last_wake: Option<Instant>,
    batches: Vec<(TransferKey, BatchInfo)>,
    listings: HashMap<u32, PendingListing>,
    /// Where files go that were asked for, by what they were asked for under.
    pulls: HashMap<u32, PathBuf>,
    serving: u32,
}

impl State {
    fn entry(&mut self, key: TransferKey) -> Option<&mut Entry> {
        self.entries.iter_mut().find(|e| e.transfer.key == key)
    }

    fn state_of(&mut self, key: TransferKey) -> Option<TransferState> {
        self.entry(key).map(|e| e.transfer.state.clone())
    }

    fn is_running(&mut self, key: TransferKey) -> bool {
        self.state_of(key) == Some(TransferState::Running)
    }

    /// Change a transfer's state, unless it's over already.
    fn set(&mut self, key: TransferKey, state: TransferState) {
        if let Some(entry) = self.entry(key) {
            if !entry.transfer.is_over() {
                entry.transfer.state = state;
            }
        }
    }

    fn batch(&mut self, key: TransferKey) -> &mut BatchInfo {
        let index = match self.batches.iter().position(|(k, _)| *k == key) {
            Some(index) => index,
            None => {
                self.batches.push((key, BatchInfo::default()));
                self.batches.len() - 1
            }
        };
        &mut self.batches[index].1
    }

    fn new_id(&mut self) -> u32 {
        self.next_id += 1;
        self.next_id
    }

    fn add(&mut self, key: TransferKey, name: String, size: u64, state: TransferState) -> u32 {
        self.entries.push(Entry {
            transfer: Transfer {
                key,
                name,
                size,
                done: 0,
                state,
                batch: None,
            },
            path: None,
            unconfirmed: VecDeque::new(),
            pacer: Pacer::default(),
        });
        key.id
    }
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    transport: Arc<dyn Transport>,
    /// For messages from the window's thread, which mustn't wait for a busy network.
    control: Sender<FileMessage>,
    wake: Box<dyn Fn() + Send + Sync>,
    save_dir: PathBuf,
    /// Whether the other computer may look at this one's files.
    serve: bool,
}

impl Shared {
    fn stop(&self, key: TransferKey, reason: impl Into<String>) {
        self.state
            .lock()
            .unwrap()
            .set(key, TransferState::Stopped(reason.into()));
        self.changed.notify_all();
        (self.wake)();
    }

    fn wake_soon(&self) {
        let mut state = self.state.lock().unwrap();
        let due = state
            .last_wake
            .is_none_or(|last| last.elapsed() >= WAKE_INTERVAL);
        if due {
            state.last_wake = Some(Instant::now());
            drop(state);
            (self.wake)();
        }
    }

    fn send_control(&self, message: FileMessage) {
        let _ = self.control.send(message);
    }
}

/// What the writing thread gets asked to do, in order.
enum Job {
    Start {
        id: u32,
        dir: PathBuf,
        name: String,
        size: u64,
    },
    MakeFolder {
        path: PathBuf,
        /// Who's waiting to hear about it, and which folder to show them after.
        reply: Option<(u32, String)>,
    },
    Chunk {
        id: u32,
        data: Vec<u8>,
    },
    Finish {
        id: u32,
    },
    Discard {
        id: u32,
    },
}

/// A file arriving under a temporary name, removed unless it's completed.
struct Partial {
    file: Option<File>,
    path: PathBuf,
    dir: PathBuf,
    name: String,
    size: u64,
    written: u64,
}

impl Drop for Partial {
    fn drop(&mut self) {
        self.file = None;
        let _ = fs::remove_file(&self.path);
    }
}

fn create_partial(dir: &Path, name: &str, size: u64) -> std::io::Result<Partial> {
    fs::create_dir_all(dir)?;
    let part_name = format!("{name}{PART_SUFFIX}");
    let path = unused_path(dir, &part_name).ok_or(std::io::ErrorKind::AlreadyExists)?;
    // Refuses to follow a link, or to touch anything that's appeared there since.
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    Ok(Partial {
        file: Some(file),
        path,
        dir: dir.to_path_buf(),
        name: name.to_string(),
        size,
        written: 0,
    })
}

/// Give a complete file its real name.
fn complete(partial: &mut Partial) -> std::io::Result<PathBuf> {
    // Windows can't rename a file that's still open.
    partial.file = None;
    let path = unused_path(&partial.dir, &partial.name).ok_or(std::io::ErrorKind::AlreadyExists)?;
    fs::rename(&partial.path, &path)?;
    Ok(path)
}

/// Thread body: all writing to disk, so the thread that reads the network never waits for
/// it. That thread also carries the other computer's mouse and keyboard.
fn write_files(shared: &Shared, jobs: mpsc::Receiver<Job>) {
    let mut partials: HashMap<u32, Partial> = HashMap::new();
    let key = |id| TransferKey {
        direction: Direction::Receiving,
        id,
    };
    let forget = |shared: &Shared, path: &Path| {
        shared.state.lock().unwrap().partial.retain(|p| p != path);
    };
    let fail = |partials: &mut HashMap<u32, Partial>, id, reason: String| {
        if let Some(partial) = partials.remove(&id) {
            forget(shared, &partial.path);
        }
        shared.stop(key(id), reason);
        shared.send_control(FileMessage::Decline { id });
    };
    for job in jobs {
        match job {
            Job::MakeFolder { path, reply } => {
                let made = fs::create_dir_all(&path);
                if let Some((id, base)) = reply {
                    match made {
                        Ok(()) => serve_listing(shared, id, &base, ""),
                        Err(e) => shared.send_control(FileMessage::ListFailed {
                            id,
                            refused: false,
                            reason: format!("Couldn't make the folder: {e}"),
                        }),
                    }
                }
            }
            Job::Start {
                id,
                dir,
                name,
                size,
            } => match create_partial(&dir, &name, size) {
                Ok(partial) => {
                    let path = partial.path.clone();
                    shared.state.lock().unwrap().partial.push(path);
                    partials.insert(id, partial);
                    shared.send_control(FileMessage::Accept { id });
                }
                Err(e) => fail(&mut partials, id, format!("Couldn't save this file: {e}")),
            },
            Job::Chunk { id, data } => {
                shared.state.lock().unwrap().queued_chunks -= 1;
                let Some(partial) = partials.get_mut(&id) else {
                    continue;
                };
                let new_total = partial.written + data.len() as u64;
                if new_total > partial.size {
                    fail(
                        &mut partials,
                        id,
                        "The other computer sent more than it said it would.".to_string(),
                    );
                    continue;
                }
                let written = partial
                    .file
                    .as_mut()
                    .map_or(Ok(()), |file| file.write_all(&data));
                if let Err(e) = written {
                    fail(&mut partials, id, format!("Couldn't save this file: {e}"));
                    continue;
                }
                partial.written = new_total;
                if let Some(entry) = shared.state.lock().unwrap().entry(key(id)) {
                    entry.transfer.done = new_total;
                }
                let ack = FileMessage::Ack {
                    id,
                    bytes: data.len() as u32,
                };
                // Acknowledged only now, so a slow disk slows the sender.
                if shared.transport.send(&encode_file(&ack)).is_err() {
                    fail(&mut partials, id, "The connection was lost.".to_string());
                    continue;
                }
                shared.wake_soon();
            }
            Job::Finish { id } => {
                let Some(mut partial) = partials.remove(&id) else {
                    continue;
                };
                forget(shared, &partial.path);
                if partial.written != partial.size {
                    drop(partial);
                    fail(
                        &mut partials,
                        id,
                        "Part of this file didn't arrive.".to_string(),
                    );
                    continue;
                }
                match complete(&mut partial) {
                    Ok(saved_as) => {
                        // It has moved, so there's nothing to clean up.
                        partial.path = PathBuf::new();
                        let finished = TransferState::Finished {
                            saved_as: Some(saved_as),
                        };
                        shared.state.lock().unwrap().set(key(id), finished);
                        shared.send_control(FileMessage::Saved { id });
                        (shared.wake)();
                    }
                    Err(e) => fail(&mut partials, id, format!("Couldn't save this file: {e}")),
                }
            }
            Job::Discard { id } => {
                if let Some(partial) = partials.remove(&id) {
                    forget(shared, &partial.path);
                }
            }
        }
    }
}

/// Where a file goes, given the folder it's for and its place in what's being copied. Each
/// step is cleaned up like any other name from the network, so it can't lead elsewhere.
fn placement(folder: &Path, relative: &str) -> (PathBuf, String) {
    let mut steps: Vec<String> = relative
        .split(['/', '\\'])
        .filter(|step| !step.is_empty() && *step != "." && *step != "..")
        .map(safe_file_name)
        .collect();
    let name = steps.pop().unwrap_or_else(|| "file".to_string());
    let mut dir = folder.to_path_buf();
    dir.extend(steps);
    (dir, name)
}

/// Answer a request to see a folder, in as many messages as that takes.
fn serve_listing(shared: &Shared, id: u32, base: &str, name: &str) {
    let listing = match browse::list(base, name) {
        Ok(listing) => listing,
        Err(reason) => {
            return shared.send_control(FileMessage::ListFailed {
                id,
                refused: false,
                reason,
            })
        }
    };
    let part = |last, entries| FileMessage::Listing {
        id,
        last,
        path: listing.path.clone(),
        parent: listing.parent.clone(),
        entries,
    };
    let mut entries: Vec<DirEntry> = Vec::new();
    let mut bytes = 0;
    for entry in &listing.entries {
        if bytes + entry.wire_len() > LISTING_PART_BYTES {
            shared.send_control(part(false, std::mem::take(&mut entries)));
            bytes = 0;
        }
        bytes += entry.wire_len();
        entries.push(entry.clone());
    }
    shared.send_control(part(true, entries));
}

/// Where what's found gets sent.
#[derive(Clone)]
enum Copying {
    /// To a folder on the other computer, which has allowed this.
    Push { folder: String },
    /// Because the other computer asked for it.
    Pull,
}

/// Go through what's to be copied, telling the other computer about all of it. This can
/// take a while, so it happens on a thread of its own. Returns what went wrong, if anything.
fn offer_tree(shared: &Shared, batch: u32, roots: &[PathBuf], copying: &Copying) -> Option<String> {
    let key = TransferKey {
        direction: Direction::Sending,
        id: batch,
    };
    let mut left_out = 0;
    for root in roots {
        left_out += browse::walk(root, &mut |found| {
            let mut state = shared.state.lock().unwrap();
            if state.closed || state.batch(key).cancelled {
                return false;
            }
            match found {
                Found::Folder { relative } => {
                    drop(state);
                    shared.send_control(match copying {
                        Copying::Push { folder } => FileMessage::MakeFolder {
                            id: 0,
                            base: folder.clone(),
                            relative,
                        },
                        Copying::Pull => FileMessage::PullFolder {
                            id: batch,
                            relative,
                        },
                    });
                }
                Found::File {
                    path,
                    relative,
                    size,
                } => {
                    let id = state.new_id();
                    let file = TransferKey {
                        direction: Direction::Sending,
                        id,
                    };
                    let name = relative.rsplit('/').next().unwrap_or_default().to_string();
                    state.add(file, name, size, TransferState::WaitingForThem);
                    if let Some(entry) = state.entry(file) {
                        entry.path = Some(path);
                        entry.transfer.batch = Some(batch);
                    }
                    drop(state);
                    shared.send_control(match copying {
                        Copying::Push { folder } => FileMessage::Push {
                            id,
                            batch,
                            size,
                            folder: folder.clone(),
                            relative,
                        },
                        Copying::Pull => FileMessage::PullFile {
                            id,
                            batch,
                            size,
                            relative,
                        },
                    });
                }
            }
            true
        });
    }
    (left_out > 0).then(|| format!("{left_out} couldn't be read, or were links, so were left out."))
}

/// Wait until another chunk may go. False means this transfer isn't to continue.
fn wait_for_room(shared: &Shared, key: TransferKey) -> bool {
    let mut state = shared.state.lock().unwrap();
    loop {
        if state.closed || !state.is_running(key) {
            return false;
        }
        if let Some(entry) = state.entry(key) {
            if (entry.unconfirmed.len() as u32) < entry.pacer.window {
                entry.unconfirmed.push_back(Instant::now());
                return true;
            }
        }
        state = shared
            .changed
            .wait_timeout(state, WAIT_CHECK_INTERVAL)
            .unwrap()
            .0;
    }
}

fn send_file(shared: &Shared, id: u32) {
    let key = TransferKey {
        direction: Direction::Sending,
        id,
    };
    let details = shared.state.lock().unwrap().entry(key).and_then(|entry| {
        let running = entry.transfer.state == TransferState::Running;
        running
            .then(|| entry.path.clone().map(|path| (path, entry.transfer.size)))
            .flatten()
    });
    let Some((path, size)) = details else {
        return;
    };
    let give_up = |reason: String| {
        shared.stop(key, reason);
        shared.send_control(FileMessage::Cancel { id });
    };
    let mut file = match File::open(&path) {
        Ok(file) => file,
        Err(e) => return give_up(format!("Couldn't open this file: {e}")),
    };
    let mut remaining = size;
    let mut buffer = vec![0; MAX_FILE_CHUNK];
    while remaining > 0 {
        let length = remaining.min(MAX_FILE_CHUNK as u64) as usize;
        if let Err(e) = file.read_exact(&mut buffer[..length]) {
            return give_up(format!("Couldn't read all of this file: {e}"));
        }
        if !wait_for_room(shared, key) {
            return;
        }
        let chunk = FileMessage::Chunk {
            id,
            data: buffer[..length].to_vec(),
        };
        if shared.transport.send(&encode_file(&chunk)).is_err() {
            return shared.stop(key, "The connection was lost.");
        }
        remaining -= length as u64;
    }
    if shared
        .transport
        .send(&encode_file(&FileMessage::Done { id }))
        .is_err()
    {
        shared.stop(key, "The connection was lost.");
    }
}

/// The files going each way during one session. Dropping this ends them, and removes
/// anything that had only partly arrived.
pub struct FileTransfers {
    shared: Arc<Shared>,
    to_send: Sender<u32>,
    to_write: Sender<Job>,
}

impl FileTransfers {
    pub fn start(
        transport: Arc<dyn Transport>,
        save_dir: PathBuf,
        serve: bool,
        wake: Box<dyn Fn() + Send + Sync>,
    ) -> Arc<Self> {
        let (control, outgoing) = mpsc::channel::<FileMessage>();
        let control_transport = transport.clone();
        std::thread::spawn(move || {
            for message in outgoing {
                // A failed send also shows up as the session ending.
                if control_transport.send(&encode_file(&message)).is_err() {
                    return;
                }
            }
        });
        let shared = Arc::new(Shared {
            state: Mutex::default(),
            changed: Condvar::new(),
            transport,
            control,
            wake,
            save_dir,
            serve,
        });

        let (to_send, send_jobs) = mpsc::channel();
        let sender = shared.clone();
        std::thread::spawn(move || {
            // One at a time, in the order they were accepted.
            for id in send_jobs {
                send_file(&sender, id);
            }
        });
        let (to_write, write_jobs) = mpsc::channel();
        let writer = shared.clone();
        std::thread::spawn(move || write_files(&writer, write_jobs));

        Arc::new(Self {
            shared,
            to_send,
            to_write,
        })
    }

    /// Offer files to the other computer.
    pub fn send_paths(&self, paths: Vec<PathBuf>) {
        for path in paths {
            let name = path.file_name().map_or_else(
                || path.display().to_string(),
                |name| name.to_string_lossy().into_owned(),
            );
            let name = safe_file_name(&name);
            let details = fs::metadata(&path);
            let mut state = self.shared.state.lock().unwrap();
            state.next_id += 1;
            let key = TransferKey {
                direction: Direction::Sending,
                id: state.next_id,
            };
            let problem = match &details {
                Ok(details) if details.is_dir() => {
                    Some("Folders can't be sent. Put it in a zip file, and send that.".to_string())
                }
                Ok(details) if !details.is_file() => {
                    Some("This isn't a file that can be sent.".to_string())
                }
                Ok(_) => None,
                Err(e) => Some(format!("Couldn't open this file: {e}")),
            };
            let size = details.map_or(0, |details| details.len());
            if let Some(problem) = problem {
                state.add(key, name, size, TransferState::Stopped(problem));
                continue;
            }
            state.add(key, name.clone(), size, TransferState::WaitingForThem);
            if let Some(entry) = state.entry(key) {
                entry.path = Some(path);
            }
            drop(state);
            self.shared.send_control(FileMessage::Offer {
                id: key.id,
                size,
                name,
            });
        }
        (self.shared.wake)();
    }

    /// Show a problem with sending that isn't about any one file.
    pub fn report_problem(&self, reason: String) {
        let mut state = self.shared.state.lock().unwrap();
        state.next_id += 1;
        let key = TransferKey {
            direction: Direction::Sending,
            id: state.next_id,
        };
        state.add(key, String::new(), 0, TransferState::Stopped(reason));
        drop(state);
        (self.shared.wake)();
    }

    /// A message arrived from the other computer. This runs on the thread that reads the
    /// network, so it only ever passes work on.
    pub fn handle(&self, message: FileMessage) {
        let incoming = |id| TransferKey {
            direction: Direction::Receiving,
            id,
        };
        let outgoing = |id| TransferKey {
            direction: Direction::Sending,
            id,
        };
        let mut state = self.shared.state.lock().unwrap();
        match message {
            FileMessage::Offer { id, size, name } => {
                if state.entry(incoming(id)).is_some() {
                    return;
                }
                let waiting = state
                    .entries
                    .iter()
                    .filter(|e| e.transfer.state == TransferState::WaitingForYou)
                    .count();
                if waiting >= MAX_WAITING_OFFERS {
                    drop(state);
                    self.shared.send_control(FileMessage::Decline { id });
                    return;
                }
                let name = safe_file_name(&name);
                state.add(incoming(id), name, size, TransferState::WaitingForYou);
                state.alert = true;
                drop(state);
                (self.shared.wake)();
            }
            FileMessage::Chunk { id, data } => {
                if !state.is_running(incoming(id)) {
                    return; // Not accepted, or no longer wanted.
                }
                if state.queued_chunks >= MAX_QUEUED_CHUNKS {
                    state.set(
                        incoming(id),
                        TransferState::Stopped(
                            "The other computer sent this too fast.".to_string(),
                        ),
                    );
                    drop(state);
                    let _ = self.to_write.send(Job::Discard { id });
                    self.shared.send_control(FileMessage::Decline { id });
                    return;
                }
                state.queued_chunks += 1;
                let _ = self.to_write.send(Job::Chunk { id, data });
            }
            FileMessage::Done { id } => {
                if state.is_running(incoming(id)) {
                    let _ = self.to_write.send(Job::Finish { id });
                }
            }
            FileMessage::Cancel { id } => {
                let reason = "The other computer cancelled this.".to_string();
                state.set(incoming(id), TransferState::Stopped(reason));
                drop(state);
                let _ = self.to_write.send(Job::Discard { id });
                (self.shared.wake)();
            }
            FileMessage::Accept { id } => {
                if state.state_of(outgoing(id)) == Some(TransferState::WaitingForThem) {
                    state.set(outgoing(id), TransferState::Running);
                    let _ = self.to_send.send(id);
                    drop(state);
                    (self.shared.wake)();
                }
            }
            FileMessage::Decline { id } => {
                let reason = if state.is_running(outgoing(id)) {
                    "The other computer stopped this."
                } else {
                    "The other computer said no to this."
                };
                state.set(outgoing(id), TransferState::Stopped(reason.to_string()));
                drop(state);
                self.shared.changed.notify_all();
                (self.shared.wake)();
            }
            FileMessage::Ack { id, bytes } => {
                if let Some(entry) = state.entry(outgoing(id)) {
                    if let Some(sent) = entry.unconfirmed.pop_front() {
                        entry.pacer.on_confirmed(sent.elapsed());
                    }
                    entry.transfer.done = entry
                        .transfer
                        .done
                        .saturating_add(u64::from(bytes))
                        .min(entry.transfer.size);
                }
                drop(state);
                self.shared.changed.notify_all();
                self.shared.wake_soon();
            }
            FileMessage::List { id, base, name } => {
                if !self.shared.serve {
                    drop(state);
                    self.refuse(id);
                } else if self.begin_serving(&mut state, id) {
                    drop(state);
                    let shared = self.shared.clone();
                    std::thread::spawn(move || {
                        serve_listing(&shared, id, &base, &name);
                        shared.state.lock().unwrap().serving -= 1;
                    });
                }
            }
            FileMessage::Listing {
                id,
                last,
                path,
                parent,
                entries,
            } => {
                let Some(pending) = state.listings.get_mut(&id) else {
                    return; // Nobody asked.
                };
                pending.listing.path = path;
                pending.listing.parent = parent;
                pending.listing.entries.extend(entries);
                pending.listing.entries.truncate(MAX_ENTRIES + 100);
                if last {
                    pending.result = Some(Ok(std::mem::take(&mut pending.listing)));
                    drop(state);
                    (self.shared.wake)();
                }
            }
            FileMessage::ListFailed {
                id,
                refused,
                reason,
            } => {
                if let Some(pending) = state.listings.get_mut(&id) {
                    pending.result = Some(Err(if refused {
                        ListFailure::Refused
                    } else {
                        ListFailure::Problem(reason)
                    }));
                    drop(state);
                    (self.shared.wake)();
                }
            }
            FileMessage::Pull { id, base, name } => {
                if !self.shared.serve {
                    drop(state);
                    self.shared.send_control(FileMessage::PullEnded {
                        id,
                        reason: "This computer's owner didn't allow it.".to_string(),
                    });
                } else if self.begin_serving(&mut state, id) {
                    drop(state);
                    let shared = self.shared.clone();
                    std::thread::spawn(move || {
                        let reason = match browse::resolve(&base, &name) {
                            Ok(root) => offer_tree(&shared, id, &[root], &Copying::Pull),
                            Err(reason) => Some(reason),
                        };
                        shared.send_control(FileMessage::PullEnded {
                            id,
                            reason: reason.unwrap_or_default(),
                        });
                        shared.state.lock().unwrap().serving -= 1;
                    });
                }
            }
            FileMessage::Push {
                id,
                batch,
                size,
                folder,
                relative,
            } => {
                let folder = PathBuf::from(folder);
                if !self.shared.serve || !folder.is_absolute() {
                    drop(state);
                    self.shared.send_control(FileMessage::Decline { id });
                    return;
                }
                let (dir, name) = placement(&folder, &relative);
                self.receive_batch_file(state, batch, id, dir, name, size);
            }
            FileMessage::PullFile {
                id,
                batch,
                size,
                relative,
            } => {
                // Only what this computer asked for, and only into where it said.
                let Some(folder) = state.pulls.get(&batch).cloned() else {
                    drop(state);
                    self.shared.send_control(FileMessage::Decline { id });
                    return;
                };
                let (dir, name) = placement(&folder, &relative);
                self.receive_batch_file(state, batch, id, dir, name, size);
            }
            FileMessage::PullFolder { id, relative } => {
                if let Some(folder) = state.pulls.get(&id).cloned() {
                    let (dir, name) = placement(&folder, &relative);
                    let _ = self.to_write.send(Job::MakeFolder {
                        path: dir.join(name),
                        reply: None,
                    });
                }
            }
            FileMessage::PullEnded { id, reason } => {
                let info = state.batch(incoming(id));
                info.still_looking = info.still_looking.saturating_sub(1);
                if !reason.is_empty() {
                    info.problem = Some(reason);
                }
                drop(state);
                (self.shared.wake)();
            }
            FileMessage::MakeFolder { id, base, relative } => {
                let folder = PathBuf::from(&base);
                if !self.shared.serve || !folder.is_absolute() {
                    drop(state);
                    if id != 0 {
                        self.refuse(id);
                    }
                    return;
                }
                let (dir, name) = placement(&folder, &relative);
                let reply = (id != 0).then_some((id, base));
                let _ = self.to_write.send(Job::MakeFolder {
                    path: dir.join(name),
                    reply,
                });
            }
            FileMessage::Saved { id } => {
                if state.is_running(outgoing(id)) {
                    if let Some(entry) = state.entry(outgoing(id)) {
                        entry.transfer.done = entry.transfer.size;
                    }
                    state.set(outgoing(id), TransferState::Finished { saved_as: None });
                }
                drop(state);
                (self.shared.wake)();
            }
        }
    }

    fn refuse(&self, id: u32) {
        self.shared.send_control(FileMessage::ListFailed {
            id,
            refused: true,
            reason: "This computer's owner didn't allow it.".to_string(),
        });
    }

    /// Count another request as being worked on, unless there are too many.
    fn begin_serving(&self, state: &mut State, id: u32) -> bool {
        if state.serving >= MAX_SERVING {
            self.shared.send_control(FileMessage::ListFailed {
                id,
                refused: false,
                reason: "That computer is busy. Try again in a moment.".to_string(),
            });
            return false;
        }
        state.serving += 1;
        true
    }

    /// Start writing a file that needs no answer, as it's part of an agreed copy.
    fn receive_batch_file(
        &self,
        mut state: std::sync::MutexGuard<'_, State>,
        batch: u32,
        id: u32,
        dir: PathBuf,
        name: String,
        size: u64,
    ) {
        let direction = Direction::Receiving;
        let key = TransferKey { direction, id };
        if state.entry(key).is_some() {
            return;
        }
        let batch_key = TransferKey {
            direction,
            id: batch,
        };
        if state.batch(batch_key).cancelled {
            drop(state);
            self.shared.send_control(FileMessage::Decline { id });
            return;
        }
        state.add(key, name.clone(), size, TransferState::Running);
        if let Some(entry) = state.entry(key) {
            entry.transfer.batch = Some(batch);
        }
        drop(state);
        let _ = self.to_write.send(Job::Start {
            id,
            dir,
            name,
            size,
        });
        self.shared.wake_soon();
    }

    /// Ask what's in a folder on the other computer. The answer turns up in `take_listing`.
    pub fn request_listing(&self, base: &str, name: &str) -> u32 {
        let id = self.new_request();
        self.shared.send_control(FileMessage::List {
            id,
            base: base.to_string(),
            name: name.to_string(),
        });
        id
    }

    /// Make a folder on the other computer. The answer is the updated contents of `base`.
    pub fn request_new_folder(&self, base: &str, name: &str) -> u32 {
        let id = self.new_request();
        self.shared.send_control(FileMessage::MakeFolder {
            id,
            base: base.to_string(),
            relative: name.to_string(),
        });
        id
    }

    fn new_request(&self) -> u32 {
        let mut state = self.shared.state.lock().unwrap();
        let id = state.new_id();
        state.listings.insert(id, PendingListing::default());
        id
    }

    /// The answer to a request, once it's all here.
    pub fn take_listing(&self, id: u32) -> Option<Result<Listing, ListFailure>> {
        let mut state = self.shared.state.lock().unwrap();
        let result = state.listings.get_mut(&id)?.result.take()?;
        state.listings.remove(&id);
        Some(result)
    }

    /// Copy files and folders from this computer into a folder on the other one.
    pub fn copy_to_other(&self, paths: Vec<PathBuf>, folder: String) {
        let mut state = self.shared.state.lock().unwrap();
        let batch = state.new_id();
        let key = TransferKey {
            direction: Direction::Sending,
            id: batch,
        };
        state.batch(key).still_looking = 1;
        drop(state);
        let shared = self.shared.clone();
        std::thread::spawn(move || {
            let problem = offer_tree(&shared, batch, &paths, &Copying::Push { folder });
            let mut state = shared.state.lock().unwrap();
            let info = state.batch(key);
            info.still_looking = 0;
            info.problem = problem;
            drop(state);
            (shared.wake)();
        });
    }

    /// Copy things from a folder on the other computer into a folder on this one.
    pub fn copy_from_other(&self, base: &str, names: &[String], folder: PathBuf) {
        let mut state = self.shared.state.lock().unwrap();
        let batch = state.new_id();
        let key = TransferKey {
            direction: Direction::Receiving,
            id: batch,
        };
        state.batch(key).still_looking = names.len() as u32;
        state.pulls.insert(batch, folder);
        drop(state);
        for name in names {
            self.shared.send_control(FileMessage::Pull {
                id: batch,
                base: base.to_string(),
                name: name.clone(),
            });
        }
    }

    /// Everything the copy buttons have started, in order, with its progress added up.
    pub fn batches(&self) -> Vec<Batch> {
        let state = self.shared.state.lock().unwrap();
        let mut batches: Vec<Batch> = state
            .batches
            .iter()
            .map(|(key, info)| Batch {
                key: *key,
                files: 0,
                files_done: 0,
                files_failed: 0,
                bytes: 0,
                bytes_done: 0,
                current: None,
                still_looking: info.still_looking > 0,
                cancelled: info.cancelled,
                problem: info.problem.clone(),
                first_saved: None,
            })
            .collect();
        for entry in &state.entries {
            let transfer = &entry.transfer;
            let Some(id) = transfer.batch else {
                continue;
            };
            let direction = transfer.key.direction;
            let Some(batch) = batches
                .iter_mut()
                .find(|b| b.key.direction == direction && b.key.id == id)
            else {
                continue;
            };
            batch.files += 1;
            batch.bytes += transfer.size;
            batch.bytes_done += transfer.done;
            match &transfer.state {
                TransferState::Finished { saved_as } => {
                    batch.files_done += 1;
                    if batch.first_saved.is_none() {
                        batch.first_saved.clone_from(saved_as);
                    }
                }
                TransferState::Stopped(reason) => {
                    batch.files_failed += 1;
                    if batch.problem.is_none() && !batch.cancelled {
                        batch.problem = Some(reason.clone());
                    }
                }
                TransferState::Running if batch.current.is_none() && transfer.done > 0 => {
                    batch.current = Some(transfer.name.clone());
                }
                _ => {}
            }
        }
        batches
    }

    /// Stop everything in a batch that hasn't finished.
    pub fn cancel_batch(&self, key: TransferKey) {
        let mut state = self.shared.state.lock().unwrap();
        state.batch(key).cancelled = true;
        state.batch(key).still_looking = 0;
        if key.direction == Direction::Receiving {
            state.pulls.remove(&key.id);
        }
        let files: Vec<TransferKey> = state
            .entries
            .iter()
            .filter(|e| {
                e.transfer.batch == Some(key.id) && e.transfer.key.direction == key.direction
            })
            .map(|e| e.transfer.key)
            .collect();
        drop(state);
        for file in files {
            self.cancel(file);
        }
        (self.shared.wake)();
    }

    /// Take a batch off the list, if it's over.
    pub fn dismiss_batch(&self, key: TransferKey) {
        let over = self
            .batches()
            .iter()
            .any(|batch| batch.key == key && batch.is_over());
        if !over {
            return;
        }
        let mut state = self.shared.state.lock().unwrap();
        state.batches.retain(|(k, _)| *k != key);
        state.pulls.remove(&key.id);
        state.entries.retain(|e| {
            e.transfer.batch != Some(key.id) || e.transfer.key.direction != key.direction
        });
    }

    /// Say yes to a file on offer. It's only accepted once there's somewhere to put it.
    pub fn accept(&self, key: TransferKey) {
        let mut state = self.shared.state.lock().unwrap();
        if key.direction != Direction::Receiving
            || state.state_of(key) != Some(TransferState::WaitingForYou)
        {
            return;
        }
        state.set(key, TransferState::Running);
        let Some(entry) = state.entry(key) else {
            return;
        };
        let job = Job::Start {
            id: key.id,
            dir: self.shared.save_dir.clone(),
            name: entry.transfer.name.clone(),
            size: entry.transfer.size,
        };
        let _ = self.to_write.send(job);
    }

    /// Say yes to everything on offer.
    pub fn accept_all(&self) {
        for transfer in self.transfers() {
            if transfer.state == TransferState::WaitingForYou {
                self.accept(transfer.key);
            }
        }
    }

    /// Say no to a file on offer, or stop one on its way in either direction.
    pub fn cancel(&self, key: TransferKey) {
        let mut state = self.shared.state.lock().unwrap();
        let Some(current) = state.state_of(key) else {
            return;
        };
        let reason = match current {
            TransferState::WaitingForYou => "You said no to this.",
            TransferState::WaitingForThem | TransferState::Running => "You cancelled this.",
            TransferState::Finished { .. } | TransferState::Stopped(_) => return,
        };
        state.set(key, TransferState::Stopped(reason.to_string()));
        drop(state);
        self.shared.changed.notify_all();
        match key.direction {
            Direction::Sending => self.shared.send_control(FileMessage::Cancel { id: key.id }),
            Direction::Receiving => {
                let _ = self.to_write.send(Job::Discard { id: key.id });
                self.shared
                    .send_control(FileMessage::Decline { id: key.id });
            }
        }
    }

    /// Take a finished transfer off the list.
    pub fn dismiss(&self, key: TransferKey) {
        self.shared
            .state
            .lock()
            .unwrap()
            .entries
            .retain(|e| e.transfer.key != key || !e.transfer.is_over());
    }

    /// Take everything that's finished off the list.
    pub fn clear_finished(&self) {
        self.shared
            .state
            .lock()
            .unwrap()
            .entries
            .retain(|e| e.transfer.batch.is_some() || !e.transfer.is_over());
        for batch in self.batches() {
            if batch.is_over() {
                self.dismiss_batch(batch.key);
            }
        }
    }

    pub fn transfers(&self) -> Vec<Transfer> {
        self.shared
            .state
            .lock()
            .unwrap()
            .entries
            .iter()
            .map(|e| e.transfer.clone())
            .collect()
    }

    /// Those that aren't part of a batch: files offered one at a time.
    pub fn loose_transfers(&self) -> Vec<Transfer> {
        self.shared
            .state
            .lock()
            .unwrap()
            .entries
            .iter()
            .filter(|e| e.transfer.batch.is_none())
            .map(|e| e.transfer.clone())
            .collect()
    }

    /// Whether a file has been offered since this was last asked.
    pub fn take_alert(&self) -> bool {
        std::mem::take(&mut self.shared.state.lock().unwrap().alert)
    }

    /// Remove temporary files now, for when the program is about to exit and the threads
    /// that would have done it won't get the chance.
    pub fn discard_partial_files(&self) {
        let partial = std::mem::take(&mut self.shared.state.lock().unwrap().partial);
        for path in partial {
            let _ = fs::remove_file(path);
        }
    }
}

impl Drop for FileTransfers {
    fn drop(&mut self) {
        self.shared.state.lock().unwrap().closed = true;
        self.shared.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use opendesk_transport::{decode_file, LoopbackTransport};

    use super::*;

    const TIMEOUT: Duration = Duration::from_secs(20);

    /// One end of a connection between two computers in this process.
    struct Link {
        out: Sender<Vec<u8>>,
        input: Mutex<mpsc::Receiver<Vec<u8>>>,
    }

    impl Transport for Link {
        fn send(&self, message: &[u8]) -> anyhow::Result<()> {
            self.out
                .send(message.to_vec())
                .map_err(|_| anyhow::anyhow!("closed"))
        }

        fn recv(&self) -> anyhow::Result<Vec<u8>> {
            Ok(self.input.lock().unwrap().recv()?)
        }

        fn close(&self) {}
    }

    fn link_pair() -> (Arc<Link>, Arc<Link>) {
        let (a_out, b_in) = mpsc::channel();
        let (b_out, a_in) = mpsc::channel();
        let end = |out, input| {
            Arc::new(Link {
                out,
                input: Mutex::new(input),
            })
        };
        (end(a_out, a_in), end(b_out, b_in))
    }

    fn temp_dir() -> PathBuf {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "opendesk-files-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    struct Computers {
        a: Arc<FileTransfers>,
        b: Arc<FileTransfers>,
        a_dir: PathBuf,
        b_dir: PathBuf,
    }

    impl Drop for Computers {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.a_dir);
            let _ = fs::remove_dir_all(&self.b_dir);
        }
    }

    /// Reads what reaches one computer and hands it over, like a session does.
    fn pump(link: Arc<Link>, target: std::sync::Weak<FileTransfers>) {
        std::thread::spawn(move || {
            while let Ok(bytes) = link.recv() {
                let Some(target) = target.upgrade() else {
                    return;
                };
                target.handle(decode_file(&bytes).unwrap());
            }
        });
    }

    fn computers() -> Computers {
        let (a_link, b_link) = link_pair();
        let (a_dir, b_dir) = (temp_dir(), temp_dir());
        let a = FileTransfers::start(a_link.clone(), a_dir.clone(), true, Box::new(|| {}));
        let b = FileTransfers::start(b_link.clone(), b_dir.clone(), true, Box::new(|| {}));
        pump(a_link, Arc::downgrade(&a));
        pump(b_link, Arc::downgrade(&b));
        Computers { a, b, a_dir, b_dir }
    }

    fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn only(files: &FileTransfers) -> Transfer {
        let transfers = files.transfers();
        assert_eq!(transfers.len(), 1, "{transfers:?}");
        transfers.into_iter().next().unwrap()
    }

    fn wait_for_offer(files: &FileTransfers) -> Transfer {
        wait_until("an offer", || {
            files
                .transfers()
                .iter()
                .any(|t| t.state == TransferState::WaitingForYou)
        });
        only(files)
    }

    fn write_source(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, bytes).unwrap();
        path
    }

    fn pattern(len: usize) -> Vec<u8> {
        (0..len).map(|n| (n * 31 % 251) as u8).collect()
    }

    fn files_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn transfer_whole_file(bytes: &[u8]) {
        let c = computers();
        let source = write_source(&c.a_dir, "report.pdf", bytes);
        c.a.send_paths(vec![source]);
        let offer = wait_for_offer(&c.b);
        assert_eq!(offer.name, "report.pdf");
        assert_eq!(offer.size, bytes.len() as u64);
        assert!(c.b.take_alert());
        assert!(
            files_in(&c.b_dir).is_empty(),
            "nothing is written before saying yes"
        );

        c.b.accept(offer.key);
        wait_until("the sender to finish", || {
            matches!(only(&c.a).state, TransferState::Finished { .. })
        });
        let TransferState::Finished {
            saved_as: Some(saved_as),
        } = only(&c.b).state
        else {
            panic!("no saved path: {:?}", only(&c.b));
        };
        assert_eq!(saved_as, c.b_dir.join("report.pdf"));
        assert_eq!(fs::read(saved_as).unwrap(), bytes);
        assert_eq!(only(&c.a).done, bytes.len() as u64);
        assert_eq!(files_in(&c.b_dir), ["report.pdf"], "no temporary file left");
    }

    #[test]
    fn a_file_arrives_whole_and_identical() {
        transfer_whole_file(&pattern(5 * MAX_FILE_CHUNK + 1234));
    }

    #[test]
    fn sizes_on_the_chunk_boundaries_arrive_whole() {
        transfer_whole_file(&pattern(MAX_FILE_CHUNK));
        transfer_whole_file(&pattern(MAX_FILE_CHUNK + 1));
        transfer_whole_file(&pattern(1));
    }

    #[test]
    fn an_empty_file_arrives() {
        transfer_whole_file(&[]);
    }

    #[test]
    fn saying_no_writes_nothing_and_tells_the_sender() {
        let c = computers();
        c.a.send_paths(vec![write_source(&c.a_dir, "a.txt", b"hello")]);
        let offer = wait_for_offer(&c.b);
        c.b.cancel(offer.key);
        wait_until("the refusal", || {
            matches!(only(&c.a).state, TransferState::Stopped(_))
        });
        assert!(files_in(&c.b_dir).is_empty());
    }

    #[test]
    fn several_files_go_one_after_another_and_keep_their_own_names() {
        let c = computers();
        let names = ["one.bin", "two.bin", "three.bin"];
        let paths = names
            .iter()
            .enumerate()
            .map(|(n, name)| write_source(&c.a_dir, name, &pattern((n + 1) * 100_000)))
            .collect();
        c.a.send_paths(paths);
        wait_until("three offers", || c.b.transfers().len() == 3);
        c.b.accept_all();
        wait_until("all to finish", || {
            c.a.transfers()
                .iter()
                .all(|t| matches!(t.state, TransferState::Finished { .. }))
        });
        for (n, name) in names.iter().enumerate() {
            assert_eq!(
                fs::read(c.b_dir.join(name)).unwrap(),
                pattern((n + 1) * 100_000)
            );
        }
    }

    #[test]
    fn files_can_go_both_ways_at_once() {
        let c = computers();
        let (from_a, from_b) = (pattern(600_000), pattern(700_000));
        c.a.send_paths(vec![write_source(&c.a_dir, "from-a", &from_a)]);
        c.b.send_paths(vec![write_source(&c.b_dir, "from-b", &from_b)]);
        let offered = |files: &FileTransfers| {
            files
                .transfers()
                .iter()
                .any(|t| t.state == TransferState::WaitingForYou)
        };
        wait_until("both offers", || offered(&c.a) && offered(&c.b));
        c.a.accept_all();
        c.b.accept_all();
        let sent = |files: &FileTransfers| {
            files
                .transfers()
                .iter()
                .all(|t| matches!(t.state, TransferState::Finished { .. }))
        };
        wait_until("both to finish", || sent(&c.a) && sent(&c.b));
        assert_eq!(fs::read(c.b_dir.join("from-a")).unwrap(), from_a);
        assert_eq!(fs::read(c.a_dir.join("from-b")).unwrap(), from_b);
    }

    #[test]
    fn a_name_already_in_use_is_not_overwritten() {
        let c = computers();
        write_source(&c.b_dir, "report.pdf", b"precious");
        c.a.send_paths(vec![write_source(&c.a_dir, "report.pdf", b"new")]);
        c.b.accept(wait_for_offer(&c.b).key);
        wait_until("it to finish", || {
            matches!(only(&c.a).state, TransferState::Finished { .. })
        });
        assert_eq!(fs::read(c.b_dir.join("report.pdf")).unwrap(), b"precious");
        assert_eq!(fs::read(c.b_dir.join("report (1).pdf")).unwrap(), b"new");
    }

    /// A receiver on its own, driven by hand as a hostile sender would.
    fn receiver() -> (Arc<FileTransfers>, PathBuf) {
        let dir = temp_dir();
        let transport = Arc::new(LoopbackTransport::default());
        (
            FileTransfers::start(transport, dir.clone(), true, Box::new(|| {})),
            dir,
        )
    }

    fn accepted_offer(files: &FileTransfers, dir: &Path, size: u64) -> TransferKey {
        files.handle(FileMessage::Offer {
            id: 1,
            size,
            name: "x.bin".to_string(),
        });
        let key = only(files).key;
        files.accept(key);
        wait_until("the temporary file", || !files_in(dir).is_empty());
        key
    }

    #[test]
    fn data_nobody_agreed_to_is_thrown_away() {
        let (files, dir) = receiver();
        files.handle(FileMessage::Chunk {
            id: 1,
            data: b"unsolicited".to_vec(),
        });
        files.handle(FileMessage::Done { id: 1 });
        files.handle(FileMessage::Offer {
            id: 2,
            size: 5,
            name: "offered.txt".to_string(),
        });
        // Offered, but not accepted.
        files.handle(FileMessage::Chunk {
            id: 2,
            data: b"early".to_vec(),
        });
        files.handle(FileMessage::Done { id: 2 });
        std::thread::sleep(Duration::from_millis(50));
        assert!(files_in(&dir).is_empty());
        assert_eq!(only(&files).state, TransferState::WaitingForYou);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_hostile_name_stays_in_the_save_folder() {
        for name in ["../../evil.txt", "..\\..\\evil.txt", "/etc/evil.txt"] {
            let (files, dir) = receiver();
            files.handle(FileMessage::Offer {
                id: 1,
                size: 1,
                name: name.to_string(),
            });
            files.accept(only(&files).key);
            wait_until("the temporary file", || !files_in(&dir).is_empty());
            files.handle(FileMessage::Chunk {
                id: 1,
                data: b"x".to_vec(),
            });
            files.handle(FileMessage::Done { id: 1 });
            wait_until("it to finish", || {
                matches!(only(&files).state, TransferState::Finished { .. })
            });
            assert_eq!(files_in(&dir), ["evil.txt"], "for {name}");
            fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn sending_more_than_promised_stops_it_and_keeps_nothing() {
        let (files, dir) = receiver();
        let _ = accepted_offer(&files, &dir, 3);
        files.handle(FileMessage::Chunk {
            id: 1,
            data: b"too long".to_vec(),
        });
        wait_until("it to stop", || {
            matches!(only(&files).state, TransferState::Stopped(_))
        });
        wait_until("the temporary file to go", || files_in(&dir).is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn saying_done_too_early_stops_it_and_keeps_nothing() {
        let (files, dir) = receiver();
        let _ = accepted_offer(&files, &dir, 100);
        files.handle(FileMessage::Chunk {
            id: 1,
            data: b"short".to_vec(),
        });
        files.handle(FileMessage::Done { id: 1 });
        wait_until("it to stop", || {
            matches!(only(&files).state, TransferState::Stopped(_))
        });
        wait_until("the temporary file to go", || files_in(&dir).is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cancelling_either_way_removes_the_temporary_file() {
        let (files, dir) = receiver();
        let key = accepted_offer(&files, &dir, 100);
        files.cancel(key);
        wait_until("the temporary file to go", || files_in(&dir).is_empty());

        let (files, dir2) = receiver();
        let _ = accepted_offer(&files, &dir2, 100);
        files.handle(FileMessage::Cancel { id: 1 });
        wait_until("the temporary file to go", || files_in(&dir2).is_empty());
        fs::remove_dir_all(dir).unwrap();
        fs::remove_dir_all(dir2).unwrap();
    }

    #[test]
    fn a_session_ending_removes_the_temporary_file() {
        let (files, dir) = receiver();
        let _ = accepted_offer(&files, &dir, 100);
        drop(files);
        wait_until("the temporary file to go", || files_in(&dir).is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn exiting_the_program_removes_the_temporary_file() {
        let (files, dir) = receiver();
        let _ = accepted_offer(&files, &dir, 100);
        files.discard_partial_files();
        // Windows can keep the name until the file is closed, which exiting does.
        #[cfg(not(target_os = "windows"))]
        assert!(files_in(&dir).is_empty());
        drop(files);
        wait_until("the temporary file to go", || files_in(&dir).is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn too_many_offers_are_declined_without_asking() {
        let (files, dir) = receiver();
        for id in 0..MAX_WAITING_OFFERS as u32 + 50 {
            files.handle(FileMessage::Offer {
                id,
                size: 1,
                name: "x".to_string(),
            });
        }
        assert_eq!(files.transfers().len(), MAX_WAITING_OFFERS);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_folder_is_explained_and_not_offered() {
        let (files, dir) = receiver();
        files.send_paths(vec![dir.clone()]);
        let TransferState::Stopped(reason) = only(&files).state else {
            panic!("expected a stop");
        };
        assert!(reason.contains("Folders"), "{reason}");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_missing_file_is_explained() {
        let (files, dir) = receiver();
        files.send_paths(vec![dir.join("does-not-exist")]);
        assert!(matches!(only(&files).state, TransferState::Stopped(_)));
        fs::remove_dir_all(dir).unwrap();
    }

    /// The sender on its own, with nobody acknowledging anything.
    #[test]
    fn the_sender_stops_at_the_window_until_it_hears_back() {
        let (near, far) = link_pair();
        let dir = temp_dir();
        let files = FileTransfers::start(near, dir.clone(), true, Box::new(|| {}));
        let source = write_source(&dir, "big.bin", &pattern(40 * MAX_FILE_CHUNK));
        files.send_paths(vec![source]);
        let mut chunks = 0;
        let next = || decode_file(&far.recv().unwrap()).unwrap();
        assert!(matches!(next(), FileMessage::Offer { id: 1, .. }));
        files.handle(FileMessage::Accept { id: 1 });
        for _ in 0..INITIAL_WINDOW {
            assert!(matches!(next(), FileMessage::Chunk { .. }));
            chunks += 1;
        }
        std::thread::sleep(Duration::from_millis(100));
        let waiting = far.input.lock().unwrap().try_recv();
        assert!(waiting.is_err(), "sent more than the window at {chunks}");

        files.handle(FileMessage::Ack {
            id: 1,
            bytes: MAX_FILE_CHUNK as u32,
        });
        assert!(matches!(next(), FileMessage::Chunk { .. }));
        std::thread::sleep(Duration::from_millis(100));
        assert!(far.input.lock().unwrap().try_recv().is_err());

        // And cancelling stops it for good.
        files.cancel(only(&files).key);
        assert!(matches!(next(), FileMessage::Cancel { id: 1 }));
        drop(files);
        fs::remove_dir_all(dir).unwrap();
    }

    /// A viewer and a host that has allowed access or not.
    fn viewer_and_host(allowed: bool) -> Computers {
        let (a_link, b_link) = link_pair();
        let (a_dir, b_dir) = (temp_dir(), temp_dir());
        let a = FileTransfers::start(a_link.clone(), a_dir.clone(), false, Box::new(|| {}));
        let b = FileTransfers::start(b_link.clone(), b_dir.clone(), allowed, Box::new(|| {}));
        pump(a_link, Arc::downgrade(&a));
        pump(b_link, Arc::downgrade(&b));
        Computers { a, b, a_dir, b_dir }
    }

    fn wait_for_listing(files: &FileTransfers, id: u32) -> Result<Listing, ListFailure> {
        let mut result = None;
        wait_until("a listing", || {
            result = files.take_listing(id);
            result.is_some()
        });
        result.unwrap()
    }

    fn wait_for_batch(files: &FileTransfers) -> Batch {
        wait_until("the copy to finish", || {
            files.batches().first().is_some_and(Batch::is_over)
        });
        files.batches().remove(0)
    }

    fn names_of(listing: &Listing) -> Vec<&str> {
        listing
            .entries
            .iter()
            .filter(|e| e.kind != opendesk_transport::EntryKind::Place)
            .map(|e| e.name.as_str())
            .collect()
    }

    #[test]
    fn a_viewer_can_look_in_a_folder_only_if_the_host_allowed_it() {
        let c = viewer_and_host(true);
        write_source(&c.b_dir, "shared.txt", b"x");
        let id = c.a.request_listing(c.b_dir.to_str().unwrap(), "");
        assert_eq!(
            names_of(&wait_for_listing(&c.a, id).unwrap()),
            ["shared.txt"]
        );

        let c = viewer_and_host(false);
        write_source(&c.b_dir, "private.txt", b"x");
        let id = c.a.request_listing(c.b_dir.to_str().unwrap(), "");
        assert_eq!(wait_for_listing(&c.a, id), Err(ListFailure::Refused));
    }

    #[test]
    fn a_host_can_never_look_at_the_viewers_files() {
        let c = viewer_and_host(true);
        write_source(&c.a_dir, "viewers.txt", b"x");
        let id = c.b.request_listing(c.a_dir.to_str().unwrap(), "");
        assert_eq!(wait_for_listing(&c.b, id), Err(ListFailure::Refused));

        // Nor take them, nor put anything there unasked.
        c.b.copy_from_other(
            c.a_dir.to_str().unwrap(),
            &["viewers.txt".to_string()],
            c.b_dir.clone(),
        );
        let batch = wait_for_batch(&c.b);
        assert_eq!(batch.files, 0);
        assert!(batch.problem.is_some());
        assert!(files_in(&c.b_dir).is_empty());
        let source = write_source(&c.b_dir, "pushed.txt", b"x");
        c.b.copy_to_other(vec![source], c.a_dir.to_str().unwrap().to_string());
        wait_for_batch(&c.b);
        assert_eq!(files_in(&c.a_dir), ["viewers.txt"]);
    }

    #[test]
    fn a_refused_viewer_cannot_copy_or_make_anything() {
        let c = viewer_and_host(false);
        write_source(&c.b_dir, "private.txt", b"secret");
        c.a.copy_from_other(
            c.b_dir.to_str().unwrap(),
            &["private.txt".to_string()],
            c.a_dir.clone(),
        );
        let pulled = wait_for_batch(&c.a);
        assert!(files_in(&c.a_dir).is_empty());
        c.a.dismiss_batch(pulled.key);

        let source = write_source(&c.a_dir, "pushed.txt", b"x");
        c.a.copy_to_other(vec![source], c.b_dir.to_str().unwrap().to_string());
        let batch = wait_for_batch(&c.a);
        assert_eq!(batch.files_failed, 1);
        let id = c.a.request_new_folder(c.b_dir.to_str().unwrap(), "made");
        assert_eq!(wait_for_listing(&c.a, id), Err(ListFailure::Refused));
        assert_eq!(files_in(&c.b_dir), ["private.txt"]);
    }

    /// A folder with something at each level, and something empty.
    fn make_project(dir: &Path) -> PathBuf {
        let root = dir.join("project");
        fs::create_dir_all(root.join("src/deep")).unwrap();
        fs::create_dir_all(root.join("empty")).unwrap();
        fs::write(root.join("top.txt"), pattern(10)).unwrap();
        fs::write(root.join("src/main.rs"), pattern(200_000)).unwrap();
        fs::write(root.join("src/deep/data.bin"), pattern(5)).unwrap();
        root
    }

    fn check_project(root: &Path) {
        assert_eq!(fs::read(root.join("top.txt")).unwrap(), pattern(10));
        assert_eq!(
            fs::read(root.join("src/main.rs")).unwrap(),
            pattern(200_000)
        );
        assert_eq!(
            fs::read(root.join("src/deep/data.bin")).unwrap(),
            pattern(5)
        );
        assert!(root.join("empty").is_dir());
    }

    #[test]
    fn a_whole_folder_copies_to_the_host() {
        let c = viewer_and_host(true);
        let root = make_project(&c.a_dir);
        let target = c.b_dir.join("incoming");
        fs::create_dir(&target).unwrap();
        c.a.copy_to_other(vec![root], target.to_str().unwrap().to_string());
        let batch = wait_for_batch(&c.a);
        assert_eq!((batch.files, batch.files_done), (3, 3));
        assert_eq!(batch.bytes_done, 200_015);
        assert!(batch.problem.is_none(), "{:?}", batch.problem);
        wait_until("the empty folder", || target.join("project/empty").is_dir());
        check_project(&target.join("project"));
    }

    #[test]
    fn a_whole_folder_copies_from_the_host() {
        let c = viewer_and_host(true);
        make_project(&c.b_dir);
        let target = c.a_dir.join("picked");
        fs::create_dir(&target).unwrap();
        c.a.copy_from_other(
            c.b_dir.to_str().unwrap(),
            &["project".to_string()],
            target.clone(),
        );
        let batch = wait_for_batch(&c.a);
        assert_eq!((batch.files, batch.files_done), (3, 3));
        assert_eq!(batch.first_saved.as_deref().map(Path::is_file), Some(true));
        check_project(&target.join("project"));
    }

    #[test]
    fn copying_over_existing_files_keeps_them_all() {
        let c = viewer_and_host(true);
        write_source(&c.b_dir, "same.txt", b"on the host");
        let source = write_source(&c.a_dir, "same.txt", b"from the viewer");
        c.a.copy_to_other(vec![source], c.b_dir.to_str().unwrap().to_string());
        wait_for_batch(&c.a);
        assert_eq!(fs::read(c.b_dir.join("same.txt")).unwrap(), b"on the host");
        assert_eq!(
            fs::read(c.b_dir.join("same (1).txt")).unwrap(),
            b"from the viewer"
        );
    }

    #[test]
    fn hostile_paths_stay_inside_the_chosen_folder() {
        for relative in [
            "../../evil.txt",
            "..\\..\\evil.txt",
            "/etc/evil.txt",
            "a/../../evil.txt",
        ] {
            let (dir, name) = placement(Path::new("/chosen"), relative);
            assert!(dir.starts_with("/chosen"), "{relative} -> {dir:?}");
            assert!(
                !dir.to_str().unwrap().contains(".."),
                "{relative} -> {dir:?}"
            );
            assert_eq!(name, "evil.txt");
        }
        let (dir, name) = placement(Path::new("/chosen"), "..");
        assert_eq!((dir, name.as_str()), (PathBuf::from("/chosen"), "file"));
    }

    #[test]
    fn a_pulled_file_nobody_asked_for_is_refused() {
        let (files, dir) = receiver();
        files.handle(FileMessage::PullFile {
            id: 1,
            batch: 99,
            size: 5,
            relative: "planted.txt".to_string(),
        });
        files.handle(FileMessage::PullFolder {
            id: 99,
            relative: "planted".to_string(),
        });
        std::thread::sleep(Duration::from_millis(50));
        assert!(files.transfers().is_empty());
        assert!(files_in(&dir).is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cancelling_a_batch_stops_it_and_keeps_nothing_partial() {
        let c = viewer_and_host(true);
        let root = c.a_dir.join("big");
        fs::create_dir(&root).unwrap();
        for n in 0..20 {
            fs::write(root.join(format!("{n}.bin")), pattern(3_000_000)).unwrap();
        }
        c.a.copy_to_other(vec![root], c.b_dir.to_str().unwrap().to_string());
        wait_until("it to start", || {
            c.a.batches().first().is_some_and(|b| b.bytes_done > 0)
        });
        let key = c.a.batches()[0].key;
        c.a.cancel_batch(key);
        let batch = wait_for_batch(&c.a);
        assert!(batch.cancelled);
        assert!(batch.files_done < 20, "it should have stopped early");
        wait_until("temporary files to go", || {
            !files_of_tree(&c.b_dir)
                .iter()
                .any(|name| name.ends_with(PART_SUFFIX))
        });
        c.a.dismiss_batch(key);
        assert!(c.a.batches().is_empty());
    }

    fn files_of_tree(dir: &Path) -> Vec<String> {
        let mut found = Vec::new();
        browse::walk(dir, &mut |item| {
            if let Found::File { relative, .. } = item {
                found.push(relative);
            }
            true
        });
        found
    }

    #[test]
    fn listings_too_big_for_one_message_arrive_whole() {
        let c = viewer_and_host(true);
        for n in 0..3000 {
            fs::write(
                c.b_dir
                    .join(format!("a-rather-long-file-name-number-{n}.txt")),
                b"",
            )
            .unwrap();
        }
        let id = c.a.request_listing(c.b_dir.to_str().unwrap(), "");
        assert_eq!(names_of(&wait_for_listing(&c.a, id).unwrap()).len(), 3000);
    }

    #[test]
    fn a_new_folder_appears_in_the_answer_and_replaces_nothing() {
        let c = viewer_and_host(true);
        let base = c.b_dir.to_str().unwrap();
        let id = c.a.request_new_folder(base, "made");
        assert_eq!(names_of(&wait_for_listing(&c.a, id).unwrap()), ["made"]);
        assert!(c.b_dir.join("made").is_dir());
    }

    const QUICK: Duration = Duration::from_millis(2);
    const QUEUED: Duration = Duration::from_millis(150);

    /// Confirmations for one whole window, all taking this long.
    fn confirm_window(pacer: &mut Pacer, round_trip: Duration) {
        for _ in 0..pacer.until_next_change {
            pacer.on_confirmed(round_trip);
        }
    }

    #[test]
    fn a_fast_network_opens_the_window_up_to_the_limit() {
        let mut pacer = Pacer::default();
        for _ in 0..100 {
            confirm_window(&mut pacer, QUICK);
        }
        assert_eq!(pacer.window, MAX_WINDOW);
    }

    #[test]
    fn a_queue_building_up_closes_the_window_down_to_one_chunk() {
        let mut pacer = Pacer::default();
        for _ in 0..100 {
            confirm_window(&mut pacer, QUICK);
        }
        for _ in 0..100 {
            confirm_window(&mut pacer, QUEUED);
        }
        assert_eq!(pacer.window, 1, "and never to nothing, or it would stop");
    }

    #[test]
    fn the_window_recovers_when_the_queue_goes() {
        let mut pacer = Pacer::default();
        confirm_window(&mut pacer, QUICK);
        for _ in 0..20 {
            confirm_window(&mut pacer, QUEUED);
        }
        for _ in 0..100 {
            confirm_window(&mut pacer, QUICK);
        }
        assert_eq!(pacer.window, MAX_WINDOW);
    }

    #[test]
    fn a_slow_but_steady_link_is_not_mistaken_for_a_queue() {
        let mut pacer = Pacer::default();
        for _ in 0..100 {
            confirm_window(&mut pacer, Duration::from_millis(80));
        }
        assert_eq!(pacer.window, MAX_WINDOW);
    }

    #[test]
    fn dismissing_only_removes_what_is_over() {
        let (files, dir) = receiver();
        files.handle(FileMessage::Offer {
            id: 1,
            size: 1,
            name: "a".to_string(),
        });
        files.handle(FileMessage::Offer {
            id: 2,
            size: 1,
            name: "b".to_string(),
        });
        let keys: Vec<_> = files.transfers().iter().map(|t| t.key).collect();
        files.dismiss(keys[0]);
        assert_eq!(files.transfers().len(), 2, "still waiting for an answer");
        files.cancel(keys[0]);
        files.dismiss(keys[0]);
        assert_eq!(files.transfers().len(), 1);
        files.cancel(keys[1]);
        files.clear_finished();
        assert!(files.transfers().is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn file_names_are_made_safe() {
        for (raw, safe) in [
            ("report.pdf", "report.pdf"),
            ("résumé 2026.pdf", "résumé 2026.pdf"),
            ("../../etc/passwd", "passwd"),
            ("..\\..\\windows\\system32\\evil.dll", "evil.dll"),
            ("C:\\Users\\me\\a.txt", "a.txt"),
            ("/absolute/path.txt", "path.txt"),
            ("..", "file"),
            ("", "file"),
            ("/", "file"),
            ("   ", "file"),
            ("...", "file"),
            (".bashrc", "bashrc"),
            ("name. . ", "name"),
            ("what?*<>|\":.txt", "what.txt"),
            ("line\nbreak\t.txt", "linebreak.txt"),
            ("CON", "_CON"),
            ("con.txt", "_con.txt"),
            ("nul.tar.gz", "_nul.tar.gz"),
            ("COM1.log", "_COM1.log"),
            ("lpt9", "_lpt9"),
            ("CONSOLE.txt", "CONSOLE.txt"),
            ("COM10.txt", "COM10.txt"),
            ("photo\u{202e}gpj.exe", "photogpj.exe"),
            ("a\u{200b}b\u{feff}.txt", "ab.txt"),
        ] {
            assert_eq!(safe_file_name(raw), safe, "for {raw:?}");
        }
    }

    #[test]
    fn long_names_are_shortened_and_keep_their_extension() {
        let long = format!("{}.pdf", "a".repeat(5000));
        let short = safe_file_name(&long);
        assert!(short.len() <= MAX_NAME_BYTES);
        assert!(short.ends_with(".pdf"));

        // Not cut through the middle of a character.
        let wide = format!("{}.txt", "😀".repeat(500));
        let short = safe_file_name(&wide);
        assert!(short.len() <= MAX_NAME_BYTES);
        assert!(short.ends_with(".txt"));
    }

    #[test]
    fn unused_names_count_up() {
        let dir = temp_dir();
        assert_eq!(unused_path(&dir, "a.txt").unwrap(), dir.join("a.txt"));
        fs::write(dir.join("a.txt"), b"").unwrap();
        assert_eq!(unused_path(&dir, "a.txt").unwrap(), dir.join("a (1).txt"));
        fs::write(dir.join("a (1).txt"), b"").unwrap();
        assert_eq!(unused_path(&dir, "a.txt").unwrap(), dir.join("a (2).txt"));
        fs::write(dir.join("noext"), b"").unwrap();
        assert_eq!(unused_path(&dir, "noext").unwrap(), dir.join("noext (1)"));
        fs::remove_dir_all(dir).unwrap();
    }
}
