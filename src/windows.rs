//! The main windows. One Weft holds any number of them, each with its own
//! workspace and its own control registration, `PID-N`, so commands can
//! pick a window. Closing the last one quits, except on macOS, where Weft
//! stays in the menu bar and the Dock until it is quit.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use futures::StreamExt as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{TitleBar, WindowExt as _};
use gpui_kit::*;
use weft_core::control::{Command, Instance, PROTOCOL, Reply};
use weft_core::view_file;

use crate::control::server::{Server, SharedInstance, lock};
use crate::control::{self, ControlRequest, ControlSender};
use crate::settings::Store;
use crate::theme;
use crate::workspace::Workspace;

/// How far a new window sits from the one it opens over.
const CASCADE: f32 = 24.;

struct MainWindow {
    handle: AnyWindowHandle,
    workspace: Entity<Workspace>,
    /// What the window tells control clients. Read here rather than through
    /// the workspace, which may be busy.
    instance: SharedInstance,
    /// Unregisters when the window goes.
    _server: Option<Server>,
}

#[derive(Default)]
struct Windows {
    open: Vec<MainWindow>,
    /// The number the next window gets, from 1.
    next: u32,
    /// The registration of a Weft with no window, see
    /// [`weft_core::control::Instance::is_windowless`].
    windowless: Option<Server>,
}

impl Global for Windows {}

