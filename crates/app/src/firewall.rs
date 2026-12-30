//! Windows Firewall blocks incoming connections for each program separately. Without
//! its permission other computers can't find this one, although connecting out from
//! here works fine, so the app checks and offers to fix it. Asking needs administrator
//! rights, so it only happens when the person presses the button, and Windows shows its
//! own prompt. The rule covers this program and the local network only.

use std::sync::{Arc, Mutex};

// Off Windows, it's only ever `Allowed`.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirewallStatus {
    /// Allowed, or not something this system needs.
    Allowed,
    /// Other computers probably can't reach this one yet.
    NeedsPermission,
    /// Windows' permission prompt is showing.
    Waiting,
    /// The person said no, or the rule didn't appear.
    NotGranted,
}

pub struct Firewall {
    status: Mutex<FirewallStatus>,
    wake: Box<dyn Fn() + Send + Sync>,
}

impl Firewall {
    pub fn start(wake: Box<dyn Fn() + Send + Sync>) -> Arc<Self> {
        let firewall = Arc::new(Self {
            status: Mutex::new(FirewallStatus::Allowed),
            wake,
        });
        #[cfg(target_os = "windows")]
        {
            let checking = firewall.clone();
            std::thread::spawn(move || {
                if !platform::rule_exists() {
                    checking.set(FirewallStatus::NeedsPermission);
                }
            });
        }
        firewall
    }

    pub fn status(&self) -> FirewallStatus {
        *self.status.lock().unwrap()
    }

    #[cfg(target_os = "windows")]
    fn set(&self, status: FirewallStatus) {
        *self.status.lock().unwrap() = status;
        (self.wake)();
    }

    /// Ask Windows for permission, showing its prompt, and watch for the result.
    pub fn request_permission(self: &Arc<Self>) {
        #[cfg(target_os = "windows")]
        {
            self.set(FirewallStatus::Waiting);
            let firewall = self.clone();
            std::thread::spawn(move || firewall.set(platform::add_rule()));
        }
        #[cfg(not(target_os = "windows"))]
        (self.wake)();
    }
}

/// The command that replaces whatever rules exist for this program with one allowing
/// the local network. Earlier rules go first because Windows adds a blocking rule when
/// its own popup is cancelled, and a blocking rule beats an allowing one.
#[cfg(any(target_os = "windows", test))]
fn allow_command(program: &str) -> String {
    format!(
        "/c \"netsh advfirewall firewall delete rule name=all dir=in program=\"{program}\" & \
         netsh advfirewall firewall add rule name=\"OpenDesk\" dir=in action=allow \
         program=\"{program}\" enable=yes profile=any remoteip=localsubnet\""
    )
}

/// Does `netsh`'s description of the rule cover this program? The labels in its output
/// depend on the Windows language, but the path doesn't.
#[cfg(any(target_os = "windows", test))]
fn rule_covers_program(netsh_output: &str, program: &str) -> bool {
    netsh_output
        .to_lowercase()
        .contains(&program.to_lowercase())
}

#[cfg(target_os = "windows")]
mod platform {
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    use std::time::{Duration, Instant};

    use windows::core::{w, HSTRING};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

    use super::{allow_command, rule_covers_program, FirewallStatus};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    /// How long to wait for someone to answer the prompt.
    const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);
    /// `ShellExecuteW` reports success with a value above this.
    const SHELL_EXECUTE_ERROR_MAX: isize = 32;

    fn program_path() -> Option<String> {
        Some(std::env::current_exe().ok()?.to_str()?.to_string())
    }

    pub fn rule_exists() -> bool {
        let Some(program) = program_path() else {
            return false;
        };
        Command::new("netsh")
            .args([
                "advfirewall",
                "firewall",
                "show",
                "rule",
                "name=OpenDesk",
                "verbose",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .is_ok_and(|output| {
                output.status.success()
                    && rule_covers_program(&String::from_utf8_lossy(&output.stdout), &program)
            })
    }

    pub fn add_rule() -> FirewallStatus {
        let Some(program) = program_path() else {
            return FirewallStatus::NotGranted;
        };
        // SAFETY: passes valid strings, which outlive the call, and no owner window.
        let started = unsafe {
            ShellExecuteW(
                None,
                w!("runas"),
                w!("cmd.exe"),
                &HSTRING::from(allow_command(&program)),
                None,
                SW_HIDE,
            )
        };
        if started.0 as isize <= SHELL_EXECUTE_ERROR_MAX {
            return FirewallStatus::NotGranted;
        }
        let asked = Instant::now();
        while asked.elapsed() < ANSWER_TIMEOUT {
            if rule_exists() {
                return FirewallStatus::Allowed;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        FirewallStatus::NotGranted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROGRAM: &str = r"C:\Users\Sara Khan\Downloads\OpenDesk-0.1.5-x86_64.exe";

    #[test]
    fn blocking_rules_are_removed_before_the_new_one_is_added() {
        let command = allow_command(PROGRAM);
        let delete = command.find("delete rule").unwrap();
        let add = command.find("add rule").unwrap();
        assert!(delete < add);
    }

    #[test]
    fn the_rule_is_limited_to_this_program_and_the_local_network() {
        let command = allow_command(PROGRAM);
        assert!(command.contains("dir=in action=allow"));
        assert!(command.contains("remoteip=localsubnet"));
        // Quoted both times, because paths can contain spaces.
        assert_eq!(
            command.matches(&format!("program=\"{PROGRAM}\"")).count(),
            2
        );
    }

    #[test]
    fn the_whole_command_is_quoted_for_cmd() {
        let command = allow_command(PROGRAM);
        assert!(command.starts_with("/c \""));
        assert!(command.ends_with('"'));
    }

    #[test]
    fn a_rule_only_counts_if_it_is_for_this_copy_of_the_program() {
        let output = format!(
            "Regelname: OpenDesk\nProgramm: {}\n",
            PROGRAM.to_uppercase()
        );
        assert!(rule_covers_program(&output, PROGRAM));
        assert!(!rule_covers_program(
            "Program: C:\\Other\\OpenDesk-0.1.4.exe",
            PROGRAM
        ));
        assert!(!rule_covers_program("", PROGRAM));
    }

    #[test]
    fn nothing_is_needed_where_this_check_does_not_apply() {
        let firewall = Firewall::start(Box::new(|| {}));
        if cfg!(not(target_os = "windows")) {
            assert_eq!(firewall.status(), FirewallStatus::Allowed);
        }
    }
}
