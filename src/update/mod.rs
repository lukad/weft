//! Updates: finding a newer release on GitHub, downloading it and putting
//! it in place the way this copy of Weft was installed (see `channel`).
//! Weft looks once a day unless the setting is off, and always asks before
//! it installs anything.

mod channel;
mod install;
mod release;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui_kit::component::button::Button;
use gpui_kit::component::link::Link;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::progress::Progress as ProgressBar;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, WindowExt as _, v_flex};
use gpui_kit::*;

pub use channel::Channel;
#[cfg(target_os = "macos")]
pub(crate) use channel::app_bundle;
use install::Next;
use release::{Release, VERSION};

use crate::actions::CheckForUpdates;
use crate::settings::Store;

/// Automatic checks are at least this far apart.
const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
/// How often a running Weft sees whether a check is due.
const CHECK_TICK: Duration = Duration::from_secs(60 * 60);
/// The first check after launch waits this long, so it is not in the way of
/// opening a file.
const FIRST_CHECK_DELAY: Duration = Duration::from_secs(10);

/// Every update toast has this id, so a new one replaces the last.
struct UpdateToast;

pub struct Updater {
    channel: Channel,
    /// The main window, which shows the toasts.
    window: AnyWindowHandle,
    phase: Phase,
}

enum Phase {
    Idle,
    Checking { manual: bool },
    Installing { version: String, progress: Arc<Progress> },
}

/// How far an install has come, written by the background thread.
#[derive(Default)]
struct Progress {
    received: AtomicU64,
    /// The download's size, 0 while it is not known.
    total: AtomicU64,
    /// Set once the download is done and the update is being put in place.
    installing: AtomicBool,
}

struct UpdaterHandle(Entity<Updater>);

impl Global for UpdaterHandle {}

/// Starts the updater once the main window is open.
pub fn init(window: AnyWindowHandle, cx: &mut App) {
    let channel = Channel::current().clone();
    let checks = channel.checks();
    let updater = cx.new(|_| Updater {
        channel,
        window,
        phase: Phase::Idle,
    });
    cx.set_global(UpdaterHandle(updater.clone()));
    cx.on_action(move |_: &CheckForUpdates, cx| updater.update(cx, |u, cx| u.check(true, cx)));
    if checks {
        cx.spawn(async move |cx| {
            cx.background_executor().timer(FIRST_CHECK_DELAY).await;
            loop {
                cx.update(|cx| {
                    if check_due(cx)
                        && let Some(updater) = cx.try_global::<UpdaterHandle>().map(|h| h.0.clone())
                    {
                        updater.update(cx, |u, cx| u.check(false, cx));
                    }
                });
                cx.background_executor().timer(CHECK_TICK).await;
            }
        })
        .detach();
    }
}

