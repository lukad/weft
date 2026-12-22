//! The root view: title bar, sidebar, waveform area, status bar and the
//! open / reload / save flows.

mod remote;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::menu::AppMenuBar;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{
    ActiveTheme as _, IconName, ResizablePanelEvent, ResizableState, Sizable as _, StyledExt as _, TitleBar,
    WindowExt as _, h_flex, h_resizable, resizable_panel, v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::*;
use weft_core::control::{Instance, PROTOCOL};
use weft_core::source::FileStamp;
use weft_core::view_file::{self, ViewFile};
use weft_core::{FilterSpec, OpenOptions, Progress, Project, Waveform};

use crate::actions::*;
use crate::control::server::{SharedInstance, lock};
use crate::control::{ControlRequest, now_ms};
use crate::document::{Document, DocumentEvent, Edge, NamesChoice, project_problem};
use crate::settings::{Settings, Store, ThemePreference};
use crate::ui::hierarchy::HierarchyPanel;
use crate::ui::jump_dialog;
use crate::ui::markers::markers_button;
use crate::ui::trust_dialog;
use crate::ui::wave_view::{WaveView, add_decoder_dialog, load_filter_dialog, load_map_dialog};
use crate::watch::FileWatcher;
use crate::{menus, theme};

type Icon = gpui_kit::assets::IconName;

struct Loading {
    path: PathBuf,
    progress: Progress,
    _task: Task<()>,
}

/// Marks the reload toast, so a new one replaces the last.
struct ReloadToast;

/// Marks what an import left out, so the next import's replaces it.
struct ImportToast;

/// What to do with a waveform once it has loaded.
enum OpenIntent {
    /// A new file, optionally with an explicit view to apply. Without one,
    /// the load reads the view Weft remembers for the file into
    /// `remembered`.
    Fresh {
        view: Option<Box<OpenView>>,
        remembered: Option<Box<ViewFile>>,
    },
    /// The open file changed on disk.
    Reload,
}

/// A view file opened along with its waveform.
struct OpenView {
    view: ViewFile,
    path: PathBuf,
    /// For a GTKWave save file: what its view leaves out. Its times wait
    /// for the waveform's timescale, see [`Document::import_view`].
    imported: Option<Vec<String>>,
}

/// Why a view file did not open.
enum Unread {
    /// The file could not be read.
    Failed(String),
    /// It names no waveform, or one that is not there. One can be picked
    /// for it.
    NoWaveform(String),
}

/// Reads the view file at `path`, and which waveform to open with it: `wave`
/// when given, else the one the view names, else `located`, the one picked
/// for it before.
fn read_view(path: &Path, wave: Option<PathBuf>, located: Option<PathBuf>) -> Result<(PathBuf, OpenView), Unread> {
    let (view, imported) = if weft_core::gtkw::is_gtkw(path) {
        let import = weft_core::gtkw::read(path).map_err(|e| Unread::Failed(format!("{e:#}")))?;
        (import.view, Some(import.warnings))
    } else {
        (
            ViewFile::read(path).map_err(|e| Unread::Failed(format!("{e:#}")))?,
            None,
        )
    };
    let name = file_name(path);
    let given = wave.is_some();
    let wave = match (wave.or_else(|| view.waveform_path(path)), located) {
        (Some(wave), _) if given || wave.is_file() => wave,
        (_, Some(located)) => located,
        (Some(wave), None) => wave,
        (None, None) if imported.is_some() => return Err(Unread::NoWaveform(format!("{name} names no dump file."))),
        (None, None) => return Err(Unread::NoWaveform(format!("{name} names no waveform."))),
    };
    if given && !wave.is_file() {
        return Err(Unread::Failed(format!("{} is not a file", wave.display())));
    }
    // Saved on another machine, or before the simulation ran again.
    if !wave.is_file() {
        return Err(Unread::NoWaveform(format!(
            "{name} names {}, which is not there.",
            wave.display()
        )));
    }
    let path = path.to_path_buf();
    Ok((wave, OpenView { view, path, imported }))
}

/// The project file that applies to a waveform, by its path, as read.
type ProjectRead = Option<(PathBuf, anyhow::Result<Project>)>;

/// Finds and reads the project file for `waveform`.
fn read_project(waveform: &Path) -> ProjectRead {
    let path = Project::find(waveform)?;
    let project = Project::load(&path);
    Some((path, project))
}

pub struct Workspace {
    focus: FocusHandle,
    doc: Option<Entity<Document>>,
    hierarchy: Option<Entity<HierarchyPanel>>,
    waves: Option<Entity<WaveView>>,
    loading: Option<Loading>,
    split: Entity<ResizableState>,
    watcher: Option<FileWatcher>,
    markers_open: bool,
    /// Whether the signal browser is shown beside the waves.
    sidebar_open: bool,
    /// The menus on Windows and Linux, shown in the title bar.
    menu_bar: Option<Entity<AppMenuBar>>,
    /// The settings last applied, to tell what a store change touched.
    applied: Settings,
    /// The open file as it was when its last load started.
    loaded_stamp: Option<FileStamp>,
    /// A change arrived while a load was running.
    reload_pending: bool,
    /// What this window tells other programs about itself.
    instance: SharedInstance,
    /// Remote `open` and `reload` commands, answered when the load ends.
    load_waiters: Vec<ControlRequest>,
    /// Remote commands that arrived during a load, run after it.
    queued: Vec<ControlRequest>,
    /// The folder trust dialog is open.
    asking_trust: bool,
    _doc_subscriptions: Vec<Subscription>,
    /// Runs or stops programs as the trusted folders change.
    _trust: Subscription,
    _ticker: Option<Task<()>>,
}

impl Workspace {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_window_appearance(window, |_, window, cx| {
            if Store::settings(cx).theme == ThemePreference::System {
                theme::apply(ThemePreference::System, window, cx);
            }
        })
        .detach();
        Store::remember_window(cx, window.window_bounds().get_bounds());
        cx.observe_window_bounds(window, |_, window, cx| {
            // The restore frame, so a maximized window comes back at its normal size.
            Store::remember_window(cx, window.window_bounds().get_bounds());
        })
        .detach();
        cx.observe_global_in::<Store>(window, |this, window, cx| this.settings_changed(window, cx))
            .detach();
        // A dialog hands focus back to what had it when it opened. Opened from
        // a context menu or popover, that is gone by the time the dialog
        // closes, and with nothing focused no shortcut of the waves applies.
        // So focus that lands nowhere goes to the waves.
        cx.on_focus_lost(window, |this, window, cx| {
            let focus = match &this.waves {
                Some(waves) => waves.read(cx).focus_handle().clone(),
                None => this.focus.clone(),
            };
            focus.focus(window, cx);
        })
        .detach();
        // Commands without a target go to the window used last.
        cx.observe_window_activation(window, |this, window, _| {
            if window.is_window_active() {
                lock(&this.instance).last_active = now_ms();
            }
        })
        .detach();
        let split = cx.new(|_| ResizableState::default());
        cx.subscribe(&split, |_, split, _: &ResizablePanelEvent, cx| {
            if let Some(width) = split.read(cx).sizes().first().copied() {
                Store::remember_sidebar(cx, width.as_f32());
            }
        })
        .detach();
        Self {
            focus: cx.focus_handle(),
            doc: None,
            hierarchy: None,
            waves: None,
            loading: None,
            split,
            watcher: None,
            markers_open: false,
            sidebar_open: !Store::global(cx).state.sidebar_hidden,
            menu_bar: menus::menu_bar(cx),
            applied: Store::settings(cx).clone(),
            loaded_stamp: None,
            reload_pending: false,
            instance: Arc::new(Mutex::new(Instance {
                pid: std::process::id(),
                window: 0,
                version: env!("CARGO_PKG_VERSION").into(),
                protocol: PROTOCOL,
                file: None,
                loading: false,
                last_active: now_ms(),
            })),
            load_waiters: Vec::new(),
            queued: Vec::new(),
            asking_trust: false,
            _doc_subscriptions: Vec::new(),
            _trust: cx.observe_global::<trust_dialog::TrustChanged>(|this, cx| this.trust_changed(cx)),
            _ticker: None,
        }
    }

