//! User settings and remembered app state, stored under the platform config
//! directory (`~/Library/Application Support/weft` on macOS).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use gpui_kit::{App, Global};
use serde::{Deserialize, Serialize};
use weft_core::view_file::write_atomic;
use weft_core::{FilterSpec, Radix};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemePreference {
    pub const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    pub fn label(self) -> &'static str {
        match self {
            Self::System => "Match System",
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
    }

    /// The name used in `settings.toml`.
    pub fn key(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.key() == key)
    }
}

/// Settings the user can edit, by hand in `settings.toml` or in the Settings window.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: ThemePreference,
    /// Radix for newly added buses.
    pub default_radix: Radix,
    /// Height of one waveform row in pixels.
    pub row_height: f32,
    /// Reload the open file when it changes on disk.
    pub auto_reload: bool,
    /// Remember the signals of each file and restore them when it is reopened.
    pub restore_views: bool,
    pub recent_limit: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: ThemePreference::System,
            default_radix: Radix::Hex,
            row_height: 26.0,
            auto_reload: true,
            restore_views: true,
            recent_limit: 12,
        }
    }
}

impl Settings {
    pub fn row_height(&self) -> f32 {
        self.row_height.clamp(18.0, 48.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowGeometry {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Things Weft remembers between runs that are not settings.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppState {
    pub recent: Vec<PathBuf>,
    pub window: Option<WindowGeometry>,
    pub sidebar_width: Option<f32>,
    pub sidebar_hidden: bool,
    /// Value filter commands the user started or allowed. A filter that a
    /// view brings runs without asking only when it is one of these.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allowed_filters: Vec<FilterCommand>,
    /// Value filter commands the user chose not to run. A view that brings
    /// one opens without asking again.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub denied_filters: Vec<FilterCommand>,
}

/// A program and its arguments, which the user allowed or chose not to run
/// as a value filter.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FilterCommand {
    pub program: PathBuf,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Its real paths, looked up once, as checks run on the UI thread.
    #[serde(skip)]
    real: OnceLock<RealPaths>,
}

impl PartialEq for FilterCommand {
    fn eq(&self, other: &Self) -> bool {
        self.program == other.program && self.args == other.args
    }
}

impl Eq for FilterCommand {}

/// The real paths of a command's program and arguments, `None` for one
/// that is no absolute path of a file that is there.
#[derive(Clone, Debug)]
struct RealPaths {
    program: Option<PathBuf>,
    args: Vec<Option<PathBuf>>,
}

impl RealPaths {
    fn of(program: &Path, args: &[String]) -> Self {
        let real = |p: &Path| p.is_absolute().then(|| dunce::canonicalize(p).ok()).flatten();
        Self {
            program: real(program),
            args: args.iter().map(|a| real(Path::new(a))).collect(),
        }
    }
}

impl FilterCommand {
    #[cfg(test)]
    fn new(program: impl Into<PathBuf>, args: &[&str]) -> Self {
        Self {
            program: program.into(),
            args: args.iter().map(|a| a.to_string()).collect(),
            real: OnceLock::new(),
        }
    }

    fn of(spec: &FilterSpec) -> Self {
        Self {
            program: spec.program.clone(),
            args: spec.args.clone(),
            real: OnceLock::new(),
        }
    }

    /// Whether `spec` runs this command. A path may be written two ways, as
    /// with `/tmp` and `/private/tmp`, and still be one file. `spec_real`
    /// keeps the real paths of `spec` for the next command to check.
    fn matches(&self, spec: &FilterSpec, spec_real: &OnceLock<RealPaths>) -> bool {
        if self.program == spec.program && self.args == spec.args {
            return true;
        }
        if self.args.len() != spec.args.len() {
            return false;
        }
        let mine = self.real.get_or_init(|| RealPaths::of(&self.program, &self.args));
        let theirs = spec_real.get_or_init(|| RealPaths::of(&spec.program, &spec.args));
        let same = |a: &Path, b: &Path, x: &Option<PathBuf>, y: &Option<PathBuf>| a == b || (x.is_some() && x == y);
        same(&self.program, &spec.program, &mine.program, &theirs.program)
            && (self.args.iter().zip(&spec.args))
                .zip(mine.args.iter().zip(&theirs.args))
                .all(|((a, b), (x, y))| same(Path::new(a), Path::new(b), x, y))
    }
}

impl AppState {
    /// Whether `spec` may run without asking. Only what runs counts: the
    /// radix and name of a filter do not.
    pub fn allows_filter(&self, spec: &FilterSpec) -> bool {
        let real = OnceLock::new();
        self.allowed_filters.iter().any(|c| c.matches(spec, &real))
    }

    /// Whether the user chose not to run `spec` and was not asked again.
    pub fn denies_filter(&self, spec: &FilterSpec) -> bool {
        let real = OnceLock::new();
        !self.allowed_filters.iter().any(|c| c.matches(spec, &real))
            && self.denied_filters.iter().any(|c| c.matches(spec, &real))
    }

    /// Whether the user chose not to run `spec` at some point.
    fn ever_denied(&self, spec: &FilterSpec) -> bool {
        let real = OnceLock::new();
        self.denied_filters.iter().any(|c| c.matches(spec, &real))
    }
}

#[derive(Clone, Debug)]
pub struct Paths {
    pub settings: PathBuf,
    pub state: PathBuf,
    pub views: PathBuf,
    pub snapshots: PathBuf,
}

impl Paths {
    fn new() -> Option<Self> {
        let config = dirs::config_dir()?.join("weft");
        let data = dirs::data_dir().unwrap_or_else(|| config.clone()).join("weft");
        let cache = dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("weft");
        Some(Self {
            settings: config.join("settings.toml"),
            state: config.join("state.toml"),
            views: data.join("views"),
            snapshots: cache.join("snapshots"),
        })
    }

    /// Where the automatic view for a waveform file is kept.
    pub fn auto_view(&self, waveform: &Path) -> PathBuf {
        use std::hash::{Hash, Hasher};
        let canonical = dunce::canonicalize(waveform).unwrap_or_else(|_| waveform.to_path_buf());
        let mut h = std::collections::hash_map::DefaultHasher::new();
        canonical.hash(&mut h);
        let stem = canonical.file_stem().and_then(|s| s.to_str()).unwrap_or("wave");
        self.views.join(format!("{stem}-{:016x}.weft", h.finish()))
    }
}

/// The global holding settings, state and their locations.
pub struct Store {
    pub settings: Settings,
    pub state: AppState,
    pub paths: Option<Paths>,
    /// A problem found while loading settings, shown once at startup.
    pub load_error: Option<String>,
}

impl Global for Store {}

impl Store {
    pub fn load() -> Self {
        let paths = Paths::new();
        let mut load_error = None;
        let mut settings = Settings::default();
        let mut state = AppState::default();
        if let Some(p) = &paths {
            match read_toml::<Settings>(&p.settings) {
                Ok(Some(s)) => settings = s,
                Ok(None) => {}
                Err(e) => load_error = Some(format!("Settings could not be read, using defaults. {e}")),
            }
            if let Ok(Some(s)) = read_toml::<AppState>(&p.state) {
                state = s;
            }
        }
        Self {
            settings,
            state,
            paths,
            load_error,
        }
    }

    pub fn global(cx: &App) -> &Self {
        cx.global::<Self>()
    }

    pub fn settings(cx: &App) -> &Settings {
        &cx.global::<Self>().settings
    }

    pub fn update_settings(cx: &mut App, f: impl FnOnce(&mut Settings)) {
        let store = cx.global_mut::<Self>();
        f(&mut store.settings);
        store.save_settings();
    }

    pub fn update_state(cx: &mut App, f: impl FnOnce(&mut AppState)) {
        let store = cx.global_mut::<Self>();
        f(&mut store.state);
        store.save_state();
    }

    pub fn save_settings(&self) {
        if let Some(p) = &self.paths {
            write_toml(&p.settings, &self.settings);
        }
    }

    pub fn save_state(&self) {
        if let Some(p) = &self.paths {
            write_toml(&p.state, &self.state);
        }
    }

    /// Remembers the window frame in memory. It is written out with the rest
    /// of the state when the app quits.
    pub fn remember_window(cx: &mut App, bounds: gpui_kit::Bounds<gpui_kit::Pixels>) {
        cx.global_mut::<Self>().state.window = Some(WindowGeometry {
            x: bounds.origin.x.as_f32(),
            y: bounds.origin.y.as_f32(),
            width: bounds.size.width.as_f32(),
            height: bounds.size.height.as_f32(),
        });
    }

    /// Remembers the sidebar width in memory, like the window frame.
    pub fn remember_sidebar(cx: &mut App, width: f32) {
        cx.global_mut::<Self>().state.sidebar_width = Some(width.round());
    }

    /// Remembers whether the signal browser is hidden, for new windows and
    /// the next run.
    pub fn remember_sidebar_hidden(cx: &mut App, hidden: bool) {
        cx.global_mut::<Self>().state.sidebar_hidden = hidden;
    }

    /// Moves `path` to the front of the recent list.
    pub fn add_recent(cx: &mut App, path: &Path) {
        let limit = Self::settings(cx).recent_limit.max(1);
        let path = dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        Self::update_state(cx, |s| {
            s.recent.retain(|p| p != &path);
            s.recent.insert(0, path.clone());
            s.recent.truncate(limit);
        });
        cx.add_recent_document(&path);
    }

    /// Drops a recent file that no longer exists.
    pub fn forget_recent(cx: &mut App, path: &Path) {
        Self::update_state(cx, |s| s.recent.retain(|p| p != path));
    }

    /// Remembers that `spec`'s command may run, for views that bring it, also
    /// when the user chose not to run it before.
    pub fn allow_filter(cx: &mut App, spec: &FilterSpec) {
        let state = &Self::global(cx).state;
        if state.allows_filter(spec) && !state.ever_denied(spec) {
            return;
        }
        Self::update_state(cx, |s| {
            let real = OnceLock::new();
            s.denied_filters.retain(|c| !c.matches(spec, &real));
            if !s.allows_filter(spec) {
                s.allowed_filters.push(FilterCommand::of(spec));
            }
        });
    }

    /// Remembers that the user chose not to run `spec`'s command, so views
    /// that bring it open without asking.
    pub fn deny_filter(cx: &mut App, spec: &FilterSpec) {
        if Self::global(cx).state.denies_filter(spec) {
            return;
        }
        Self::update_state(cx, |s| s.denied_filters.push(FilterCommand::of(spec)));
    }

    /// A store that reads and writes no files, for tests.
    #[cfg(test)]
    pub fn in_memory() -> Self {
        Self {
            settings: Settings::default(),
            state: AppState::default(),
            paths: None,
            load_error: None,
        }
    }

    pub fn snapshot_dir(cx: &App) -> Option<PathBuf> {
        Self::global(cx).paths.as_ref().map(|p| p.snapshots.clone())
    }
}

fn read_toml<T: for<'de> Deserialize<'de>>(path: &Path) -> anyhow::Result<Option<T>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(toml::from_str(&text)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn write_toml<T: Serialize>(path: &Path, value: &T) {
    let result = toml::to_string_pretty(value)
        .map_err(anyhow::Error::from)
        .and_then(|text| write_atomic(path, text.as_bytes()));
    if let Err(e) = result {
        log::warn!("could not save {}: {e:#}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_settings_fill_defaults() {
        let s: Settings = toml::from_str("theme = \"dark\"\nrow_height = 30.0").unwrap();
        assert_eq!(s.theme, ThemePreference::Dark);
        assert_eq!(s.row_height, 30.0);
        assert!(s.auto_reload);
        assert_eq!(s.default_radix, Radix::Hex);
    }

    #[test]
    fn theme_keys_match_the_file_format() {
        for t in ThemePreference::ALL {
            let text = toml::to_string(&Settings {
                theme: t,
                ..Default::default()
            })
            .unwrap();
            assert!(text.contains(&format!("theme = \"{}\"", t.key())));
            assert_eq!(ThemePreference::from_key(t.key()), Some(t));
        }
    }

    #[test]
    fn row_height_is_clamped() {
        let s = Settings {
            row_height: 2.0,
            ..Default::default()
        };
        assert_eq!(s.row_height(), 18.0);
    }

    #[test]
    fn allowed_filters_match_the_command_only() {
        let mut spec = FilterSpec::new("/opt/rv.py");
        spec.args = vec!["--xlen".into(), "32".into()];
        let mut state = AppState::default();
        assert!(!state.allows_filter(&spec));
        state
            .allowed_filters
            .push(FilterCommand::new("/opt/rv.py", &["--xlen", "32"]));
        assert!(state.allows_filter(&spec));
        spec.radix = weft_core::FilterRadix::Bin;
        spec.name = Some("rv".into());
        assert!(state.allows_filter(&spec), "radix and name change nothing that runs");
        spec.args.push("--evil".into());
        assert!(!state.allows_filter(&spec));
        let text = toml::to_string(&state).unwrap();
        assert_eq!(toml::from_str::<AppState>(&text).unwrap(), state);
        let empty = toml::to_string(&AppState::default()).unwrap();
        assert!(!empty.contains("allowed") && !empty.contains("denied"), "{empty}");
    }

    #[test]
    fn a_denied_filter_stays_denied_until_allowed() {
        let spec = FilterSpec::new("/opt/rv.py");
        let mut state = AppState {
            denied_filters: vec![FilterCommand::of(&spec)],
            ..Default::default()
        };
        assert!(state.denies_filter(&spec) && !state.allows_filter(&spec));
        state.allowed_filters.push(FilterCommand::of(&spec));
        assert!(!state.denies_filter(&spec), "allowing wins");
    }

    #[cfg(unix)]
    #[test]
    fn filter_commands_match_one_file_by_two_paths() {
        let dir = std::env::temp_dir().join(format!("weft-settings-{}-filter", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("rv.py");
        std::fs::write(&script, "").unwrap();
        let link = dir.join("tools");
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        let mut spec = FilterSpec::new("/usr/bin/python3");
        spec.args = vec![script.to_string_lossy().into_owned()];
        let state = AppState {
            allowed_filters: vec![FilterCommand::of(&spec)],
            ..Default::default()
        };
        spec.args = vec![link.join("rv.py").to_string_lossy().into_owned()];
        assert!(state.allows_filter(&spec));
        spec.args = vec![link.join("other.py").to_string_lossy().into_owned()];
        assert!(!state.allows_filter(&spec));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn auto_view_names_are_stable() {
        let p = Paths {
            settings: "s".into(),
            state: "t".into(),
            views: "/v".into(),
            snapshots: "/s".into(),
        };
        let a = p.auto_view(Path::new("/nonexistent/sim/out.vcd"));
        assert_eq!(a, p.auto_view(Path::new("/nonexistent/sim/out.vcd")));
        assert_eq!(a.parent(), Some(Path::new("/v")));
        assert!(a.file_name().unwrap().to_string_lossy().starts_with("out-"));
        assert_ne!(a, p.auto_view(Path::new("/nonexistent/other/out.vcd")));
    }
}
