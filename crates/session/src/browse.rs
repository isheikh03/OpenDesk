//! Reading folders, for showing them in the file manager and for copying them. The same
//! code serves this computer and, when its owner allows it, the other person.
//!
//! The other computer may be running a different system, whose paths this one can't
//! take apart. So a path is only ever worked on by the computer it belongs to: the other
//! side just gets it back as it was, along with a plain name to go into.

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use opendesk_transport::{DirEntry, EntryKind};

/// A folder holding more than this is cut short, so showing it can't use up memory.
pub const MAX_ENTRIES: usize = 20_000;
/// A longer path won't fit in a message, and nothing normal gets near it.
const MAX_PATH_BYTES: usize = 8 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing {
    /// Where this is, to show and to ask for things relative to.
    pub path: String,
    pub parent: Option<String>,
    /// Folders first, then by name, with the handy starting places at the very front.
    pub entries: Vec<DirEntry>,
}

/// The starting places, and the drives on Windows.
fn places() -> Vec<DirEntry> {
    let place = |name: &str, target: Option<PathBuf>| {
        let target = target.filter(|path| path.is_dir())?;
        Some(DirEntry {
            name: name.to_string(),
            kind: EntryKind::Place,
            size: 0,
            modified: 0,
            hidden: false,
            target: target.to_str()?.to_string(),
        })
    };
    let mut places: Vec<DirEntry> = [
        place("Home", dirs::home_dir()),
        place("Desktop", dirs::desktop_dir()),
        place("Documents", dirs::document_dir()),
        place("Downloads", dirs::download_dir()),
        place("Pictures", dirs::picture_dir()),
    ]
    .into_iter()
    .flatten()
    .collect();
    #[cfg(target_os = "windows")]
    places.extend(('C'..='Z').filter_map(|letter| {
        let root = format!("{letter}:\\");
        place(&format!("Drive {letter}:"), Some(PathBuf::from(root)))
    }));
    #[cfg(not(target_os = "windows"))]
    places.extend(place("Whole computer", Some(PathBuf::from("/"))));
    places
}

/// Is this the name of something directly inside a folder, and nothing more?
fn is_plain_name(name: &str) -> bool {
    // Windows also treats these as separators, wherever this happens to be running.
    !name.contains(['/', '\\'])
        && matches!(
            Path::new(name).components().collect::<Vec<_>>().as_slice(),
            [Component::Normal(_)]
        )
}

/// Where `name` is in the folder `base`. An empty `base` means the home folder, and an
/// empty `name` means the folder itself.
pub fn resolve(base: &str, name: &str) -> Result<PathBuf, String> {
    let folder = if base.is_empty() {
        dirs::home_dir().ok_or("This computer has no home folder.")?
    } else {
        PathBuf::from(base)
    };
    if !folder.is_absolute() {
        return Err("That isn't a complete path.".to_string());
    }
    if name.is_empty() {
        return Ok(folder);
    }
    if !is_plain_name(name) {
        return Err("That isn't a valid name.".to_string());
    }
    Ok(folder.join(name))
}

fn is_hidden(name: &str, details: &fs::Metadata) -> bool {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_HIDDEN: u32 = 2;
        if details.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0 {
            return true;
        }
    }
    let _ = details;
    name.starts_with('.')
}

