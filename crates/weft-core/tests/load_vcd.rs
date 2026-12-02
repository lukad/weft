use std::path::{Path, PathBuf};

use weft_core::format::{FormatContext, format_value};
use weft_core::model::{Encoding, TimeUnit, Timescale};
use weft_core::value::Unknown;
use weft_core::{Format, OpenOptions, Progress, Radix, Waveform};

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
    let w = open("basic.vcd");
    assert_eq!(w.meta.format, "VCD");
    assert_eq!(
        w.timescale(),
        Timescale {
            factor: 1,
            unit: TimeUnit::Ns
        }
    );
    assert_eq!(&*w.time_table, &[0, 5, 10, 15, 20]);
    assert_eq!(w.end_time(), 20);
    assert!(w.meta.version.contains("handwritten"));

    let h = &w.hierarchy;
    let top = h.top_scopes()[0];
    assert_eq!(&*h.scope(top).name, "top");
    assert_eq!(h.scope(top).vars.len(), 5);
    let count = h.resolve_path("top.count[7:0]").unwrap();
    assert_eq!(h.var(count).encoding, Encoding::Bits(8));
    assert_eq!(h.var(count).range, Some((7, 0)));
    assert_eq!(h.var(h.resolve_path("top.temp").unwrap()).encoding, Encoding::Real);
    assert_eq!(h.var(h.resolve_path("top.tick").unwrap()).encoding, Encoding::Event);

    let clk = h.resolve_path("top.clk").unwrap();
    let alias = h.resolve_path("top.cpu.clk").unwrap();
    assert_eq!(h.var(clk).signal, h.var(alias).signal, "aliases share storage");
}

#[test]
fn values_over_time() {
    let w = open("basic.vcd");
    assert_eq!(sample(&w, "top.clk", 0, Radix::Bin).as_deref(), Some("0"));
    assert_eq!(sample(&w, "top.clk", 7, Radix::Bin).as_deref(), Some("1"));
    assert_eq!(sample(&w, "top.count[7:0]", 9, Radix::Hex).as_deref(), Some("00"));
    assert_eq!(
        sample(&w, "top.count[7:0]", 10, Radix::Hex).as_deref(),
        Some("a5"),
        "last delta wins"
    );
    assert_eq!(sample(&w, "top.count[7:0]", 20, Radix::Signed).as_deref(), Some("-1"));
    assert_eq!(sample(&w, "top.bus[3:0]", 0, Radix::Hex).as_deref(), Some("x"));
    assert_eq!(sample(&w, "top.bus[3:0]", 12, Radix::Bin).as_deref(), Some("zzzz"));
    assert_eq!(sample(&w, "top.bus[3:0]", 15, Radix::Bin).as_deref(), Some("1x01"));
    assert_eq!(sample(&w, "top.temp", 3, Radix::Hex).as_deref(), Some("1.5"));
    assert_eq!(sample(&w, "top.temp", 10, Radix::Hex).as_deref(), Some("-2.25"));
    assert_eq!(
        sample(&w, "top.cpu.pc[31:0]", 20, Radix::Hex).as_deref(),
        Some("deadbeef")
    );
    assert_eq!(
        sample(&w, "top.cpu.wide[159:0]", 20, Radix::Hex).as_deref(),
        Some("8000000000000000000000000000000000000001")
    );
}

#[test]
fn unknowns_are_classified() {
    let w = open("basic.vcd");
    let bus = w.hierarchy.var(w.hierarchy.resolve_path("top.bus[3:0]").unwrap());
    w.ensure_loaded(&[bus.signal]);
    let sig = w.signal(bus.signal).unwrap();
    assert_eq!(sig.value_at(0).unwrap().unknown(), Some(Unknown::X));
    assert_eq!(sig.value_at(10).unwrap().unknown(), Some(Unknown::HighZ));
}

#[test]
fn events_and_edges() {
    let w = open("basic.vcd");
    let tick = w.hierarchy.var(w.hierarchy.resolve_path("top.tick").unwrap());
    let clk = w.hierarchy.var(w.hierarchy.resolve_path("top.clk").unwrap());
    w.ensure_loaded(&[tick.signal, clk.signal]);
    let tick = w.signal(tick.signal).unwrap();
    assert_eq!(tick.change_at(10).map(|k| tick.time_at(k)), Some(10));

    let clk = w.signal(clk.signal).unwrap();
    let sigs = [clk.as_ref()];
    assert_eq!(weft_core::query::next_edge(sigs, 5), Some(10));
    assert_eq!(weft_core::query::prev_edge(sigs, 15), Some(10));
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
fn rejects_non_waveforms() {
    let err = Waveform::open(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"),
        &OpenOptions::default(),
        &Progress::new(),
    );
    assert!(err.is_err());
}
