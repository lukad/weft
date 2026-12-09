//! Putting a downloaded release in place of the running Weft. All of it
//! blocks, so it runs on a background thread.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, anyhow, bail};

use super::channel::Channel;

/// What the app does once the update is in place.
#[derive(Debug, PartialEq, Eq)]
pub enum Next {
    /// Quit and start the Weft at this path.
    Restart(PathBuf),
    /// Quit, so the installer can replace Weft. It starts the new one.
    Quit,
}

/// Fails when the update could not be put in place, before anything is
/// downloaded.
pub fn check_writable(channel: &Channel) -> anyhow::Result<()> {
    let dir = match channel {
        Channel::MacApp(bundle) => {
            // Gatekeeper runs an app that was never moved out of Downloads
            // from a read-only copy.
            if bundle.components().any(|c| c.as_os_str() == "AppTranslocation") {
                bail!(
                    "macOS runs this copy of Weft from a temporary location. Move Weft to the Applications \
                     folder, open it from there and update again."
                );
            }
            bundle.parent()
        }
        Channel::Executable(path) | Channel::AppImage(path) => path.parent(),
        Channel::WindowsInstaller => return Ok(()),
        Channel::Elsewhere(text) => bail!("{text}"),
    };
    let dir = dir.context("the install location has no folder")?;
    let probe = dir.join(format!(".weft-update-{}", std::process::id()));
    fs::write(&probe, b"").map_err(|e| anyhow!("Weft can't write to {}: {e}", dir.display()))?;
    fs::remove_file(&probe).ok();
    Ok(())
}

/// Installs `version` from `download`, the release file of `channel`.
/// `work` is an empty folder for anything else the install needs.
pub fn install(channel: &Channel, version: &str, download: &Path, work: &Path) -> anyhow::Result<Next> {
    match channel {
        Channel::MacApp(bundle) => {
            replace_bundle(download, bundle, work)?;
            Ok(Next::Restart(bundle.clone()))
        }
        Channel::WindowsInstaller => {
            run_installer(download)?;
            Ok(Next::Quit)
        }
        Channel::Executable(exe) => {
            replace_executable(download, version, work)?;
            Ok(Next::Restart(exe.clone()))
        }
        Channel::AppImage(image) => Ok(Next::Restart(replace_appimage(download, image, version)?)),
        Channel::Elsewhere(text) => bail!("{text}"),
    }
}

/// Swaps the running executable for the one in the portable zip or the
/// tarball. The old one stays in use until Weft quits.
fn replace_executable(archive: &Path, version: &str, work: &Path) -> anyhow::Result<()> {
    use self_update::{ArchiveKind, Compression, Extract};
    let (kind, inner) = if cfg!(windows) {
        (ArchiveKind::Zip, PathBuf::from("weft.exe"))
    } else {
        let top = format!("weft-{version}-linux-{}", std::env::consts::ARCH);
        (
            ArchiveKind::Tar(Some(Compression::Gz)),
            Path::new(&top).join("bin/weft"),
        )
    };
    Extract::from_source(archive)
        .archive(kind)
        .extract_file(work, &inner)
        .context("could not unpack the update")?;
    self_replace::self_replace(work.join(&inner)).context("could not replace Weft")?;
    Ok(())
}

/// Moves the new AppImage in place of the running one. One named after its
/// version, as downloaded, gets the new version's name. Returns where the
/// new AppImage is.
fn replace_appimage(download: &Path, image: &Path, version: &str) -> anyhow::Result<PathBuf> {
    let dir = image.parent().context("the AppImage has no folder")?;
    let name = image.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let target = dir.join(appimage_name(name, version));
    // Copied next to the target first, so the rename is on one file system.
    let part = dir.join(format!(".{}.part", appimage_name(name, version)));
    fs::copy(download, &part).with_context(|| format!("could not write to {}", dir.display()))?;
    let placed = set_executable(&part).and_then(|()| fs::rename(&part, &target));
    if let Err(e) = placed {
        fs::remove_file(&part).ok();
        return Err(anyhow!("could not replace {}: {e}", image.display()));
    }
    if target != image {
        fs::remove_file(image).ok();
    }
    Ok(target)
}

