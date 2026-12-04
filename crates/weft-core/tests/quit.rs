//! The quit sweep. It closes snapshots for the whole process, so it has a
//! test binary to itself.

use std::path::Path;

use weft_core::{OpenOptions, Progress, Waveform};

#[test]
fn quitting_removes_own_snapshots_and_makes_no_more() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("snapshots-quit");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let vcd = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/basic.vcd");
    // As a load leaves it that the quit cuts off between copy and parse.
    let own = dir.join(format!("{}-0-basic.vcd", std::process::id()));
    std::fs::copy(&vcd, &own).unwrap();
    // Another Weft that is still running owns this one.
    let other = dir.join(format!("{}-0-basic.vcd", std::process::id().wrapping_add(1)));
    std::fs::copy(&vcd, &other).unwrap();

    weft_core::source::close_snapshots(&dir);
    assert!(!own.exists(), "own snapshot removed");
    assert!(other.exists(), "the snapshot of another process stays");

    // A load that starts after the sweep reads in place and leaves nothing.
    let options = OpenOptions {
        snapshot_dir: Some(dir.clone()),
    };
    Waveform::open(&vcd, &options, &Progress::new()).unwrap();
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no new snapshot");
}
