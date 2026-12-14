//! The `.weft` view file: which signals are shown and how, plus markers,
//! cursor and zoom. Signals are stored by path so a view survives a reload
//! or a re-run of the simulation.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

use crate::analog::Analog;
use crate::derive::DecoderSpec;
use crate::filter::{FilterSpec, absolute_path, find_program, is_bare, is_marked_relative, map_arg_path};
use crate::format::{Format, Gray};
use crate::model::Time;
use crate::value::Radix;
use crate::viewport::Viewport;

pub const EXTENSION: &str = "weft";
/// 2 added groups, row heights and analog rows. 3 added value maps. 4 added
/// value filters. 5 added decoders. 6 added signed values for filters and
/// time shifts of rows.
pub const VERSION: u32 = 6;

/// Whether `path` names a view file, Weft's own or a GTKWave save file.
pub fn is_view(path: &Path) -> bool {
    crate::gtkw::is_gtkw(path) || path.extension().is_some_and(|e| e.eq_ignore_ascii_case(EXTENSION))
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ViewFile {
    pub version: u32,
    /// The waveform, relative to the view file when saved next to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waveform: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewport: Option<Viewport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Time>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline: Option<Time>,
    /// Value map files loaded into the view, in load order. Relative to the
    /// view file when saved next to it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub maps: Vec<PathBuf>,
    /// Value filters loaded into the view, in load order. A program near the
    /// view file is stored relative to it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filters: Vec<FilterSpec>,
    /// Decoders whose outputs rows show, at `@name.output` paths.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decoders: Vec<DecoderSpec>,
    /// Decoders of the project file the view shows, by name. They follow
    /// edits of the project file, where `decoders` keeps the view's own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub project_decoders: Vec<String>,
    /// In a view Weft remembers for a waveform: the folder whose trust the
    /// view's programs need, which is not the waveform's when they came
    /// from a view file elsewhere. Only read from the views Weft remembers
    /// itself, never from a view file the user opens, as such a file could
    /// name any trusted folder here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub programs_from: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signals: Vec<SignalEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub markers: Vec<MarkerEntry>,
}

/// One row: a signal by its path, or a group header when `group` is set. A
/// derived signal's path starts with `@`, see [`crate::derive`].
/// The rows after a group that are deeper than it are inside it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SignalEntry {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
    /// The group's name, for a group header.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Whether the group is folded.
    #[serde(default, skip_serializing_if = "is_default")]
    pub collapsed: bool,
    /// Nesting level, 0 at the top.
    #[serde(default, skip_serializing_if = "is_default")]
    pub depth: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radix: Option<Radix>,
    /// Fixed point fraction bits, with the unsigned and signed radixes.
    #[serde(default, skip_serializing_if = "is_default")]
    pub frac_bits: u8,
    #[serde(default, skip_serializing_if = "is_default")]
    pub invert: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub reverse: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub gray: Gray,
    /// Index into the signal palette.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    /// Height in row units, when taller than one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u8>,
    /// How the signal is drawn as a trace, when it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analog: Option<Analog>,
    /// The value map file the row asked for. Without one or a filter, the
    /// row uses the first map or filter whose signals take it in, see
    /// [`crate::project`] for the order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub map: Option<PathBuf>,
    /// The value filter the row asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<FilterSpec>,
    /// The project file's value filter the row asked for, by its name, so
    /// the row follows edits of the project file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_filter: Option<String>,
    /// The row shows no value names, even when a map would apply.
    #[serde(default, skip_serializing_if = "is_default")]
    pub map_off: bool,
    /// How many ticks later the row shows its values, earlier when negative.
    #[serde(default, skip_serializing_if = "is_default")]
    pub shift: i64,
}

fn is_default<T: Default + PartialEq>(v: &T) -> bool {
    *v == T::default()
}

impl SignalEntry {
    /// The row format this entry describes. Entries without a radix start
    /// from `default_radix`.
    pub fn format(&self, default_radix: Radix) -> Format {
        Format {
            radix: self.radix.unwrap_or(default_radix),
            frac_bits: self.frac_bits,
            invert: self.invert,
            reverse: self.reverse,
            gray: self.gray,
        }
    }

