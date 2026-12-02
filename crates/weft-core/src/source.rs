//! The seam between file formats and the rest of Weft.
//!
//! A [`WaveFormat`] turns a file into a [`Loaded`] hierarchy plus a
//! [`SignalBackend`]. The backend loads [`SignalData`] on demand, and
//! [`Waveform`] caches it. Adding a format means implementing these traits
//! and registering the format in [`formats`].

use std::any::Any;
use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};

use crate::formats;
use crate::model::{Hierarchy, SignalId, Time, Timescale};
use crate::value::Value;

/// The changes of one signal, sorted by time. Several changes may share a
/// time (delta cycles). The last one wins when sampling.
pub trait SignalData: Send + Sync {
    fn change_count(&self) -> usize;

    /// Time of change `k`.
    fn time_at(&self, k: usize) -> Time;

    /// Value after change `k`.
    fn value(&self, k: usize) -> Value<'_>;

    /// Index of the last change at or before `t`.
    fn change_at(&self, t: Time) -> Option<usize> {
        let (mut lo, mut hi) = (0, self.change_count());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.time_at(mid) <= t {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo.checked_sub(1)
    }

    /// Index of the first change strictly after `t`.
    fn change_after(&self, t: Time) -> Option<usize> {
        let k = self.change_at(t).map_or(0, |k| k + 1);
        (k < self.change_count()).then_some(k)
    }

    /// The value in effect at `t`, if the signal has one yet.
    fn value_at(&self, t: Time) -> Option<Value<'_>> {
        self.change_at(t).map(|k| self.value(k))
    }
}

/// Loads signal data from an opened file.
pub trait SignalBackend: Send {
    fn load(&mut self, signals: &[SignalId]) -> Vec<(SignalId, Arc<dyn SignalData>)>;
}

/// Byte progress of a load, readable from another thread.
#[derive(Clone, Default)]
pub struct Progress {
    pub done: Arc<AtomicU64>,
    pub total: Arc<AtomicU64>,
}

impl Progress {
    pub fn new() -> Self {
        Self::default()
    }

    /// Fraction in `0.0..=1.0`, or `None` before the total is known.
    pub fn fraction(&self) -> Option<f32> {
        let total = self.total.load(Ordering::Relaxed);
        if total == 0 {
            return None;
        }
        let done = self.done.load(Ordering::Relaxed);
        Some((done as f64 / total as f64).clamp(0.0, 1.0) as f32)
    }
}

/// What a format loader produces.
pub struct Loaded {
    pub hierarchy: Hierarchy,
    pub timescale: Option<Timescale>,
    pub time_table: Arc<[Time]>,
    pub date: String,
    pub version: String,
    pub backend: Box<dyn SignalBackend>,
}

pub trait WaveFormat: Send + Sync {
    fn name(&self) -> &'static str;

    /// Cheap content sniffing. Must not read the whole file.
    fn detect(&self, path: &Path) -> bool;

    fn load(&self, path: &Path, progress: &Progress) -> Result<Loaded>;

    /// True when signals are read from the file after `load` returns, so the
    /// file has to stay in place for the lifetime of the waveform.
    fn reads_lazily(&self) -> bool {
        false
    }
}

#[derive(Clone, Debug, Default)]
pub struct OpenOptions {
    /// When set, the file is copied here before parsing. On APFS and btrfs
    /// the copy is a cheap clone. It protects the memory mapped parse from a
    /// simulator truncating the file underneath us.
    pub snapshot_dir: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub struct Meta {
    pub path: PathBuf,
    pub format: &'static str,
    pub timescale: Option<Timescale>,
    pub date: String,
    pub version: String,
    pub file_size: u64,
    pub load_time: Duration,
}

/// A loaded waveform with a cache of signals that have been requested.
pub struct Waveform {
    pub meta: Meta,
    pub hierarchy: Hierarchy,
    pub time_table: Arc<[Time]>,
    backend: Mutex<Box<dyn SignalBackend>>,
    cache: RwLock<HashMap<SignalId, Arc<dyn SignalData>>>,
    _snapshot: Option<Snapshot>,
}

impl Waveform {
    /// Detects the format and loads `path`. Blocks, so call it off the UI thread.
    pub fn open(path: &Path, options: &OpenOptions, progress: &Progress) -> Result<Waveform> {
        let started = Instant::now();
        let file_size = std::fs::metadata(path)
            .with_context(|| format!("cannot read {}", path.display()))?
            .len();
        let Some(format) = formats::all().iter().find(|f| f.detect(path)) else {
            bail!("{} is not a supported waveform file", path.display());
        };

        let snapshot = match &options.snapshot_dir {
            Some(dir) => Some(Snapshot::create(path, dir)?),
            None => None,
        };
        let load_path = snapshot.as_ref().map_or(path, |s| s.path.as_path());
        // Parsers index and unwrap their way through damaged files. A panic
        // here would unwind out of a background thread and take the app with
        // it, so it becomes a load error like any other.
        let loaded = catch_unwind(AssertUnwindSafe(|| format.load(load_path, progress)))
            .unwrap_or_else(|panic| {
                Err(anyhow!(
                    "the file looks damaged, the {} reader gave up: {}",
                    format.name(),
                    panic_message(&*panic)
                ))
            })
            .with_context(|| format!("failed to load {}", path.display()))?;
        let keep_snapshot = format.reads_lazily();

        let meta = Meta {
            path: path.to_path_buf(),
            format: format.name(),
            timescale: loaded.timescale,
            date: loaded.date,
            version: loaded.version,
            file_size,
            load_time: started.elapsed(),
        };
        Ok(Waveform {
            meta,
            hierarchy: loaded.hierarchy,
            time_table: loaded.time_table,
            backend: Mutex::new(loaded.backend),
            cache: RwLock::new(HashMap::new()),
            _snapshot: if keep_snapshot { snapshot } else { None },
        })
    }

