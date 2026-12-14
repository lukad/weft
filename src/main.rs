//! Weft, a fast and friendly waveform viewer.

// No console window next to the app in Windows release builds.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

// The `Action` derive refers to `gpui::...` paths.
extern crate gpui_kit as gpui;

mod about;
mod actions;
#[cfg(target_os = "linux")]
mod appimage;
mod assets;
#[cfg(target_os = "macos")]
mod command_line;
mod control;
mod document;
mod help;
mod history;
mod layout;
mod menus;
mod outline;
mod preferences;
mod settings;
mod shell_path;
mod theme;
mod ui;
mod update;
mod watch;
mod workspace;

use std::path::PathBuf;

use clap::Parser as _;
use futures::StreamExt as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme as _, TitleBar, WindowExt as _};
use gpui_kit::*;

use crate::control::cli::{self, Plan};
use crate::settings::Store;
use crate::workspace::Workspace;

fn main() {
    console::attach();
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    // Commands for a running window end here. So does opening a file when
    // a window is already running, and a start from a terminal, which runs
    // Weft in a process of its own.
    let (files, focus): (Vec<PathBuf>, bool) = match cli::plan(cli::Args::parse()) {
        Plan::Exit(code) => std::process::exit(code),
        Plan::App { file, view, focus } => (file.into_iter().chain(view).collect(), focus),
    };
    console::release();
    #[cfg(target_os = "linux")]
    appimage::integrate();
    shell_path::read();
    let store = Store::load();
    // Before anything opens, so no load of ours is between copy and parse.
    // Only a Weft that was killed during a load leaves anything here.
    if let Some(paths) = &store.paths {
        weft_core::source::remove_stale_snapshots(&paths.snapshots);
        // Off the main thread, as it reads every remembered view.
        let views = paths.views.clone();
        std::thread::spawn(move || {
            let removed = weft_core::view_file::forget_views_of_missing_files(&views, std::time::SystemTime::now());
            if removed > 0 {
                log::info!("forgot {removed} remembered views of waveforms that are gone");
            }
        });
    }

    // Finder hands files over before the app context exists, so they travel
    // through a channel.
    let (url_tx, mut url_rx) = futures::channel::mpsc::unbounded::<Vec<String>>();
    let (control_tx, mut control_rx) = control::channel();
    let app = gpui_kit::application().with_assets(assets::Assets);
    app.on_open_urls(move |urls| {
        url_tx.unbounded_send(urls).ok();
    });
    app.run(move |cx| {
        gpui_kit::init(cx);
        cx.set_global(store);
        actions::bind_keys(cx);
        menus::set(cx);

        let mut options = TitleBar::window_options();
        options.window_min_size = Some(size(px(760.), px(440.)));
        options.window_bounds = Some(WindowBounds::Windowed(initial_bounds(cx)));
        options.app_id = Some("tech.fnord.weft".into());
        // Started by a build with --no-focus, it opens behind the window in use.
        options.focus = focus;

        cx.on_action(|_: &actions::Quit, cx| cx.quit());
        cx.on_action(|_: &actions::Hide, cx| cx.hide());
        cx.on_action(|_: &actions::HideOthers, cx| cx.hide_other_apps());
        cx.on_action(|_: &actions::ShowAll, cx| cx.unhide_other_apps());
        cx.on_action(|_: &actions::ShowControls, cx| help::open(cx));
        cx.on_action(|_: &actions::About, cx| about::open(cx));
        cx.on_action(|_: &actions::OpenPreferences, cx| preferences::open(cx));
        // The workspace handles it with its window's appearance, and this is
        // for a menu click with no window. The workspace observes the store
        // and applies the new theme.
        cx.on_action(|_: &actions::ToggleTheme, cx| {
            let next = theme::toggled(cx.theme().mode.is_dark(), cx.window_appearance());
            Store::update_settings(cx, |s| s.theme = next);
        });

        // The window opens asynchronously, and the rest needs it.
        let opening = gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| Workspace::new(window, cx)));
        cx.spawn(async move |cx| {
            let (window, workspace) = match opening.await {
                Ok(opened) => opened,
                Err(e) => {
                    log::error!("could not open the window: {e:#}");
                    cx.update(|cx| cx.quit());
                    return;
                }
            };
            cx.update(|cx| {
                let mut server = start_control(workspace.read(cx).instance(), control_tx);
                update::init(window, cx);
                #[cfg(target_os = "macos")]
                command_line::init(window, cx);

                // Every way out ends here: the menu, the Dock, logging out and
                // closing the main window. So the session is saved in one place.
                {
                    let workspace = workspace.clone();
                    cx.on_app_quit(move |cx| {
                        save_session(&workspace, cx);
                        // Unregisters, so no one sends commands to a closed window.
                        server.take();
                        // Filters and decoder programs, which may outlive Weft.
                        weft_core::filter::stop_all_programs();
                        // A load cut off by the quit cannot remove its own snapshot.
                        if let Some(paths) = &Store::global(cx).paths {
                            weft_core::source::close_snapshots(&paths.snapshots);
                        }
                        async {}
                    })
                    .detach();
                }
                // Weft has one main window. Closing it ends the app, even while
                // the Settings window is still open.
                let main_window = window.window_id();
                cx.on_window_closed(move |cx, closed| {
                    if closed == main_window || cx.windows().is_empty() {
                        cx.quit();
                    }
                })
                .detach();

                window
                    .update(cx, |_, window, cx| {
                        theme::apply(Store::settings(cx).theme, window, cx);
                        workspace.read(cx).focus_handle(cx).focus(window, cx);
                        if let Some(error) = Store::global(cx).load_error.clone() {
                            window.push_notification(Notification::warning(error), cx);
                        }
                        workspace.update(cx, |w, cx| w.open_paths(&files, window, cx));
                    })
                    .ok();

                {
                    let workspace = workspace.clone();
                    cx.spawn(async move |cx| {
                        while let Some(request) = control_rx.next().await {
                            let workspace = workspace.clone();
                            window
                                .update(cx, |_, window, cx| {
                                    workspace.update(cx, |w, cx| w.handle_control(request, window, cx));
                                })
                                .ok();
                        }
                    })
                    .detach();
                }

                cx.spawn(async move |cx| {
                    while let Some(urls) = url_rx.next().await {
                        // A waveform and a view handed over together open as one.
                        let paths: Vec<PathBuf> = urls.iter().filter_map(|u| file_url_to_path(u)).collect();
                        window
                            .update(cx, |_, window, cx| {
                                workspace.update(cx, |w, cx| w.open_paths(&paths, window, cx));
                            })
                            .ok();
                    }
                })
                .detach();

                if focus {
                    cx.activate(true);
                }
            });
        })
        .detach();
    });
}