    pub fn set_format(&mut self, format: &Format) {
        self.radix = Some(format.radix);
        self.frac_bits = format.frac_bits;
        self.invert = format.invert;
        self.reverse = format.reverse;
        self.gray = format.gray;
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MarkerEntry {
    pub name: String,
    pub time: Time,
}

impl ViewFile {
    pub fn new() -> Self {
        Self {
            version: VERSION,
            ..Default::default()
        }
    }

    pub fn from_toml(s: &str) -> Result<Self> {
        let view: ViewFile = toml::from_str(s).context("invalid view file")?;
        if view.version > VERSION {
            bail!(
                "view file version {} is newer than this Weft understands ({VERSION})",
                view.version
            );
        }
        Ok(view)
    }

    pub fn to_toml(&self) -> Result<String> {
        Ok(toml::to_string_pretty(self)?)
    }

    /// Reads a view file. Its value map and filter paths come back absolute.
    /// That may wait a moment for the shell's PATH, see `resolve_files`, so
    /// call it off the UI thread.
    pub fn load(path: &Path) -> Result<Self> {
        let mut view = Self::read(path)?;
        view.resolve_files(path);
        Ok(view)
    }

    /// Reads a view file as it is written, with its paths relative to it
    /// where they are. `resolve_files` makes them absolute.
    pub fn read(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
        Self::from_toml(&text)
    }

    /// Writes atomically, so a crash never leaves half a file behind.
    pub fn save(&self, path: &Path) -> Result<()> {
        write_atomic(path, self.to_toml()?.as_bytes())
    }

    /// Stores `waveform` relative to `view_path`'s directory when it is below it.
    pub fn set_waveform(&mut self, waveform: &Path, view_path: &Path) {
        self.waveform = Some(relativize(waveform, view_path));
    }

    /// The absolute waveform path for a view loaded from `view_path`.
    pub fn waveform_path(&self, view_path: &Path) -> Option<PathBuf> {
        Some(resolve(self.waveform.as_ref()?, view_path))
    }

    /// Makes the paths of value maps, filter and decoder programs and the
    /// files in their arguments relative to `view_path`'s directory where they are near it,
    /// for a view saved there.
    pub fn relative_files(&mut self, view_path: &Path) {
        let find = |name: &str| find_program(name, false);
        let dir = view_path.parent().unwrap_or(Path::new("."));
        self.file_paths(|p| relativize(p, view_path), |f| relative_filter(f, dir, &find));
    }

    /// Makes the paths of value maps, filter programs and filter arguments of
    /// a view loaded from `view_path` absolute. Maps get their real paths,
    /// so one file always has one path. Programs keep theirs, see
    /// [`absolute_path`], and one named bare is looked up on the PATH, which
    /// may wait a moment for the shell's at startup.
    pub fn resolve_files(&mut self, view_path: &Path) {
        let find = |name: &str| find_program(name, true);
        self.file_paths(
            |p| {
                let p = resolve(p, view_path);
                dunce::canonicalize(&p).unwrap_or(p)
            },
            |f| resolve_filter(f, view_path, &find),
        );
    }

    fn file_paths(&mut self, mut map: impl FnMut(&Path) -> PathBuf, mut filter: impl FnMut(&mut FilterSpec)) {
        for p in &mut self.maps {
            *p = map(p);
        }
        self.filters.iter_mut().for_each(&mut filter);
        self.decoders
            .iter_mut()
            .filter_map(|d| d.program.as_mut())
            .for_each(&mut filter);
        for e in &mut self.signals {
            if let Some(p) = &mut e.map {
                *p = map(p);
            }
            if let Some(spec) = &mut e.filter {
                filter(spec);
            }
        }
    }
}

/// Program lookup on the PATH, `find_program` outside of tests.
pub(crate) type Find<'a> = &'a dyn Fn(&str) -> Option<PathBuf>;

/// Makes a filter's program and the files in its arguments relative to
/// `dir`, the view's folder, where they are near it, so a view shared with
/// its project finds them on other machines. Arguments become `./x` or `../x`,
/// which tells them from other arguments when the view is read. A program
/// that the PATH finds by its name, such as `python3`, keeps only the name.
fn relative_filter(spec: &mut FilterSpec, dir: &Path, find: Find) {
    let on_path = spec
        .program
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|name| find(name).as_deref() == Some(spec.program.as_path()))
        .map(PathBuf::from);
    let near = relativize_link(&spec.program, dir);
    // One in the view's folder or below goes with the project. Further up,
    // like `~/.local/bin`, the PATH finds it on other machines too.
    let outside = near.as_ref().is_some_and(|p| p.starts_with(".."));
    spec.program = match (near, on_path) {
        (_, Some(name)) if outside => name,
        // A bare name is for the PATH, so one next to the view says `./`.
        // Written with `/`, which every system reads.
        (Some(p), _) if is_bare(&p) => PathBuf::from(format!("./{}", p.display())),
        (Some(p), _) => p,
        (None, Some(name)) => name,
        (None, None) => std::mem::take(&mut spec.program),
    };
    for arg in &mut spec.args {
        *arg = map_arg_path(arg, |p| {
            let rel = relativize_link(Path::new(p), dir)?;
            let rel = rel.to_str()?;
            Some(if rel.starts_with("../") {
                rel.to_string()
            } else {
                format!("./{rel}")
            })
        });
    }
}

/// `spec`'s command line as a view or project file in `dir` names it: a
/// program the PATH finds by its name with only the name, and files near
/// `dir` relative to it. That is what the user wrote, where Weft runs
/// absolute paths. A relative argument drops its `./` when the file is
/// there, as `FilterSpec::from_command` reads it back from `dir` either way.
pub fn command_line_in(spec: &FilterSpec, dir: &Path) -> String {
    command_line_found(spec, dir, &|name| find_program(name, false))
}

fn command_line_found(spec: &FilterSpec, dir: &Path, find: Find) -> String {
    let mut spec = spec.clone();
    relative_filter(&mut spec, dir, find);
    for arg in &mut spec.args {
        *arg = map_arg_path(arg, |p| {
            let rest = p.strip_prefix("./")?;
            dir.join(rest).is_file().then(|| rest.to_string())
        });
    }
    spec.command_line()
}

/// Undoes `relative_filter` for a view loaded from `view_path`. An argument
/// is a path when it starts with `./` or `../`, or names a file next to the
/// view, as one written by hand may. Project files read their filters so too.
pub(crate) fn resolve_filter(spec: &mut FilterSpec, view_path: &Path, find: Find) {
    let dir = view_path.parent().unwrap_or(Path::new("."));
    spec.program = if is_bare(&spec.program) {
        let name = spec.program.to_string_lossy().into_owned();
        // A hand-written view may name a program next to it so. Not found
        // either way, the name stays and starting the filter says so.
        find(&name)
            .or_else(|| Some(dir.join(&name)).filter(|p| p.is_file()))
            .unwrap_or_else(|| spec.program.clone())
    } else {
        absolute_path(&spec.program, dir)
    };
    for arg in &mut spec.args {
        *arg = map_arg_path(arg, |p| {
            let path = Path::new(p);
            if p.is_empty() || path.is_absolute() {
                return None;
            }
            (is_marked_relative(p) || dir.join(path).is_file())
                .then(|| absolute_path(path, dir).to_string_lossy().into_owned())
        });
    }
}

/// Like `relativize`, for a path whose own name matters because it may be
/// a link, as a program often is: only its folder is compared as a real
/// path. `None` when it is not near `dir`.
fn relativize_link(path: &Path, dir: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    relative_path(path, dir).or_else(|| {
        let real = |p: &Path| dunce::canonicalize(p).ok();
        relative_path(&real(path.parent()?)?.join(path.file_name()?), &real(dir)?)
    })
}

/// `path` relative to `view_path`'s directory when it is near it, else the
/// absolute path.
fn relativize(path: &Path, view_path: &Path) -> PathBuf {
    // Compare real paths, so `/tmp` and `/private/tmp` count as one place.
    let real = |p: &Path| dunce::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let target = real(path);
    let rel = view_path.parent().and_then(|dir| relative_path(&target, &real(dir)));
    rel.unwrap_or(target)
}

/// A path from a view loaded from `view_path`, made absolute.
pub(crate) fn resolve(path: &Path, view_path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        let joined = view_path.parent().unwrap_or(Path::new(".")).join(path);
        dunce::canonicalize(&joined).unwrap_or(joined)
    }
}

