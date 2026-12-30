//! What the app remembers: this computer's ID. The passcode is never stored, as a new
//! one is made for each run and after each session.

use std::fs::{self, File};
use std::path::{Path, PathBuf};

use anyhow::Context;
use opendesk_transport::session_code::{generate_id, normalize_id};

fn config_dir() -> anyhow::Result<PathBuf> {
    // Lets two copies run side by side when testing.
    if let Some(dir) = std::env::var_os("OPENDESK_CONFIG_DIR") {
        return Ok(dir.into());
    }
    if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME") {
        return Ok(PathBuf::from(dir).join("opendesk"));
    }
    if let Some(dir) = std::env::var_os("APPDATA") {
        return Ok(PathBuf::from(dir).join("OpenDesk"));
    }
    let home = std::env::var_os("HOME").context("cannot find the home folder")?;
    Ok(PathBuf::from(home).join(".config/opendesk"))
}

/// This computer's ID, created the first time and then kept for good.
fn load_or_create_id(dir: &Path) -> anyhow::Result<String> {
    let path = dir.join("id");
    if let Ok(saved) = fs::read_to_string(&path) {
        if let Some(id) = normalize_id(&saved) {
            return Ok(id);
        }
    }
    let id = generate_id();
    fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    fs::write(&path, &id).with_context(|| format!("cannot write {}", path.display()))?;
    Ok(id)
}

pub struct Config {
    pub dir: PathBuf,
    pub id: String,
    pub computer_name: String,
    /// Held open for as long as the app runs, marking it as running.
    _lock: File,
}

/// Why the app can't start normally.
#[derive(Debug)]
pub enum LoadError {
    AlreadyRunning,
    Other(anyhow::Error),
}

pub fn load() -> Result<Config, LoadError> {
    let dir = config_dir().map_err(LoadError::Other)?;
    let id = load_or_create_id(&dir).map_err(LoadError::Other)?;
    let lock = File::create(dir.join("running.lock"))
        .context("cannot create the lock file")
        .map_err(LoadError::Other)?;
    if lock.try_lock().is_err() {
        return Err(LoadError::AlreadyRunning);
    }
    Ok(Config {
        dir,
        id,
        computer_name: computer_name(),
        _lock: lock,
    })
}

fn computer_name() -> String {
    std::env::var("COMPUTERNAME")
        .ok()
        .or_else(|| fs::read_to_string("/etc/hostname").ok())
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "This computer".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("opendesk-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn the_id_is_created_once_and_kept() {
        let dir = temp_dir("id");
        let first = load_or_create_id(&dir).unwrap();
        assert_eq!(load_or_create_id(&dir).unwrap(), first);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_damaged_id_file_is_replaced() {
        let dir = temp_dir("damaged");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("id"), "garbage").unwrap();
        let id = load_or_create_id(&dir).unwrap();
        assert!(normalize_id(&id).is_some());
        let _ = fs::remove_dir_all(&dir);
    }
}