    pub fn start_time(&self) -> Time {
        self.time_table.first().copied().unwrap_or(0)
    }

    pub fn end_time(&self) -> Time {
        self.time_table.last().copied().unwrap_or(0)
    }

    pub fn timescale(&self) -> Timescale {
        self.meta.timescale.unwrap_or_default()
    }

    pub fn signal(&self, id: SignalId) -> Option<Arc<dyn SignalData>> {
        self.cache.read().unwrap().get(&id).cloned()
    }

    pub fn is_loaded(&self, id: SignalId) -> bool {
        self.cache.read().unwrap().contains_key(&id)
    }

    /// Loads every signal in `ids` that is not cached yet. Blocks.
    pub fn ensure_loaded(&self, ids: &[SignalId]) {
        let missing: Vec<SignalId> = {
            let cache = self.cache.read().unwrap();
            let mut m: Vec<SignalId> = ids.iter().copied().filter(|id| !cache.contains_key(id)).collect();
            m.sort_unstable();
            m.dedup();
            m
        };
        if missing.is_empty() {
            return;
        }
        // Caught inside the lock, so a panic does not poison the backend.
        let loaded = {
            let mut backend = self.backend.lock().unwrap();
            catch_unwind(AssertUnwindSafe(|| backend.load(&missing)))
        };
        let mut cache = self.cache.write().unwrap();
        match loaded {
            Ok(loaded) => {
                for (id, data) in loaded {
                    cache.insert(id, data);
                }
            }
            // Lazy readers can still trip over a damaged block long after the
            // header parsed. Those signals show no data instead of loading
            // forever.
            Err(_) => {
                for id in missing {
                    cache.insert(id, Arc::new(NoData));
                }
            }
        }
    }
}

fn panic_message(panic: &(dyn Any + Send)) -> &str {
    if let Some(s) = panic.downcast_ref::<&str>() {
        s
    } else if let Some(s) = panic.downcast_ref::<String>() {
        s
    } else {
        "unknown error"
    }
}

/// Stands in for a signal the backend failed to read.
struct NoData;

impl SignalData for NoData {
    fn change_count(&self) -> usize {
        0
    }

    fn time_at(&self, _k: usize) -> Time {
        0
    }

    fn value(&self, _k: usize) -> Value<'_> {
        Value::Event
    }
}

/// A temporary copy of the input file, removed on drop.
struct Snapshot {
    path: PathBuf,
}

impl Snapshot {
    fn create(source: &Path, dir: &Path) -> Result<Snapshot> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
        let name = format!(
            "{}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed),
            source.file_name().and_then(|n| n.to_str()).unwrap_or("wave")
        );
        let path = dir.join(name);
        std::fs::copy(source, &path).with_context(|| format!("cannot snapshot {}", source.display()))?;
        Ok(Snapshot { path })
    }
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Removes the snapshots in `dir` that other processes left behind. Lazy
/// formats keep theirs until the waveform drops, which never happens when
/// the app quits or crashes, so call this at startup.
///
/// Snapshots of this process stay. One that another running Weft has open
/// is safe as well: Windows refuses to remove an open file, and on Unix the
/// open handle keeps reading after the name is gone.
pub fn remove_stale_snapshots(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let own = format!("{}-", std::process::id());
    for entry in entries.flatten() {
        let ours = entry.file_name().to_str().is_some_and(|n| n.starts_with(&own));
        if !ours {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}
