//! Embeds the Windows resources into `weft.exe`: the app icon and version info.
//! The manifest (per-monitor DPI awareness, common controls 6) comes from
//! gpui, whose resource library lands in every binary that links it. Other
//! platforms get the icon and version from their packages instead.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        windows::embed();
    }
}

#[cfg(windows)]
mod windows {
    use std::path::PathBuf;

    pub fn embed() {
        // `cargo xtask icons` renders the icon. Without it the exe still builds,
        // just with the default icon.
        println!("cargo:rerun-if-env-changed=WEFT_ICON");
        let icon = std::env::var_os("WEFT_ICON")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("target/icon/weft.ico"));
        println!("cargo:rerun-if-changed={}", icon.display());

        let mut res = winresource::WindowsResource::new();
        res.set("FileDescription", "Weft");
        res.set("ProductName", "Weft");
        res.set("OriginalFilename", "weft.exe");
        if icon.exists() {
            res.set_icon(&icon.to_string_lossy());
        } else {
            println!(
                "cargo:warning=no icon at {}, run `cargo xtask icons` first",
                icon.display()
            );
        }
        res.compile().expect("embedding the Windows resources");
    }
}

/// Building for Windows from another host: resources need the Windows SDK.
#[cfg(not(windows))]
mod windows {
    pub fn embed() {
        println!("cargo:warning=skipping Windows resources, they only build on Windows");
    }
}