/// Hooks closing and quitting up for every window. Call once at startup.
pub fn init(cx: &mut App) {
    cx.set_global(Windows::default());
    cx.on_window_closed(|cx, closed| {
        let Some(at) = cx
            .global::<Windows>()
            .open
            .iter()
            .position(|w| w.handle.window_id() == closed)
        else {
            return;
        };
        let gone = cx.global_mut::<Windows>().open.remove(at);
        gone.workspace.read(cx).autosave_view(cx);
        Store::global(cx).save_state();
        if cx.global::<Windows>().open.is_empty() {
            if cfg!(target_os = "macos") {
                register_windowless(cx);
            } else {
                cx.quit();
            }
        }
    })
    .detach();
    // Every way out ends here: the menu, the Dock, logging out and closing
    // the last window off macOS. So the session is saved in one place.
    cx.on_app_quit(|cx| {
        let open = std::mem::take(&mut cx.global_mut::<Windows>().open);
        cx.global_mut::<Windows>().windowless = None;
        for w in &open {
            w.workspace.read(cx).autosave_view(cx);
        }
        Store::global(cx).save_state();
        // Unregisters, so no one sends commands to a closed window.
        drop(open);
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

/// A main window just opened, as control clients reach it.
pub struct Opened {
    control: ControlSender,
    instance: SharedInstance,
}

/// Opens a main window showing `files`, which may be none. With `focus` it
/// comes to the front. The task ends once it is open.
pub fn open(files: Vec<PathBuf>, focus: bool, cx: &mut App) -> Task<Option<Opened>> {
    // Spawned, so it runs once whatever called is done. A command that asks
    // for a window comes in while its own window is being updated, and that
    // window cannot be read until then.
    cx.spawn(async move |cx| {
        let opening = cx.update(|cx| {
            let mut options = TitleBar::window_options();
            options.window_min_size = Some(size(px(760.), px(440.)));
            options.window_bounds = Some(WindowBounds::Windowed(new_bounds(cx)));
            options.app_id = Some("tech.fnord.weft".into());
            // Started by a build with --no-focus, it opens behind the window in use.
            options.focus = focus;
            gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| Workspace::new(window, cx)))
        });
        let (window, workspace) = match opening.await {
            Ok(opened) => opened,
            Err(e) => {
                log::error!("could not open a window: {e:#}");
                // A Weft with no window at all would be stuck off macOS.
                cx.update(|cx| {
                    if cx.global::<Windows>().open.is_empty() && !cfg!(target_os = "macos") {
                        cx.quit();
                    }
                });
                return None;
            }
        };
        cx.update(|cx| {
            let number = {
                let windows = cx.global_mut::<Windows>();
                windows.next += 1;
                windows.next
            };
            let instance = workspace.read(cx).instance();
            lock(&instance).window = number;
            let (tx, mut rx) = control::channel();
            let server = register(instance.clone(), tx.clone(), number);
            cx.global_mut::<Windows>().windowless = None;
            cx.global_mut::<Windows>().open.push(MainWindow {
                handle: window,
                workspace: workspace.clone(),
                instance: instance.clone(),
                _server: server,
            });
            {
                let workspace = workspace.clone();
                cx.spawn(async move |cx| {
                    while let Some(request) = rx.next().await {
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
            window
                .update(cx, |_, window, cx| {
                    theme::apply(Store::settings(cx).theme, window, cx);
                    workspace.read(cx).focus_handle(cx).focus(window, cx);
                    workspace.update(cx, |w, cx| w.open_paths(&files, window, cx));
                })
                .ok();
            if focus {
                cx.activate(true);
            }
            Some(Opened { control: tx, instance })
        })
    })
}

/// Registers a window so other programs can find and control it.
fn register(instance: SharedInstance, tx: ControlSender, number: u32) -> Option<Server> {
    let dir = control::instance_dir()?;
    let key = format!("{}-{number}", std::process::id());
    match Server::start(&dir, &key, instance, tx) {
        Ok(server) => Some(server),
        Err(e) => {
            log::warn!("remote control is off for window {number}: {e}");
            None
        }
    }
}

/// Registers Weft while it has no window, so `weft FILE` opens one here
/// instead of starting another Weft.
fn register_windowless(cx: &mut App) {
    let Some(dir) = control::instance_dir() else {
        return;
    };
    let instance = Arc::new(Mutex::new(Instance {
        pid: std::process::id(),
        window: 0,
        version: env!("CARGO_PKG_VERSION").into(),
        protocol: PROTOCOL,
        file: None,
        loading: false,
        last_active: 0,
    }));
    let (tx, mut rx) = control::channel();
    let key = format!("{}-0", std::process::id());
    match Server::start(&dir, &key, instance, tx) {
        Ok(server) => cx.global_mut::<Windows>().windowless = Some(server),
        Err(e) => {
            log::warn!("remote control is off while no window is open: {e}");
            return;
        }
    }
    cx.spawn(async move |cx| {
        while let Some(request) = rx.next().await {
            cx.update(|cx| match &request.command {
                Command::Open { path, background, .. } => {
                    let (path, background) = (path.clone(), *background);
                    open_for_request(&path, background, request, cx);
                }
                Command::NewWindow { background } => {
                    let background = *background;
                    new_window_for_request(background, request, cx);
                }
                Command::Quit => quit_for_request(request, cx),
                _ => request.answer(Reply::error("Weft has no window open")),
            });
        }
    })
    .detach();
}

/// Quits Weft for a control client. The reply goes out first, since the
/// connection closes with Weft.
pub fn quit_for_request(request: ControlRequest, cx: &mut App) {
    request.answer(Reply::ok());
    // Deferred, since quitting reads every window and one may be mid-update.
    cx.defer(|cx| cx.quit());
}

/// Where a new window goes: a step down and right of the window in use,
/// else where the last window was.
fn new_bounds(cx: &mut App) -> Bounds<Pixels> {
    if let Some(window) = active(cx)
        && let Some(bounds) = window
            .update(cx, |_, window, _| window.window_bounds().get_bounds())
            .ok()
    {
        return Bounds::new(bounds.origin + point(px(CASCADE), px(CASCADE)), bounds.size);
    }
    initial_bounds(cx)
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

/// The main window used last, which shows notes that belong to no window.
pub fn active(cx: &App) -> Option<AnyWindowHandle> {
    let windows = cx.try_global::<Windows>()?;
    windows
        .open
        .iter()
        .max_by_key(|w| lock(&w.instance).last_active)
        .map(|w| w.handle)
}

/// Whether any main window is open.
pub fn any_open(cx: &App) -> bool {
    cx.try_global::<Windows>().is_some_and(|w| !w.open.is_empty())
}

/// Opens files handed over together, as from Finder, File > Open or Open
/// Recent. A waveform that a window shows already opens there, to reload
/// it if it changed. Otherwise they go to `from`, the window that asked,
/// when it is empty, and else to a new window.
pub fn open_paths(paths: Vec<PathBuf>, from: Option<AnyWindowHandle>, cx: &mut App) {
    if paths.is_empty() {
        return;
    }
    // Deferred: from a menu or a key the window is busy dispatching it, and
    // its workspace cannot be read or updated until then.
    cx.defer(move |cx| open_paths_now(paths, from, cx));
}

fn open_paths_now(paths: Vec<PathBuf>, from: Option<AnyWindowHandle>, cx: &mut App) {
    let target = shown_in(&paths, cx).or_else(|| {
        let from = from.or_else(|| active(cx))?;
        let w = cx.global::<Windows>().open.iter().find(|w| w.handle == from)?;
        w.workspace.read(cx).is_empty().then_some(w)
    });
    let Some(target) = target.map(|w| (w.handle, w.workspace.clone())) else {
        open(paths, true, cx).detach();
        return;
    };
    let (handle, workspace) = target;
    handle
        .update(cx, |_, window, cx| {
            window.activate_window();
            workspace.update(cx, |w, cx| w.open_paths(&paths, window, cx));
        })
        .ok();
}

/// The window that shows the waveform among `paths`.
fn shown_in<'a>(paths: &[PathBuf], cx: &'a App) -> Option<&'a MainWindow> {
    let waveform = paths.iter().find(|p| !view_file::is_view(p))?;
    cx.global::<Windows>()
        .open
        .iter()
        .find(|w| w.workspace.read(cx).shows(waveform, cx))
}

/// Opens `path` in a new window for an `open` command. That window opens
/// the file, and the reply names it in `instance`, so the client sends what
/// comes after the `open` there.
pub fn open_for_request(path: &Path, background: bool, request: ControlRequest, cx: &mut App) {
    let opening = open(Vec::new(), !background, cx);
    let command = Command::Open {
        path: path.to_path_buf(),
        background,
        new_window: false,
    };
    cx.spawn(async move |_| {
        let Some(opened) = opening.await else {
            request.answer(Reply::error("could not open a new window"));
            return;
        };
        let (forwarded, reply) = ControlRequest::new(command);
        opened.control.unbounded_send(forwarded).ok();
        let mut reply = reply.await.unwrap_or_else(|_| Reply::error("the new window closed"));
        reply.instance = Some(lock(&opened.instance).clone());
        request.answer(reply);
    })
    .detach();
}

/// Answers a `new_window` command with the window it opens.
pub fn new_window_for_request(background: bool, request: ControlRequest, cx: &mut App) {
    let opening = open(Vec::new(), !background, cx);
    cx.spawn(async move |_| {
        let reply = match opening.await {
            Some(opened) => Reply {
                instance: Some(lock(&opened.instance).clone()),
                ..Reply::ok()
            },
            None => Reply::error("could not open a new window"),
        };
        request.answer(reply);
    })
    .detach();
}

/// Shows `note` in the main window used last, or in a new window when none
/// is open, as on macOS after the last one closed.
pub fn notify(note: Notification, cx: &mut App) {
    // Deferred: a button in a note or a menu item calls in here while the
    // window is busy dispatching it, and updating it now would fail.
    cx.defer(move |cx| {
        if let Some(window) = active(cx) {
            window
                .update(cx, |_, window, cx| window.push_notification(note, cx))
                .ok();
            return;
        }
        let opening = open(Vec::new(), true, cx);
        cx.spawn(async move |cx| {
            opening.await?;
            cx.update(|cx| {
                let window = active(cx)?;
                window
                    .update(cx, |_, window, cx| window.push_notification(note, cx))
                    .ok()
            })
        })
        .detach();
    });
}