    /// Applies whatever changed in the settings, from the Settings window or the
    /// theme toggle.
    fn settings_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = Store::settings(cx).clone();
        if now == self.applied {
            return;
        }
        let old = std::mem::replace(&mut self.applied, now.clone());
        if old.theme != now.theme {
            theme::apply(now.theme, window, cx);
            cx.refresh_windows();
        }
        if old.default_radix != now.default_radix {
            self.with_doc(cx, |d| d.default_radix = now.default_radix);
        }
        if old.auto_reload != now.auto_reload {
            let path = self.doc.as_ref().map(|d| d.read(cx).path.clone());
            match path {
                Some(path) if now.auto_reload => self.watch(&path, window, cx),
                _ => self.watcher = None,
            }
        }
        if old.recent_limit != now.recent_limit {
            let limit = now.recent_limit.max(1);
            Store::update_state(cx, |s| s.recent.truncate(limit));
            menus::set(cx);
        }
        if let Some(waves) = &self.waves {
            waves.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    pub fn instance(&self) -> SharedInstance {
        self.instance.clone()
    }

    /// Whether the window shows no file and loads none.
    pub fn is_empty(&self) -> bool {
        self.doc.is_none() && self.loading.is_none()
    }

    /// Whether the window shows the waveform at `path`, or is loading it.
    pub fn shows(&self, path: &Path, cx: &App) -> bool {
        let loading = self.loading.as_ref().is_some_and(|l| remote::same_file(&l.path, path));
        loading
            || self
                .doc
                .as_ref()
                .is_some_and(|d| remote::same_file(&d.read(cx).path, path))
    }

    /// Applies `f` to the open document, if any, and repaints.
    fn with_doc(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Document)) {
        if let Some(doc) = &self.doc {
            doc.update(cx, |d, cx| {
                f(d);
                cx.notify();
            });
        }
    }

    /// Moves the cursor to the next or previous rising or falling edge, and
    /// says so when there is none.
    fn jump_level(&mut self, edge: Edge, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(doc) = &self.doc {
            let task = doc.update(cx, |d, cx| d.jump_level(edge, forward, cx));
            jump_dialog::report(task, window, cx);
        }
    }

    /// Looks for the last value searched for again, or asks for one.
    fn find_value_again(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.doc.clone() else {
            return;
        };
        match doc.update(cx, |d, cx| d.find_value_again(forward, cx)) {
            Some(task) => jump_dialog::report(task, window, cx),
            None => jump_dialog::find_value(doc, window, cx),
        }
    }

    // Opening ------------------------------------------------------------

