//! User settings and remembered app state, stored under the platform config
//! directory (`~/Library/Application Support/weft` on macOS).

use std::path::{Path, PathBuf};

use gpui_kit::{App, Global};
use serde::{Deserialize, Serialize};
use weft_core::Radix;
use weft_core::view_file::write_atomic;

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
    /// Look for a new release once a day.
    pub check_for_updates: bool,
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
            check_for_updates: true,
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
    /// Folders whose views and project files may run the programs they
    /// name, subfolders included. Elsewhere Weft is in restricted mode.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub trusted_folders: Vec<PathBuf>,
    /// Waveforms picked with Locate for view files whose own was not there,
    /// the latest last.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub located: Vec<Located>,
    /// When Weft last looked for an update, in seconds since 1970.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_update_check: Option<u64>,
}

/// A waveform picked for a view file, both by their real paths.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Located {
    pub view: PathBuf,
    pub waveform: PathBuf,
}

/// How many picked waveforms Weft remembers.
const LOCATED_LIMIT: usize = 100;

impl AppState {
    /// The waveform picked for the view file at `view`, if it is still there.
    pub fn located(&self, view: &Path) -> Option<PathBuf> {
        let view = real_path(view);
        let found = self.located.iter().rev().find(|l| l.view == view)?;
        found.waveform.is_file().then(|| found.waveform.clone())
    }

    /// The trusted folder that holds `folder`, maybe `folder` itself. None
    /// when the folder's real path cannot be found: compared as written, a
    /// path like `/trusted/../elsewhere` would count as inside `/trusted`.
    pub fn trusted_parent(&self, folder: &Path) -> Option<&Path> {
        let real = dunce::canonicalize(folder).ok()?;
        self.trusted_folders
            .iter()
            .filter(|t| real.starts_with(t))
            .max_by_key(|t| t.components().count())
            .map(PathBuf::as_path)
    }

    pub fn trusts(&self, folder: &Path) -> bool {
        self.trusted_parent(folder).is_some()
    }
}

/// `folder` as trust compares it: its real path, so a link or `/tmp` for
/// `/private/tmp` names the same place.
pub fn real_folder(folder: &Path) -> PathBuf {
    dunce::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf())
}

/// The real path of a file, or `path` when it has none.
fn real_path(path: &Path) -> PathBuf {
    dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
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

    /// Trusts `folder` and its subfolders. Folders it holds that were
    /// trusted on their own need no entry of their own any more.
    pub fn trust_folder(cx: &mut App, folder: &Path) {
        let folder = real_folder(folder);
        if Self::global(cx).state.trusts(&folder) {
            return;
        }
        Self::update_state(cx, |s| {
            s.trusted_folders.retain(|t| !t.starts_with(&folder));
            s.trusted_folders.push(folder);
        });
    }

    /// Remembers `waveform` as the one to show the view file at `view` with
    /// while the waveform the view names is not there.
    pub fn remember_located(cx: &mut App, view: &Path, waveform: &Path) {
        let located = Located {
            view: real_path(view),
            waveform: real_path(waveform),
        };
        Self::update_state(cx, |s| {
            s.located.retain(|l| l.view != located.view);
            s.located.push(located);
            let over = s.located.len().saturating_sub(LOCATED_LIMIT);
            s.located.drain(..over);
        });
    }

    /// Stops trusting `folder`, which may be the parent the trust came from.
    pub fn stop_trusting(cx: &mut App, folder: &Path) {
        let folder = real_folder(folder);
        Self::update_state(cx, |s| s.trusted_folders.retain(|t| *t != folder));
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
    fn trust_covers_subfolders() {
        let dir = std::env::temp_dir().join(format!("weft-settings-{}-trust", std::process::id()));
        let (proj, sim) = (dir.join("proj"), dir.join("proj").join("sim"));
        std::fs::create_dir_all(&sim).unwrap();
        let mut state = AppState::default();
        assert!(!state.trusts(&sim));
        state.trusted_folders.push(real_folder(&proj));
        assert!(state.trusts(&sim) && state.trusts(&proj));
        assert!(!state.trusts(&dir), "not the parent");
        // A folder that is not there is never trusted, even by its name.
        let gone = real_folder(&proj).join("gone").join("..").join("..").join("elsewhere");
        assert!(!state.trusts(&gone));
        assert_eq!(state.trusted_parent(&sim), Some(real_folder(&proj).as_path()));
        let text = toml::to_string(&state).unwrap();
        assert_eq!(toml::from_str::<AppState>(&text).unwrap(), state);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn old_denied_filters_are_ignored() {
        let state: AppState = toml::from_str("[[denied_filters]]\nprogram = \"/opt/rv.py\"\n").unwrap();
        assert_eq!(state, AppState::default());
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