/// Whether an automatic check is on and the last one is a day old.
fn check_due(cx: &App) -> bool {
    let store = Store::global(cx);
    let last = store.state.last_update_check.unwrap_or(0);
    store.settings.check_for_updates && now().saturating_sub(last) >= CHECK_INTERVAL.as_secs()
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Where downloads and unpacked files go, emptied first.
fn work_dir() -> anyhow::Result<PathBuf> {
    let dir = std::env::temp_dir().join("weft-update");
    if dir.exists() {
        std::fs::remove_dir_all(&dir)?;
    }
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

impl Updater {
    /// Looks for a newer release. A manual check says what it found, an
    /// automatic one only speaks up when there is an update.
    fn check(&mut self, manual: bool, cx: &mut Context<Self>) {
        if let Channel::Elsewhere(text) = self.channel {
            if manual {
                self.toast(Notification::info(text), cx);
            }
            return;
        }
        match &mut self.phase {
            Phase::Idle => {}
            // Already looking: say what it finds.
            Phase::Checking { manual: m } => {
                *m |= manual;
                return;
            }
            Phase::Installing { .. } => {
                if manual {
                    self.show_progress(cx);
                }
                return;
            }
        }
        self.phase = Phase::Checking { manual };
        if manual {
            self.toast(Notification::info("Checking for updates...").autohide(false), cx);
        }
        let channel = self.channel.clone();
        let found = cx.background_spawn(async move { release::newer(&channel) });
        cx.spawn(async move |this, cx| {
            let found = found.await;
            this.update(cx, |this, cx| this.checked(found, cx)).ok();
        })
        .detach();
    }

    fn checked(&mut self, found: anyhow::Result<Option<Release>>, cx: &mut Context<Self>) {
        let manual = matches!(self.phase, Phase::Checking { manual: true });
        self.phase = Phase::Idle;
        match found {
            Ok(found) => {
                Store::update_state(cx, |s| s.last_update_check = Some(now()));
                match found {
                    Some(release) => self.offer(release, cx),
                    None if manual => self.toast(
                        Notification::success(format!("Weft {VERSION} is the latest version.")).autohide(true),
                        cx,
                    ),
                    None => {}
                }
            }
            Err(e) => {
                log::warn!("could not check for updates: {e:#}");
                if manual {
                    self.toast(
                        Notification::error(format!("Could not check for updates. {}", sentence(&e))).autohide(false),
                        cx,
                    );
                }
            }
        }
    }

    /// Offers `release`, with a button that installs it, or downloads it when
    /// this copy can't install it itself.
    fn offer(&mut self, release: Release, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let page = release.page.clone();
        let note = Notification::new()
            .title(format!("Weft {} is available", release.version))
            .message(format!("You have {VERSION}."))
            .content(move |_, _, _| {
                let page = page.clone();
                Link::new("update-notes")
                    .href(page)
                    .text_sm()
                    .child("What's new")
                    .into_any_element()
            })
            .action(move |_, _, cx| {
                let note = cx.entity().downgrade();
                let (this, release) = (this.clone(), release.clone());
                let label = if release.asset.is_some() {
                    "Install and Restart"
                } else {
                    "Download"
                };
                Button::new("update")
                    .small()
                    .label(label)
                    .on_click(move |_, window, cx| {
                        if release.asset.is_some() {
                            this.update(cx, |u, cx| u.install(release.clone(), cx)).ok();
                        } else {
                            cx.open_url(&release.page);
                            note.update(cx, |n, cx| n.dismiss(window, cx)).ok();
                        }
                    })
            });
        self.toast(note, cx);
    }

    /// Downloads and installs `release`, then restarts Weft.
    fn install(&mut self, release: Release, cx: &mut Context<Self>) {
        let Some(asset) = release.asset.clone() else { return };
        if !matches!(self.phase, Phase::Idle) {
            return;
        }
        let progress = Arc::new(Progress::default());
        self.phase = Phase::Installing {
            version: release.version.clone(),
            progress: progress.clone(),
        };
        self.show_progress(cx);

        let channel = self.channel.clone();
        let version = release.version.clone();
        let task = cx.background_spawn(async move {
            install::check_writable(&channel)?;
            let work = work_dir()?;
            let done = (|| {
                let download = work.join(&asset.name);
                let seen = progress.clone();
                release::download(&asset, &download, move |received, total| {
                    seen.received.store(received, Ordering::Relaxed);
                    seen.total.store(total.unwrap_or(0), Ordering::Relaxed);
                })?;
                progress.installing.store(true, Ordering::Relaxed);
                let unpacked = work.join("unpacked");
                std::fs::create_dir_all(&unpacked)?;
                install::install(&channel, &version, &download, &unpacked)
            })();
            // The Windows installer still runs from the work dir, so it stays
            // until the next update empties it.
            if !matches!(done, Ok(Next::Quit)) {
                std::fs::remove_dir_all(&work).ok();
            }
            done
        });
        cx.spawn(async move |this, cx| {
            let done = task.await;
            this.update(cx, |this, cx| this.installed(release, done, cx)).ok();
        })
        .detach();
        // Redraws the progress bar while the install runs.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(100)).await;
                let running = this
                    .update(cx, |this, cx| {
                        cx.notify();
                        matches!(this.phase, Phase::Installing { .. })
                    })
                    .unwrap_or(false);
                if !running {
                    break;
                }
            }
        })
        .detach();
    }

    fn installed(&mut self, release: Release, done: anyhow::Result<Next>, cx: &mut Context<Self>) {
        match done {
            Ok(Next::Restart(path)) => {
                log::info!("updated to Weft {}, restarting {}", release.version, path.display());
                if let Err(e) = restart(path, cx) {
                    log::error!("could not restart Weft: {e}");
                    self.phase = Phase::Idle;
                    let note = Notification::success(format!(
                        "Weft {} is installed. Quit Weft and open it again to use it.",
                        release.version
                    ))
                    .autohide(false);
                    self.toast(note, cx);
                }
            }
            Ok(Next::Quit) => {
                log::info!("the installer updates Weft to {}", release.version);
                cx.quit();
            }
            Err(e) => {
                log::error!("could not update to Weft {}: {e:#}", release.version);
                self.phase = Phase::Idle;
                let page = release.page.clone();
                let note = Notification::error(format!(
                    "Could not update to Weft {}. {}",
                    release.version,
                    sentence(&e)
                ))
                .autohide(false)
                .action(move |_, _, cx| {
                    let note = cx.entity().downgrade();
                    let page = page.clone();
                    Button::new("update-download")
                        .small()
                        .label("Download")
                        .on_click(move |_, window, cx| {
                            cx.open_url(&page);
                            note.update(cx, |n, cx| n.dismiss(window, cx)).ok();
                        })
                });
                self.toast(note, cx);
            }
        }
    }

    /// Shows the install's progress, drawn by this entity.
    fn show_progress(&mut self, cx: &mut Context<Self>) {
        let Phase::Installing { version, .. } = &self.phase else {
            return;
        };
        let this = cx.entity();
        let note = Notification::new()
            .title(format!("Updating to Weft {version}"))
            .content(move |_, _, _| this.clone().into_any_element())
            .autohide(false);
        self.toast(note, cx);
    }

    /// Shows `note` in the main window, in place of the last update toast.
    fn toast(&self, note: Notification, cx: &mut App) {
        let note = note.id::<UpdateToast>();
        let window = self.window;
        // Deferred: a button in a toast or a menu item calls in here while
        // the window is busy dispatching it, and updating it now would fail.
        cx.defer(move |cx| {
            if let Err(e) = window.update(cx, |_, window, cx| window.push_notification(note, cx)) {
                log::warn!("could not show an update toast: {e:#}");
            }
        });
    }
}