    /// Starts loading a waveform, or a view and its waveform.
    pub fn open_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if view_file::is_view(&path) {
            self.open_view_file(path, None, window, cx);
        } else {
            let intent = OpenIntent::Fresh {
                view: None,
                remembered: None,
            };
            self.start_load(path, intent, window, cx);
        }
    }

    /// Opens files handed over together, as by a drop. A waveform and a
    /// view open as one, the view on that waveform. Otherwise the first
    /// file opens.
    pub fn open_paths(&mut self, paths: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        match paths {
            [a, b] if view_file::is_view(a) != view_file::is_view(b) => {
                let (view, wave) = if view_file::is_view(a) { (a, b) } else { (b, a) };
                self.open_view_file(view.clone(), Some(wave.clone()), window, cx);
            }
            [first, ..] => self.open_path(first.clone(), window, cx),
            [] => {}
        }
    }

    /// Reads the view file at `path` off the UI thread, then loads the
    /// waveform it names, or `wave` in its place.
    fn open_view_file(&mut self, path: PathBuf, wave: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading.is_some() {
            self.control_superseded(&path);
        }
        let located = Store::global(cx).state.located(&path);
        let task = {
            let path = path.clone();
            cx.spawn_in(window, async move |this, cx| {
                let read = {
                    let path = path.clone();
                    cx.background_spawn(async move { read_view(&path, wave, located) })
                        .await
                };
                this.update_in(cx, |this, window, cx| {
                    // The waveform's load takes over, or nothing does.
                    this.loading = None;
                    match read {
                        Ok((wave, view)) => {
                            let intent = OpenIntent::Fresh {
                                view: Some(Box::new(view)),
                                remembered: None,
                            };
                            this.start_load(wave, intent, window, cx);
                        }
                        Err(Unread::Failed(e)) => {
                            this.error(e.clone(), window, cx);
                            this.control_loaded(Err(e), window, cx);
                        }
                        Err(Unread::NoWaveform(e)) => {
                            this.offer_to_locate(path, e.clone(), window, cx);
                            this.control_loaded(Err(e), window, cx);
                        }
                    }
                })
                .ok();
            })
        };
        self.loading = Some(Loading {
            path,
            progress: Progress::new(),
            _task: task,
        });
        self.publish_instance(cx);
        self.ensure_ticker(cx);
        cx.notify();
    }

    /// Says that the view file at `view` has no waveform to open, with a
    /// button to pick one for it.
    fn offer_to_locate(&mut self, view: PathBuf, message: String, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let label = if weft_core::gtkw::is_gtkw(&view) {
            "Locate Dump File..."
        } else {
            "Locate Waveform..."
        };
        let note = Notification::error(message).action(move |_, _, cx| {
            let note = cx.entity().downgrade();
            let (this, view) = (this.clone(), view.clone());
            Button::new("locate")
                .small()
                .label(label)
                .on_click(move |_, window, cx| {
                    note.update(cx, |n, cx| n.dismiss(window, cx)).ok();
                    this.update(cx, |w, cx| w.locate_waveform(view.clone(), window, cx))
                        .ok();
                })
        });
        window.push_notification(note, cx);
        cx.notify();
    }

    /// Asks for the waveform to show the view file at `view` with, and
    /// remembers it for the next time the view opens without its own.
    fn locate_waveform(&mut self, view: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(wave) = paths.into_iter().next() else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                Store::remember_located(cx, &view, &wave);
                this.open_view_file(view, Some(wave), window, cx);
            })
            .ok();
        })
        .detach();
    }

    fn prompt_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = window.window_handle();
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open".into()),
        });
        cx.spawn(async move |_, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            cx.update(|cx| crate::windows::open_paths(vec![path], Some(handle), cx));
        })
        .detach();
    }

    fn start_load(&mut self, path: PathBuf, intent: OpenIntent, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading.is_some() {
            self.control_superseded(&path);
        }
        // Taken before reading, so a write that lands during the load still
        // counts as a change afterwards.
        self.loaded_stamp = FileStamp::of(&path);
        let progress = Progress::new();
        let options = OpenOptions {
            snapshot_dir: Store::snapshot_dir(cx),
        };
        let remembered = match &intent {
            OpenIntent::Fresh { view: None, .. } if Store::settings(cx).restore_views => {
                Store::global(cx).paths.as_ref().map(|p| p.auto_view(&path))
            }
            _ => None,
        };
        let task = {
            let progress = progress.clone();
            let path = path.clone();
            cx.spawn_in(window, async move |this, cx| {
                let load_path = path.clone();
                let mut intent = intent;
                // Views and the project file name programs that are looked up
                // on the PATH, which may wait for the shell's at startup, so
                // they are read here too.
                let (result, intent, project) = cx
                    .background_spawn(async move {
                        let result = Waveform::open(&load_path, &options, &progress);
                        if let OpenIntent::Fresh {
                            view,
                            remembered: found,
                        } = &mut intent
                        {
                            match view {
                                Some(open) => open.view.resolve_files(&open.path),
                                None => *found = remembered.and_then(|p| ViewFile::load(&p).ok()).map(Box::new),
                            }
                        }
                        let project = if result.is_ok() { read_project(&load_path) } else { None };
                        (result, intent, project)
                    })
                    .await;
                this.update_in(cx, |this, window, cx| {
                    this.loading = None;
                    let reloading = matches!(intent, OpenIntent::Reload);
                    let outcome = match result {
                        Ok(wave) => Ok(this.finish_load(path, Arc::new(wave), intent, project, window, cx)),
                        // A file caught halfway through a rewrite fails to
                        // parse. Keep the old data, the next write retries.
                        Err(e) if reloading => {
                            window.push_notification(
                                Notification::warning(format!(
                                    "Could not reload {}, showing the previous data. {e:#}",
                                    file_name(&path)
                                ))
                                .id::<ReloadToast>()
                                .autohide(true),
                                cx,
                            );
                            Err(format!("{e:#}"))
                        }
                        Err(e) => {
                            if !path.exists() {
                                Store::forget_recent(cx, &path);
                                menus::set(cx);
                            }
                            this.error(format!("{e:#}"), window, cx);
                            Err(format!("{e:#}"))
                        }
                    };
                    if std::mem::take(&mut this.reload_pending) {
                        this.reload_if_changed(window, cx);
                    }
                    this.control_loaded(outcome, window, cx);
                    cx.notify();
                })
                .ok();
            })
        };
        self.loading = Some(Loading {
            path,
            progress,
            _task: task,
        });
        self.publish_instance(cx);
        self.ensure_ticker(cx);
        cx.notify();
    }

    /// Repaints while a load is running so progress moves.
    fn ensure_ticker(&mut self, cx: &mut Context<Self>) {
        self._ticker = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(60)).await;
                let busy = this
                    .update(cx, |this, cx| {
                        cx.notify();
                        this.loading.is_some() || this.doc.as_ref().is_some_and(|d| d.read(cx).is_loading_signals())
                    })
                    .unwrap_or(false);
                if !busy {
                    break;
                }
            }
        }));
    }

    fn finish_load(
        &mut self,
        path: PathBuf,
        wave: Arc<Waveform>,
        intent: OpenIntent,
        project: ProjectRead,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<String> {
        // A project file that cannot be read is reported, and a reload
        // keeps the project it had.
        let (project, problem) = match project {
            None => (Some(None), None),
            Some((_, Ok(project))) => (Some(Some(project)), None),
            Some((file, Err(e))) => (None, Some(project_problem(&file, &e))),
        };
        // What a GTKWave save file opened with it leaves out.
        let mut imported_warnings = Vec::new();
        match intent {
            OpenIntent::Reload => {
                if let Some(doc) = &self.doc {
                    let tell = doc.update(cx, |doc, cx| {
                        doc.replace_wave(wave, cx);
                        if let Some(project) = project {
                            doc.set_project(project, cx);
                        }
                        problem.filter(|p| doc.note_project_problem(p))
                    });
                    if let Some(problem) = tell {
                        window.push_notification(Notification::warning(problem), cx);
                    }
                    window.push_notification(
                        Notification::new()
                            .message(format!("Reloaded {}", file_name(&path)))
                            .id::<ReloadToast>()
                            .autohide(true),
                        cx,
                    );
                }
            }
            OpenIntent::Fresh { view, remembered } => {
                self.autosave_view(cx);
                let radix = Store::settings(cx).default_radix;
                let doc = cx.new(|cx| Document::new(path.clone(), wave, radix, cx));
                let mut imported = None;
                doc.update(cx, |d, cx| {
                    // Before the view, which may ask for the project's
                    // filters by name.
                    d.set_project(project.flatten(), cx);
                    if let Some(problem) = &problem {
                        d.note_project_problem(problem);
                    }
                    match (view.map(|v| *v), remembered) {
                        (
                            Some(OpenView {
                                view,
                                path,
                                imported: None,
                            }),
                            _,
                        ) => d.open_view(&view, path, cx),
                        (
                            Some(OpenView {
                                view,
                                path,
                                imported: Some(warnings),
                            }),
                            _,
                        ) => {
                            let mut warnings = warnings;
                            warnings.extend(d.import_view(view, &path, cx));
                            imported = Some((path, warnings));
                        }
                        (None, Some(view)) => d.apply_remembered_view(&view, cx),
                        (None, None) => {}
                    }
                });
                self._doc_subscriptions = vec![
                    cx.subscribe_in(&doc, window, Self::on_document_event),
                    // The status bar shows cursor and baseline.
                    cx.observe(&doc, |_, _, cx| cx.notify()),
                ];
                self.hierarchy = Some(cx.new(|cx| HierarchyPanel::new(doc.clone(), window, cx)));
                self.waves = Some(cx.new(|cx| WaveView::new(doc.clone(), window, cx)));
                self.doc = Some(doc);
                // The view applied above may bring filters and decoder
                // programs, before anyone listened to the document.
                self.ask_to_trust(false, window, cx);
                Store::add_recent(cx, &path);
                menus::set(cx);
                self.watch(&path, window, cx);
                if let Some(waves) = &self.waves {
                    let focus = waves.read(cx).focus_handle().clone();
                    focus.focus(window, cx);
                }
                self.ensure_ticker(cx);
                if let Some(problem) = problem {
                    window.push_notification(Notification::warning(problem), cx);
                }
                import_warnings(imported.as_ref().map(|(p, w)| (p.as_path(), w.as_slice())), window, cx);
                if let Some((_, warnings)) = imported {
                    imported_warnings = warnings;
                }
            }
        }
        window.set_window_title(&format!("{} - Weft", file_name(&path)));
        imported_warnings
    }

    fn on_document_event(
        &mut self,
        _: &Entity<Document>,
        event: &DocumentEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            DocumentEvent::Reloaded => self.ensure_ticker(cx),
            DocumentEvent::SourceChanged => self.source_changed(window, cx),
            DocumentEvent::MapProblems { name, problems } => map_problems(name, problems, window, cx),
            DocumentEvent::FilterProblem { message }
            | DocumentEvent::ProjectProblem { message }
            | DocumentEvent::DecoderProblem { message } => {
                window.push_notification(Notification::warning(message.clone()), cx);
            }
            DocumentEvent::ProgramsBlocked => self.ask_to_trust(false, window, cx),
            DocumentEvent::SearchReady => {}
        }
    }

    /// Asks whether to trust the folders that views and project files
    /// named programs from, which did not run. Asks once for what a file
    /// brings, or with `always` as the user asks, then also about a folder
    /// that is trusted, which the user may stop trusting.
    pub fn ask_to_trust(&mut self, always: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.asking_trust {
            return;
        }
        let Some(doc) = self.doc.clone() else {
            return;
        };
        let new = doc.update(cx, |d, _| d.take_unasked());
        if !new && !always {
            return;
        }
        let d = doc.read(cx);
        let programs = d.untrusted();
        let ask = if programs.is_empty() {
            let roots = d.trust_roots();
            let state = &Store::global(cx).state;
            let trusted = roots
                .iter()
                .find_map(|r| Some((r.clone(), state.trusted_parent(r)?.to_path_buf())));
            match trusted {
                Some((root, by)) => trust_dialog::Ask::Trusted { root, by },
                None => trust_dialog::Ask::Restricted {
                    roots: roots.into_iter().take(1).collect(),
                    programs,
                },
            }
        } else {
            let mut roots: Vec<PathBuf> = Vec::new();
            for p in &programs {
                if !roots.contains(&p.root) {
                    roots.push(p.root.clone());
                }
            }
            trust_dialog::Ask::Restricted { roots, programs }
        };
        self.asking_trust = true;
        let closed_this = cx.entity().downgrade();
        let answered = move |answer: trust_dialog::Answer, _: &mut Window, cx: &mut App| {
            match answer {
                trust_dialog::Answer::Trust(folders) => {
                    for f in &folders {
                        Store::trust_folder(cx, f);
                    }
                }
                trust_dialog::Answer::StopTrusting(folder) => Store::stop_trusting(cx, &folder),
            }
            // Every window runs or stops what trust lets run, as their
            // files may be from that folder too.
            trust_dialog::trust_changed(cx);
        };
        let closed = move |window: &mut Window, cx: &mut App| {
            closed_this
                .update(cx, |this, cx| {
                    this.asking_trust = false;
                    // More may have come while the dialog was open.
                    cx.defer_in(window, |this, window, cx| this.ask_to_trust(false, window, cx));
                })
                .ok();
        };
        trust_dialog::open(ask, answered, closed, window, cx);
    }

    /// The trusted folders changed, maybe in another window: runs what may
    /// run now and stops what may not.
    fn trust_changed(&mut self, cx: &mut Context<Self>) {
        if let Some(doc) = &self.doc {
            doc.update(cx, |d, cx| {
                d.run_trusted(cx);
                d.restrict(cx);
            });
        }
    }

    /// A signal fetch found the file rewritten or gone, so the rows it was
    /// for came up empty. A reload fills them. Without auto-reload that is
    /// the user's call.
    fn source_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = &self.doc else {
            return;
        };
        let path = doc.read(cx).path.clone();
        let message = if !path.exists() {
            format!(
                "{} is gone from disk. Signals added now have no data.",
                file_name(&path)
            )
        } else if Store::settings(cx).auto_reload {
            // The watcher may be yet to report the write, or missed it.
            return self.reload_if_changed(window, cx);
        } else {
            format!(
                "{} changed on disk. Reload it to show the signals you added.",
                file_name(&path)
            )
        };
        window.push_notification(Notification::warning(message).id::<ReloadToast>().autohide(true), cx);
    }

    /// Reloads the open file at `path` whenever it changes on disk, unless
    /// auto-reload is off.
    fn watch(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        self.watcher = None;
        if !Store::settings(cx).auto_reload {
            return;
        }
        self.start_watcher(path, window, cx);
        // A write from before the watcher ran, as during the first load,
        // sends no event.
        self.reload_if_changed(window, cx);
    }

    fn start_watcher(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        // gpui's test scheduler fails a test on activity from the watcher's
        // thread.
        if cfg!(test) {
            return;
        }
        let (watcher, mut rx) = match FileWatcher::new(path) {
            Ok(w) => w,
            Err(e) => {
                log::warn!("not watching {}: {e:#}", path.display());
                return;
            }
        };
        self.watcher = Some(watcher);
        let watched = path.to_path_buf();
        cx.spawn_in(window, async move |this, cx| {
            use futures::StreamExt as _;
            while rx.next().await.is_some() {
                let still_open = this
                    .update_in(cx, |this, window, cx| {
                        let same = this.doc.as_ref().is_some_and(|d| d.read(cx).path == watched);
                        if same {
                            this.reload_if_changed(window, cx);
                        }
                        same
                    })
                    .unwrap_or(false);
                if !still_open {
                    break;
                }
            }
        })
        .detach();
    }

    /// Reloads after a change on disk. Several events for one write, or an
    /// event for a file that is already loaded, come down to at most one
    /// reload, and an event during a load queues one more.
    fn reload_if_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = &self.doc else {
            return;
        };
        if self.loading.is_some() {
            self.reload_pending = true;
            return;
        }
        let path = doc.read(cx).path.clone();
        match FileStamp::of(&path) {
            // Gone for now, as when a writer deletes before it recreates.
            // Its create event comes next.
            None => {}
            Some(stamp) if Some(stamp) == self.loaded_stamp => {}
            Some(_) => self.start_load(path, OpenIntent::Reload, window, cx),
        }
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = &self.doc else {
            return;
        };
        if self.loading.is_some() {
            return;
        }
        let path = doc.read(cx).path.clone();
        self.start_load(path, OpenIntent::Reload, window, cx);
    }

    fn close_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.autosave_view(cx);
        self.doc = None;
        self.hierarchy = None;
        self.waves = None;
        self.watcher = None;
        self._doc_subscriptions.clear();
        self.publish_instance(cx);
        window.set_window_title("Weft");
        cx.notify();
    }

    // Views ----------------------------------------------------------------

    /// Remembers the current rows and zoom for this file.
    pub fn autosave_view(&self, cx: &App) {
        let Some(doc) = &self.doc else {
            return;
        };
        if !Store::settings(cx).restore_views {
            return;
        }
        let Some(paths) = &Store::global(cx).paths else {
            return;
        };
        let doc = doc.read(cx);
        let target = paths.auto_view(&doc.path);
        if let Err(e) = doc.view_to_remember().save(&target) {
            log::warn!("could not remember view: {e:#}");
        }
    }

    fn save_view(&mut self, save_as: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.doc.clone() else {
            return;
        };
        let existing = doc.read(cx).view_path.clone();
        if let (Some(path), false) = (existing, save_as) {
            self.write_view(&doc, path, window, cx);
            return;
        }
        // Beside the GTKWave save file the view came from, by its name, or
        // else beside the waveform.
        let beside = doc
            .read(cx)
            .imported_from
            .clone()
            .unwrap_or_else(|| doc.read(cx).path.clone());
        let dir = beside.parent().map(Path::to_path_buf).unwrap_or_default();
        let name = format!("{}.{}", weft_core::wave_stem(&beside), view_file::EXTENSION);
        let rx = cx.prompt_for_new_path(&dir, Some(&name));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else {
                return;
            };
            this.update_in(cx, |this, window, cx| this.write_view(&doc, path, window, cx))
                .ok();
        })
        .detach();
    }

    fn write_view(&mut self, doc: &Entity<Document>, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let save = save_view_file(doc, path.clone(), cx);
        cx.spawn_in(window, async move |this, cx| {
            let saved = save.await;
            this.update_in(cx, |this, window, cx| match saved {
                Ok(()) => {
                    window.push_notification(
                        Notification::success(format!("Saved view {}", file_name(&path))).autohide(true),
                        cx,
                    );
                }
                Err(e) => this.error(format!("{e:#}"), window, cx),
            })
            .ok();
        })
        .detach();
    }

    /// Asks where to save a picture of the view, a PNG beside the waveform
    /// unless the name ends in `.svg`.
    fn export_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(doc), Some(waves)) = (self.doc.clone(), self.waves.clone()) else {
            return;
        };
        let file = doc.read(cx).path.clone();
        let dir = file.parent().map(Path::to_path_buf).unwrap_or_default();
        let name = format!("{}.png", weft_core::wave_stem(&file));
        let rx = cx.prompt_for_new_path(&dir, Some(&name));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else {
                return;
            };
            let Ok(export) = waves.update_in(cx, |w, window, cx| w.export(path.clone(), window, cx)) else {
                return;
            };
            let exported = export.await;
            this.update_in(cx, |this, window, cx| match exported {
                Ok(()) => window.push_notification(
                    Notification::success(format!("Saved image {}", file_name(&path))).autohide(true),
                    cx,
                ),
                Err(e) => this.error(format!("{e:#}"), window, cx),
            })
            .ok();
        })
        .detach();
    }

    fn set_sidebar_open(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        if open == self.sidebar_open {
            return;
        }
        // Focus inside a hidden browser would leave the keys going nowhere.
        if !open
            && let (Some(hierarchy), Some(waves)) = (&self.hierarchy, &self.waves)
            && hierarchy.focus_handle(cx).contains_focused(window, cx)
        {
            let focus = waves.read(cx).focus_handle().clone();
            focus.focus(window, cx);
        }
        self.sidebar_open = open;
        Store::remember_sidebar_hidden(cx, !open);
        cx.notify();
    }

    fn error(&mut self, message: impl Into<SharedString>, window: &mut Window, cx: &mut Context<Self>) {
        window.push_notification(Notification::error(message.into()).autohide(false), cx);
        cx.notify();
    }

    // Rendering -------------------------------------------------------------

    fn render_title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let has_doc = self.doc.is_some();
        let title: SharedString = match (&self.doc, &self.loading) {
            (Some(doc), _) => doc.read(cx).file_name(),
            (None, Some(l)) => file_name(&l.path).into(),
            _ => "".into(),
        };
        let dark = theme.mode.is_dark();
        let tool = |id: &'static str, icon: Icon, tip: &'static str, action: Box<dyn Action>| {
            Button::new(id)
                .ghost()
                .small()
                .icon(icon)
                .accessibility_label(tip)
                .tooltip_with_action(tip, action.as_ref(), None)
                .on_click(move |_, window, cx| {
                    // The title bar zooms or fills the window on a double
                    // click, and two quick presses on a button are one.
                    cx.stop_propagation();
                    window.dispatch_action(action.boxed_clone(), cx);
                })
        };
        // A flat fill like the status bar, in place of the kit's gradient.
        TitleBar::new().bg(theme.title_bar).child(
            h_flex()
                .w_full()
                .pr_2()
                .justify_between()
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        // With the menus in the bar, File comes first, as in other apps on that platform.
                        .when(self.menu_bar.is_none(), |this| {
                            this.child(
                                div()
                                    .text_sm()
                                    .font_semibold()
                                    .text_color(theme.foreground)
                                    .child("Weft"),
                            )
                        })
                        .when_some(self.menu_bar.clone(), |this, bar| {
                            this.child(div().h_full().flex_shrink_0().child(bar))
                        })
                        .when(!title.is_empty(), |this| {
                            this.child(div().text_sm().text_color(theme.muted_foreground).child(title))
                        }),
                )
                .child(
                    h_flex()
                        .gap_0p5()
                        .items_center()
                        .child(tool("open", Icon::FolderOpen, "Open", Box::new(Open)))
                        .when(has_doc, |this| {
                            this.child(tool("reload", Icon::RefreshCw, "Reload", Box::new(Reload)))
                                .child(divider(cx))
                                .child(tool("zoom-out", Icon::ZoomOut, "Zoom out", Box::new(ZoomOut)))
                                .child(tool("zoom-in", Icon::ZoomIn, "Zoom in", Box::new(ZoomIn)))
                                .child(tool("zoom-fit", Icon::Scan, "Zoom to fit", Box::new(ZoomFit)))
                                .child(divider(cx))
                                .child(tool("prev-edge", Icon::StepBack, "Previous edge", Box::new(PrevEdge)))
                                .child(tool("next-edge", Icon::StepForward, "Next edge", Box::new(NextEdge)))
                                .child(tool("marker", Icon::Flag, "Add marker", Box::new(AddMarker)))
                        })
                        .when_some(self.doc.clone(), |this, doc| {
                            let view = cx.entity().downgrade();
                            this.child(markers_button(
                                doc,
                                self.markers_open,
                                move |open, _, cx| {
                                    let open = *open;
                                    view.update(cx, |this, cx| {
                                        this.markers_open = open;
                                        cx.notify();
                                    })
                                    .ok();
                                },
                                cx,
                            ))
                        })
                        .child(divider(cx))
                        .child(tool(
                            "theme",
                            if dark { Icon::Sun } else { Icon::Moon },
                            "Switch appearance",
                            Box::new(ToggleTheme),
                        ))
                        .child(tool("prefs", Icon::Settings, "Settings", Box::new(OpenPreferences))),
                ),
        )
    }

    fn render_empty(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let recent = Store::global(cx).state.recent.clone();
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_6()
            .child(
                v_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        gpui_kit::component::Icon::new(Icon::AudioWaveform)
                            .size(px(44.))
                            .text_color(theme.primary),
                    )
                    .child(div().text_2xl().font_semibold().child("Weft"))
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child("Open a VCD, FST or GHW file, or drop one anywhere in this window."),
                    ),
            )
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(
                        Button::new("open-empty")
                            .primary()
                            .icon(IconName::FolderOpen)
                            .label("Open Waveform...")
                            .on_click(|_, window, cx| window.dispatch_action(Box::new(Open), cx)),
                    )
                    .child(Kbd::new(Keystroke::parse(primary!("o")).unwrap())),
            )
            .when(!recent.is_empty(), |this| {
                this.child(
                    v_flex()
                        .w(px(440.))
                        .gap_1()
                        .child(
                            div()
                                .px_2()
                                .text_xs()
                                .font_semibold()
                                .text_color(theme.muted_foreground)
                                .child("RECENT"),
                        )
                        .children(recent.into_iter().take(8).enumerate().map(|(i, path)| {
                            let dir = path.parent().map(|p| p.display().to_string()).unwrap_or_default();
                            let name = file_name(&path);
                            let exists = path.exists();
                            h_flex()
                                .id(("recent", i))
                                .px_2()
                                .py_1()
                                .gap_3()
                                .rounded(theme.radius)
                                .cursor_pointer()
                                .when(!exists, |this| this.opacity(0.5))
                                .hover(|s| s.bg(theme.list_hover))
                                .child(
                                    gpui_kit::component::Icon::new(IconName::File)
                                        .small()
                                        .text_color(theme.muted_foreground),
                                )
                                .child(div().text_sm().child(name))
                                .child(
                                    div()
                                        .flex_1()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .text_ellipsis()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .child(dir),
                                )
                                .on_click(move |_, window, cx| {
                                    window.dispatch_action(Box::new(OpenPath { path: path.clone() }), cx)
                                })
                        })),
                )
            })
    }

    fn render_loading(&self, loading: &Loading, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let fraction = loading.progress.fraction().unwrap_or(0.0);
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .text_color(theme.foreground)
                    .child(format!("Loading {}", file_name(&loading.path))),
            )
            .child(
                div().w(px(320.)).h(px(6.)).rounded_full().bg(theme.muted).child(
                    div()
                        .h_full()
                        .rounded_full()
                        .bg(theme.primary)
                        .w(relative(fraction.max(0.02))),
                ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(format!("{:.0}%", fraction * 100.0)),
            )
    }

    fn render_status(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let mut left = h_flex().gap_4().items_center();
        let mut right = h_flex().gap_4().items_center();
        if let Some(doc) = &self.doc {
            // The browser toggle sits under the browser, the same on every
            // platform, clear of the traffic lights and the in-window menus.
            let (icon, tip) = if self.sidebar_open {
                (Icon::PanelLeftClose, "Hide signal browser")
            } else {
                (Icon::PanelLeftOpen, "Show signal browser")
            };
            left = left.child(
                Button::new("sidebar")
                    .ghost()
                    .xsmall()
                    .icon(icon)
                    .accessibility_label(tip)
                    .tooltip_with_action(tip, &ToggleSidebar, None)
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(ToggleSidebar), cx)),
            );
            let doc = doc.read(cx);
            let tf = doc.view_time_format();
            let label = |name: &'static str, value: String| {
                h_flex()
                    .gap_1()
                    .child(div().text_color(theme.muted_foreground).child(name))
                    .child(div().font_family(theme.mono_font_family.clone()).child(value))
            };
            if let Some(c) = doc.cursor {
                left = left.child(label("Cursor", tf.format(c)));
            }
            if let Some(b) = doc.baseline {
                left = left.child(label("Baseline", tf.format(b)));
                if let Some(c) = doc.cursor {
                    left = left.child(label("Delta", tf.format_delta(c as i128 - b as i128)));
                }
            }
            if doc.cursor.is_none() {
                left = left.child(
                    div()
                        .text_color(theme.muted_foreground)
                        .child("Click the waves to place the cursor, shift-click for a baseline"),
                );
            }
            // Programs from an untrusted folder did not run.
            if doc.is_restricted() {
                right = right.child(
                    Button::new("restricted")
                        .ghost()
                        .xsmall()
                        .icon(Icon::ShieldAlert)
                        .label("Restricted")
                        .text_color(theme.warning)
                        .tooltip("Programs this folder's files name did not run. Click to trust the folder.")
                        .on_click(|_, window, cx| window.dispatch_action(Box::new(FolderTrust), cx)),
                );
            }
            if doc.is_seeking_slowly() {
                right = right.child(
                    div()
                        .text_color(theme.muted_foreground)
                        .child("Searching... Escape stops it"),
                );
            }
            if doc.is_loading_signals() {
                right = right.child(div().text_color(theme.muted_foreground).child("Loading signals..."));
            } else if doc.is_decoding() {
                right = right.child(div().text_color(theme.muted_foreground).child("Decoding..."));
            }
            let meta = &doc.wave.meta;
            right = right
                .child(div().text_color(theme.muted_foreground).child(format!(
                    "{} - {} signals - {} - ends at {}",
                    meta.format,
                    group_thousands(doc.wave.hierarchy.var_count()),
                    meta.timescale
                        .map(|t| format!("timescale {t}"))
                        .unwrap_or_else(|| "no timescale".into()),
                    tf.format(doc.wave.end_time()),
                )))
                .child(
                    div()
                        .text_color(theme.muted_foreground)
                        .child(format!("loaded in {} ms", meta.load_time.as_millis())),
                );
        }
        h_flex()
            .h(px(26.))
            .pl(px(if self.doc.is_some() { 4. } else { 12. }))
            .pr_3()
            .justify_between()
            .items_center()
            .text_xs()
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.title_bar)
            .child(left)
            .child(right)
    }
}

