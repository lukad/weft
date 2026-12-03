//! Desktop integration for the AppImage.
//!
//! Wayland compositors find a window's icon through the desktop entry named
//! after its app id, `tech.fnord.weft.desktop`. An AppImage is never
//! installed, so there is no such entry and the window gets a generic icon.
//! When Weft runs from an AppImage it writes that entry, and the icons it
//! points at, into the user's data dir. That also puts Weft in the app menu.
//! The entry follows the AppImage when it moves, and `TryExec` hides it from
//! menus once the AppImage is gone.

use std::fs;
use std::io;
use std::path::Path;

const APP_ID: &str = "tech.fnord.weft";
/// Marks entries we wrote, so one the user installed is never replaced.
const MARKER: &str = "X-Weft-AppImage=true";
const SIZES: [u32; 8] = [16, 24, 32, 48, 64, 128, 256, 512];
/// The entry the packages install. Ours is this with `Exec` and `Icon`
/// pointing into the AppImage and the user's data dir.
const PACKAGED_ENTRY: &str = include_str!("../packaging/linux/tech.fnord.weft.desktop");

/// Installs the desktop entry when running from an AppImage. Runs before
/// the window opens, so the compositor finds the entry when it maps the
/// window. Writes a handful of small files, and only when they changed.
pub fn integrate() {
    // The AppImage runtime sets both: where the image lives and where it
    // is mounted.
    let (Some(appimage), Some(appdir)) = (std::env::var_os("APPIMAGE"), std::env::var_os("APPDIR")) else {
        return;
    };
    // Programs started from an AppImage inherit both, so check that it is
    // ours: this executable lives inside the mount.
    let (Ok(exe), Ok(appdir)) = (std::env::current_exe(), fs::canonicalize(&appdir)) else {
        return;
    };
    let Some(data) = dirs::data_dir() else { return };
    if let Err(e) = install(Path::new(&appimage), &appdir, &exe, &data) {
        log::warn!("could not install the desktop entry: {e}");
    }
}

fn install(appimage: &Path, appdir: &Path, exe: &Path, data: &Path) -> io::Result<()> {
    if !exe.starts_with(appdir) {
        return Ok(());
    }
    let entry_path = data.join("applications").join(format!("{APP_ID}.desktop"));
    if let Ok(existing) = fs::read_to_string(&entry_path)
        && !existing.lines().any(|line| line.trim() == MARKER)
    {
        return Ok(());
    }

    let icons = data.join("icons/hicolor");
    let icon = icons.join(format!("256x256/apps/{APP_ID}.png"));
    // Desktop entries are UTF-8, so a path that is not can't be named.
    let (Some(appimage), Some(icon)) = (appimage.to_str(), icon.to_str()) else {
        return Ok(());
    };

    for size in SIZES {
        let rel = format!("{size}x{size}/apps/{APP_ID}.png");
        let from = appdir.join("usr/share/icons/hicolor").join(&rel);
        if let Ok(bytes) = fs::read(&from) {
            write_if_changed(&icons.join(&rel), &bytes)?;
        }
    }
    write_if_changed(&entry_path, desktop_entry(appimage, icon).as_bytes())
}

/// The packaged entry, launching the AppImage. It names the icon by
/// absolute path: a compositor that is already running may hold a stale
/// view of the icon theme, but it reads a file.
fn desktop_entry(appimage: &str, icon: &str) -> String {
    let mut out = String::with_capacity(PACKAGED_ENTRY.len() + 2 * appimage.len() + icon.len() + 64);
    let mut main_group = false;
    for line in PACKAGED_ENTRY.lines() {
        if line.starts_with('[') {
            main_group = line == "[Desktop Entry]";
        }
        if main_group && line.starts_with("Exec=") {
            out.push_str(&format!("TryExec={}\n", escape_string(appimage)));
            out.push_str(&format!("Exec={} %f\n", escape_string(&quote_arg(appimage))));
        } else if main_group && line.starts_with("Icon=") {
            out.push_str(&format!("Icon={}\n", escape_string(icon)));
        } else {
            out.push_str(line);
            out.push('\n');
            if line == "[Desktop Entry]" {
                out.push_str(MARKER);
                out.push('\n');
            }
        }
    }
    out
}

