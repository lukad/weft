//! Imports GTKWave save files against the waveforms in `tests/data`.
//!
//! `basic.gtkw` is written as GTKWave saves a view of `basic.vcd`, on another
//! machine, so its paths only work relative to where it was saved.

use std::path::{Path, PathBuf};

use weft_core::{OpenOptions, Progress, Radix, Waveform};
use weft_core::{bit, gtkw};

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(name)
}

fn open(path: &Path) -> Waveform {
    Waveform::open(path, &OpenOptions::default(), &Progress::new()).unwrap()
}

#[test]
fn a_saved_view_finds_its_waveform_and_signals() {
    let import = gtkw::read(&data("basic.gtkw")).unwrap();
    let wave_path = import.waveform().unwrap().to_path_buf();
    assert_eq!(wave_path, data("basic.vcd"));
    assert_eq!(import.view.maps, [data("count.map")]);
    assert!(import.warnings.is_empty(), "{:?}", import.warnings);

    let wave = open(&wave_path);
    let mut view = import.view;
    gtkw::fit_timescale(&mut view, wave.timescale());
    let h = &wave.hierarchy;
    for e in view.signals.iter().filter(|e| e.group.is_none()) {
        // The dump has the vector the bits of a combined one came from.
        let path = match bit::split_combined(&e.path) {
            Some((_, bits)) => bit::whole_vector(&bits).unwrap(),
            None => e.path.clone(),
        };
        let id = h.resolve_path(&path).unwrap_or_else(|| panic!("{path} not found"));
        assert_eq!(h.var_path(id), path, "the path names the variable itself");
    }
    let rows: Vec<_> = view
        .signals
        .iter()
        .map(|e| (e.group.as_deref().unwrap_or(&e.path), e.depth, e.radix))
        .collect();
    assert_eq!(
        rows,
        [
            ("top.clk", 0, Some(Radix::Bin)),
            ("top.count[7:0]", 0, Some(Radix::Hex)),
            ("Below: the CPU", 0, None),
            ("CPU", 0, None),
            ("top.cpu.pc[31:0]", 1, Some(Radix::Hex)),
            ("Clocks", 1, None),
            ("top.cpu.clk", 2, Some(Radix::Bin)),
            ("top.count[7:0]", 0, Some(Radix::Signed)),
            ("top.temp", 0, Some(Radix::Float)),
            (
                "#{top.bus[3:0]} top.bus[3] top.bus[2] top.bus[1] top.bus[0]",
                0,
                Some(Radix::Ascii)
            ),
            ("top.bus[3:0]", 0, None),
        ]
    );
    assert_eq!(view.signals[1].alias.as_deref(), Some("state"));
    assert_eq!(view.signals[1].map, Some(data("count.map")));
    assert_eq!(view.signals[4].color, Some(1), "blue");
    assert!(view.signals[5].collapsed);
    assert_eq!(view.signals[7].height, Some(3));
    assert!(view.signals[7].analog.is_some());
    assert_eq!(view.cursor, Some(15));
    let markers: Vec<_> = view.markers.iter().map(|m| (m.name.as_str(), m.time)).collect();
    assert_eq!(markers, [("start", 10), ("C", 20)]);
    assert_eq!(view.viewport.unwrap().ticks_per_px, 4.0 / 200.0);
}

#[test]
fn times_follow_the_timescale() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("gtkw-ten-ps");
    std::fs::create_dir_all(&dir).unwrap();
    let gtkw_path = dir.join("view.gtkw");
    // GTKWave counts `10 ps` in ps, so the change at tick 3 is at 30.
    let text = format!(
        "[dumpfile] \"{}\"\n[timestart] 20\n*-1.0 30 70\n@28\ntb.sig\n",
        data("ten_ps.vcd").display()
    );
    std::fs::write(&gtkw_path, text).unwrap();
    let import = gtkw::read(&gtkw_path).unwrap();
    let wave = open(import.waveform().unwrap());
    let mut view = import.view;
    gtkw::fit_timescale(&mut view, wave.timescale());
    assert!(wave.time_table.contains(&3) && wave.time_table.contains(&7));
    assert_eq!(view.cursor, Some(3));
    assert_eq!(view.markers[0].time, 7);
    assert_eq!(view.viewport.unwrap().start, 2.0);
    std::fs::remove_dir_all(dir).unwrap();
}