/// What's in a folder. See `resolve` for what the arguments mean.
pub fn list(base: &str, name: &str) -> Result<Listing, String> {
    let folder = resolve(base, name)?;
    let path = folder
        .to_str()
        .filter(|path| path.len() <= MAX_PATH_BYTES)
        .ok_or("This folder's path can't be shown.")?
        .to_string();
    let reading = fs::read_dir(&folder)
        .map_err(|e| format!("Couldn't open this folder: {}", plain_error(&e)))?;
    let mut entries = Vec::new();
    for item in reading.flatten().take(MAX_ENTRIES) {
        // A name that isn't valid text couldn't be asked for again.
        let Ok(name) = item.file_name().into_string() else {
            continue;
        };
        // This follows links, to show what they lead to. A broken one isn't much use.
        let Ok(details) = fs::metadata(item.path()) else {
            continue;
        };
        let kind = if details.is_dir() {
            EntryKind::Folder
        } else if details.is_file() {
            EntryKind::File
        } else {
            continue; // Devices, sockets and so on aren't files anyone can copy.
        };
        entries.push(DirEntry {
            hidden: is_hidden(&name, &details),
            modified: details
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |since| since.as_secs()),
            size: if kind == EntryKind::File {
                details.len()
            } else {
                0
            },
            kind,
            name,
            target: String::new(),
        });
    }
    entries
        .sort_by_cached_key(|entry| (entry.kind != EntryKind::Folder, entry.name.to_lowercase()));
    let mut all = places();
    all.append(&mut entries);
    Ok(Listing {
        parent: folder
            .parent()
            .and_then(Path::to_str)
            .filter(|parent| parent.len() <= MAX_PATH_BYTES)
            .map(str::to_string),
        path,
        entries: all,
    })
}

fn plain_error(error: &std::io::Error) -> String {
    match error.kind() {
        std::io::ErrorKind::PermissionDenied => "you don't have permission.".to_string(),
        std::io::ErrorKind::NotFound => "it isn't there any more.".to_string(),
        _ => error.to_string(),
    }
}

/// Make a new folder inside `base`.
pub fn make_folder(base: &str, name: &str) -> Result<(), String> {
    let path = resolve(base, name)?;
    fs::create_dir(&path).map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => {
            "There's already something with that name.".to_string()
        }
        _ => format!("Couldn't make the folder: {}", plain_error(&e)),
    })
}

/// Something to copy, found while going through a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    File {
        path: PathBuf,
        /// Where it goes in the copy, with "/" between folders on every system.
        relative: String,
        size: u64,
    },
    Folder {
        relative: String,
    },
}

