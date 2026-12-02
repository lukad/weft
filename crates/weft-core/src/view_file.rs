//! The `.weft` view file: which signals are shown and how, plus markers,
//! cursor and zoom. Signals are stored by path so a view survives a reload
//! or a re-run of the simulation.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

use crate::analog::Analog;
use crate::format::{Format, Gray};
use crate::model::Time;
use crate::value::Radix;
use crate::viewport::Viewport;

pub const EXTENSION: &str = "weft";
/// 2 added groups, row heights and analog rows.
pub const VERSION: u32 = 2;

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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signals: Vec<SignalEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub markers: Vec<MarkerEntry>,
}

/// One row: a signal by its path, or a group header when `group` is set.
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

    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
        Self::from_toml(&text)
    }

    /// Writes atomically, so a crash never leaves half a file behind.
    pub fn save(&self, path: &Path) -> Result<()> {
        write_atomic(path, self.to_toml()?.as_bytes())
    }

    /// Stores `waveform` relative to `view_path`'s directory when it is below it.
    pub fn set_waveform(&mut self, waveform: &Path, view_path: &Path) {
        // Compare real paths, so `/tmp` and `/private/tmp` count as one place.
        let real = |p: &Path| dunce::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let wave = real(waveform);
        let rel = view_path.parent().and_then(|dir| relative_path(&wave, &real(dir)));
        self.waveform = Some(rel.unwrap_or(wave));
    }

    /// The absolute waveform path for a view loaded from `view_path`.
    pub fn waveform_path(&self, view_path: &Path) -> Option<PathBuf> {
        let wf = self.waveform.as_ref()?;
        if wf.is_absolute() {
            Some(wf.clone())
        } else {
            let joined = view_path.parent().unwrap_or(Path::new(".")).join(wf);
            Some(dunce::canonicalize(&joined).unwrap_or(joined))
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analog::{Interpolation, Scale};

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
        let text = v.to_toml().unwrap();
        assert_eq!(ViewFile::from_toml(&text).unwrap(), v);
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
}
