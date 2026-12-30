//! The computers this one has connected to, so they can be reached again without
//! retyping an ID. Passcodes are never kept here.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Context;
use opendesk_transport::session_code::normalize_id;
use serde::{Deserialize, Serialize};

const FILE_NAME: &str = "recent.json";
const MAX_ENTRIES: usize = 20;
pub const MAX_NAME_CHARS: usize = 40;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentEntry {
    pub id: String,
    /// What that computer calls itself.
    pub host_name: Option<String>,
    /// What the person here renamed it to, which wins over `host_name`.
    pub custom_name: Option<String>,
    /// Seconds since 1970.
    pub last_connected: u64,
}

impl RecentEntry {
    /// The name to show, if it has one.
    pub fn name(&self) -> Option<&str> {
        self.custom_name.as_deref().or(self.host_name.as_deref())
    }
}

pub fn now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// Most recent first, and saved to disk after every change.
#[derive(Debug)]
pub struct RecentList {
    path: PathBuf,
    entries: Vec<RecentEntry>,
}

impl RecentList {
    /// A missing or damaged file just means an empty list.
    pub fn load(dir: &Path) -> Self {
        let path = dir.join(FILE_NAME);
        let mut entries: Vec<RecentEntry> = fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        entries.retain(|entry| normalize_id(&entry.id).as_deref() == Some(entry.id.as_str()));
        entries.sort_by_key(|entry| std::cmp::Reverse(entry.last_connected));
        entries.truncate(MAX_ENTRIES);
        Self { path, entries }
    }

    pub fn entries(&self) -> &[RecentEntry] {
        &self.entries
    }

    /// Note a successful connection. Any name the person chose is kept.
    pub fn record(&mut self, id: &str, host_name: Option<String>, now: u64) -> anyhow::Result<()> {
        let existing = self.entries.iter().position(|entry| entry.id == id);
        let custom_name = existing.and_then(|i| self.entries.remove(i).custom_name);
        self.entries.insert(
            0,
            RecentEntry {
                id: id.to_string(),
                host_name,
                custom_name,
                last_connected: now,
            },
        );
        self.entries.truncate(MAX_ENTRIES);
        self.save()
    }

    /// Give an entry a name of the person's choosing. A blank one goes back to the
    /// computer's own name.
    pub fn rename(&mut self, id: &str, name: &str) -> anyhow::Result<()> {
        let cleaned: String = name
            .chars()
            .filter(|c| !c.is_control())
            .take(MAX_NAME_CHARS)
            .collect();
        let cleaned = cleaned.trim();
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.id == id) {
            entry.custom_name = (!cleaned.is_empty()).then(|| cleaned.to_string());
        }
        self.save()
    }

    pub fn remove(&mut self, id: &str) -> anyhow::Result<()> {
        self.entries.retain(|entry| entry.id != id);
        self.save()
    }

    /// Written to a temporary file first, so a crash can't leave half a list.
    fn save(&self) -> anyhow::Result<()> {
        let dir = self.path.parent().context("the list has no folder")?;
        fs::create_dir_all(dir)?;
        let temporary = self.path.with_extension("json.tmp");
        fs::write(&temporary, serde_json::to_string_pretty(&self.entries)?)
            .and_then(|()| fs::rename(&temporary, &self.path))
            .with_context(|| format!("cannot save {}", self.path.display()))
    }
}