impl Render for Updater {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Phase::Installing { progress, .. } = &self.phase else {
            return div();
        };
        let received = progress.received.load(Ordering::Relaxed);
        let total = progress.total.load(Ordering::Relaxed);
        let (bar, text) = if progress.installing.load(Ordering::Relaxed) {
            (
                ProgressBar::new("update-progress").loading(true),
                "Installing...".to_string(),
            )
        } else if total > 0 {
            (
                ProgressBar::new("update-progress").value(received as f32 * 100.0 / total as f32),
                format!("Downloading, {} of {}", megabytes(received), megabytes(total)),
            )
        } else {
            (
                ProgressBar::new("update-progress").loading(true),
                format!("Downloading, {}", megabytes(received)),
            )
        };
        div().child(
            v_flex()
                .gap_1()
                .mt_1()
                .child(bar)
                .child(div().text_xs().text_color(cx.theme().muted_foreground).child(text)),
        )
    }
}

/// Quits and starts the Weft at `path` once this one is gone.
#[cfg(target_os = "macos")]
fn restart(path: PathBuf, cx: &mut App) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt as _;
    use std::process::{Command, Stdio};
    // gpui's restart opens the bundle without -n, which brings another
    // running Weft forward instead of starting the new one.
    let script = r#"while kill -0 "$0" 2>/dev/null; do sleep 0.1; done; exec /usr/bin/open -n "$1""#;
    Command::new("/bin/sh")
        .arg("-c")
        .arg(script)
        .arg(std::process::id().to_string())
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    cx.quit();
    Ok(())
}

/// Quits and starts the Weft at `path` once this one is gone.
#[cfg(not(target_os = "macos"))]
fn restart(path: PathBuf, cx: &mut App) -> std::io::Result<()> {
    cx.set_restart_path(path);
    cx.restart();
    Ok(())
}

fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_000_000.0)
}

/// An error as the end of a sentence in a toast: capitalized, with a full
/// stop.
fn sentence(e: &anyhow::Error) -> String {
    let text = format!("{e:#}");
    let mut chars = text.chars();
    let mut out: String = match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => return String::new(),
    };
    if !out.ends_with('.') {
        out.push('.');
    }
    out
}
