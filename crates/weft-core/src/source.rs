//! The seam between file formats and the rest of Weft.
//!
//! A [`WaveFormat`] turns a file into a [`Loaded`] hierarchy plus a
//! [`SignalBackend`]. The backend loads [`SignalData`] on demand, and
//! [`Waveform`] caches it. Adding a format means implementing these traits
//! and registering the format in [`formats`].

use std::any::Any;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek as _, SeekFrom, Write as _};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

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

/// `data` moved `shift` ticks later in time, or earlier when negative, as
/// a row with a time shift shows it. At time `t` it has the value `data`
/// has at `t - shift`. Changes moved before time 0 all land on 0, where the
/// last of them wins.
pub fn shifted(data: Arc<dyn SignalData>, shift: i64) -> Arc<dyn SignalData> {
    if shift == 0 {
        return data;
    }
    Arc::new(Shifted { data, shift })
}

struct Shifted {
    data: Arc<dyn SignalData>,
    shift: i64,
}

impl Shifted {
    /// The time in `data` that shows at `t`, `None` before `data` starts.
    fn source_time(&self, t: Time) -> Option<Time> {
        match self.shift {
            s if s > 0 => t.checked_sub(s.unsigned_abs()),
            s => Some(t.saturating_add(s.unsigned_abs())),
        }
    }
}

impl SignalData for Shifted {
    fn change_count(&self) -> usize {
        self.data.change_count()
    }

    fn time_at(&self, k: usize) -> Time {
        let t = self.data.time_at(k);
        match self.shift {
            s if s > 0 => t.saturating_add(s.unsigned_abs()),
            s => t.saturating_sub(s.unsigned_abs()),
        }
    }

    fn value(&self, k: usize) -> Value<'_> {
        self.data.value(k)
    }

    fn change_at(&self, t: Time) -> Option<usize> {
        self.data.change_at(self.source_time(t)?)
    }

    fn change_after(&self, t: Time) -> Option<usize> {
        match self.source_time(t) {
            Some(t) => self.data.change_after(t),
            None => (self.change_count() > 0).then_some(0),
        }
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

    /// Loads `path`. Call `opened` once the file is open and will not be
    /// opened by path again. `path` may be a snapshot, and its name goes
    /// away at that point, so a load that dies later leaves no file behind.
    fn load(&self, path: &Path, progress: &Progress, opened: &dyn Fn()) -> Result<Loaded>;

    /// True when `load` memory maps the file. A writer that truncates a
    /// mapped file kills the process with a bus error that nothing can
    /// catch, so these formats load from a snapshot.
    fn maps_file(&self) -> bool {
        false
    }

    /// True when signals are read from the file after `load` returns. The
    /// file is read in place, and [`Waveform`] drops what it reads once the
    /// file has changed.
    fn reads_lazily(&self) -> bool {
        false
    }
}

#[derive(Clone, Debug, Default)]
pub struct OpenOptions {
    /// Where formats that memory map their file get a snapshot to parse. On
    /// APFS and btrfs the copy is a cheap clone. It only exists during the
    /// load. Other formats read the file in place and never use it.
    pub snapshot_dir: Option<PathBuf>,
}

/// Size and modification time of a file, to tell whether it was rewritten.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
}

impl FileStamp {
    pub fn of(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        Some(Self {
            len: meta.len(),
            modified: meta.modified().ok(),
        })
    }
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
    /// Set for formats that keep reading the file after the load.
    source: Option<LazySource>,
}

impl Waveform {
    /// Detects the format and loads `path`. Blocks, so call it off the UI thread.
    pub fn open(path: &Path, options: &OpenOptions, progress: &Progress) -> Result<Waveform> {
        let started = Instant::now();
        let file_size = std::fs::metadata(path)
            .with_context(|| format!("cannot read {}", path.display()))?
            .len();
        if is_gzip(path) {
            return Self::open_gzip(path, file_size, options, progress, started);
        }
        let Some(format) = formats::all().iter().find(|f| f.detect(path)) else {
            bail!("{} is not a supported waveform file", path.display());
        };
        Self::load(*format, path, None, file_size, options, progress, started)
    }

