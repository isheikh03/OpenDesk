//! Using what the desktop provides: choosing files, and showing where one went.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use opendesk_session::files::FileTransfers;

const CHOOSER_TITLE: &str = "Choose files to send";

/// Ask which files to send, then offer them to the other computer. The chooser stays
/// open for as long as the person likes, so this happens on a thread of its own.
pub fn choose_and_send(files: Arc<FileTransfers>) {
    static CHOOSING: AtomicBool = AtomicBool::new(false);
    if CHOOSING.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(move || {
        let chosen = choose_files();
        CHOOSING.store(false, Ordering::SeqCst);
        match chosen {
            Ok(paths) if paths.is_empty() => {}
            Ok(paths) => files.send_paths(paths),
            Err(problem) => files.report_problem(problem),
        }
    });
}

#[cfg(target_os = "windows")]
fn choose_files() -> Result<Vec<PathBuf>, String> {
    Ok(rfd::FileDialog::new()
        .set_title(CHOOSER_TITLE)
        .pick_files()
        .unwrap_or_default())
}

/// There's no one standard chooser to call on Linux, but these two cover the usual
/// desktops. Each prints what was chosen, a line for each file.
#[cfg(not(target_os = "windows"))]
fn choose_files() -> Result<Vec<PathBuf>, String> {
    use std::process::Command;

    let title = format!("--title={CHOOSER_TITLE}");
    let choosers: [(&str, &[&str]); 2] = [
        (
            "zenity",
            &["--file-selection", "--multiple", "--separator=\n", &title],
        ),
        (
            "kdialog",
            &["--getopenfilename", "--multiple", "--separate-output"],
        ),
    ];
    for (program, arguments) in choosers {
        let Ok(output) = Command::new(program).args(arguments).output() else {
            continue;
        };
        match output.status.code() {
            Some(0) => return Ok(chosen_paths(&String::from_utf8_lossy(&output.stdout))),
            // Closed without choosing anything.
            Some(1) => return Ok(Vec::new()),
            _ => {}
        }
    }
    Err(
        "OpenDesk couldn't open a file chooser here. Install zenity, or drag files onto this \
         window."
            .to_string(),
    )
}

#[cfg(any(not(target_os = "windows"), test))]
fn chosen_paths(output: &str) -> Vec<PathBuf> {
    output
        .lines()
        .filter(|line| !line.is_empty())
        .map(PathBuf::from)
        .collect()
}

/// Open the folder holding a file, with the file selected where that's possible.
pub fn show_in_folder(path: &Path) {
    // If this doesn't work, the file is still there, and the interface says where.
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("explorer")
            .raw_arg(format!("/select,\"{}\"", path.display()))
            .spawn();
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(folder) = path.parent() {
            let _ = std::process::Command::new("xdg-open").arg(folder).spawn();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chooser_output_becomes_paths() {
        assert_eq!(
            chosen_paths("/home/me/a file.txt\n/home/me/b.pdf\n"),
            [
                PathBuf::from("/home/me/a file.txt"),
                PathBuf::from("/home/me/b.pdf")
            ]
        );
        assert!(chosen_paths("").is_empty());
        assert!(chosen_paths("\n").is_empty());
    }
}
