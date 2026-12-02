//! The `.weft` view file: which signals are shown and how, plus markers,
//! cursor and zoom. Signals are stored by path so a view survives a reload
//! or a re-run of the simulation.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

use crate::model::Time;
use crate::value::Radix;
use crate::viewport::Viewport;

pub const EXTENSION: &str = "weft";
pub const VERSION: u32 = 1;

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

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SignalEntry {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radix: Option<Radix>,
    /// Index into the signal palette.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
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
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        Self::from_toml(&text)
    }

    /// Writes atomically, so a crash never leaves half a file behind.
    pub fn save(&self, path: &Path) -> Result<()> {
        write_atomic(path, self.to_toml()?.as_bytes())
    }

    /// Stores `waveform` relative to `view_path`'s directory when it is below it.
    pub fn set_waveform(&mut self, waveform: &Path, view_path: &Path) {
        let rel = view_path
            .parent()
            .and_then(|dir| waveform.strip_prefix(dir).ok())
            .map(Path::to_path_buf);
        self.waveform = Some(rel.unwrap_or_else(|| waveform.to_path_buf()));
    }

    /// The absolute waveform path for a view loaded from `view_path`.
    pub fn waveform_path(&self, view_path: &Path) -> Option<PathBuf> {
        let wf = self.waveform.as_ref()?;
        if wf.is_absolute() {
            Some(wf.clone())
        } else {
            Some(view_path.parent().unwrap_or(Path::new(".")).join(wf))
        }
    }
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
        });
        v.signals.push(SignalEntry {
            path: "top.clk".into(),
            ..Default::default()
        });
        v.markers.push(MarkerEntry {
            name: "M1".into(),
            time: 100,
        });
        let text = v.to_toml().unwrap();
        assert_eq!(ViewFile::from_toml(&text).unwrap(), v);
    }

    #[test]
    fn rejects_future_versions() {
        assert!(ViewFile::from_toml("version = 99").is_err());
    }

    #[test]
    fn relative_waveform_paths() {
        let mut v = ViewFile::new();
        v.set_waveform(Path::new("/proj/sim/out.vcd"), Path::new("/proj/views/a.weft"));
        assert_eq!(v.waveform, Some(PathBuf::from("/proj/sim/out.vcd")));
        v.set_waveform(Path::new("/proj/sim/out.vcd"), Path::new("/proj/a.weft"));
        assert_eq!(v.waveform, Some(PathBuf::from("sim/out.vcd")));
        assert_eq!(
            v.waveform_path(Path::new("/proj/a.weft")),
            Some(PathBuf::from("/proj/sim/out.vcd"))
        );
    }
}