/// Go through a file, or a folder and all that's in it, until `visit` returns false.
/// Links inside folders aren't followed: they can lead back to where they started, or
/// out to things nobody meant to copy. Returns how many things had to be left out.
pub fn walk(root: &Path, visit: &mut dyn FnMut(Found) -> bool) -> u32 {
    let mut left_out = 0;
    let Some(name) = root.file_name().and_then(|name| name.to_str()) else {
        return 1;
    };
    // The one thing chosen by hand can be a link, as it's clearly what was meant.
    let Ok(details) = fs::metadata(root) else {
        return 1;
    };
    if details.is_file() {
        visit(Found::File {
            path: root.to_path_buf(),
            relative: name.to_string(),
            size: details.len(),
        });
        return 0;
    }
    if !details.is_dir() {
        return 1;
    }
    let mut folders = vec![(root.to_path_buf(), name.to_string())];
    while let Some((folder, relative)) = folders.pop() {
        if !visit(Found::Folder {
            relative: relative.clone(),
        }) {
            return left_out;
        }
        let Ok(reading) = fs::read_dir(&folder) else {
            left_out += 1;
            continue;
        };
        for item in reading {
            let Ok(item) = item else {
                left_out += 1;
                continue;
            };
            let (Ok(name), Ok(kind)) = (item.file_name().into_string(), item.file_type()) else {
                left_out += 1;
                continue;
            };
            let inner = format!("{relative}/{name}");
            if kind.is_dir() {
                folders.push((item.path(), inner));
            } else if kind.is_file() {
                let Ok(details) = item.metadata() else {
                    left_out += 1;
                    continue;
                };
                let found = Found::File {
                    path: item.path(),
                    relative: inner,
                    size: details.len(),
                };
                if !visit(found) {
                    return left_out;
                }
            } else {
                left_out += 1;
            }
        }
    }
    left_out
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    fn temp_dir() -> PathBuf {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "opendesk-browse-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn own_entries(listing: &Listing) -> Vec<&DirEntry> {
        listing
            .entries
            .iter()
            .filter(|e| e.kind != EntryKind::Place)
            .collect()
    }

    #[test]
    fn folders_come_first_then_names_in_order() {
        let dir = temp_dir();
        fs::write(dir.join("b.txt"), b"12345").unwrap();
        fs::write(dir.join("A.txt"), b"").unwrap();
        fs::create_dir(dir.join("zebra")).unwrap();
        fs::write(dir.join(".secret"), b"").unwrap();
        let listing = list(dir.to_str().unwrap(), "").unwrap();
        let entries = own_entries(&listing);
        let names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["zebra", ".secret", "A.txt", "b.txt"]);
        assert_eq!(entries[0].kind, EntryKind::Folder);
        assert!(entries[1].hidden);
        assert!(!entries[2].hidden);
        assert_eq!(entries[3].size, 5);
        assert!(entries[3].modified > 0);
        assert_eq!(listing.path, dir.to_str().unwrap());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn going_into_a_folder_and_back_up() {
        let dir = temp_dir();
        fs::create_dir(dir.join("inner")).unwrap();
        let listing = list(dir.to_str().unwrap(), "inner").unwrap();
        assert_eq!(listing.path, dir.join("inner").to_str().unwrap());
        assert_eq!(listing.parent.as_deref(), dir.to_str());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn names_cannot_climb_out_of_the_folder() {
        let dir = temp_dir();
        let base = dir.to_str().unwrap();
        for name in ["..", ".", "../x", "a/b", "a\\b", "/etc/passwd", "..\\x"] {
            assert!(resolve(base, name).is_err(), "{name}");
        }
        assert!(resolve("relative/path", "").is_err());
        assert_eq!(resolve(base, "report.pdf").unwrap(), dir.join("report.pdf"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_missing_folder_is_explained() {
        let dir = temp_dir();
        let problem = list(dir.join("gone").to_str().unwrap(), "").unwrap_err();
        assert!(problem.contains("isn't there"), "{problem}");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_new_folder_never_replaces_anything() {
        let dir = temp_dir();
        let base = dir.to_str().unwrap();
        make_folder(base, "new").unwrap();
        assert!(dir.join("new").is_dir());
        assert!(make_folder(base, "new").is_err());
        assert!(make_folder(base, "../escape").is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    fn walked(root: &Path) -> (Vec<Found>, u32) {
        let mut found = Vec::new();
        let left_out = walk(root, &mut |item| {
            found.push(item);
            true
        });
        found.sort_by_key(|item| format!("{item:?}"));
        (found, left_out)
    }

    #[test]
    fn walking_a_folder_finds_everything_in_it() {
        let dir = temp_dir();
        let root = dir.join("project");
        fs::create_dir_all(root.join("src/empty")).unwrap();
        fs::write(root.join("src/main.rs"), b"fn main").unwrap();
        fs::write(root.join("top.txt"), b"x").unwrap();
        let (found, left_out) = walked(&root);
        assert_eq!(left_out, 0);
        let relative: Vec<_> = found
            .iter()
            .map(|item| match item {
                Found::File { relative, .. } | Found::Folder { relative } => relative.as_str(),
            })
            .collect();
        for expected in [
            "project",
            "project/src",
            "project/src/empty",
            "project/src/main.rs",
            "project/top.txt",
        ] {
            assert!(relative.contains(&expected), "{expected} in {relative:?}");
        }
        assert_eq!(found.len(), 5);
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn links_inside_a_folder_are_left_out_so_loops_cannot_trap_it() {
        let dir = temp_dir();
        let root = dir.join("looped");
        fs::create_dir(&root).unwrap();
        std::os::unix::fs::symlink(&root, root.join("again")).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", root.join("outside")).unwrap();
        fs::write(root.join("real.txt"), b"x").unwrap();
        let (found, left_out) = walked(&root);
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(left_out, 2);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn stopping_a_walk_stops_it() {
        let dir = temp_dir();
        for n in 0..20 {
            fs::write(dir.join(n.to_string()), b"x").unwrap();
        }
        let mut seen = 0;
        walk(&dir, &mut |_| {
            seen += 1;
            seen < 3
        });
        assert_eq!(seen, 3);
        fs::remove_dir_all(dir).unwrap();
    }
}