/// `target` relative to the directory `base`, when it is at most two levels
/// up. Further away, a view is more likely to move without its waveform, so
/// the absolute path is kept. The result always uses `/`, which Windows reads
/// too, so a view saved on one system opens on the others.
fn relative_path(target: &Path, base: &Path) -> Option<PathBuf> {
    use std::path::Component;
    if !target.is_absolute() || !base.is_absolute() {
        return None;
    }
    let t: Vec<Component> = target.components().collect();
    let b: Vec<Component> = base.components().collect();
    let common = t.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let up = b.len() - common;
    // Sharing only the root (or the drive) is too far apart.
    let shares_a_dir = t[..common].iter().any(|c| matches!(c, Component::Normal(_)));
    if up > 2 || !shares_a_dir {
        return None;
    }
    let mut parts = vec![".."; up];
    for c in &t[common..] {
        parts.push(c.as_os_str().to_str()?);
    }
    Some(PathBuf::from(parts.join("/")))
}

/// Writes `bytes` to a temp file next to `path`, then renames it over `path`.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, bytes).with_context(|| format!("cannot write {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("cannot write {}", path.display()))?;
    Ok(())
}

/// How long a view Weft remembers for a waveform that is gone stays. A
/// simulation may remove its waveform before writing it again, and a drive
/// may be away for a while, so only views left unused this long go.
pub const FORGET_AFTER: std::time::Duration = std::time::Duration::from_secs(90 * 24 * 60 * 60);

