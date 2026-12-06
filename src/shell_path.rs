//! The PATH of the user's login shell, for value filters.
//!
//! An app started from the Finder, the Dock or a desktop launcher inherits a
//! bare PATH, without what a shell profile adds: Homebrew, mise, pyenv, a
//! venv. A filter named `python3` should find the same program the user's
//! terminal does, so the app asks the shell once, in the background.

use std::ffi::OsString;
use std::io::{BufRead as _, BufReader};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use weft_core::filter::{expect_shell_path, set_shell_path};

/// How long the shell gets to start and print its environment.
const TIMEOUT: Duration = Duration::from_secs(5);

/// Printed before the environment, so whatever a profile prints itself
/// stays out of it.
const MARKER: &str = "WEFT_SHELL_PATH_FOLLOWS";

/// Starts reading the login shell's PATH, unless the app runs from a
/// terminal and has that PATH already. Windows apps get the user's PATH from
/// the system, so there is nothing to read.
pub fn read() {
    if cfg!(windows) || std::env::var_os("TERM").is_some() {
        return;
    }
    expect_shell_path();
    std::thread::Builder::new()
        .name("shell path".into())
        .spawn(|| {
            let path = from_shell();
            match &path {
                Some(p) => log::debug!("shell PATH: {}", p.to_string_lossy()),
                None => log::info!("could not read the login shell's PATH, filters use the app's"),
            }
            set_shell_path(path);
        })
        .ok();
}

fn from_shell() -> Option<OsString> {
    let shell = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into());
    // Interactive as well as login, as many keep their PATH in the rc file.
    let mut command = Command::new(&shell);
    command
        .args(["-l", "-i", "-c", &format!("echo {MARKER}; /usr/bin/env")])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // An interactive shell takes over the terminal it finds, if the app has
    // one. In a process group of its own it cannot take it from the app.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command.spawn().ok()?;
    let stdout = child.stdout.take()?;
    let (tx, rx) = mpsc::channel();
    // A profile may start something that holds on to the output, so the
    // reader stops at the PATH, not at the end of the output.
    std::thread::Builder::new()
        .name("shell path reader".into())
        .spawn(move || {
            let lines = BufReader::new(stdout).lines().map_while(Result::ok);
            tx.send(path_in(lines)).ok();
        })
        .ok()?;
    let path = rx.recv_timeout(TIMEOUT).ok().flatten();
    // The whole group, as what the profile started, like a slow version
    // manager, would outlive the timeout otherwise.
    #[cfg(unix)]
    weft_core::filter::kill_group(child.id());
    child.kill().ok();
    child.wait().ok();
    path
}

/// The PATH in the output of `env` after the marker line.
fn path_in(lines: impl Iterator<Item = String>) -> Option<OsString> {
    lines
        .skip_while(|l| l.trim() != MARKER)
        .skip(1)
        .find_map(|l| l.strip_prefix("PATH=").map(OsString::from))
        .filter(|p| !p.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> impl Iterator<Item = String> + '_ {
        text.lines().map(str::to_string)
    }

    #[test]
    fn the_path_comes_from_after_the_marker() {
        let out = format!("PATH=/from/the/profile\nWelcome!\n{MARKER}\nHOME=/home/x\nPATH=/opt/bin:/usr/bin\nX=1\n");
        assert_eq!(path_in(lines(&out)), Some("/opt/bin:/usr/bin".into()));
        assert_eq!(path_in(lines("PATH=/usr/bin\n")), None, "no marker, no PATH");
        assert_eq!(path_in(lines(&format!("{MARKER}\nPATH=\n"))), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_shell_gives_its_path() {
        // `sh` stands in for the user's shell, which a test cannot know.
        let Some(sh) = weft_core::filter::find_in_path("sh", &std::env::var_os("PATH").unwrap_or_default()) else {
            return;
        };
        let out = Command::new(sh)
            .args(["-c", &format!("echo {MARKER}; PATH=/a:/b /usr/bin/env")])
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert_eq!(path_in(lines(&text)), Some("/a:/b".into()));
    }
}
