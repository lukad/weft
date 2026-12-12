//! How this copy of Weft was installed, which decides how it updates.

use std::path::{Path, PathBuf};

/// Where updates for this copy of Weft come from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Channel {
    /// `Weft.app` from the DMG or the Homebrew cask, at this path. The update
    /// replaces the bundle. The cask says `auto_updates`, so Homebrew leaves
    /// it to Weft.
    MacApp(PathBuf),
    /// Installed by the Windows installer, which also installs the update.
    WindowsInstaller,
    /// `weft.exe` from the portable zip or `bin/weft` from the Linux tarball,
    /// at this path. The update replaces the executable.
    Executable(PathBuf),
    /// The AppImage at this path, replaced by the new one.
    AppImage(PathBuf),
    /// Updates come from somewhere else, which the text names.
    Elsewhere(&'static str),
}

const DEVELOPMENT: &str = "This is a development build of Weft. Update it from its source.";
const PACKAGE_MANAGER: &str = "Weft was installed by your package manager, which keeps it up to date.";
const NOT_A_RELEASE: &str = "This copy of Weft was not installed from a release. Update it the way you installed it.";
const CARGO_INSTALL: &str = "Weft was installed with cargo install. Run it again to update.";

impl Channel {
    /// The channel of the running Weft, found once.
    pub fn current() -> &'static Self {
        static CURRENT: std::sync::OnceLock<Channel> = std::sync::OnceLock::new();
        CURRENT.get_or_init(Self::find)
    }

    fn find() -> Self {
        // Distribution packages built from source can name where their
        // updates come from.
        if let Some(text) = option_env!("WEFT_UPDATE_EXPLANATION") {
            return Self::Elsewhere(text);
        }
        if cfg!(debug_assertions) {
            return Self::Elsewhere(DEVELOPMENT);
        }
        let Ok(exe) = std::env::current_exe() else {
            return Self::Elsewhere(NOT_A_RELEASE);
        };
        let exe = dunce::canonicalize(&exe).unwrap_or(exe);
        detect(std::env::consts::OS, &exe, appimage(&exe))
    }

    /// Whether Weft checks for updates itself.
    pub fn checks(&self) -> bool {
        !matches!(self, Self::Elsewhere(_))
    }
}

/// The AppImage this executable runs from. The runtime sets `APPIMAGE` to
/// the image and `APPDIR` to where it is mounted. Programs started from an
/// AppImage inherit both, so the executable must live inside the mount.
fn appimage(exe: &Path) -> Option<PathBuf> {
    let image = std::env::var_os("APPIMAGE")?;
    let mount = dunce::canonicalize(std::env::var_os("APPDIR")?).ok()?;
    exe.starts_with(mount).then(|| PathBuf::from(image))
}

/// The channel of the executable at `exe` on `os`, as `std::env::consts::OS`
/// names it, given the AppImage it runs from.
fn detect(os: &str, exe: &Path, appimage: Option<PathBuf>) -> Channel {
    if os == "macos"
        && let Some(bundle) = app_bundle(exe)
    {
        return Channel::MacApp(bundle);
    }
    if os == "linux"
        && let Some(image) = appimage
    {
        return Channel::AppImage(image);
    }
    if in_cargo_target(exe) {
        return Channel::Elsewhere(DEVELOPMENT);
    }
    if cargo_installed(exe) {
        return Channel::Elsewhere(CARGO_INSTALL);
    }
    match os {
        // Distribution packages, Nix, Guix, Flatpak and Snap. The tarball
        // is unpacked somewhere else, usually in the home folder or /opt.
        "linux"
            if ["/usr/", "/nix/", "/gnu/", "/app/", "/snap/"]
                .iter()
                .any(|p| exe.starts_with(p)) =>
        {
            Channel::Elsewhere(PACKAGE_MANAGER)
        }
        "linux" => Channel::Executable(exe.to_path_buf()),
        // Inno Setup puts its uninstaller next to the program.
        "windows" if exe.with_file_name("unins000.exe").is_file() => Channel::WindowsInstaller,
        "windows" => Channel::Executable(exe.to_path_buf()),
        _ => Channel::Elsewhere(NOT_A_RELEASE),
    }
}