/// Removes the views in `dir`, where Weft remembers one per waveform, whose
/// waveform no longer exists and that were last written `FORGET_AFTER`
/// before `now`. Views it cannot read stay. Returns how many went.
pub fn forget_views_of_missing_files(dir: &Path, now: std::time::SystemTime) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "weft") {
            continue;
        }
        let unused = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|written| now.duration_since(written).is_ok_and(|age| age >= FORGET_AFTER));
        if !unused {
            continue;
        }
        let gone = ViewFile::read(&path)
            .ok()
            .and_then(|view| view.waveform_path(&path))
            .is_some_and(|waveform| !waveform.exists());
        if gone && std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analog::{Interpolation, Scale};

    #[test]
    fn views_of_waveforms_gone_for_long_are_forgotten() {
        let dir = std::env::temp_dir().join(format!("weft-view-{}-forget", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let here = dir.join("here.vcd");
        std::fs::write(&here, "").unwrap();
        let remember = |name: &str, waveform: Option<&Path>| {
            let mut view = ViewFile::new();
            view.waveform = waveform.map(Path::to_path_buf);
            let path = dir.join(name);
            view.save(&path).unwrap();
            path
        };
        let kept = remember("here.weft", Some(&here));
        let gone = remember("gone.weft", Some(&dir.join("gone.vcd")));
        let unnamed = remember("unnamed.weft", None);
        let broken = dir.join("broken.weft");
        std::fs::write(&broken, "not a view").unwrap();
        let other = dir.join("notes.txt");
        std::fs::write(&other, "").unwrap();

        // Written just now, everything stays, even the view of a missing file.
        let now = std::time::SystemTime::now();
        assert_eq!(forget_views_of_missing_files(&dir, now), 0);
        assert!(gone.exists());
        // Unused for long, only the view of the missing file goes.
        assert_eq!(forget_views_of_missing_files(&dir, now + FORGET_AFTER), 1);
        assert!(!gone.exists());
        for path in [&kept, &unnamed, &broken, &other] {
            assert!(path.exists(), "{}", path.display());
        }
        assert_eq!(forget_views_of_missing_files(&dir.join("none"), now), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn round_trip() {
        let mut v = ViewFile::new();
        v.waveform = Some("sim/out.vcd".into());
        v.viewport = Some(Viewport {
            start: 10.0,
            ticks_per_px: 2.5,
        });
        v.cursor = Some(42);
        v.signals.push(SignalEntry {
            path: "top.cpu.pc[31:0]".into(),
            radix: Some(Radix::Hex),
            color: Some(3),
            alias: Some("PC".into()),
            height: Some(3),
            analog: Some(Analog {
                interpolation: Interpolation::Linear,
                scale: Scale::Visible,
            }),
            ..Default::default()
        });
        v.signals.push(SignalEntry {
            path: "top.clk".into(),
            ..Default::default()
        });
        let mut fixed = SignalEntry {
            path: "top.dsp.acc[15:0]".into(),
            ..Default::default()
        };
        fixed.set_format(&Format {
            radix: Radix::Signed,
            frac_bits: 12,
            invert: true,
            reverse: false,
            gray: Gray::Decode,
        });
        v.signals.push(fixed);
        v.markers.push(MarkerEntry {
            name: "M1".into(),
            time: 100,
        });
        let mut decoder = DecoderSpec {
            name: "axi_aw".into(),
            kind: "handshake".into(),
            program: None,
            inputs: [("clk", "top.clk"), ("valid", "top.awvalid")]
                .into_iter()
                .map(|(p, s)| (p.to_string(), s.to_string()))
                .collect(),
            params: Default::default(),
        };
        decoder
            .params
            .insert("edge".into(), crate::derive::ParamValue::Str("falling".into()));
        v.decoders.push(decoder);
        v.signals.push(SignalEntry {
            path: "@axi_aw.transfer".into(),
            ..Default::default()
        });
        let text = v.to_toml().unwrap();
        assert_eq!(ViewFile::from_toml(&text).unwrap(), v);
        assert!(text.contains("[[decoders]]"), "{text}");
        // Defaults stay out of the file.
        assert!(!text.contains("reverse"));
        assert!(text.contains("gray = \"decode\""));
        assert!(text.contains("interpolation = \"linear\""));
        assert_eq!(text.matches("interpolation").count(), 1);
        assert_eq!(v.signals[2].format(Radix::Hex).frac_bits, 12);
        assert_eq!(v.signals[1].format(Radix::Oct), Format::new(Radix::Oct));
    }

    #[test]
    fn rejects_future_versions() {
        assert!(ViewFile::from_toml("version = 99").is_err());
    }

    /// An absolute path on every platform. Windows needs a drive for that.
    fn abs(p: &str) -> PathBuf {
        PathBuf::from(if cfg!(windows) { format!("C:{p}") } else { p.to_string() })
    }

    #[test]
    fn relative_waveform_paths() {
        let mut v = ViewFile::new();
        v.set_waveform(&abs("/proj/sim/out.vcd"), &abs("/proj/views/a.weft"));
        assert_eq!(v.waveform, Some(PathBuf::from("../sim/out.vcd")));
        assert_eq!(
            v.waveform_path(&abs("/proj/views/a.weft")),
            Some(abs("/proj/views/../sim/out.vcd"))
        );
        v.set_waveform(&abs("/a/b/c/d/out.vcd"), &abs("/a/x/y/z/v.weft"));
        assert_eq!(v.waveform, Some(abs("/a/b/c/d/out.vcd")));
        v.set_waveform(&abs("/proj/out.vcd"), &abs("/other/v.weft"));
        assert_eq!(v.waveform, Some(abs("/proj/out.vcd")));
        v.set_waveform(&abs("/proj/sim/out.vcd"), &abs("/proj/a.weft"));
        assert_eq!(v.waveform, Some(PathBuf::from("sim/out.vcd")));
        assert_eq!(v.waveform_path(&abs("/proj/a.weft")), Some(abs("/proj/sim/out.vcd")));
    }

    #[test]
    fn relative_paths_use_forward_slashes() {
        let mut v = ViewFile::new();
        v.set_waveform(&abs("/proj/sim/deep/out.vcd"), &abs("/proj/views/a.weft"));
        let text = v.to_toml().unwrap();
        assert!(text.contains("\"../sim/deep/out.vcd\""), "{text}");
    }

    #[test]
    fn map_paths_go_relative_and_back() {
        let view = abs("/proj/views/a.weft");
        let mut v = ViewFile::new();
        v.maps = vec![abs("/proj/maps/fsm.txt"), abs("/elsewhere/far/away/x.txt")];
        v.signals.push(SignalEntry {
            path: "top.state".into(),
            map: Some(abs("/proj/maps/fsm.txt")),
            ..Default::default()
        });
        v.signals.push(SignalEntry {
            path: "top.raw".into(),
            map_off: true,
            ..Default::default()
        });
        v.relative_files(&view);
        assert_eq!(v.maps[0], PathBuf::from("../maps/fsm.txt"));
        assert_eq!(v.maps[1], abs("/elsewhere/far/away/x.txt"));
        assert_eq!(v.signals[0].map, Some(PathBuf::from("../maps/fsm.txt")));
        let text = v.to_toml().unwrap();
        assert!(text.contains("map_off = true"), "{text}");
        let mut back = ViewFile::from_toml(&text).unwrap();
        assert_eq!(back, v);
        back.resolve_files(&view);
        assert_eq!(back.maps[0], abs("/proj/views/../maps/fsm.txt"));
        assert_eq!(back.signals[0].map, Some(abs("/proj/views/../maps/fsm.txt")));
        assert_eq!(back.signals[1].map, None);
    }

    #[test]
    fn filters_and_their_files_go_relative_and_back() {
        let view = abs("/proj/views/a.weft");
        let path = |p: &str| abs(p).to_string_lossy().into_owned();
        let mut spec = FilterSpec::new(abs("/proj/tools/rv.py"));
        spec.args = vec![
            path("/proj/tools/table.txt"),
            "--xlen".into(),
            "32".into(),
            format!("--elf={}", path("/proj/views/fw.elf")),
        ];
        spec.radix = crate::filter::FilterRadix::Bin;
        spec.signals = vec!["top.cpu.**.instr".into()];
        let mut far = FilterSpec::new(abs("/usr/local/bin/weft-test-no-such-python"));
        far.args = vec![path("/opt/disasm.py")];
        let mut v = ViewFile::new();
        v.filters = vec![spec.clone(), far.clone()];
        v.signals.push(SignalEntry {
            path: "top.cpu.instr".into(),
            filter: Some(spec.clone()),
            ..Default::default()
        });
        // A project filter goes by its name, with nothing to resolve.
        v.signals.push(SignalEntry {
            path: "top.cpu.ir".into(),
            project_filter: Some("rv32".into()),
            ..Default::default()
        });
        v.relative_files(&view);
        assert_eq!(v.filters[0].program, PathBuf::from("../tools/rv.py"));
        assert_eq!(
            v.filters[0].args,
            ["../tools/table.txt", "--xlen", "32", "--elf=./fw.elf"]
        );
        assert_eq!(v.filters[1], far, "far from the view, paths stay absolute");
        assert_eq!(v.signals[0].filter.as_ref(), Some(&v.filters[0]));
        let text = v.to_toml().unwrap();
        assert!(text.contains("radix = \"bin\""), "{text}");
        assert!(text.contains("signals = [\"top.cpu.**.instr\"]"), "{text}");
        assert!(text.contains("project_filter = \"rv32\""), "{text}");
        let mut back = ViewFile::from_toml(&text).unwrap();
        assert_eq!(back, v);
        back.resolve_files(&view);
        let resolved = &back.filters[0];
        assert_eq!(resolved.program, abs("/proj/tools/rv.py"));
        assert_eq!(Path::new(&resolved.args[0]), abs("/proj/tools/table.txt"));
        assert_eq!(resolved.args[1..3], ["--xlen", "32"]);
        let elf = resolved.args[3].strip_prefix("--elf=").unwrap();
        assert_eq!(Path::new(elf), abs("/proj/views/fw.elf"));
        assert_eq!(back.signals[0].filter.as_ref(), Some(resolved));
        assert_eq!(back.signals[1].project_filter.as_deref(), Some("rv32"));
        assert_eq!(back.filters[1], far);
    }

    #[test]
    fn commands_show_as_written_near_their_file() {
        let dir = std::env::temp_dir().join(format!("weft-view-{}-written", std::process::id()));
        std::fs::create_dir_all(dir.join("tools")).unwrap();
        std::fs::write(dir.join("tools").join("packets.py"), "").unwrap();
        let python = abs("/usr/local/bin/python3");
        let find = |name: &str| (name == "python3").then(|| python.clone());
        let mut spec = FilterSpec::new(python.clone());
        let arg = |p: PathBuf| p.to_string_lossy().into_owned();
        spec.args = vec![
            arg(dir.join("tools").join("packets.py")),
            format!("--out={}", arg(dir.join("out.txt"))),
            "--fast".into(),
        ];
        // The script is there, so it needs no `./`. The output file is not.
        assert_eq!(
            command_line_found(&spec, &dir, &find),
            "python3 tools/packets.py --out=./out.txt --fast"
        );
        // Far from the folder, paths stay whole.
        let elsewhere = FilterSpec::new(abs("/opt/venv/bin/python3"));
        assert_eq!(command_line_found(&elsewhere, &dir, &find), elsewhere.command_line());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn programs_next_to_the_view_go_relative_and_those_on_the_path_by_name() {
        let dir = abs("/home/a/proj");
        let on_path = [abs("/home/a/.local/bin/tool"), abs("/home/a/proj/bin/rv")];
        let find = |name: &str| on_path.iter().find(|p| p.file_name().unwrap() == name).cloned();
        let saved = |program: PathBuf| {
            let mut spec = FilterSpec::new(program);
            relative_filter(&mut spec, &dir, &find);
            spec.program
        };
        // Two folders up, but the PATH finds it, so the name goes anywhere.
        assert_eq!(saved(abs("/home/a/.local/bin/tool")), PathBuf::from("tool"));
        // In the project it goes with the project, on the PATH or not.
        assert_eq!(saved(abs("/home/a/proj/bin/rv")), PathBuf::from("bin/rv"));
        // Next to the view it says `./`, with `/` on every system.
        assert_eq!(saved(abs("/home/a/proj/rv")).to_str(), Some("./rv"));
        assert_eq!(saved(abs("/home/a/other/x")), PathBuf::from("../other/x"));
    }

    #[test]
    fn decoder_programs_go_relative_and_back() {
        let view = abs("/proj/views/a.weft");
        let mut v = ViewFile::new();
        let mut program = FilterSpec::new(abs("/proj/tools/frames.py"));
        program.args = vec!["--fast".into()];
        let mut inputs = std::collections::BTreeMap::new();
        inputs.insert("clk".to_string(), "top.clk".to_string());
        v.decoders.push(crate::derive::DecoderSpec {
            name: "frames".into(),
            kind: crate::derive::PROGRAM.into(),
            program: Some(program.clone()),
            inputs,
            params: Default::default(),
        });
        v.relative_files(&view);
        let text = v.to_toml().unwrap();
        assert!(text.contains("[decoders.program]"), "{text}");
        assert!(text.contains("program = \"../tools/frames.py\""), "{text}");
        let mut back = ViewFile::from_toml(&text).unwrap();
        back.resolve_files(&view);
        assert_eq!(back.decoders[0].program.as_ref(), Some(&program));
    }

    #[test]
    fn programs_on_the_path_go_by_name() {
        let view = abs("/proj/views/a.weft");
        let bin = abs("/opt/homebrew/bin");
        let find = |name: &str| Some(bin.join(name));
        let mut python = FilterSpec::new(bin.join("python3"));
        python.args = vec![abs("/proj/tools/disasm.py").to_string_lossy().into_owned()];
        // One the PATH would not find under its name keeps its full path,
        // as a Python in a virtual environment.
        let venv = FilterSpec::new(abs("/home/me/venv/bin/python3"));
        // Next to the view, a program says so, as a bare name is looked up.
        let local = FilterSpec::new(abs("/proj/views/rv-disasm"));
        let mut saved = [python.clone(), venv.clone(), local];
        for spec in &mut saved {
            relative_filter(spec, view.parent().unwrap(), &find);
        }
        assert_eq!(saved[0].program, PathBuf::from("python3"));
        assert_eq!(saved[0].args, ["../tools/disasm.py"]);
        assert_eq!(saved[1], venv);
        assert_eq!(saved[2].program, Path::new(".").join("rv-disasm"));

        // On another machine the name finds that machine's Python.
        let elsewhere = abs("/usr/bin");
        let find = |name: &str| Some(elsewhere.join(name));
        let mut loaded = saved.clone();
        for spec in &mut loaded {
            resolve_filter(spec, &view, &find);
        }
        assert_eq!(loaded[0].program, elsewhere.join("python3"));
        assert_eq!(Path::new(&loaded[0].args[0]), abs("/proj/tools/disasm.py"));
        assert_eq!(loaded[1], venv);
        assert_eq!(loaded[2].program, abs("/proj/views/rv-disasm"));

        // A name the PATH does not have stays, for starting to report.
        let mut missing = FilterSpec::new("rv-disasm");
        resolve_filter(&mut missing, &view, &|_: &str| None);
        assert_eq!(missing.program, PathBuf::from("rv-disasm"));
    }

    #[test]
    fn hand_written_filter_arguments_find_files_next_to_the_view() {
        let dir = std::env::temp_dir().join(format!("weft-view-{}-args", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("table.txt"), "").unwrap();
        std::fs::write(dir.join("disasm.py"), "").unwrap();
        let mut v = ViewFile::new();
        let mut spec = FilterSpec::new("disasm.py");
        spec.args = vec!["table.txt".into(), "rv32".into()];
        v.filters = vec![spec];
        v.resolve_files(&dir.join("a.weft"));
        let spec = &v.filters[0];
        assert_eq!(spec.program, dir.join("disasm.py"));
        assert_eq!(Path::new(&spec.args[0]), dir.join("table.txt"));
        assert_eq!(spec.args[1], "rv32");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
