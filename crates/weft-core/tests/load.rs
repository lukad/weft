//! Loads the fixtures in `tests/data` through every format Weft reads.
//!
//! `basic.fst` is `basic.vcd` converted with GTKWave's `vcd2fst`, so the value
//! tests run against both and must agree. Regenerate it with
//! `vcd2fst basic.vcd basic.fst` after changing the VCD.

use std::path::{Path, PathBuf};

use weft_core::format::{FormatContext, format_value};
use weft_core::model::{Encoding, TimeUnit, Timescale};
use weft_core::value::Unknown;
use weft_core::{Format, OpenOptions, Progress, Radix, Waveform};

/// The same waveform in each format.
const BASIC: &[&str] = &["basic.vcd", "basic.fst"];

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(name)
}

fn open(name: &str) -> Waveform {
    Waveform::open(&data(name), &OpenOptions::default(), &Progress::new()).unwrap()
}

/// Formats the value of `path` at time `t`.
fn sample(w: &Waveform, path: &str, t: u64, radix: Radix) -> Option<String> {
    let var = w.hierarchy.var(w.hierarchy.resolve_path(path).expect(path));
    w.ensure_loaded(&[var.signal]);
    let sig = w.signal(var.signal).expect("loaded");
    sig.value_at(t).map(|v| {
        let ctx = FormatContext {
            enum_map: var.enum_map.as_deref(),
            time: None,
        };
        format_value(&v, &Format::new(radix), &ctx)
    })
}

#[test]
fn hierarchy_and_metadata() {
    for (name, format) in BASIC.iter().zip(["VCD", "FST"]) {
        let w = open(name);
        assert_eq!(w.meta.format, format);
        assert_eq!(
            w.timescale(),
            Timescale {
                factor: 1,
                unit: TimeUnit::Ns
            },
            "{name}"
        );
        assert_eq!(&*w.time_table, &[0, 5, 10, 15, 20], "{name}");
        assert_eq!(w.end_time(), 20, "{name}");
        assert!(w.meta.version.contains("handwritten"), "{name}");

        let h = &w.hierarchy;
        let top = h.top_scopes()[0];
        assert_eq!(&*h.scope(top).name, "top", "{name}");
        assert_eq!(h.scope(top).vars.len(), 5, "{name}");
        let count = h.resolve_path("top.count[7:0]").unwrap();
        assert_eq!(h.var(count).encoding, Encoding::Bits(8), "{name}");
        assert_eq!(h.var(count).range, Some((7, 0)), "{name}");
        assert_eq!(
            h.var(h.resolve_path("top.temp").unwrap()).encoding,
            Encoding::Real,
            "{name}"
        );
        assert_eq!(
            h.var(h.resolve_path("top.tick").unwrap()).encoding,
            Encoding::Event,
            "{name}"
        );

        let clk = h.resolve_path("top.clk").unwrap();
        let alias = h.resolve_path("top.cpu.clk").unwrap();
        assert_eq!(h.var(clk).signal, h.var(alias).signal, "{name}: aliases share storage");
    }
}

#[test]
fn values_over_time() {
    for name in BASIC {
        let w = open(name);
        let at = |path, t, radix| sample(&w, path, t, radix);
        assert_eq!(at("top.clk", 0, Radix::Bin).as_deref(), Some("0"), "{name}");
        assert_eq!(at("top.clk", 7, Radix::Bin).as_deref(), Some("1"), "{name}");
        assert_eq!(at("top.count[7:0]", 9, Radix::Hex).as_deref(), Some("00"), "{name}");
        assert_eq!(
            at("top.count[7:0]", 10, Radix::Hex).as_deref(),
            Some("a5"),
            "{name}: last delta wins"
        );
        assert_eq!(at("top.count[7:0]", 20, Radix::Signed).as_deref(), Some("-1"), "{name}");
        assert_eq!(at("top.bus[3:0]", 0, Radix::Hex).as_deref(), Some("x"), "{name}");
        assert_eq!(at("top.bus[3:0]", 12, Radix::Bin).as_deref(), Some("zzzz"), "{name}");
        assert_eq!(at("top.bus[3:0]", 15, Radix::Bin).as_deref(), Some("1x01"), "{name}");
        assert_eq!(at("top.temp", 3, Radix::Hex).as_deref(), Some("1.5"), "{name}");
        assert_eq!(at("top.temp", 10, Radix::Hex).as_deref(), Some("-2.25"), "{name}");
        assert_eq!(
            at("top.cpu.pc[31:0]", 20, Radix::Hex).as_deref(),
            Some("deadbeef"),
            "{name}"
        );
        assert_eq!(
            at("top.cpu.wide[159:0]", 20, Radix::Hex).as_deref(),
            Some("8000000000000000000000000000000000000001"),
            "{name}"
        );
    }
}