fn divider(cx: &App) -> impl IntoElement {
    div().mx_1().w(px(1.)).h(px(16.)).bg(cx.theme().border)
}

pub fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| path.display().to_string())
}

pub fn group_thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let body: AnyElement = match (&self.doc, &self.hierarchy, &self.waves, &self.loading) {
            (_, _, _, Some(loading)) if self.doc.is_none() => self.render_loading(loading, cx).into_any_element(),
            (Some(_), Some(hierarchy), Some(waves), _) => {
                let sidebar_width = Store::global(cx).state.sidebar_width.unwrap_or(280.0);
                h_resizable("workspace-split")
                    .with_state(&self.split)
                    .child(
                        resizable_panel()
                            .size(px(sidebar_width))
                            .size_range(px(180.)..px(640.))
                            .visible(self.sidebar_open)
                            .child(hierarchy.clone()),
                    )
                    .child(resizable_panel().child(waves.clone()))
                    .into_any_element()
            }
            _ => self.render_empty(cx).into_any_element(),
        };
        let _ = window;

        v_flex()
            .id("workspace")
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .key_context(WORKSPACE_CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &Open, window, cx| this.prompt_open(window, cx)))
            .on_action(|a: &OpenPath, window, cx| {
                crate::windows::open_paths(vec![a.path.clone()], Some(window.window_handle()), cx)
            })
            .on_action(|_: &CloseWindow, window, _| window.remove_window())
            .on_action(|_: &Minimize, window, _| window.minimize_window())
            .on_action(|_: &Zoom, window, _| window.zoom_window())
            .on_action(cx.listener(|_, _: &ToggleTheme, window, cx| {
                let next = theme::toggled(cx.theme().mode.is_dark(), window.appearance());
                Store::update_settings(cx, |s| s.theme = next);
            }))
            .on_action(cx.listener(|this, _: &Reload, window, cx| this.reload(window, cx)))
            .on_action(cx.listener(|this, _: &SaveView, window, cx| this.save_view(false, window, cx)))
            .on_action(cx.listener(|this, _: &SaveViewAs, window, cx| this.save_view(true, window, cx)))
            .on_action(cx.listener(|this, _: &ExportImage, window, cx| this.export_image(window, cx)))
            .on_action(cx.listener(|this, _: &CloseFile, window, cx| this.close_file(window, cx)))
            .on_action(cx.listener(|this, _: &LoadValueMap, _, cx| {
                if let Some(doc) = &this.doc {
                    load_map_dialog(doc.clone(), |_, _, _| true, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &LoadValueFilter, window, cx| {
                let Some(doc) = this.doc.clone() else {
                    return;
                };
                // The filter names the values of the selected rows, as a map
                // file chosen from a row's menu does. With none selected, it
                // names the signals it is for.
                let row = doc.read(cx).rows.iter().find(|r| r.selected).map(|r| r.id);
                let then = move |d: &mut Document, spec: FilterSpec, _: &mut Context<Document>| {
                    if let Some(row) = row {
                        d.set_names_choice(row, NamesChoice::Filter(Box::new(spec)));
                    }
                    true
                };
                load_filter_dialog(doc, row.is_none(), then, window, cx);
            }))
            .on_action(cx.listener(|this, _: &FolderTrust, window, cx| {
                this.ask_to_trust(true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &AddDecoder, window, cx| {
                let Some(doc) = this.doc.clone() else {
                    return;
                };
                // The inputs start from the selected rows where their names tell.
                let d = doc.read(cx);
                let selected = if d.rows.iter().any(|r| r.selected) {
                    d.selected_signals().iter().filter_map(|r| r.var()).collect()
                } else {
                    Vec::new()
                };
                add_decoder_dialog(doc, selected, window, cx);
            }))
            .on_action(cx.listener(|_, _: &ClearRecent, _, cx| {
                Store::update_state(cx, |s| s.recent.clear());
                menus::set(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &FocusSearch, window, cx| {
                if let Some(h) = this.hierarchy.clone() {
                    this.set_sidebar_open(true, window, cx);
                    h.update(cx, |h, cx| h.focus_search(window, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, window, cx| {
                if this.doc.is_some() {
                    this.set_sidebar_open(!this.sidebar_open, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &FocusWaves, window, cx| {
                if let Some(w) = &this.waves {
                    let focus = w.read(cx).focus_handle().clone();
                    focus.focus(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ZoomIn, _, cx| this.with_doc(cx, |d| d.zoom(2.0, None))))
            .on_action(cx.listener(|this, _: &ZoomOut, _, cx| this.with_doc(cx, |d| d.zoom(0.5, None))))
            .on_action(cx.listener(|this, _: &ZoomFit, _, cx| this.with_doc(cx, |d| d.zoom_fit())))
            .on_action(cx.listener(|this, _: &PrevEdge, _, cx| this.with_doc(cx, |d| d.jump_edge(false))))
            .on_action(cx.listener(|this, _: &NextEdge, _, cx| this.with_doc(cx, |d| d.jump_edge(true))))
            .on_action(
                cx.listener(|this, _: &PrevRisingEdge, window, cx| this.jump_level(Edge::Rising, false, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &NextRisingEdge, window, cx| this.jump_level(Edge::Rising, true, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &PrevFallingEdge, window, cx| this.jump_level(Edge::Falling, false, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &NextFallingEdge, window, cx| this.jump_level(Edge::Falling, true, window, cx)),
            )
            .on_action(cx.listener(|this, _: &GoToTime, window, cx| {
                if let Some(doc) = this.doc.clone() {
                    jump_dialog::go_to_time(doc, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &SliceBus, window, cx| {
                if let Some(doc) = this.doc.clone() {
                    jump_dialog::slice_bus(doc, None, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &TimeShift, window, cx| {
                if let Some(doc) = this.doc.clone() {
                    jump_dialog::time_shift(doc, None, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &FindValue, window, cx| {
                if let Some(doc) = this.doc.clone() {
                    jump_dialog::find_value(doc, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &FindNextValue, window, cx| this.find_value_again(true, window, cx)))
            .on_action(cx.listener(|this, _: &FindPrevValue, window, cx| this.find_value_again(false, window, cx)))
            .on_action(
                cx.listener(|this, _: &CursorStart, _, cx| this.with_doc(cx, |d| d.move_cursor_to(d.span().start))),
            )
            .on_action(cx.listener(|this, _: &CursorEnd, _, cx| this.with_doc(cx, |d| d.move_cursor_to(d.span().end))))
            .on_action(cx.listener(|this, _: &AddMarker, _, cx| {
                this.with_doc(cx, |d| {
                    d.add_marker(d.cursor_or_center());
                })
            }))
            .on_action(cx.listener(|this, _: &SetBaseline, _, cx| {
                this.with_doc(cx, |d| d.set_baseline(Some(d.cursor_or_center())))
            }))
            // Escape stops a search first, as the baseline is easy to set again.
            .on_action(cx.listener(|this, _: &ClearBaseline, _, cx| {
                this.with_doc(cx, |d| {
                    if !d.cancel_seek() {
                        d.set_baseline(None)
                    }
                })
            }))
            .on_action(cx.listener(|this, _: &PrevMarker, _, cx| this.with_doc(cx, |d| d.jump_marker(false))))
            .on_action(cx.listener(|this, _: &NextMarker, _, cx| this.with_doc(cx, |d| d.jump_marker(true))))
            .on_action(cx.listener(|this, _: &ShowMarkers, _, cx| {
                if this.doc.is_some() {
                    this.markers_open = !this.markers_open;
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &ClearMarkers, _, cx| this.with_doc(cx, |d| d.clear_markers())))
            .on_action(cx.listener(|this, _: &Undo, _, cx| {
                if let Some(doc) = &this.doc {
                    doc.update(cx, |d, cx| {
                        d.undo(cx);
                    });
                }
            }))
            .on_action(cx.listener(|this, _: &Redo, _, cx| {
                if let Some(doc) = &this.doc {
                    doc.update(cx, |d, cx| {
                        d.redo(cx);
                    });
                }
            }))
            .on_action(cx.listener(|this, _: &RemoveSelected, _, cx| this.with_doc(cx, |d| d.remove_selected(false))))
            .on_action(
                cx.listener(|this, _: &RemoveSelectedBackward, _, cx| this.with_doc(cx, |d| d.remove_selected(true))),
            )
            .on_action(cx.listener(|this, _: &SelectAllRows, _, cx| this.with_doc(cx, |d| d.select_all())))
            .on_action(
                cx.listener(|this, _: &SelectPrevRow, _, cx| this.with_doc(cx, |d| d.step_selection(false, false))),
            )
            .on_action(
                cx.listener(|this, _: &SelectNextRow, _, cx| this.with_doc(cx, |d| d.step_selection(true, false))),
            )
            .on_action(
                cx.listener(|this, _: &ExtendPrevRow, _, cx| this.with_doc(cx, |d| d.step_selection(false, true))),
            )
            .on_action(
                cx.listener(|this, _: &ExtendNextRow, _, cx| this.with_doc(cx, |d| d.step_selection(true, true))),
            )
            .on_action(cx.listener(|this, _: &MoveRowsUp, _, cx| this.with_doc(cx, |d| d.move_selected(true))))
            .on_action(cx.listener(|this, _: &MoveRowsDown, _, cx| this.with_doc(cx, |d| d.move_selected(false))))
            .on_action(cx.listener(|this, _: &GroupSelected, window, cx| {
                if let Some(waves) = this.waves.clone() {
                    waves.update(cx, |w, cx| w.group_selection(window, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &Ungroup, _, cx| this.with_doc(cx, |d| d.ungroup_selected())))
            .on_action(
                cx.listener(|this, _: &CollapseAllGroups, _, cx| this.with_doc(cx, |d| d.set_all_collapsed(true))),
            )
            .on_action(
                cx.listener(|this, _: &ExpandAllGroups, _, cx| this.with_doc(cx, |d| d.set_all_collapsed(false))),
            )
            .on_action(cx.listener(|this, _: &ExpandBits, _, cx| this.with_doc(cx, |d| d.expand_selected_bits())))
            .on_action(cx.listener(|this, _: &CollapseBits, _, cx| this.with_doc(cx, |d| d.collapse_selected_bits())))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.open_paths(paths.paths(), window, cx);
            }))
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(theme.drop_target))
            .child(self.render_title_bar(cx))
            .child(div().flex_1().min_h_0().child(body))
            .child(self.render_status(cx))
    }
}

/// Tells the user what was wrong with a value map file: the first few
/// problems and how many more there are.
fn map_problems(name: &str, problems: &[String], window: &mut Window, cx: &mut App) {
    const SHOWN: usize = 3;
    let mut message = format!("Value map {name}:");
    for p in problems.iter().take(SHOWN) {
        message.push('\n');
        message.push_str(p);
    }
    if problems.len() > SHOWN {
        message.push_str(&format!("\nand {} more", problems.len() - SHOWN));
    }
    window.push_notification(Notification::warning(message), cx);
}

/// Tells what importing the GTKWave save file at `path` left out, if
/// anything. It stays until closed, as it explains rows that are missing,
/// or until another file or view takes the window, as that puts the rows
/// it explains away. `None` only takes the last one away.
pub(crate) fn import_warnings(imported: Option<(&Path, &[String])>, window: &mut Window, cx: &mut App) {
    window.remove_notification::<ImportToast>(cx);
    let Some((path, warnings)) = imported.filter(|(_, w)| !w.is_empty()) else {
        return;
    };
    let mut message = format!("Imported {}:", file_name(path));
    for w in warnings {
        message.push('\n');
        message.push_str(w);
    }
    window.push_notification(Notification::warning(message).id::<ImportToast>().autohide(false), cx);
}

/// Writes the view to a `.weft` file and makes that the view's file.
fn save_view_file(doc: &Entity<Document>, path: PathBuf, cx: &mut App) -> Task<anyhow::Result<()>> {
    let mut view = doc.read(cx).to_view_file();
    view.set_waveform(&doc.read(cx).path, &path);
    // Off the UI thread: keeping a program by its name looks it up on
    // the PATH.
    let save = {
        let path = path.clone();
        cx.background_spawn(async move {
            view.relative_files(&path);
            view.save(&path)
        })
    };
    let doc = doc.downgrade();
    cx.spawn(async move |cx| {
        save.await?;
        doc.update(cx, |d, _| d.view_path = Some(path)).ok();
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use gpui_kit::component::Root;
    use gpui_kit::{AppContext as _, Entity, TestAppContext, WindowHandle};

    use super::{Unread, Workspace, read_view};
    use crate::settings::Store;

    /// A folder with a waveform that ends at 10, and a window to open it in.
    fn setup(name: &str, cx: &mut TestAppContext) -> (PathBuf, PathBuf, WindowHandle<Root>, Entity<Workspace>) {
        let dir = std::env::temp_dir().join(format!("weft-workspace-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sim.vcd");
        let vcd = "$timescale 1ns $end\n$var wire 1 ! clk $end\n$enddefinitions $end\n#0\n0!\n#10\n1!\n";
        std::fs::write(&path, vcd).unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(Store::in_memory());
        });
        let mut workspace = None;
        let window = cx.add_window(|window, cx| {
            let w = cx.new(|cx| Workspace::new(window, cx));
            workspace = Some(w.clone());
            Root::new(w, window, cx)
        });
        (dir, path, window, workspace.unwrap())
    }

    fn append(path: &Path, text: &str) {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        file.write_all(text.as_bytes()).unwrap();
    }

    fn end(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> u64 {
        workspace.read_with(cx, |w, cx| w.doc.as_ref().unwrap().read(cx).wave.end_time())
    }

    #[gpui_kit::test]
    fn a_write_during_the_first_load_reloads(cx: &mut TestAppContext) {
        let (dir, path, window, workspace) = setup("first-load", cx);
        window
            .update(cx, |_, window, cx| {
                workspace.update(cx, |w, cx| w.open_path(path.clone(), window, cx));
            })
            .unwrap();
        // Until the file is read, but not shown yet.
        let read = |w: &Workspace| w.loading.as_ref().unwrap().progress.fraction() == Some(1.0);
        while !workspace.read_with(cx, |w, _| read(w)) {
            assert!(cx.executor().tick(), "the load never ran");
        }
        append(&path, "#20\n0!\n");
        cx.run_until_parked();
        assert_eq!(end(&workspace, cx), 20);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[gpui_kit::test]
    fn turning_auto_reload_on_catches_up(cx: &mut TestAppContext) {
        let (dir, path, window, workspace) = setup("auto-reload", cx);
        cx.update(|cx| Store::update_settings(cx, |s| s.auto_reload = false));
        cx.run_until_parked();
        window
            .update(cx, |_, window, cx| {
                workspace.update(cx, |w, cx| w.open_path(path.clone(), window, cx));
            })
            .unwrap();
        cx.run_until_parked();
        append(&path, "#20\n0!\n");
        cx.run_until_parked();
        assert_eq!(end(&workspace, cx), 10, "auto-reload is off");
        cx.update(|cx| Store::update_settings(cx, |s| s.auto_reload = true));
        cx.run_until_parked();
        assert_eq!(end(&workspace, cx), 20);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_view_opens_with_the_waveform_picked_for_it_while_its_own_is_gone() {
        let dir = std::env::temp_dir().join(format!("weft-workspace-{}-located", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (view, named, picked) = (dir.join("top.gtkw"), dir.join("named.vcd"), dir.join("picked.vcd"));
        std::fs::write(&view, format!("[dumpfile] \"{}\"\ntop.clk\n", named.display())).unwrap();
        std::fs::write(&picked, "").unwrap();
        assert!(matches!(read_view(&view, None, None), Err(Unread::NoWaveform(_))));
        let (wave, _) = read_view(&view, None, Some(picked.clone())).ok().unwrap();
        assert_eq!(wave, picked);
        // Once the dump the save file names is back, it wins.
        std::fs::write(&named, "").unwrap();
        let (wave, _) = read_view(&view, None, Some(picked.clone())).ok().unwrap();
        assert_eq!(wave, named);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