    /// Unpacks a gzip file, like `sim.vcd.gz`, into a snapshot and loads
    /// that. The snapshot goes away once it is read, so only formats that
    /// load into memory can come compressed.
    fn open_gzip(
        path: &Path,
        file_size: u64,
        options: &OpenOptions,
        progress: &Progress,
        started: Instant,
    ) -> Result<Waveform> {
        let dir = options.snapshot_dir.clone().unwrap_or_else(std::env::temp_dir);
        let unpacked = Snapshot::unpack(path, &dir, progress)?;
        let Some(format) = formats::all().iter().find(|f| f.detect(&unpacked.path)) else {
            bail!("{} holds no supported waveform file", path.display());
        };
        if format.reads_lazily() {
            bail!(
                "{} is a compressed {} file, which Weft opens only once it is unpacked",
                path.display(),
                format.name()
            );
        }
        Self::load(*format, path, Some(unpacked), file_size, options, progress, started)
    }

    /// Loads `path`, or `unpacked` in its place when it came compressed.
    fn load(
        format: &dyn WaveFormat,
        path: &Path,
        unpacked: Option<Snapshot>,
        file_size: u64,
        options: &OpenOptions,
        progress: &Progress,
        started: Instant,
    ) -> Result<Waveform> {
        let snapshot = match &options.snapshot_dir {
            _ if unpacked.is_some() => unpacked,
            Some(dir) if format.maps_file() => match Snapshot::create(path, dir) {
                Ok(snapshot) => Some(snapshot),
                // A full disk should not keep the file from opening. Reading
                // it in place is only unsafe while a writer truncates it.
                Err(e) => {
                    log::warn!("reading {} without a snapshot: {e:#}", path.display());
                    None
                }
            },
            _ => None,
        };
        let load_path = snapshot.as_ref().map_or(path, |s| s.path.as_path());
        // Dropped before the snapshot, on every way out of this function.
        let read_ahead = snapshot.as_ref().and_then(|s| ReadAhead::start(&s.path));
        // Taken before reading, so a write that lands during the load still
        // counts as a change afterwards.
        let source = format.reads_lazily().then(|| LazySource {
            path: path.to_path_buf(),
            stamp: FileStamp::of(path),
            changed: AtomicBool::new(false),
        });
        let opened = || {
            if let Some(snapshot) = &snapshot {
                snapshot.remove();
            }
        };
        // Parsers index and unwrap their way through damaged files. A panic
        // here would unwind out of a background thread and take the app with
        // it, so it becomes a load error like any other.
        let loaded = catch_unwind(AssertUnwindSafe(|| format.load(load_path, progress, &opened)))
            .unwrap_or_else(|panic| {
                Err(anyhow!(
                    "the file looks damaged, the {} reader gave up: {}",
                    format.name(),
                    panic_message(&*panic)
                ))
            })
            .with_context(|| format!("failed to load {}", path.display()))?;
        drop(read_ahead);
        drop(snapshot);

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
            source,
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

    /// True once a fetch found the file of a lazily read format rewritten,
    /// truncated or gone. It stays true. Signals fetched from then on have
    /// no data, and only a new load brings them back.
    pub fn source_changed(&self) -> bool {
        self.source.as_ref().is_some_and(|s| s.changed.load(Ordering::Relaxed))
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
        let changed = || self.source.as_ref().is_some_and(LazySource::check);
        let loaded = {
            let mut backend = self.backend.lock().unwrap();
            // The file is checked on both sides of the read. Bytes of a
            // rewritten file, decoded with the index of the old one, could
            // pass for data.
            if changed() {
                None
            } else {
                // Caught inside the lock, so a panic does not poison the backend.
                let loaded = catch_unwind(AssertUnwindSafe(|| backend.load(&missing))).ok();
                loaded.filter(|_| !changed())
            }
        };
        let mut cache = self.cache.write().unwrap();
        match loaded {
            Some(loaded) => {
                for (id, data) in loaded {
                    cache.insert(id, data);
                }
            }
            // Lazy readers can still trip over a damaged block long after the
            // header parsed, and a changed file gives nothing to trust. Those
            // signals show no data instead of loading forever.
            None => {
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

/// The file of a format that reads lazily, and what it looked like when it
/// was loaded.
struct LazySource {
    path: PathBuf,
    stamp: Option<FileStamp>,
    changed: AtomicBool,
}

impl LazySource {
    /// True when the file is no longer the one that was loaded.
    fn check(&self) -> bool {
        if FileStamp::of(&self.path) != self.stamp {
            self.changed.store(true, Ordering::Relaxed);
        }
        self.changed.load(Ordering::Relaxed)
    }
}

/// A waveform file's name without its extension, and without `.gz` too
/// when it came compressed: `sim` for `sim.vcd.gz`.
pub fn wave_stem(path: &Path) -> &str {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("wave");
    let name = name.strip_suffix(".gz").unwrap_or(name);
    match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => name,
    }
}

/// Whether a file starts like a gzip file.
fn is_gzip(path: &Path) -> bool {
    let mut magic = [0u8; 2];
    File::open(path).and_then(|mut f| f.read_exact(&mut magic)).is_ok() && magic == [0x1f, 0x8b]
}

/// A reader that adds the bytes it reads to a count.
struct Counted<R> {
    inner: R,
    done: Arc<AtomicU64>,
}

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.done.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

/// Set when the app quits. No snapshot is made from then on.
static SNAPSHOTS_CLOSED: AtomicBool = AtomicBool::new(false);

/// A temporary copy of the input file for the length of a load.
struct Snapshot {
    path: PathBuf,
}

impl Snapshot {
    fn create(source: &Path, dir: &Path) -> Result<Snapshot> {
        let name = source.file_name().and_then(|n| n.to_str()).unwrap_or("wave");
        let snapshot = Self::new(dir, name)?;
        std::fs::copy(source, &snapshot.path).with_context(|| format!("cannot snapshot {}", source.display()))?;
        snapshot.check_open()?;
        Ok(snapshot)
    }

    /// Unpacks a gzip file into a snapshot, counting the compressed bytes
    /// read as progress. A file of several gzip members, as `cat` of two
    /// `.gz` files makes, unpacks whole.
    fn unpack(source: &Path, dir: &Path, progress: &Progress) -> Result<Snapshot> {
        let name = source.file_stem().and_then(|n| n.to_str()).unwrap_or("wave");
        let snapshot = Self::new(dir, name)?;
        let file = File::open(source).with_context(|| format!("cannot read {}", source.display()))?;
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        progress.total.store(len.max(1), Ordering::Relaxed);
        let counted = Counted {
            inner: BufReader::new(file),
            done: progress.done.clone(),
        };
        let mut gz = flate2::read::MultiGzDecoder::new(counted);
        let out = File::create(&snapshot.path).with_context(|| format!("cannot create {}", snapshot.path.display()))?;
        let mut out = BufWriter::new(out);
        std::io::copy(&mut gz, &mut out)
            .and_then(|_| out.flush())
            .with_context(|| format!("cannot unpack {}", source.display()))?;
        progress.done.store(0, Ordering::Relaxed);
        snapshot.check_open()?;
        Ok(snapshot)
    }

    /// A snapshot named for this process, so the sweep at startup can tell
    /// whose it is. From here on the drop removes whatever the copy leaves,
    /// also the partial file of a copy that ran out of space.
    fn new(dir: &Path, name: &str) -> Result<Snapshot> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
        let name = format!(
            "{}-{}-{name}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let snapshot = Snapshot { path: dir.join(name) };
        snapshot.check_open()?;
        Ok(snapshot)
    }

    /// Fails once the app quits. The quit sweep may have run while a copy
    /// was on its way.
    fn check_open(&self) -> Result<()> {
        if SNAPSHOTS_CLOSED.load(Ordering::SeqCst) {
            bail!("the app is quitting");
        }
        Ok(())
    }

    /// Removes the name. On Unix a file that is open or mapped keeps its
    /// data until it is closed, so the parser reads on. Windows refuses to
    /// remove a mapped file, and there the drop tries again after the load.
    fn remove(&self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        self.remove();
    }
}

/// Reads a file into the page cache while a parser works through it.
///
/// A fresh clone shares its blocks with the original but none of the cached
/// pages, so a memory mapped parse would wait on the disk one page fault at
/// a time. A 7.4 GB VCD took 5.2 to 6.8 s that way, 4.2 to 4.8 s with these
/// readers, and 4.0 to 4.3 s from the cached original.
struct ReadAhead {
    stop: Arc<AtomicBool>,
    readers: Vec<JoinHandle<()>>,
}

impl ReadAhead {
    const READERS: u64 = 4;
    /// Small enough that a reader notices the stop flag soon.
    const CHUNK: usize = 4 << 20;
    /// Below this the parser is done before a reader has started.
    const MIN_LEN: u64 = 16 << 20;

    /// The readers open the file here, before the caller removes its name.
    fn start(path: &Path) -> Option<ReadAhead> {
        let len = std::fs::metadata(path).ok()?.len();
        if len < Self::MIN_LEN {
            return None;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let stripe = len.div_ceil(Self::READERS);
        let readers = (0..Self::READERS)
            .filter_map(|i| {
                let mut file = File::open(path).ok()?;
                let stop = stop.clone();
                let read = move || {
                    let (mut at, end) = (i * stripe, ((i + 1) * stripe).min(len));
                    if file.seek(SeekFrom::Start(at)).is_err() {
                        return;
                    }
                    let mut buf = vec![0u8; Self::CHUNK];
                    while at < end && !stop.load(Ordering::Relaxed) {
                        match file.read(&mut buf) {
                            Ok(n) if n > 0 => at += n as u64,
                            _ => break,
                        }
                    }
                };
                std::thread::Builder::new()
                    .name("weft read-ahead".into())
                    .spawn(read)
                    .ok()
            })
            .collect();
        Some(ReadAhead { stop, readers })
    }
}

impl Drop for ReadAhead {
    /// Waits for the readers, so their handles are closed and the snapshot
    /// is gone for good when the load returns.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for reader in self.readers.drain(..) {
            let _ = reader.join();
        }
    }
}

/// Removes the snapshots in `dir` that other processes left behind. A
/// snapshot only lives for the length of a load, so these are from a Weft
/// that was killed while it copied one. Call this at startup.
///
/// Snapshots of this process stay. One that another running Weft is loading
/// from is safe as well: Windows refuses to remove an open file, and on
/// Unix the open handle keeps reading after the name is gone.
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

/// Removes the snapshots of this process in `dir` and makes no new ones.
/// Call this when the app quits, where a load still running on a background
/// thread is cut off before it can clean up after itself.
pub fn close_snapshots(dir: &Path) {
    SNAPSHOTS_CLOSED.store(true, Ordering::SeqCst);
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let own = format!("{}-", std::process::id());
    for entry in entries.flatten() {
        if entry.file_name().to_str().is_some_and(|n| n.starts_with(&own)) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::HierarchyBuilder;

    /// Changes at the given times.
    struct Times(Vec<Time>);

    impl SignalData for Times {
        fn change_count(&self) -> usize {
            self.0.len()
        }

        fn time_at(&self, k: usize) -> Time {
            self.0[k]
        }

        fn value(&self, _k: usize) -> Value<'_> {
            Value::Event
        }
    }

    #[test]
    fn a_shifted_signal_changes_later_or_earlier() {
        let data: Arc<dyn SignalData> = Arc::new(Times(vec![0, 10, 20]));
        let later = shifted(data.clone(), 5);
        let times: Vec<Time> = (0..3).map(|k| later.time_at(k)).collect();
        assert_eq!(times, [5, 15, 25]);
        assert_eq!(later.change_at(4), None, "no value before the first change");
        assert_eq!(later.change_at(5), Some(0));
        assert_eq!(later.change_at(24), Some(1));
        assert_eq!(later.change_after(0), Some(0));
        assert_eq!(later.change_after(15), Some(2));
        assert_eq!(later.change_after(25), None);

        // Earlier: the changes before time 0 land on 0, the last one wins.
        let earlier = shifted(data.clone(), -12);
        let times: Vec<Time> = (0..3).map(|k| earlier.time_at(k)).collect();
        assert_eq!(times, [0, 0, 8]);
        assert_eq!(earlier.change_at(0), Some(1));
        assert_eq!(earlier.change_at(7), Some(1));
        assert_eq!(earlier.change_at(8), Some(2));
        assert_eq!(earlier.change_after(0), Some(2));
        assert_eq!(earlier.change_after(8), None);

        assert!(Arc::ptr_eq(&shifted(data.clone(), 0), &data), "no shift, no wrapper");
    }

    struct NoSignals;

    impl SignalBackend for NoSignals {
        fn load(&mut self, _signals: &[SignalId]) -> Vec<(SignalId, Arc<dyn SignalData>)> {
            Vec::new()
        }
    }

    /// What a [`Fake`] load saw of the path it was given.
    #[derive(Clone, Debug, PartialEq)]
    struct Seen {
        path: PathBuf,
        there_before_opened: bool,
        there_after_opened: bool,
    }

    /// A format that records its path around the `opened` call.
    #[derive(Default)]
    struct Fake {
        maps: bool,
        panics: bool,
        seen: Mutex<Option<Seen>>,
    }

    impl WaveFormat for Fake {
        fn name(&self) -> &'static str {
            "fake"
        }

        fn detect(&self, _path: &Path) -> bool {
            true
        }

        fn load(&self, path: &Path, _progress: &Progress, opened: &dyn Fn()) -> Result<Loaded> {
            let there_before_opened = path.exists();
            // As a parser does: open first, then report.
            let file = File::open(path)?;
            opened();
            *self.seen.lock().unwrap() = Some(Seen {
                path: path.to_path_buf(),
                there_before_opened,
                there_after_opened: path.exists(),
            });
            drop(file);
            if self.panics {
                panic!("the parser gave up");
            }
            Ok(Loaded {
                hierarchy: HierarchyBuilder::new().finish(),
                timescale: None,
                time_table: Arc::from([]),
                date: String::new(),
                version: String::new(),
                backend: Box::new(NoSignals),
            })
        }

        fn maps_file(&self) -> bool {
            self.maps
        }
    }

    /// A fresh directory with a `source` file of `len` bytes in it.
    fn scratch(name: &str, len: usize) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("weft-source-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("source");
        std::fs::write(&source, vec![b'x'; len]).unwrap();
        (dir, source)
    }

    fn load(format: &Fake, source: &Path, snapshots: &Path) -> Result<Waveform> {
        let options = OpenOptions {
            snapshot_dir: Some(snapshots.to_path_buf()),
        };
        Waveform::load(format, source, None, 0, &options, &Progress::new(), Instant::now())
    }

    fn files(dir: &Path) -> usize {
        std::fs::read_dir(dir).map_or(0, |entries| entries.count())
    }

    /// Writes `data` gzipped to `path`, in `members` gzip members.
    fn gzip(path: &Path, data: &[u8], members: usize) {
        use std::io::Write as _;
        let mut out = Vec::new();
        for chunk in data.chunks(data.len().div_ceil(members)) {
            let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            gz.write_all(chunk).unwrap();
            out.extend(gz.finish().unwrap());
        }
        std::fs::write(path, out).unwrap();
    }

    fn test_data(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(name)
    }

    #[test]
    fn a_stem_drops_the_extension_and_gz() {
        for (path, stem) in [
            ("/w/sim.vcd", "sim"),
            ("/w/sim.vcd.gz", "sim"),
            ("/w/run.1.fst", "run.1"),
            ("/w/.vcd", ".vcd"),
            ("/w/dump", "dump"),
        ] {
            assert_eq!(wave_stem(Path::new(path)), stem, "{path}");
        }
    }

    #[test]
    fn a_gzipped_vcd_opens_like_the_plain_one() {
        let (dir, _) = scratch("gzip", 0);
        let snapshots = dir.join("snapshots");
        let options = OpenOptions {
            snapshot_dir: Some(snapshots.clone()),
        };
        let plain = Waveform::open(&test_data("basic.vcd"), &options, &Progress::new()).unwrap();
        let vcd = std::fs::read(test_data("basic.vcd")).unwrap();
        // Two members, as `cat a.gz b.gz` writes, unpack as one file.
        for members in [1, 2] {
            let packed = dir.join("basic.vcd.gz");
            gzip(&packed, &vcd, members);
            let wave = Waveform::open(&packed, &options, &Progress::new()).unwrap();
            assert_eq!(wave.meta.format, "VCD");
            assert_eq!(wave.meta.path, packed);
            assert_eq!(wave.time_table, plain.time_table);
            assert_eq!(wave.hierarchy.var_ids().count(), plain.hierarchy.var_ids().count());
            assert_eq!(files(&snapshots), 0, "the unpacked copy goes after the load");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_gzip_file_must_hold_a_waveform_that_loads_into_memory() {
        let (dir, _) = scratch("gzip-bad", 0);
        let snapshots = dir.join("snapshots");
        let options = OpenOptions {
            snapshot_dir: Some(snapshots.clone()),
        };
        let fst = dir.join("basic.fst.gz");
        gzip(&fst, &std::fs::read(test_data("basic.fst")).unwrap(), 1);
        let text = dir.join("notes.txt.gz");
        gzip(&text, b"no waveform here\n", 1);
        let cut = dir.join("cut.vcd.gz");
        let mut packed = Vec::new();
        {
            use std::io::Write as _;
            let mut gz = flate2::write::GzEncoder::new(&mut packed, flate2::Compression::fast());
            gz.write_all(&std::fs::read(test_data("basic.vcd")).unwrap()).unwrap();
        }
        std::fs::write(&cut, &packed[..packed.len() / 2]).unwrap();
        let error = |path: &Path| match Waveform::open(path, &options, &Progress::new()) {
            Ok(_) => panic!("{} opened", path.display()),
            Err(e) => format!("{e:#}"),
        };
        assert_eq!(
            error(&fst),
            format!(
                "{} is a compressed FST file, which Weft opens only once it is unpacked",
                fst.display()
            )
        );
        assert_eq!(
            error(&text),
            format!("{} holds no supported waveform file", text.display())
        );
        assert!(
            error(&cut).starts_with(&format!("cannot unpack {}", cut.display())),
            "{}",
            error(&cut)
        );
        assert_eq!(files(&snapshots), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_mapped_load_reads_a_snapshot_that_is_gone_afterwards() {
        let (dir, source) = scratch("mapped", 64);
        let snapshots = dir.join("snapshots");
        let format = Fake {
            maps: true,
            ..Fake::default()
        };
        let wave = load(&format, &source, &snapshots).unwrap();
        let seen = format.seen.lock().unwrap().clone().unwrap();
        assert!(seen.path.starts_with(&snapshots), "{seen:?}");
        assert!(seen.there_before_opened);
        // Unix drops the name while the parser still reads. Windows may
        // keep it until the load is over.
        if cfg!(unix) {
            assert!(!seen.there_after_opened, "the name goes once the file is open");
        }
        assert_eq!(files(&snapshots), 0);
        assert_eq!(wave.meta.path, source, "meta keeps the real path");
        assert!(!wave.source_changed());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_load_that_panics_leaves_no_snapshot() {
        let (dir, source) = scratch("panics", 64);
        let snapshots = dir.join("snapshots");
        let format = Fake {
            maps: true,
            panics: true,
            ..Fake::default()
        };
        let err = load(&format, &source, &snapshots).err().expect("the load panicked");
        assert!(format!("{err:#}").contains("the parser gave up"), "{err:#}");
        assert_eq!(files(&snapshots), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn other_formats_read_the_file_in_place() {
        let (dir, source) = scratch("in-place", 64);
        let snapshots = dir.join("snapshots");
        let format = Fake::default();
        load(&format, &source, &snapshots).unwrap();
        let seen = format.seen.lock().unwrap().clone().unwrap();
        assert_eq!(seen.path, source);
        assert!(seen.there_after_opened, "the original is never removed");
        assert!(!snapshots.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn read_ahead_covers_large_files_only() {
        let (dir, small) = scratch("read-ahead", 1024);
        assert!(ReadAhead::start(&small).is_none());
        let large = dir.join("large");
        std::fs::write(&large, vec![0u8; ReadAhead::MIN_LEN as usize + 1]).unwrap();
        let read_ahead = ReadAhead::start(&large).expect("large enough");
        assert_eq!(read_ahead.readers.len(), ReadAhead::READERS as usize);
        // The readers have the file open, so they finish without its name.
        std::fs::remove_file(&large).unwrap();
        drop(read_ahead);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
