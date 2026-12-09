//! Finding the latest release on GitHub and downloading its files. All of
//! it blocks, so it runs on a background thread.

use std::fs::File;
use std::io::{self, Read as _};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context as _, bail};
use self_update::backends::github;
use self_update::http::header::ACCEPT;
use sha2::{Digest as _, Sha256};

use super::channel::Channel;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const OWNER: &str = "lukad";
const REPO: &str = "weft";
/// No release file comes close. A download that grows past this is not one.
const MAX_DOWNLOAD: u64 = 512 * 1024 * 1024;

/// A release newer than the running Weft.
#[derive(Clone, Debug)]
pub struct Release {
    pub version: String,
    /// The release's page, with its notes and every file.
    pub page: String,
    /// The file this copy of Weft updates from. None when the release has
    /// none for this platform, so the update can only be downloaded by hand.
    pub asset: Option<Asset>,
}

#[derive(Clone, Debug)]
pub struct Asset {
    pub name: String,
    url: String,
    sha256: Option<String>,
    /// The release's `SHA256SUMS`, for an asset GitHub gives no digest for.
    sums_url: Option<String>,
}

/// The latest release when it is newer than this Weft. Prereleases are
/// never offered.
pub fn newer(channel: &Channel) -> anyhow::Result<Option<Release>> {
    let releases = github::Update::configure()
        .repo_owner(OWNER)
        .repo_name(REPO)
        .bin_name("weft")
        .current_version(VERSION)
        .build()?
        .get_latest_release()?;
    let Some(latest) = releases.latest() else {
        return Ok(None);
    };
    if !self_update::version::bump_is_greater(VERSION, latest.version())? {
        return Ok(None);
    }
    let version = latest.version().to_string();
    let assets = latest.assets();
    let sums_url = assets
        .iter()
        .find(|a| a.name() == "SHA256SUMS")
        .map(|a| a.download_url().to_string());
    let asset = asset_name(channel, &version).and_then(|name| {
        let found = assets.iter().find(|a| a.name() == name)?;
        Some(Asset {
            name,
            url: found.download_url().to_string(),
            sha256: found
                .digest()
                .and_then(|d| d.strip_prefix("sha256:"))
                .map(str::to_string),
            sums_url: sums_url.clone(),
        })
    });
    let page = latest
        .release_notes_url()
        .map(str::to_string)
        .unwrap_or_else(|| format!("https://github.com/{OWNER}/{REPO}/releases/tag/v{version}"));
    Ok(Some(Release { version, page, asset }))
}

/// The release file `channel` updates from, as the packaging scripts name
/// it. None for a platform the releases have no file for.
pub fn asset_name(channel: &Channel, version: &str) -> Option<String> {
    asset_name_for(channel, version, std::env::consts::ARCH)
}

fn asset_name_for(channel: &Channel, version: &str, arch: &str) -> Option<String> {
    Some(match (channel, arch) {
        (Channel::MacApp(_), "aarch64") => format!("Weft-{version}-macos-arm64.dmg"),
        (Channel::WindowsInstaller, "x86_64") => format!("Weft-{version}-windows-x64-setup.exe"),
        (Channel::Executable(_), "x86_64") if cfg!(windows) => {
            format!("Weft-{version}-windows-x64-portable.zip")
        }
        (Channel::Executable(_), "x86_64") => format!("weft-{version}-linux-x86_64.tar.gz"),
        (Channel::AppImage(_), "x86_64") => format!("Weft-{version}-linux-x86_64.AppImage"),
        _ => return None,
    })
}

/// Downloads `asset` to `dest` and checks it against the digest GitHub
/// computed for it, or the release's `SHA256SUMS`. `progress` hears the
/// bytes so far and the total, when the server says it.
pub fn download(
    asset: &Asset,
    dest: &Path,
    progress: impl Fn(u64, Option<u64>) + Send + Sync + 'static,
) -> anyhow::Result<()> {
    let expected = match (&asset.sha256, &asset.sums_url) {
        (Some(sha), _) => sha.clone(),
        (None, Some(url)) => {
            let mut sums = Vec::new();
            fetch(url, Duration::from_secs(60)).download_to(&mut sums)?;
            sum_for(&String::from_utf8_lossy(&sums), &asset.name)
                .with_context(|| format!("SHA256SUMS lists no {}", asset.name))?
        }
        (None, None) => bail!("the release gives no checksum for {}", asset.name),
    };
    let file = File::create(dest).with_context(|| format!("could not create {}", dest.display()))?;
    fetch(&asset.url, Duration::from_secs(30 * 60))
        .max_download_size(MAX_DOWNLOAD)
        .progress_callback(progress)
        .download_to(&file)?;
    drop(file);
    let actual = sha256_file(dest)?;
    if !actual.eq_ignore_ascii_case(expected.trim()) {
        bail!(
            "the download of {} is damaged (its checksum does not match)",
            asset.name
        );
    }
    Ok(())
}

/// A download of `url`, given up after `timeout` in all.
fn fetch(url: &str, timeout: Duration) -> self_update::Download {
    let mut download = self_update::Download::from_url(url);
    download
        .request_header(ACCEPT, "application/octet-stream")
        .timeout(timeout);
    download
}

/// The digest for `name` in a `SHA256SUMS` file as `sha256sum` writes it.
fn sum_for(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let (sum, file) = line.split_once(char::is_whitespace)?;
        let file = file.trim_start().trim_start_matches('*');
        (file == name).then(|| sum.to_string())
    })
}

fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0; 1 << 16];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asset_names_match_the_packaging() {
        let mac = Channel::MacApp("/Applications/Weft.app".into());
        assert_eq!(
            asset_name_for(&mac, "0.4.0", "aarch64").as_deref(),
            Some("Weft-0.4.0-macos-arm64.dmg")
        );
        assert_eq!(asset_name_for(&mac, "0.4.0", "x86_64"), None);
        assert_eq!(
            asset_name_for(&Channel::WindowsInstaller, "0.4.0", "x86_64").as_deref(),
            Some("Weft-0.4.0-windows-x64-setup.exe")
        );
        assert_eq!(
            asset_name_for(&Channel::AppImage("/a".into()), "0.4.0", "x86_64").as_deref(),
            Some("Weft-0.4.0-linux-x86_64.AppImage")
        );
        assert_eq!(
            asset_name_for(&Channel::AppImage("/a".into()), "0.4.0", "aarch64"),
            None
        );
        assert_eq!(asset_name_for(&Channel::Elsewhere("x"), "0.4.0", "x86_64"), None);
    }

    #[test]
    fn sums_files() {
        let sums = "31b2fd87  Weft-0.3.1-linux-x86_64.AppImage\n\
                    e8a2a61d *weft-0.3.1-linux-x86_64.tar.gz\n";
        assert_eq!(
            sum_for(sums, "Weft-0.3.1-linux-x86_64.AppImage").as_deref(),
            Some("31b2fd87")
        );
        assert_eq!(
            sum_for(sums, "weft-0.3.1-linux-x86_64.tar.gz").as_deref(),
            Some("e8a2a61d")
        );
        assert_eq!(sum_for(sums, "Weft-0.3.1-macos-arm64.dmg"), None);
    }

    #[test]
    fn file_digests() {
        let path = std::env::temp_dir().join(format!("weft-sha-{}", std::process::id()));
        std::fs::write(&path, b"hello").unwrap();
        assert_eq!(
            sha256_file(&path).unwrap(),
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
        std::fs::remove_file(&path).unwrap();
    }
}