/// Quotes a program path for `Exec`, per the Desktop Entry spec. A `%`
/// starts a field code there, so a literal one is doubled.
fn quote_arg(arg: &str) -> String {
    let mut out = String::from("\"");
    for c in arg.chars() {
        match c {
            '"' | '`' | '$' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '%' => out.push_str("%%"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Escapes a value of type string. `Exec` goes through this after quoting.
fn escape_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out
}

fn write_if_changed(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if fs::read(path).is_ok_and(|old| old == bytes) {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    // Through a temporary file, so no one reads half an entry.
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exec_quotes_and_escapes() {
        assert_eq!(quote_arg("/a b/Weft.AppImage"), "\"/a b/Weft.AppImage\"");
        assert_eq!(quote_arg("/x$y\\z"), "\"/x\\$y\\\\z\"");
        assert_eq!(quote_arg("/100%/W"), "\"/100%%/W\"");
        assert_eq!(escape_string(&quote_arg("/x\\z")), "\"/x\\\\\\\\z\"");
    }

    #[test]
    fn installs_and_follows_the_appimage() {
        let root = std::env::temp_dir().join(format!("weft-appimage-test-{}", std::process::id()));
        let appdir = root.join("mnt");
        let data = root.join("data");
        let png = appdir.join(format!("usr/share/icons/hicolor/256x256/apps/{APP_ID}.png"));
        fs::create_dir_all(png.parent().unwrap()).unwrap();
        fs::write(&png, b"png").unwrap();
        let exe = appdir.join("usr/bin/weft");

        // Another AppImage's environment, inherited by a Weft from elsewhere.
        install(
            Path::new("/opt/Other.AppImage"),
            &appdir,
            Path::new("/usr/bin/weft"),
            &data,
        )
        .unwrap();
        assert!(!data.exists());

        install(Path::new("/opt/Weft.AppImage"), &appdir, &exe, &data).unwrap();
        let entry_path = data.join(format!("applications/{APP_ID}.desktop"));
        let entry = fs::read_to_string(&entry_path).unwrap();
        assert!(entry.contains("Exec=\"/opt/Weft.AppImage\" %f\n"));
        let icon = data.join(format!("icons/hicolor/256x256/apps/{APP_ID}.png"));
        assert!(entry.contains(&format!("Icon={}\n", icon.display())));
        assert_eq!(fs::read(&icon).unwrap(), b"png");
        // The rest comes from the packaged entry.
        assert!(entry.starts_with(&format!("[Desktop Entry]\n{MARKER}\n")));
        assert!(entry.contains("TryExec=/opt/Weft.AppImage\n"));
        assert!(entry.contains("Name=Weft\n"));
        assert!(entry.contains(&format!("StartupWMClass={APP_ID}\n")));
        assert_eq!(entry.matches("Exec=").count(), 2);
        assert_eq!(entry.matches("Icon=").count(), 1);

        install(Path::new("/home/me/Weft.AppImage"), &appdir, &exe, &data).unwrap();
        assert!(
            fs::read_to_string(&entry_path)
                .unwrap()
                .contains("Exec=\"/home/me/Weft.AppImage\" %f\n")
        );

        // An entry the user installed stays.
        fs::write(&entry_path, "[Desktop Entry]\nExec=weft\n").unwrap();
        install(Path::new("/opt/Weft.AppImage"), &appdir, &exe, &data).unwrap();
        assert_eq!(fs::read_to_string(&entry_path).unwrap(), "[Desktop Entry]\nExec=weft\n");

        fs::remove_dir_all(&root).unwrap();
    }
}