/// `/Applications/Weft.app` for `/Applications/Weft.app/Contents/MacOS/weft`.
pub(crate) fn app_bundle(exe: &Path) -> Option<PathBuf> {
    let contents = exe.parent().filter(|p| p.ends_with("Contents/MacOS"))?.parent()?;
    let bundle = contents.parent()?;
    (bundle.extension()? == "app").then(|| bundle.to_path_buf())
}

/// Whether `cargo install` put `exe` in the `bin` folder of its install root,
/// where Cargo keeps track of what it installed.
fn cargo_installed(exe: &Path) -> bool {
    exe.parent()
        .filter(|bin| bin.ends_with("bin"))
        .and_then(Path::parent)
        .is_some_and(|root| root.join(".crates2.json").is_file() || root.join(".crates.toml").is_file())
}

/// Whether `exe` is a build in a Cargo target folder, `target/release/weft`
/// next to a `Cargo.toml`.
fn in_cargo_target(exe: &Path) -> bool {
    exe.ancestors()
        .filter(|dir| dir.file_name().is_some_and(|name| name == "target"))
        .any(|target| target.with_file_name("Cargo.toml").is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_bundles() {
        let exe = Path::new("/Applications/Weft.app/Contents/MacOS/weft");
        assert_eq!(
            detect("macos", exe, None),
            Channel::MacApp("/Applications/Weft.app".into())
        );
        // Run from the bundle in a checkout, it still updates like a bundle.
        let exe = Path::new("/src/weft/target/dist/Weft.app/Contents/MacOS/weft");
        assert_eq!(
            detect("macos", exe, None),
            Channel::MacApp("/src/weft/target/dist/Weft.app".into())
        );
        assert_eq!(
            detect("macos", Path::new("/Users/me/.cargo/bin/weft"), None),
            Channel::Elsewhere(NOT_A_RELEASE)
        );
        assert_eq!(app_bundle(Path::new("/opt/Contents/MacOS/weft")), None);
    }

    #[test]
    fn linux_installs() {
        let image = PathBuf::from("/home/me/Weft-0.3.1-linux-x86_64.AppImage");
        let mounted = Path::new("/tmp/.mount_WeftAb12/usr/bin/weft");
        assert_eq!(detect("linux", mounted, Some(image.clone())), Channel::AppImage(image));
        assert_eq!(
            detect("linux", Path::new("/usr/bin/weft"), None),
            Channel::Elsewhere(PACKAGE_MANAGER)
        );
        assert_eq!(
            detect("linux", Path::new("/nix/store/abc-weft/bin/weft"), None),
            Channel::Elsewhere(PACKAGE_MANAGER)
        );
        let tarball = Path::new("/home/me/weft-0.3.1-linux-x86_64/bin/weft");
        assert_eq!(
            detect("linux", tarball, None),
            Channel::Executable(tarball.to_path_buf())
        );
    }

    #[test]
    fn windows_installs() {
        let dir = std::env::temp_dir().join(format!("weft-channel-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("weft.exe");
        assert_eq!(detect("windows", &exe, None), Channel::Executable(exe.clone()));
        std::fs::write(dir.join("unins000.exe"), b"").unwrap();
        assert_eq!(detect("windows", &exe, None), Channel::WindowsInstaller);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cargo_builds_are_development() {
        let root = std::env::temp_dir().join(format!("weft-channel-cargo-{}", std::process::id()));
        let exe = root.join("target/release/weft");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        assert_eq!(detect("linux", &exe, None), Channel::Executable(exe.clone()));
        std::fs::write(root.join("Cargo.toml"), b"").unwrap();
        assert_eq!(detect("linux", &exe, None), Channel::Elsewhere(DEVELOPMENT));
        assert_eq!(detect("windows", &exe, None), Channel::Elsewhere(DEVELOPMENT));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn cargo_installs_update_with_cargo() {
        let root = std::env::temp_dir().join(format!("weft-channel-install-{}", std::process::id()));
        let exe = root.join("bin/weft");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        // The tarball has a bin folder too, but no Cargo bookkeeping.
        assert_eq!(detect("linux", &exe, None), Channel::Executable(exe.clone()));
        std::fs::write(root.join(".crates2.json"), b"{}").unwrap();
        assert_eq!(detect("linux", &exe, None), Channel::Elsewhere(CARGO_INSTALL));
        assert_eq!(detect("windows", &exe, None), Channel::Elsewhere(CARGO_INSTALL));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
