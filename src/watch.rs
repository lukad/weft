//! Watches the open waveform and reports when it has been rewritten.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context as _, Result};
use futures::channel::mpsc::{UnboundedReceiver, unbounded};
use notify::{EventKind, RecursiveMode};
use notify_debouncer_full::{DebounceEventResult, Debouncer, RecommendedCache, new_debouncer};

pub struct FileWatcher {
    _debouncer: Debouncer<notify::RecommendedWatcher, RecommendedCache>,
}

impl FileWatcher {
    /// Starts watching `path`. The receiver yields once per burst of writes,
    /// after the file has been quiet for a moment.
    pub fn new(path: &Path) -> Result<(Self, UnboundedReceiver<()>)> {
        let (tx, rx) = unbounded();
        let name = path.file_name().context("path has no file name")?.to_owned();
        let dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .to_path_buf();
        let mut debouncer = new_debouncer(Duration::from_millis(400), None, move |result: DebounceEventResult| {
            let Ok(events) = result else {
                return;
            };
            let touched = events.iter().any(|e| {
                matches!(e.kind, EventKind::Modify(_) | EventKind::Create(_))
                    && e.paths.iter().any(|p| p.file_name() == Some(name.as_os_str()))
            });
            if touched {
                tx.unbounded_send(()).ok();
            }
        })?;
        // Watching the directory also catches editors and simulators that
        // write a new file and rename it over the old one.
        debouncer.watch(&dir, RecursiveMode::NonRecursive)?;
        Ok((Self { _debouncer: debouncer }, rx))
    }
}