/// The new AppImage's file name: `old` with its version replaced when it
/// is named as the releases name it, otherwise `old` as it is.
fn appimage_name(old: &str, version: &str) -> String {
    let arch = std::env::consts::ARCH;
    let suffix = format!("-linux-{arch}.AppImage");
    match old.strip_prefix("Weft-").and_then(|rest| rest.strip_suffix(&suffix)) {
        Some(old_version) if semver_like(old_version) => format!("Weft-{version}{suffix}"),
        _ => old.to_string(),
    }
}

fn semver_like(s: &str) -> bool {
    let core = s.split(['-', '+']).next().unwrap_or_default();
    core.split('.').count() == 3
        && core
            .split('.')
            .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(unix)]
fn set_executable(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
}

#[cfg(not(unix))]
fn set_executable(_: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Starts the installer without its wizard. It closes Weft if it is still
/// running, asks for elevation when Weft was installed for all users, and
/// starts the new Weft when it is done (`/LAUNCH=1`, see `weft.iss`).
fn run_installer(setup: &Path) -> anyhow::Result<()> {
    std::process::Command::new(setup)
        .args([
            "/VERYSILENT",
            "/SUPPRESSMSGBOXES",
            "/NORESTART",
            "/CLOSEAPPLICATIONS",
            "/LAUNCH=1",
        ])
        .spawn()
        .context("could not start the installer")?;
    Ok(())
}

/// Replaces the app bundle with the one on the DMG, which must be signed by
/// whoever signed the running copy.
#[cfg(target_os = "macos")]
fn replace_bundle(dmg: &Path, bundle: &Path, work: &Path) -> anyhow::Result<()> {
    let mount = work.join("mount");
    fs::create_dir_all(&mount)?;
    run(std::process::Command::new("/usr/bin/hdiutil")
        .args(["attach", "-nobrowse", "-readonly", "-noautoopen", "-mountpoint"])
        .arg(&mount)
        .arg(dmg))
    .context("could not open the disk image")?;
    let staged = beside(bundle, "new");
    let copied = stage(&mount.join("Weft.app"), bundle, &staged);
    let detach = |force: bool| {
        let mut cmd = std::process::Command::new("/usr/bin/hdiutil");
        cmd.arg("detach").arg(&mount);
        if force {
            cmd.arg("-force");
        }
        run(&mut cmd)
    };
    if detach(false).is_err()
        && let Err(e) = detach(true)
    {
        log::warn!("could not eject the update's disk image: {e:#}");
    }
    if let Err(e) = copied {
        fs::remove_dir_all(&staged).ok();
        return Err(e);
    }

    let old = beside(bundle, "old");
    fs::remove_dir_all(&old).ok();
    fs::rename(bundle, &old).with_context(|| format!("could not move {}", bundle.display()))?;
    if let Err(e) = fs::rename(&staged, bundle) {
        fs::rename(&old, bundle).ok();
        fs::remove_dir_all(&staged).ok();
        return Err(anyhow!("could not move the update into place: {e}"));
    }
    // The running Weft keeps the files it has open.
    if let Err(e) = fs::remove_dir_all(&old) {
        log::warn!("could not remove the old Weft at {}: {e}", old.display());
    }
    Ok(())
}

/// Copies the bundle at `from` to `staged` and checks its signature against
/// the designated requirement of the running `bundle`.
#[cfg(target_os = "macos")]
fn stage(from: &Path, bundle: &Path, staged: &Path) -> anyhow::Result<()> {
    use std::process::Command;
    fs::remove_dir_all(staged).ok();
    run(Command::new("/usr/bin/ditto").arg(from).arg(staged)).context("could not copy the update")?;
    let requirement = run(Command::new("/usr/bin/codesign").args(["-d", "-r-"]).arg(bundle))
        .context("could not read this copy's signature")?;
    let requirement = requirement
        .lines()
        .find_map(|line| line.strip_prefix("designated => "))
        .context("this copy of Weft has no designated requirement")?;
    run(Command::new("/usr/bin/codesign")
        .args(["--verify", "--strict", "-R"])
        .arg(format!("={requirement}"))
        .arg(staged))
    .context("the update is not signed like this copy of Weft")?;
    Ok(())
}

/// `.Weft.app.new` next to `/Applications/Weft.app`: on the same volume, so
/// it moves in place with a rename.
#[cfg(target_os = "macos")]
fn beside(bundle: &Path, tag: &str) -> PathBuf {
    let name = bundle.file_name().unwrap_or_default().to_string_lossy();
    bundle.with_file_name(format!(".{name}.{tag}"))
}

/// Runs `cmd` and returns its standard output, or fails with its error
/// output.
#[cfg(target_os = "macos")]
fn run(cmd: &mut std::process::Command) -> anyhow::Result<String> {
    let out = cmd
        .output()
        .with_context(|| format!("could not run {:?}", cmd.get_program()))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!("{} failed: {}", cmd.get_program().to_string_lossy(), err.trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(not(target_os = "macos"))]
fn replace_bundle(_: &Path, _: &Path, _: &Path) -> anyhow::Result<()> {
    bail!("app bundles only update on macOS")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appimages_take_the_new_version_name() {
        let arch = std::env::consts::ARCH;
        assert_eq!(
            appimage_name(&format!("Weft-0.3.1-linux-{arch}.AppImage"), "0.4.0"),
            format!("Weft-0.4.0-linux-{arch}.AppImage")
        );
        assert_eq!(
            appimage_name(&format!("Weft-0.4.0-rc.1-linux-{arch}.AppImage"), "0.4.0"),
            format!("Weft-0.4.0-linux-{arch}.AppImage")
        );
        // A name the user chose stays.
        assert_eq!(appimage_name("Weft.AppImage", "0.4.0"), "Weft.AppImage");
        assert_eq!(
            appimage_name(&format!("Weft-latest-linux-{arch}.AppImage"), "0.4.0"),
            format!("Weft-latest-linux-{arch}.AppImage")
        );
    }

    #[cfg(unix)]
    #[test]
    fn appimages_are_replaced() {
        use std::os::unix::fs::PermissionsExt as _;
        let arch = std::env::consts::ARCH;
        let dir = std::env::temp_dir().join(format!("weft-appimage-update-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let download = dir.join("download");
        fs::write(&download, b"new").unwrap();

        let old = dir.join(format!("Weft-0.3.1-linux-{arch}.AppImage"));
        fs::write(&old, b"old").unwrap();
        let new = replace_appimage(&download, &old, "0.4.0").unwrap();
        assert_eq!(new, dir.join(format!("Weft-0.4.0-linux-{arch}.AppImage")));
        assert_eq!(fs::read(&new).unwrap(), b"new");
        assert!(!old.exists());
        assert_eq!(fs::metadata(&new).unwrap().permissions().mode() & 0o777, 0o755);

        let kept = dir.join("Weft.AppImage");
        fs::write(&kept, b"old").unwrap();
        assert_eq!(replace_appimage(&download, &kept, "0.4.0").unwrap(), kept);
        assert_eq!(fs::read(&kept).unwrap(), b"new");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unwritable_locations_fail_early() {
        let dir = std::env::temp_dir().join(format!("weft-writable-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        assert!(check_writable(&Channel::Executable(dir.join("weft"))).is_ok());
        assert!(check_writable(&Channel::Executable(dir.join("gone/weft"))).is_err());
        let translocated = Channel::MacApp("/private/var/folders/x/AppTranslocation/y/d/Weft.app".into());
        assert!(check_writable(&translocated).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }
}