#[test]
fn unknowns_are_classified() {
    for name in BASIC {
        let w = open(name);
        let bus = w.hierarchy.var(w.hierarchy.resolve_path("top.bus[3:0]").unwrap());
        w.ensure_loaded(&[bus.signal]);
        let sig = w.signal(bus.signal).unwrap();
        assert_eq!(sig.value_at(0).unwrap().unknown(), Some(Unknown::X), "{name}");
        assert_eq!(sig.value_at(10).unwrap().unknown(), Some(Unknown::HighZ), "{name}");
    }
}

#[test]
fn events_and_edges() {
    for name in BASIC {
        let w = open(name);
        let tick = w.hierarchy.var(w.hierarchy.resolve_path("top.tick").unwrap());
        let clk = w.hierarchy.var(w.hierarchy.resolve_path("top.clk").unwrap());
        w.ensure_loaded(&[tick.signal, clk.signal]);
        let tick = w.signal(tick.signal).unwrap();
        assert_eq!(tick.change_at(10).map(|k| tick.time_at(k)), Some(10), "{name}");

        let clk = w.signal(clk.signal).unwrap();
        let sigs = [clk.as_ref()];
        assert_eq!(weft_core::query::next_edge(sigs, 5), Some(10), "{name}");
        assert_eq!(weft_core::query::prev_edge(sigs, 15), Some(10), "{name}");
    }
}

#[test]
fn timescale_factor_and_snapshot() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("snapshots");
    let options = OpenOptions {
        snapshot_dir: Some(dir.clone()),
    };
    let progress = Progress::new();
    let w = Waveform::open(&data("ten_ps.vcd"), &options, &progress).unwrap();
    assert_eq!(
        w.timescale(),
        Timescale {
            factor: 10,
            unit: TimeUnit::Ps
        }
    );
    assert_eq!(progress.fraction(), Some(1.0));
    assert_eq!(w.meta.path, data("ten_ps.vcd"), "meta keeps the real path");
    let leftovers = std::fs::read_dir(&dir).unwrap().count();
    assert_eq!(leftovers, 0, "snapshot removed after an eager load");
}

#[test]
fn fst_snapshot_lives_with_the_waveform() {
    // Its own directory, the test above counts the files in its own.
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("snapshots-fst");
    let options = OpenOptions {
        snapshot_dir: Some(dir.clone()),
    };
    let progress = Progress::new();
    let w = Waveform::open(&data("basic.fst"), &options, &progress).unwrap();
    assert_eq!(progress.fraction(), Some(1.0));
    let files = || std::fs::read_dir(&dir).unwrap().count();
    assert_eq!(files(), 1, "FST reads signals from the snapshot later");
    assert_eq!(
        sample(&w, "top.cpu.pc[31:0]", 20, Radix::Hex).as_deref(),
        Some("deadbeef")
    );
    drop(w);
    assert_eq!(files(), 0, "snapshot removed with the waveform");
}

#[test]
fn stale_snapshots_are_removed() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("snapshots-stale");
    std::fs::create_dir_all(&dir).unwrap();
    // A process id that is not this one, as a quit or crashed run leaves it.
    let stale = dir.join(format!("{}-0-old.fst", std::process::id().wrapping_add(1)));
    std::fs::copy(data("basic.fst"), &stale).unwrap();
    let options = OpenOptions {
        snapshot_dir: Some(dir.clone()),
    };
    let w = Waveform::open(&data("basic.fst"), &options, &Progress::new()).unwrap();

    weft_core::source::remove_stale_snapshots(&dir);
    assert!(!stale.exists(), "left over snapshot removed");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "own snapshot kept");
    assert_eq!(
        sample(&w, "top.cpu.pc[31:0]", 20, Radix::Hex).as_deref(),
        Some("deadbeef")
    );
}

/// `basic.fst` with the byte at `offset` flipped.
fn damaged_fst(offset: usize) -> PathBuf {
    let mut bytes = std::fs::read(data("basic.fst")).unwrap();
    bytes[offset] ^= 0xff;
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("damaged-{offset}.fst"));
    std::fs::write(&path, bytes).unwrap();
    path
}

#[test]
fn damaged_fst_fails_cleanly() {
    // The FST reader panics on this one while it parses the header.
    let err = Waveform::open(&damaged_fst(338), &OpenOptions::default(), &Progress::new())
        .err()
        .expect("damaged file loaded");
    assert!(format!("{err:#}").contains("damaged"), "{err:#}");

    // This one opens and only panics once signal data is decoded.
    let w = Waveform::open(&damaged_fst(400), &OpenOptions::default(), &Progress::new()).unwrap();
    let ids: Vec<_> = w.hierarchy.var_ids().map(|id| w.hierarchy.var(id).signal).collect();
    // One at a time, so later loads show the backend survived a panic.
    for id in &ids {
        w.ensure_loaded(std::slice::from_ref(id));
    }
    assert!(ids.iter().all(|&id| w.is_loaded(id)), "failed signals settle as empty");
}

#[test]
fn rejects_non_waveforms() {
    let err = Waveform::open(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"),
        &OpenOptions::default(),
        &Progress::new(),
    );
    assert!(err.is_err());
}