/// When something happened, as a person would say it.
pub fn time_ago(then: u64, now: u64) -> String {
    const MINUTE: u64 = 60;
    const HOUR: u64 = 60 * MINUTE;
    const DAY: u64 = 24 * HOUR;
    let plural =
        |count: u64, unit: &str| format!("{count} {unit}{} ago", if count == 1 { "" } else { "s" });
    match now.saturating_sub(then) {
        elapsed if elapsed < MINUTE => "just now".to_string(),
        elapsed if elapsed < HOUR => plural(elapsed / MINUTE, "minute"),
        elapsed if elapsed < DAY => plural(elapsed / HOUR, "hour"),
        elapsed if elapsed < 2 * DAY => "yesterday".to_string(),
        elapsed if elapsed < 30 * DAY => plural(elapsed / DAY, "day"),
        elapsed if elapsed < 365 * DAY => plural(elapsed / (30 * DAY), "month"),
        elapsed => plural(elapsed / (365 * DAY), "year"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("opendesk-recent-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    const ID: &str = "123456789";
    const OTHER: &str = "987654321";

    #[test]
    fn newest_comes_first_and_reconnecting_moves_it_up() {
        let dir = temp_dir("order");
        let mut list = RecentList::load(&dir);
        list.record(ID, Some("A".to_string()), 100).unwrap();
        list.record(OTHER, Some("B".to_string()), 200).unwrap();
        assert_eq!(list.entries()[0].id, OTHER);
        list.record(ID, Some("A".to_string()), 300).unwrap();
        assert_eq!(list.entries()[0].id, ID);
        assert_eq!(list.entries().len(), 2, "no duplicates");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn it_survives_a_restart() {
        let dir = temp_dir("restart");
        let mut list = RecentList::load(&dir);
        list.record(ID, Some("Office".to_string()), 100).unwrap();
        list.rename(ID, "My desk").unwrap();
        let reloaded = RecentList::load(&dir);
        assert_eq!(reloaded.entries(), list.entries());
        assert_eq!(reloaded.entries()[0].name(), Some("My desk"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_chosen_name_survives_reconnecting_and_the_host_name_stays_current() {
        let dir = temp_dir("rename");
        let mut list = RecentList::load(&dir);
        list.record(ID, Some("old-host".to_string()), 100).unwrap();
        list.rename(ID, "My desk").unwrap();
        list.record(ID, Some("new-host".to_string()), 200).unwrap();
        let entry = &list.entries()[0];
        assert_eq!(entry.name(), Some("My desk"));
        assert_eq!(entry.host_name.as_deref(), Some("new-host"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_blank_rename_goes_back_to_the_computers_own_name() {
        let dir = temp_dir("blank");
        let mut list = RecentList::load(&dir);
        list.record(ID, Some("Office".to_string()), 100).unwrap();
        list.rename(ID, "My desk").unwrap();
        list.rename(ID, "   ").unwrap();
        assert_eq!(list.entries()[0].name(), Some("Office"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn names_are_cleaned_and_limited() {
        let dir = temp_dir("clean");
        let mut list = RecentList::load(&dir);
        list.record(ID, None, 100).unwrap();
        assert_eq!(list.entries()[0].name(), None);
        list.rename(ID, " a\nb ").unwrap();
        assert_eq!(list.entries()[0].name(), Some("ab"));
        list.rename(ID, &"x".repeat(500)).unwrap();
        assert_eq!(
            list.entries()[0].name().unwrap().chars().count(),
            MAX_NAME_CHARS
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn removing_one_leaves_the_others_and_lasts() {
        let dir = temp_dir("remove");
        let mut list = RecentList::load(&dir);
        list.record(ID, None, 100).unwrap();
        list.record(OTHER, None, 200).unwrap();
        list.remove(ID).unwrap();
        assert_eq!(list.entries().len(), 1);
        assert_eq!(RecentList::load(&dir).entries()[0].id, OTHER);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_list_is_capped_dropping_the_oldest() {
        let dir = temp_dir("cap");
        let mut list = RecentList::load(&dir);
        for i in 0..(MAX_ENTRIES as u64 + 5) {
            list.record(&format!("{:09}", 100_000_000 + i), None, i)
                .unwrap();
        }
        assert_eq!(list.entries().len(), MAX_ENTRIES);
        assert_eq!(list.entries()[0].last_connected, MAX_ENTRIES as u64 + 4);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_damaged_file_means_an_empty_list_and_bad_ids_are_dropped() {
        let dir = temp_dir("damaged");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(FILE_NAME), "not json").unwrap();
        assert!(RecentList::load(&dir).entries().is_empty());

        let entries = r#"[
            {"id":"123456789","host_name":null,"custom_name":null,"last_connected":1},
            {"id":"nonsense","host_name":null,"custom_name":null,"last_connected":2}
        ]"#;
        fs::write(dir.join(FILE_NAME), entries).unwrap();
        let list = RecentList::load(&dir);
        assert_eq!(list.entries().len(), 1);
        assert_eq!(list.entries()[0].id, ID);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_passcode_is_ever_part_of_an_entry() {
        let dir = temp_dir("nopass");
        let mut list = RecentList::load(&dir);
        list.record(ID, Some("Office".to_string()), 100).unwrap();
        let saved = fs::read_to_string(dir.join(FILE_NAME)).unwrap();
        assert!(!saved.to_lowercase().contains("pass"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn times_read_naturally() {
        let at = 1_000_000_000;
        let ago = |seconds| time_ago(at - seconds, at);
        assert_eq!(ago(5), "just now");
        assert_eq!(ago(60), "1 minute ago");
        assert_eq!(ago(300), "5 minutes ago");
        assert_eq!(ago(3600), "1 hour ago");
        assert_eq!(ago(86_400), "yesterday");
        assert_eq!(ago(3 * 86_400), "3 days ago");
        assert_eq!(ago(90 * 86_400), "3 months ago");
        assert_eq!(ago(800 * 86_400), "2 years ago");
        // A clock that went backwards isn't a problem.
        assert_eq!(time_ago(at + 100, at), "just now");
    }
}
