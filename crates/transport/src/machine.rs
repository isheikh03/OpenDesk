//! Recognise when both ends are on the same computer. Injected keys and clicks
//! would then land back in the viewer and repeat forever, so the agent turns input
//! off. IP addresses can't show this over WebRTC, so each end hashes the OS's
//! machine id. It's salted with the session code, so the value says nothing about
//! the machine outside this session. This guards against accidents, not attackers.

use sha2::{Digest, Sha256};

pub type Fingerprint = [u8; 32];

/// Sent when a machine's id can't be read.
pub const UNKNOWN_FINGERPRINT: Fingerprint = [0; 32];

pub fn machine_fingerprint(salt: &str) -> Option<Fingerprint> {
    machine_id().map(|id| fingerprint_of(salt, &id))
}

fn fingerprint_of(salt: &str, id: &str) -> Fingerprint {
    let mut hash = Sha256::new();
    hash.update(salt.as_bytes());
    hash.update([0]);
    hash.update(id.as_bytes());
    hash.finalize().into()
}

#[cfg(target_os = "linux")]
fn machine_id() -> Option<String> {
    ["/etc/machine-id", "/var/lib/dbus/machine-id"]
        .iter()
        .find_map(|path| std::fs::read_to_string(path).ok())
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
}

#[cfg(target_os = "windows")]
fn machine_id() -> Option<String> {
    let output = std::process::Command::new("reg")
        .args([
            "query",
            r"HKLM\SOFTWARE\Microsoft\Cryptography",
            "/v",
            "MachineGuid",
        ])
        .output()
        .ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    text.lines()
        .find(|line| line.contains("MachineGuid"))?
        .split_whitespace()
        .last()
        .map(str::to_string)
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn machine_id() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_machine_and_salt_match() {
        assert_eq!(fingerprint_of("code", "id"), fingerprint_of("code", "id"));
    }

    #[test]
    fn different_machines_or_salts_differ() {
        assert_ne!(
            fingerprint_of("code", "id-a"),
            fingerprint_of("code", "id-b")
        );
        assert_ne!(
            fingerprint_of("code-a", "id"),
            fingerprint_of("code-b", "id")
        );
    }

    #[test]
    fn this_machine_has_a_stable_fingerprint() {
        // Holds wherever a machine id exists, which is any normal Linux install.
        if let Some(first) = machine_fingerprint("salt") {
            assert_eq!(Some(first), machine_fingerprint("salt"));
            assert_ne!(first, UNKNOWN_FINGERPRINT);
        }
    }
}