/// Release builds on Windows have no console of their own. Commands borrow
/// the one of the terminal they run in, so their output shows. The app
/// gives it back, or closing that terminal would close Weft as well. Debug
/// builds have a console of their own and leave it alone.
#[cfg(windows)]
mod console {
    use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole, FreeConsole};

    pub fn attach() {
        if cfg!(debug_assertions) {
            return;
        }
        // Fails when there is no such terminal, which is fine.
        unsafe {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }

    pub fn release() {
        if cfg!(debug_assertions) {
            return;
        }
        unsafe {
            FreeConsole();
        }
    }
}

#[cfg(not(windows))]
mod console {
    pub fn attach() {}
    pub fn release() {}
}

/// The saved window frame when it is still on a connected display,
/// otherwise a centered default.
fn initial_bounds(cx: &App) -> Bounds<Pixels> {
    if let Some(g) = Store::global(cx).state.window {
        let saved = Bounds::new(point(px(g.x), px(g.y)), size(px(g.width), px(g.height)));
        let visible = cx.displays().iter().any(|d| d.bounds().contains(&saved.center()));
        if visible && g.width >= 400.0 && g.height >= 300.0 {
            return saved;
        }
    }
    Bounds::centered(None, size(px(1320.), px(820.)), cx)
}

/// Registers this window so other programs can find and control it.
fn start_control(
    instance: control::server::SharedInstance,
    tx: control::ControlSender,
) -> Option<control::server::Server> {
    let dir = control::instance_dir()?;
    let key = std::process::id().to_string();
    match control::server::Server::start(&dir, &key, instance, tx) {
        Ok(server) => Some(server),
        Err(e) => {
            log::warn!("remote control is off: {e}");
            None
        }
    }
}

fn save_session(workspace: &Entity<Workspace>, cx: &mut App) {
    workspace.read(cx).autosave_view(cx);
    // Window geometry is kept current by the workspace as the window moves.
    Store::global(cx).save_state();
}

/// `file:///a/b%20c.vcd` to `/a/b c.vcd`.
fn file_url_to_path(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://")?;
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Some(b) = std::str::from_utf8(&bytes[i + 1..i + 3])
                .ok()
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        {
            out.push(b);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Some(PathBuf::from(String::from_utf8(out).ok()?))
}

#[cfg(test)]
mod tests {
    // Not `super::*`: the gpui glob would shadow the builtin `#[test]`.
    use super::file_url_to_path;
    use std::path::PathBuf;

    #[test]
    fn file_urls_decode() {
        assert_eq!(
            file_url_to_path("file:///tmp/my%20sim/out.vcd"),
            Some(PathBuf::from("/tmp/my sim/out.vcd"))
        );
        assert_eq!(file_url_to_path("https://example.com"), None);
    }
}
