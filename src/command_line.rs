//! The `weft` command for a copy of the macOS app from the DMG. Homebrew links
//! it on its own. Here "Install Command Line Tool..." links `/usr/local/bin/weft`,
//! a folder on the default PATH of every Mac, to the binary inside the bundle.
//! Updates replace the bundle where it is, so the link keeps working.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::{AnyWindowHandle, App, AppContext as _};

use crate::actions::InstallCommandLineTool;

/// Handles "Install Command Line Tool..." and shows how it went in
/// `window`. An app action, so the menu item works whatever has the focus.
pub fn init(window: AnyWindowHandle, cx: &mut App) {
    cx.on_action(move |_: &InstallCommandLineTool, cx| {
        let Some(exe) = binary() else { return };
        let done = cx.background_spawn(async move { install(&exe) });
        cx.spawn(async move |cx| {
            let note = match done.await {
                Ok(Some(message)) => Notification::success(message),
                Ok(None) => return,
                Err(message) => Notification::error(message).autohide(false),
            };
            cx.update(|cx| window.update(cx, |_, window, cx| window.push_notification(note, cx)))
                .ok();
        })
        .detach();
    });
}

/// Where the command goes.
pub const LINK: &str = "/usr/local/bin/weft";

/// What is at [`LINK`] now.
#[derive(Debug, PartialEq)]
pub enum Existing {
    Nothing,
    /// A symbolic link to this path.
    Link(PathBuf),
    /// A file or a folder.
    Other,
}

/// What installing does, worked out before anything changes.
#[derive(Debug, PartialEq)]
pub enum Plan {
    /// `weft` already runs this copy of Weft, from this path.
    Installed(PathBuf),
    /// Weft runs from the disk image, or from a copy macOS moved aside
    /// because it was opened from Downloads, so a link to it would break.
    NotInPlace,
    /// [`LINK`] belongs to something else, which is left alone.
    Taken,
    /// Link [`LINK`] to the binary, in place of a link to an older Weft.
    Link,
}

/// The binary inside the app bundle Weft runs from, `None` outside one.
pub fn binary() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let exe = dunce::canonicalize(&exe).unwrap_or(exe);
    crate::update::app_bundle(&exe).map(|_| exe)
}

/// What installing the command for `exe` does, given the `weft` the user's
/// shell finds, with the file it resolves to, and what is at [`LINK`].
pub fn plan(exe: &Path, found: Option<(PathBuf, PathBuf)>, existing: Existing) -> Plan {
    if let Some((path, _)) = found.filter(|(_, real)| real == exe) {
        return Plan::Installed(path);
    }
    if exe.starts_with("/Volumes") || exe.components().any(|c| c.as_os_str() == "AppTranslocation") {
        return Plan::NotInPlace;
    }
    match existing {
        Existing::Nothing => Plan::Link,
        Existing::Link(to) if to == exe => Plan::Installed(LINK.into()),
        Existing::Link(to) if to.ends_with("Contents/MacOS/weft") => Plan::Link,
        Existing::Link(_) | Existing::Other => Plan::Taken,
    }
}

/// What is at [`LINK`].
fn existing() -> Existing {
    match std::fs::read_link(LINK) {
        Ok(to) => Existing::Link(to),
        Err(_) if Path::new(LINK).symlink_metadata().is_ok() => Existing::Other,
        Err(_) => Existing::Nothing,
    }
}

/// Installs the command for `exe`, asking for an administrator's password
/// when the folder needs one. Blocks while the password dialog is open, so
/// it runs on a background thread. `Ok` holds what to tell the user, or
/// `None` when they cancelled.
pub fn install(exe: &Path) -> Result<Option<String>, String> {
    let found =
        weft_core::filter::find_program("weft", true).and_then(|p| dunce::canonicalize(&p).ok().map(|real| (p, real)));
    match plan(exe, found, existing()) {
        Plan::Installed(at) => Ok(Some(format!(
            "The weft command is already installed at {}.",
            at.display()
        ))),
        Plan::NotInPlace => Err(
            "Weft runs from the disk image or from a copy macOS moved aside. Move Weft to \
                                 Applications, open it from there and install the command again."
                .into(),
        ),
        Plan::Taken => Err(format!(
            "{LINK} is already there and is not Weft's. Remove it, then install the command again."
        )),
        Plan::Link => {
            let linked = match link(exe) {
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied || e.kind() == io::ErrorKind::NotFound => {
                    link_as_admin(exe)?
                }
                done => done
                    .map(|()| true)
                    .map_err(|e| format!("Could not link {LINK}: {e}."))?,
            };
            Ok(linked.then(|| format!("Installed the weft command at {LINK}. Run weft --help in a new terminal.")))
        }
    }
}

/// Links [`LINK`] to `exe` with the user's own rights, which works when they
/// own `/usr/local/bin`.
fn link(exe: &Path) -> io::Result<()> {
    if matches!(existing(), Existing::Link(_)) {
        std::fs::remove_file(LINK)?;
    }
    std::os::unix::fs::symlink(exe, LINK)
}

/// Links [`LINK`] to `exe` through macOS's administrator password dialog.
/// `false` when the user cancelled it.
fn link_as_admin(exe: &Path) -> Result<bool, String> {
    // The path goes in as an argument, so the script quotes it.
    let script = [
        "on run argv",
        "do shell script \"mkdir -p /usr/local/bin && ln -sfn \" & quoted form of item 1 of argv & \" \
         /usr/local/bin/weft\" with prompt \"Weft wants to install the weft command.\" with administrator privileges",
        "end run",
    ];
    let mut command = Command::new("/usr/bin/osascript");
    for line in script {
        command.args(["-e", line]);
    }
    let out = command
        .arg(exe)
        .output()
        .map_err(|e| format!("Could not ask for the password: {e}."))?;
    if out.status.success() {
        return Ok(true);
    }
    let err = String::from_utf8_lossy(&out.stderr);
    // AppleScript's "User canceled." error.
    if err.contains("(-128)") {
        return Ok(false);
    }
    Err(format!("Could not link {LINK}: {}", err.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = "/Applications/Weft.app/Contents/MacOS/weft";

    fn plan_for(exe: &str, found: Option<(&str, &str)>, existing: Existing) -> Plan {
        plan(Path::new(exe), found.map(|(p, r)| (p.into(), r.into())), existing)
    }

    #[test]
    fn a_weft_that_runs_this_copy_is_enough() {
        let homebrew = Some(("/opt/homebrew/bin/weft", EXE));
        assert_eq!(
            plan_for(EXE, homebrew, Existing::Nothing),
            Plan::Installed("/opt/homebrew/bin/weft".into())
        );
        assert_eq!(
            plan_for(EXE, None, Existing::Link(EXE.into())),
            Plan::Installed(LINK.into())
        );
    }

    #[test]
    fn the_link_replaces_only_an_older_weft() {
        assert_eq!(plan_for(EXE, None, Existing::Nothing), Plan::Link);
        let moved = Existing::Link("/Users/me/Apps/Weft.app/Contents/MacOS/weft".into());
        assert_eq!(plan_for(EXE, None, moved), Plan::Link);
        // Another program's weft on the PATH does not stop it.
        let other = Some(("/usr/local/bin/weft", "/opt/tools/weft"));
        assert_eq!(
            plan_for(EXE, other, Existing::Link("/opt/tools/weft".into())),
            Plan::Taken
        );
        assert_eq!(plan_for(EXE, None, Existing::Other), Plan::Taken);
    }

    #[test]
    fn a_copy_that_moves_away_gets_no_link() {
        assert_eq!(
            plan_for("/Volumes/Weft/Weft.app/Contents/MacOS/weft", None, Existing::Nothing),
            Plan::NotInPlace
        );
        let translocated = "/private/var/folders/x/T/AppTranslocation/ABC/d/Weft.app/Contents/MacOS/weft";
        assert_eq!(plan_for(translocated, None, Existing::Nothing), Plan::NotInPlace);
    }
}
