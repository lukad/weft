//! GTKWave save files (`.gtkw`), imported as a [`ViewFile`] so the views a
//! GTKWave user saved open in Weft.
//!
//! A save file is a list of lines. `[name] value` lines hold settings, most
//! of them about GTKWave's window. `*` holds the zoom and the marker times.
//! `@` sets the trace flags, in hex, of the rows after it. `-` adds a blank
//! row: a comment, a separator, or the start or end of a group. `^` names
//! the translate filter file or process of the rows after it, `+{alias}`
//! names the next row, and any other line is a signal by its full path.
//! The reading follows GTKWave's own, `parsewavline` in `savefile.c`, and
//! the flag bits are those of `TraceEntFlagBits` in its `analyzer.h`.
//!
//! A single bit of a vector, `(3)top.bus[7:0]`, keeps that path, which is
//! also how Weft knows a bit row, and so does a vector combined from single
//! bits, `#{name} bit bit ...`, see [`crate::bit`]. A row's time shift, from
//! the last `>` line, becomes the entry's. What Weft cannot show is left out
//! or shown without it, with a warning: bits a wildcard picks, bits of one
//! vector shifted by different times, and transaction filters. Blank rows
//! are left out, and a comment becomes a group header without rows.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};

use crate::analog::{Analog, Interpolation, Scale};
use crate::bit;
use crate::filter::{FilterRadix, FilterSpec, absolute_path, is_bare};
use crate::format::Gray;
use crate::model::{Time, Timescale};
use crate::value::Radix;
use crate::view_file::{MarkerEntry, SignalEntry, ViewFile};
use crate::viewport::Viewport;

pub const EXTENSION: &str = "gtkw";

/// Whether `path` names a GTKWave save file.
pub fn is_gtkw(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case(EXTENSION))
}

/// Trace flag bits, from `TraceEntFlagBits` in GTKWave's `analyzer.h`.
mod flag {
    pub const HEX: u64 = 1 << 1;
    pub const DEC: u64 = 1 << 2;
    pub const BIN: u64 = 1 << 3;
    pub const OCT: u64 = 1 << 4;
    pub const RJUSTIFY: u64 = 1 << 5;
    pub const INVERT: u64 = 1 << 6;
    pub const REVERSE: u64 = 1 << 7;
    pub const SIGNED: u64 = 1 << 10;
    pub const ASCII: u64 = 1 << 11;
    pub const FTRANSLATED: u64 = 1 << 13;
    pub const PTRANSLATED: u64 = 1 << 14;
    pub const ANALOG_STEP: u64 = 1 << 15;
    pub const ANALOG_INTERPOLATED: u64 = 1 << 16;
    pub const ANALOG_BLANK_STRETCH: u64 = 1 << 17;
    pub const REAL: u64 = 1 << 18;
    pub const ANALOG_FULLSCALE: u64 = 1 << 19;
    pub const CLOSED: u64 = 1 << 22;
    pub const GRP_BEGIN: u64 = 1 << 23;
    pub const GRP_END: u64 = 1 << 24;
    pub const BINGRAY: u64 = 1 << 25;
    pub const GRAYBIN: u64 = 1 << 26;
    pub const REAL2BITS: u64 = 1 << 27;
    pub const TTRANSLATED: u64 = 1 << 28;
    pub const POPCNT: u64 = 1 << 29;
    pub const FPDECSHIFT: u64 = 1 << 30;
    pub const TIME: u64 = 1 << 31;
    pub const ENUM: u64 = 1 << 32;
    pub const FFO: u64 = 1 << 34;
}

/// GTKWave's trace colors, red to violet, as indexes into Weft's signal
/// palette (see [`crate::mapping::SIGNAL_COLOR_NAMES`]). Weft's palette has
/// no red, which it keeps for unknown values, so red becomes pink.
const COLORS: [u8; 7] = [5, 4, 3, 0, 1, 6, 6];

/// A GTKWave save file read into a view.
#[derive(Clone, Debug, Default)]
pub struct Import {
    /// The view. Its times are in GTKWave's units until [`fit_timescale`]
    /// converts them for the waveform.
    pub view: ViewFile,
    /// What the view leaves out or shows differently, one sentence each.
    pub warnings: Vec<String>,
    /// `[dumpfile]` and `[savefile]`, as written.
    dumpfile: Option<String>,
    savefile: Option<String>,
}

/// Reads the save file at `path`. Files it names that are not where they
/// were saved are looked for where they would be now, as GTKWave does: at
/// the same place relative to the save file, then next to it.
pub fn read(path: &Path) -> Result<Import> {
    let bytes = std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    let mut import = parse(&String::from_utf8_lossy(&bytes));
    import.locate_files(path);
    Ok(import)
}

/// Reads a save file's text. Paths stay as written, see [`read`].
pub fn parse(text: &str) -> Import {
    let mut p = Parser {
        flags: flag::RJUSTIFY,
        ..Default::default()
    };
    for line in text.lines() {
        p.line(line);
    }
    p.finish()
}

/// Converts an imported view's times from GTKWave's units to ticks of
/// `timescale`. GTKWave counts in the timescale's unit, so with `10ns` its
/// 20 is the waveform's tick 2.
pub fn fit_timescale(view: &mut ViewFile, timescale: Timescale) {
    let factor = u64::from(timescale.factor.max(1));
    if factor == 1 {
        return;
    }
    if let Some(vp) = &mut view.viewport {
        vp.start /= factor as f64;
        vp.ticks_per_px /= factor as f64;
    }
    for t in [&mut view.cursor, &mut view.baseline].into_iter().flatten() {
        *t /= factor;
    }
    for m in &mut view.markers {
        m.time /= factor;
    }
    for e in &mut view.signals {
        e.shift /= factor as i64;
    }
}

impl Import {
    /// The waveform the save file names, once [`read`] located it.
    pub fn waveform(&self) -> Option<&Path> {
        self.view.waveform.as_deref()
    }

    fn locate_files(&mut self, gtkw: &Path) {
        let saved = self.savefile.as_deref();
        let find = |written: &Path| locate(&written.to_string_lossy(), saved, gtkw);
        self.view.waveform = match &self.dumpfile {
            Some(dump) => Some(locate(dump, saved, gtkw)),
            // Saved from a waveform GTKWave read from a pipe, or written by
            // hand: one of the same name next to it will do.
            None => crate::formats::EXTENSIONS
                .iter()
                .map(|ext| gtkw.with_extension(ext))
                .find(|p| p.is_file()),
        };
        // A program named bare is looked up on the PATH when the view loads,
        // as GTKWave does.
        let find_program = |spec: &mut FilterSpec| {
            if !is_bare(&spec.program) {
                spec.program = find(&spec.program);
            }
        };
        for m in &mut self.view.maps {
            *m = find(m);
        }
        self.view.filters.iter_mut().for_each(find_program);
        for e in &mut self.view.signals {
            if let Some(m) = &mut e.map {
                *m = find(m);
            }
            if let Some(spec) = &mut e.filter {
                find_program(spec);
            }
        }
        self.warn_about_map_radixes();
    }

    /// GTKWave matches a translate file's keys against the text a row
    /// shows, where Weft reads them as hex unless the file names a radix.
    fn warn_about_map_radixes(&mut self) {
        let mut told = Vec::new();
        for e in &self.view.signals {
            let (Some(map), Some(radix)) = (&e.map, e.radix) else {
                continue;
            };
            let name = match radix {
                Radix::Bin => "bin",
                Radix::Oct => "oct",
                Radix::Unsigned | Radix::Signed => "dec",
                _ => continue,
            };
            if told.contains(map) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(map) else {
                continue;
            };
            let names_radix = text.lines().any(|l| {
                l.trim_start()
                    .strip_prefix('#')
                    .is_some_and(|c| c.trim_start().starts_with("radix:"))
            });
            if !names_radix {
                told.push(map.clone());
                self.warnings.push(format!(
                    "GTKWave matched the names in {} to {name} values, Weft reads them as hex. Add a \
                     \"# radix: {name}\" line to the file to keep its names.",
                    file_name(map)
                ));
            }
        }
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// Where the file a save file names as `written` is now. `saved` is where
/// the save file was written, from its `[savefile]` line, and `gtkw` where it
/// is now. Tries the place relative to the save file first, then the
/// written path, then the file's name next to the save file. Gives the
/// written path when none is there, for the error to name it.
fn locate(written: &str, saved: Option<&str>, gtkw: &Path) -> PathBuf {
    let dir = gtkw.parent().unwrap_or(Path::new("."));
    let original = absolute_path(Path::new(written), dir);
    let moved = saved
        .and_then(|s| relative_to_dir_of(written, s))
        .map(|rel| absolute_path(&rel, dir));
    let beside = parts(written).last().map(|name| dir.join(name));
    moved
        .into_iter()
        .chain([original.clone()])
        .chain(beside)
        .find(|p| p.is_file())
        .unwrap_or(original)
}

/// `target` relative to the folder of the file `file`. Both are paths as a
/// save file has them, which may come from another system, so both
/// separators count.
fn relative_to_dir_of(target: &str, file: &str) -> Option<PathBuf> {
    let target = parts(target);
    let mut dir = parts(file);
    dir.pop()?;
    let common = target.iter().zip(&dir).take_while(|(a, b)| a == b).count();
    // Sharing nothing, the paths are on different drives or one is relative.
    if common == 0 {
        return None;
    }
    let mut rel = PathBuf::new();
    for _ in common..dir.len() {
        rel.push("..");
    }
    for p in &target[common..] {
        rel.push(p);
    }
    Some(rel)
}

fn parts(path: &str) -> Vec<&str> {
    path.split(['/', '\\']).filter(|p| !p.is_empty() && *p != ".").collect()
}

/// What a row lost, for the warnings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Loss {
    Combined,
    Shift,
    Transaction,
    FirstOne,
    RealBits,
}

impl Loss {
    /// The warning for the rows `names`.
    fn message(self, names: &[String]) -> String {
        let list = name_list(names);
        match self {
            Loss::Combined => format!("Left out {list}: Weft combines bits named one by one, not by a wildcard."),
            Loss::Shift => format!("Showed {list} without the time shifts of single bits."),
            Loss::Transaction => format!("Showed {list} without GTKWave's transaction filter."),
            Loss::FirstOne => format!("Showed {list} as plain values, not as the first set bit."),
            Loss::RealBits => format!("Showed {list} as real values, not as bits."),
        }
    }
}

/// Says which signals of a save file the waveform `wave` lacks: `missing`
/// holds their paths, out of `total`. `None` when it has them all. A save
/// file whose signals are all missing was most likely saved for another
/// design or another top level.
pub fn missing_warning(wave: &str, missing: &[String], total: usize) -> Option<String> {
    match missing.len() {
        0 => None,
        n if n == total => Some(format!(
            "None of its signals are in {wave}, so it may be for another design or top level."
        )),
        _ => Some(format!("Not in {wave}: {}.", name_list(missing))),
    }
}

/// `a`, `a and b`, `a, b and c`, or the first three and how many more.
fn name_list(names: &[String]) -> String {
    const SHOWN: usize = 3;
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [first @ .., last] if names.len() <= SHOWN => format!("{} and {last}", first.join(", ")),
        _ => format!("{} and {} more", names[..SHOWN].join(", "), names.len() - SHOWN),
    }
}

#[derive(Default)]
struct Parser {
    view: ViewFile,
    /// Each kind of loss with the rows it hit, in order.
    losses: Vec<(Loss, Vec<String>)>,
    dumpfile: Option<String>,
    savefile: Option<String>,
    /// The flags of the rows to come, from the last `@` line.
    flags: u64,
    /// The time shift of the rows to come, from the last `>` line.
    shift: i64,
    /// The color of the next row only.
    color: Option<u8>,
    fpshift: u8,
    /// The translate file, process and transaction filter of the rows to
    /// come, for those whose flags ask for one.
    map: Option<String>,
    process: Option<String>,
    transaction: bool,
    /// The open groups, true for a group header and false for a signal that
    /// starts a group, as an expanded vector does in GTKWave.
    groups: Vec<bool>,
    /// Inside a pattern search's rows, between `!` and `!!`, which are not
    /// shown.
    searching: bool,
    /// The last row, while blank rows that stretch an analog row may follow.
    stretching: Option<usize>,
    zoom: Option<f64>,
    timestart: Option<Time>,
    primary: Option<Time>,
    markers: Vec<(usize, Time)>,
    marker_names: BTreeMap<usize, String>,
}

impl Parser {
    fn line(&mut self, line: &str) {
        let w = line.trim();
        let Some(first) = w.chars().next() else {
            return;
        };
        let rest = &w[first.len_utf8()..];
        match first {
            '[' => self.setting(rest),
            '*' => self.zoom_and_markers(rest),
            '@' => {
                if let Ok(f) = u64::from_str_radix(rest.trim(), 16) {
                    self.flags = f;
                    // Both is an error in the file. GTKWave keeps the file.
                    if f & flag::FTRANSLATED != 0 {
                        self.flags &= !flag::PTRANSLATED;
                    }
                }
            }
            '>' => self.shift = rest.trim().parse().unwrap_or(0),
            '^' => self.filter(rest),
            '-' => self.blank(rest),
            '!' => self.searching = !rest.starts_with('!'),
            // The search type of a pattern search row.
            '?' => {}
            '+' => match rest.strip_prefix('{').and_then(|r| r.split_once('}')) {
                Some((alias, path)) => self.trace(path.trim(), Some(alias)),
                None => self.trace(rest.trim(), None),
            },
            _ => self.trace(w, None),
        }
    }

    fn setting(&mut self, s: &str) {
        let Some((name, value)) = s.split_once(']') else {
            return;
        };
        let value = value.trim();
        match name {
            "dumpfile" => self.dumpfile = Some(unquote(value).to_string()),
            "savefile" => self.savefile = Some(unquote(value).to_string()),
            "timestart" => self.timestart = value.parse::<i64>().ok().and_then(|t| Time::try_from(t).ok()),
            "color" => {
                self.color = value
                    .parse::<usize>()
                    .ok()
                    .and_then(|c| COLORS.get(c.checked_sub(1)?).copied())
            }
            "fpshift_count" => self.fpshift = value.parse().unwrap_or(0),
            // `A` and the name, GTKWave's short form for markers A to Z.
            "markername" => {
                let mut chars = value.chars();
                if let Some(c @ 'A'..='Z') = chars.next() {
                    self.marker_names
                        .insert(c as usize - 'A' as usize, chars.as_str().to_string());
                }
            }
            "markername_long" => {
                if let Some((id, name)) = value.split_once(' ')
                    && let Some(i) = marker_index(id)
                {
                    self.marker_names.insert(i, name.trim().to_string());
                }
            }
            // The window, the hierarchy, the ruler and the pattern search.
            _ => {}
        }
    }

    /// The zoom, the primary marker and the named markers, `-1` for one
    /// that is not set.
    fn zoom_and_markers(&mut self, s: &str) {
        let mut words = s.split_whitespace();
        self.zoom = words.next().and_then(|z| z.parse().ok());
        let mut time = || -> Option<Option<Time>> {
            let t: i64 = words.next()?.parse().ok()?;
            Some(Time::try_from(t).ok())
        };
        let Some(primary) = time() else {
            return;
        };
        self.primary = primary;
        let mut i = 0;
        while let Some(t) = time() {
            if let Some(t) = t {
                self.markers.push((i, t));
            }
            i += 1;
        }
    }

    /// `^N file`, `^>N program args` or `^<N program`, with `0` for none.
    fn filter(&mut self, s: &str) {
        let (kind, s) = match s.chars().next() {
            Some(c @ ('>' | '<')) => (c, &s[1..]),
            _ => (' ', s),
        };
        let value = match s.split_once(char::is_whitespace) {
            Some((index, value)) if !index.starts_with('0') => Some(value.trim()).filter(|v| !v.is_empty()),
            _ => None,
        };
        let value = value.map(str::to_string);
        match kind {
            '>' => self.process = value,
            '<' => self.transaction = value.is_some(),
            _ => self.map = value,
        }
    }

    fn lose(&mut self, loss: Loss, what: String) {
        match self.losses.iter_mut().find(|l| l.0 == loss) {
            Some((_, names)) if names.contains(&what) => {}
            Some((_, names)) => names.push(what),
            None => self.losses.push((loss, vec![what])),
        }
    }

    fn depth(&self) -> u8 {
        let open = self.groups.iter().filter(|g| **g).count();
        u8::try_from(open).unwrap_or(u8::MAX)
    }

    fn blank(&mut self, text: &str) {
        self.color = None;
        if self.searching {
            return;
        }
        let f = self.flags;
        let stretching = self.stretching.take();
        if f & flag::GRP_END != 0 {
            self.groups.pop();
        } else if f & flag::GRP_BEGIN != 0 {
            let name = if text.trim().is_empty() { "Group" } else { text.trim() };
            self.view.signals.push(SignalEntry {
                group: Some(name.to_string()),
                collapsed: f & flag::CLOSED != 0,
                depth: self.depth(),
                ..Default::default()
            });
            self.groups.push(true);
        } else if f & flag::ANALOG_BLANK_STRETCH != 0 {
            // The analog row above is one row taller.
            if let Some(i) = stretching {
                let row = &mut self.view.signals[i];
                row.height = Some(row.height.unwrap_or(1).saturating_add(1));
                self.stretching = Some(i);
            }
        } else if text.trim().is_empty() {
            // A blank row only spaces the rows out.
        } else {
            // A comment, shown as a group header with no rows.
            self.view.signals.push(SignalEntry {
                group: Some(text.trim().to_string()),
                depth: self.depth(),
                ..Default::default()
            });
        }
    }

    fn trace(&mut self, path: &str, alias: Option<&str>) {
        let color = self.color.take();
        if self.searching || path.is_empty() {
            return;
        }
        self.stretching = None;
        let f = self.flags;
        let mut shown = alias.filter(|a| !a.is_empty()).unwrap_or(path).to_string();
        let mut shift = self.shift;
        let mut bit_shifts = false;
        let combined = match path.strip_prefix(['#', ':']) {
            Some(vector) => {
                let annotated = path.starts_with(':');
                let (name, bits) = vector
                    .strip_prefix('{')
                    .and_then(|v| v.split_once('}'))
                    .unwrap_or(("", vector));
                let bits: Vec<&str> = bits.split_whitespace().collect();
                // `:` gives each bit a time shift and flags after it.
                let (bits, shifts): (Vec<&str>, Vec<&str>) = if annotated {
                    bits.chunks(3).map(|c| (c[0], c.get(1).copied().unwrap_or("0"))).unzip()
                } else {
                    (bits, Vec::new())
                };
                if alias.is_none_or(str::is_empty) && !name.is_empty() {
                    shown = name.to_string();
                }
                // Weft shifts whole rows, so bits shifted alike shift the row.
                let shifts: Vec<i64> = shifts.iter().map(|s| s.parse().unwrap_or(0)).collect();
                match shifts.first() {
                    Some(&first) if shifts.iter().all(|&s| s == first) => shift = shift.saturating_add(first),
                    Some(_) => bit_shifts = true,
                    None => {}
                }
                if name.is_empty() || bits.is_empty() || bits.iter().any(|b| b.contains('*')) {
                    self.lose(Loss::Combined, shown);
                    // GTKWave reads a group start on a vector it cannot make
                    // as a group header.
                    if f & flag::GRP_BEGIN != 0 {
                        self.groups.push(false);
                    }
                    return;
                }
                Some(bit::combined_path(name, &bits))
            }
            None => None,
        };
        let mut e = SignalEntry {
            path: combined.unwrap_or_else(|| path.to_string()),
            alias: alias.map(str::to_string).filter(|a| !a.is_empty()),
            depth: self.depth(),
            color,
            radix: radix(f),
            invert: f & flag::INVERT != 0,
            reverse: f & flag::REVERSE != 0,
            shift,
            ..Default::default()
        };
        e.gray = if f & flag::GRAYBIN != 0 {
            Gray::Decode
        } else if f & flag::BINGRAY != 0 {
            Gray::Encode
        } else {
            Gray::None
        };
        if f & flag::FPDECSHIFT != 0 {
            e.frac_bits = self.fpshift;
        }
        if f & (flag::ANALOG_STEP | flag::ANALOG_INTERPOLATED) != 0 {
            e.analog = Some(Analog {
                interpolation: if f & flag::ANALOG_INTERPOLATED != 0 {
                    Interpolation::Linear
                } else {
                    Interpolation::Step
                },
                // GTKWave scales to the values on screen unless told to
                // take all of them.
                scale: if f & flag::ANALOG_FULLSCALE != 0 {
                    Scale::Signal
                } else {
                    Scale::Visible
                },
            });
        }
        if f & flag::FTRANSLATED != 0
            && let Some(map) = &self.map
        {
            let map = PathBuf::from(map);
            if !self.view.maps.contains(&map) {
                self.view.maps.push(map.clone());
            }
            e.map = Some(map);
        }
        if f & flag::PTRANSLATED != 0
            && let Some(command) = &self.process
        {
            let spec = process_filter(command, e.radix);
            if !self.view.filters.contains(&spec) {
                self.view.filters.push(spec.clone());
            }
            e.filter = Some(spec);
        }
        if bit_shifts {
            self.lose(Loss::Shift, shown.clone());
        }
        if f & flag::TTRANSLATED != 0 && self.transaction {
            self.lose(Loss::Transaction, shown.clone());
        }
        if f & flag::FFO != 0 {
            self.lose(Loss::FirstOne, shown.clone());
        }
        if f & flag::REAL2BITS != 0 {
            self.lose(Loss::RealBits, shown);
        }
        // An expanded vector: the bits after it are its group's rows.
        if f & flag::GRP_BEGIN != 0 {
            self.groups.push(false);
        }
        self.stretching = Some(self.view.signals.len());
        self.view.signals.push(e);
    }

    fn finish(mut self) -> Import {
        let view = &mut self.view;
        if let Some(zoom) = self.zoom.filter(|z| z.is_finite()) {
            // GTKWave shows 2^-zoom time units in 200 pixels, at least one.
            view.viewport = Some(Viewport {
                start: self.timestart.unwrap_or(0) as f64,
                ticks_per_px: 2f64.powf(-zoom).max(1.0) / 200.0,
            });
        }
        view.cursor = self.primary;
        view.markers = self
            .markers
            .iter()
            .map(|&(i, time)| MarkerEntry {
                name: self
                    .marker_names
                    .get(&i)
                    .filter(|n| !n.is_empty())
                    .cloned()
                    .unwrap_or_else(|| marker_letters(i)),
                time,
            })
            .collect();
        Import {
            view: self.view,
            warnings: self.losses.iter().map(|(loss, names)| loss.message(names)).collect(),
            dumpfile: self.dumpfile,
            savefile: self.savefile,
        }
    }
}

/// The radix the flags ask for. `None` for the default, which also shows
/// an enum's names.
fn radix(f: u64) -> Option<Radix> {
    if f & flag::ENUM != 0 {
        return None;
    }
    [
        (flag::POPCNT, Radix::Popcount),
        (flag::ASCII, Radix::Ascii),
        (flag::REAL, Radix::Float),
        (flag::TIME, Radix::Time),
        (flag::SIGNED, Radix::Signed),
        (flag::DEC, Radix::Unsigned),
        (flag::BIN, Radix::Bin),
        (flag::OCT, Radix::Oct),
        (flag::HEX, Radix::Hex),
    ]
    .into_iter()
    .find(|(bit, _)| f & bit != 0)
    .map(|(_, r)| r)
}

/// A process filter as GTKWave runs it: the first word is the program and
/// the rest one argument. It gets the values as the row shows them.
fn process_filter(command: &str, radix: Option<Radix>) -> FilterSpec {
    let (program, arg) = command.split_once(char::is_whitespace).unwrap_or((command, ""));
    let mut spec = FilterSpec::new(program);
    let arg = arg.trim();
    if !arg.is_empty() {
        spec.args.push(arg.to_string());
    }
    spec.radix = match radix {
        Some(Radix::Bin) => FilterRadix::Bin,
        Some(Radix::Oct) => FilterRadix::Oct,
        Some(Radix::Unsigned) => FilterRadix::Dec,
        Some(Radix::Signed) => FilterRadix::Signed,
        _ => FilterRadix::Hex,
    };
    spec
}

fn unquote(s: &str) -> &str {
    s.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(s)
}

/// GTKWave's marker names: `A` to `Z`, then `AA`, `AB` and on.
fn marker_letters(index: usize) -> String {
    let mut n = index + 1;
    let mut out = Vec::new();
    while n > 0 {
        n -= 1;
        out.push(b'A' + (n % 26) as u8);
        n /= 26;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

/// The index of the marker GTKWave names `id`, the reverse of
/// [`marker_letters`].
fn marker_index(id: &str) -> Option<usize> {
    let mut n: usize = 0;
    for c in id.chars() {
        if !c.is_ascii_uppercase() {
            return None;
        }
        n = n.checked_mul(26)?.checked_add(c as usize - 'A' as usize + 1)?;
    }
    n.checked_sub(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::TimeUnit;

    /// The header GTKWave writes, with the window settings Weft passes over.
    const HEADER: &str = "\
[*]
[*] GTKWave Analyzer v3.3.118 (w)1999-2023 BSI
[*] Mon Dec  7 10:31:02 2026
[*]
[dumpfile] \"/home/ana/soc/sim/top.vcd\"
[dumpfile_mtime] \"Mon Dec  7 10:29:40 2026\"
[dumpfile_size] 48211
[savefile] \"/home/ana/soc/views/top.gtkw\"
[timestart] 1200
[size] 1440 860
[pos] -1 -1
";

    fn rows(text: &str) -> Vec<SignalEntry> {
        parse(text).view.signals
    }

    fn signal(path: &str) -> SignalEntry {
        SignalEntry {
            path: path.into(),
            ..Default::default()
        }
    }

    #[test]
    fn reads_formats_from_the_flags() {
        let text = "\
@28
top.clk
@22
top.data[7:0]
@24
top.count[7:0]
@420
top.offset[15:0]
@30
top.mode[2:0]
@820
top.char[7:0]
@e0
top.swapped[3:0]
@4000020
top.gray[3:0]
@2000020
top.bin[3:0]
@20000020
top.ones[7:0]
@80000020
top.stamp[63:0]
@40020
top.voltage
@100000028
top.state
@40000420
top.acc[15:0]
@20
top.plain[3:0]
";
        let mut text = text.replace("@40000420\n", "@40000420\n[fpshift_count] 12\n");
        text.push_str("@40000024\ntop.unsigned_fixed[15:0]\n");
        let r = rows(&text);
        let radixes: Vec<_> = r.iter().map(|e| e.radix).collect();
        use Radix::*;
        assert_eq!(
            radixes,
            [
                Some(Bin),
                Some(Hex),
                Some(Unsigned),
                Some(Signed),
                Some(Oct),
                Some(Ascii),
                None,
                None,
                None,
                Some(Popcount),
                Some(Time),
                Some(Float),
                None,
                Some(Signed),
                None,
                Some(Unsigned),
            ]
        );
        assert!(r[6].invert && r[6].reverse);
        assert!(!r[1].invert && !r[1].reverse);
        assert_eq!(r[7].gray, Gray::Decode);
        assert_eq!(r[8].gray, Gray::Encode);
        assert_eq!(r[1].gray, Gray::None);
        assert_eq!(r[13].frac_bits, 12);
        // The count stays for the rows after it, as in GTKWave.
        assert_eq!(r[15].frac_bits, 12);
        assert_eq!(r[1].frac_bits, 0);
        assert!(r.iter().all(|e| e.depth == 0 && e.group.is_none()));
    }

    #[test]
    fn colors_and_aliases_apply_to_the_next_row() {
        let r = rows(
            "@22\n[color] 1\n+{PC} top.cpu.pc[31:0]\ntop.cpu.ir[31:0]\n[color] 4\ntop.a\n[color] 0\ntop.b\n[color] 9\ntop.c\n",
        );
        assert_eq!(r[0].alias.as_deref(), Some("PC"));
        assert_eq!(r[0].path, "top.cpu.pc[31:0]");
        assert_eq!(r[0].color, Some(5), "red is pink");
        assert_eq!(r[1].color, None);
        assert_eq!(r[1].alias, None);
        assert_eq!(r[2].color, Some(0), "green");
        assert_eq!(r[3].color, None);
        assert_eq!(r[4].color, None);
    }

    #[test]
    fn groups_nest_and_keep_their_folding() {
        let text = "\
@28
top.clk
@800200
-CPU
@22
top.cpu.pc[31:0]
@c00200
-Decode
@28
top.cpu.dec.valid
@1401200
-Decode
@22
top.cpu.ir[31:0]
@1000200
-CPU
@200
-Status bits
@28
top.done
@1000200
-stray end
@800200
-
@28
top.last
";
        let r = rows(text);
        let shape: Vec<_> = r
            .iter()
            .map(|e| (e.group.as_deref().unwrap_or(&e.path), e.depth, e.collapsed))
            .collect();
        assert_eq!(
            shape,
            [
                ("top.clk", 0, false),
                ("CPU", 0, false),
                ("top.cpu.pc[31:0]", 1, false),
                ("Decode", 1, true),
                ("top.cpu.dec.valid", 2, false),
                ("top.cpu.ir[31:0]", 1, false),
                ("Status bits", 0, false),
                ("top.done", 0, false),
                ("Group", 0, false),
                ("top.last", 1, false),
            ]
        );
    }

    #[test]
    fn analog_rows_take_their_stretch_rows_as_height() {
        let text = "\
@8022
top.wave[7:0]
@20200
-
-
-
@10422
top.signed_wave[7:0]
@20200
-
@88022
top.full[7:0]
@22
top.next[3:0]
";
        let r = rows(text);
        assert_eq!(r.len(), 4, "{r:?}");
        let step = Analog {
            interpolation: Interpolation::Step,
            scale: Scale::Visible,
        };
        assert_eq!(r[0].analog, Some(step));
        assert_eq!(r[0].height, Some(4));
        assert_eq!(
            r[1].analog,
            Some(Analog {
                interpolation: Interpolation::Linear,
                scale: Scale::Visible,
            })
        );
        assert_eq!(r[1].height, Some(2));
        assert_eq!(r[1].radix, Some(Radix::Signed));
        assert_eq!(r[2].analog.map(|a| a.scale), Some(Scale::Signal));
        assert_eq!(r[2].height, None);
        assert_eq!(r[3].analog, None);
    }

    #[test]
    fn reads_zoom_markers_and_their_names() {
        let mut text = HEADER.to_string();
        // Markers A and C, and AA, the 27th, after the 23 unset in between.
        text.push_str(&format!("*-3.000000 1500 1250 -1 1900{} 3000\n", " -1".repeat(23)));
        text.push_str("[markername] Afetch\n[markername] C\n[markername_long] AA far away\n");
        text.push_str("[treeopen] top.\n[sst_width] 233\n[signals_width] 190\n[sst_expanded] 1\n");
        let view = parse(&text).view;
        let vp = view.viewport.unwrap();
        assert_eq!(vp.start, 1200.0);
        assert_eq!(vp.ticks_per_px, 8.0 / 200.0);
        assert_eq!(view.cursor, Some(1500));
        let markers: Vec<_> = view.markers.iter().map(|m| (m.name.as_str(), m.time)).collect();
        assert_eq!(markers, [("fetch", 1250), ("C", 1900), ("far away", 3000)]);
        assert_eq!(view.baseline, None);
        assert!(view.signals.is_empty());
    }

    #[test]
    fn a_zoom_closer_than_one_unit_per_frame_stops_there() {
        let view = parse("*4.0 -1\n").view;
        assert_eq!(view.viewport.unwrap().ticks_per_px, 1.0 / 200.0);
        assert_eq!(view.viewport.unwrap().start, 0.0);
        assert_eq!(view.cursor, None);
        assert!(view.markers.is_empty());
    }

    #[test]
    fn marker_names_go_both_ways() {
        for (i, id) in [(0, "A"), (25, "Z"), (26, "AA"), (27, "AB"), (701, "ZZ"), (702, "AAA")] {
            assert_eq!(marker_letters(i), id);
            assert_eq!(marker_index(id), Some(i));
        }
        assert_eq!(marker_index("a"), None);
        assert_eq!(marker_index(""), None);
    }

    #[test]
    fn maps_and_process_filters_apply_to_rows_that_ask() {
        let text = "\
@2022
^1 /home/ana/soc/maps/state.txt
top.fsm.state[3:0]
@22
top.fsm.next[3:0]
@2022
top.fsm.prev[3:0]
@4028
^>1 /home/ana/bin/rv-disasm --abi names
top.cpu.ir[31:0]
@4024
top.cpu.ir2[31:0]
@2022
^0 disabled
top.unmapped[3:0]
@4022
^>2 disasm.py
top.cpu.ir3[31:0]
@6022
top.both[3:0]
@4420
top.cpu.offset[11:0]
";
        let import = parse(text);
        let r = &import.view.signals;
        let map = PathBuf::from("/home/ana/soc/maps/state.txt");
        assert_eq!(r[0].map.as_ref(), Some(&map));
        assert_eq!(r[1].map, None, "no translate flag");
        assert_eq!(r[2].map.as_ref(), Some(&map), "the file stays for later rows");
        assert_eq!(import.view.maps, std::slice::from_ref(&map));

        let disasm = r[3].filter.as_ref().unwrap();
        assert_eq!(disasm.program, Path::new("/home/ana/bin/rv-disasm"));
        assert_eq!(disasm.args, ["--abi names"], "the rest is one argument");
        assert_eq!(disasm.radix, FilterRadix::Bin, "values go out as the row shows them");
        assert_eq!(r[4].filter.as_ref().unwrap().radix, FilterRadix::Dec);
        assert_eq!(r[5].map, None, "disabled");
        let bare = r[6].filter.as_ref().unwrap();
        assert_eq!(bare.program, Path::new("disasm.py"));
        assert!(bare.args.is_empty());
        assert_eq!(bare.radix, FilterRadix::Hex);
        // Both flags is an error in the file, the translate file wins.
        assert_eq!(r[7].filter, None);
        assert_eq!(r[7].map, None, "the file was disabled above");
        assert_eq!(
            r[8].filter.as_ref().unwrap().radix,
            FilterRadix::Signed,
            "as GTKWave sends -3"
        );
        assert_eq!(import.view.filters.len(), 4);
        assert!(import.warnings.is_empty(), "{:?}", import.warnings);
    }

    #[test]
    fn leaves_out_what_weft_cannot_show_and_says_so() {
        let text = "\
@22
#{top.bus[3:0]} top.bus[3] top.bus[2] top.bus[1] top.bus[0]
+{nibble} #{top.a[1:0]} top.a[1] (7)top.x[7:0]
:{top.b[1:0]} top.b[1] 0 0 top.b[0] 0 0
:{top.c[1:0]} top.c[1] -2 0 top.c[0] 0 0
:{top.d[1:0]} top.d[1] 3 0 top.d[0] 3 0
#{top.w[1:0]} top.w*
@28
(0)top.data[7:0]
+{msb} (7)top.data[7:0]
@200
-
-
@22
>-5
top.late[3:0]
top.later[3:0]
>0
top.ontime[3:0]
@10000022
[transaction_args] \"\"
^<1 /home/ana/bin/axi-tx
top.axi[63:0]
@400000022
top.ffo[7:0]
@8000022
top.r2b
";
        let import = parse(text);
        let paths: Vec<_> = import.view.signals.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "#{top.bus[3:0]} top.bus[3] top.bus[2] top.bus[1] top.bus[0]",
                "#{top.a[1:0]} top.a[1] (7)top.x[7:0]",
                "#{top.b[1:0]} top.b[1] top.b[0]",
                "#{top.c[1:0]} top.c[1] top.c[0]",
                "#{top.d[1:0]} top.d[1] top.d[0]",
                "(0)top.data[7:0]",
                "(7)top.data[7:0]",
                "top.late[3:0]",
                "top.later[3:0]",
                "top.ontime[3:0]",
                "top.axi[63:0]",
                "top.ffo[7:0]",
                "top.r2b"
            ]
        );
        assert_eq!(import.view.signals[1].alias.as_deref(), Some("nibble"));
        let shifts: Vec<_> = import.view.signals.iter().map(|e| e.shift).collect();
        assert_eq!(shifts, [0, 0, 0, 0, 3, 0, 0, -5, -5, 0, 0, 0, 0]);
        assert_eq!(
            import.warnings,
            [
                "Showed top.c[1:0] without the time shifts of single bits.",
                "Left out top.w[1:0]: Weft combines bits named one by one, not by a wildcard.",
                "Showed top.axi[63:0] without GTKWave's transaction filter.",
                "Showed top.ffo[7:0] as plain values, not as the first set bit.",
                "Showed top.r2b as real values, not as bits.",
            ]
        );
    }

    #[test]
    fn lists_a_few_names_and_counts_the_rest() {
        let names: Vec<String> = ["a", "b", "c", "d", "e"].map(String::from).into();
        assert_eq!(name_list(&names[..1]), "a");
        assert_eq!(name_list(&names[..2]), "a and b");
        assert_eq!(name_list(&names[..3]), "a, b and c");
        assert_eq!(name_list(&names), "a, b, c and 2 more");
    }

    #[test]
    fn says_which_signals_the_waveform_lacks() {
        let names: Vec<String> = ["top.a", "top.b"].map(String::from).into();
        assert_eq!(missing_warning("run.vcd", &[], 5), None);
        assert_eq!(
            missing_warning("run.vcd", &names, 5).as_deref(),
            Some("Not in run.vcd: top.a and top.b.")
        );
        assert!(
            missing_warning("run.vcd", &names, 2)
                .unwrap()
                .starts_with("None of its signals")
        );
    }

    #[test]
    fn an_expanded_vector_keeps_the_groups_around_it_level() {
        let text = "\
@800200
-Bus
@c00022
top.bus[3:0]
@28
(0)top.bus[3:0]
(1)top.bus[3:0]
@1401200
-top.bus[3:0]
@22
top.after[3:0]
@1000200
-Bus
@22
top.outside[3:0]
";
        let r = rows(text);
        let shape: Vec<_> = r
            .iter()
            .map(|e| (e.group.as_deref().unwrap_or(&e.path), e.depth))
            .collect();
        assert_eq!(
            shape,
            [
                ("Bus", 0),
                ("top.bus[3:0]", 1),
                // Its bits follow it, as Weft's Expand Bits puts them.
                ("(0)top.bus[3:0]", 1),
                ("(1)top.bus[3:0]", 1),
                ("top.after[3:0]", 1),
                ("top.outside[3:0]", 0)
            ]
        );
    }

    #[test]
    fn pattern_search_rows_are_not_shown() {
        let text = "\
@28
top.clk
[pattern_trace] 1
!000000@@
?02
@22
top.data[7:0]
!!
[pattern_trace] 0
";
        assert_eq!(
            rows(text),
            [SignalEntry {
                radix: Some(Radix::Bin),
                ..signal("top.clk")
            }]
        );
    }

    #[test]
    fn tolerates_windows_line_ends_and_odd_lines() {
        let text = "@28\r\n  top.clk\r\n@zz\r\n[nonsense\r\n*\r\n+\r\n^\r\n\r\ntop.rst\r\n";
        let r = rows(text);
        let paths: Vec<_> = r.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["top.clk", "top.rst"]);
        assert_eq!(r[1].radix, Some(Radix::Bin), "a bad flags line changes nothing");
    }

    #[test]
    fn fits_times_to_the_timescale() {
        let mut view = parse(&format!("{HEADER}*-1.0 150 120 -1 300\n>-40\ntop.a\n")).view;
        view.baseline = Some(40);
        fit_timescale(
            &mut view,
            Timescale {
                factor: 10,
                unit: TimeUnit::Ns,
            },
        );
        let vp = view.viewport.unwrap();
        assert_eq!(vp.start, 120.0);
        assert_eq!(vp.ticks_per_px, 2.0 / 200.0 / 10.0);
        assert_eq!(view.cursor, Some(15));
        assert_eq!(view.baseline, Some(4));
        let times: Vec<_> = view.markers.iter().map(|m| m.time).collect();
        assert_eq!(times, [12, 30]);
        assert_eq!(view.signals[0].shift, -4);
    }

    #[test]
    fn relative_paths_between_saved_places() {
        let rel = |t, f| relative_to_dir_of(t, f);
        let p = |s: &str| Some(s.split('/').collect::<PathBuf>());
        assert_eq!(
            rel("/home/ana/soc/sim/top.vcd", "/home/ana/soc/views/top.gtkw"),
            p("../sim/top.vcd")
        );
        assert_eq!(rel("/home/ana/soc/top.vcd", "/home/ana/soc/top.gtkw"), p("top.vcd"));
        assert_eq!(
            rel(r"C:\work\soc\top.fst", r"C:\work\soc\views\a.gtkw"),
            p("../top.fst")
        );
        assert_eq!(rel("/a/top.vcd", "/b/top.gtkw"), None);
        assert_eq!(rel("top.vcd", "/b/top.gtkw"), None);
    }

    /// A fresh folder for a test, removed again by the test.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("weft-gtkw-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn finds_files_that_moved_with_the_save_file() {
        let dir = scratch("moved");
        for sub in ["views", "sim", "maps"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        std::fs::write(dir.join("sim").join("top.vcd"), "").unwrap();
        std::fs::write(dir.join("maps").join("state.txt"), "# radix: dec\n0 IDLE\n").unwrap();
        std::fs::write(dir.join("views").join("alu.txt"), "0 ADD\n").unwrap();
        std::fs::write(dir.join("views").join("decode.py"), "").unwrap();
        let text = format!(
            "{HEADER}@2024\n^1 /home/ana/soc/maps/state.txt\ntop.state[3:0]\n@2028\n^2 /elsewhere/alu.txt\n\
             top.alu_op[3:0]\n@4022\n^>1 /home/ana/soc/views/decode.py\ntop.ir[31:0]\n^>2 python3 decode.py\n\
             top.ir2[31:0]\n"
        );
        let gtkw = dir.join("views").join("top.gtkw");
        std::fs::write(&gtkw, text).unwrap();
        let import = read(&gtkw).unwrap();
        let view = &import.view;
        assert_eq!(import.waveform(), Some(dir.join("sim").join("top.vcd").as_path()));
        let state = dir.join("maps").join("state.txt");
        let alu = dir.join("views").join("alu.txt");
        assert_eq!(view.maps, [state.clone(), alu.clone()]);
        assert_eq!(view.signals[0].map.as_ref(), Some(&state));
        assert_eq!(view.signals[1].map.as_ref(), Some(&alu));
        let decode = dir.join("views").join("decode.py");
        assert_eq!(view.signals[2].filter.as_ref().unwrap().program, decode);
        assert_eq!(view.filters[0].program, decode);
        assert_eq!(view.signals[3].filter.as_ref().unwrap().program, Path::new("python3"));
        // The state map names its radix, the ALU map is read as hex but
        // GTKWave matched it to binary.
        assert_eq!(
            import.warnings,
            [
                "GTKWave matched the names in alu.txt to bin values, Weft reads them as hex. Add a \
                 \"# radix: bin\" line to the file to keep its names."
            ]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn keeps_paths_that_are_where_they_were() {
        let dir = scratch("kept");
        std::fs::write(dir.join("top.fst"), "").unwrap();
        let gtkw = dir.join("top.gtkw");
        let dump = dir.join("top.fst");
        let text = format!("[dumpfile] \"{}\"\n@28\ntop.clk\n", dump.display());
        std::fs::write(&gtkw, text).unwrap();
        assert_eq!(read(&gtkw).unwrap().waveform(), Some(dump.as_path()));

        // Without a [dumpfile] line, a waveform of the same name next to it.
        std::fs::write(&gtkw, "@28\ntop.clk\n").unwrap();
        assert_eq!(read(&gtkw).unwrap().waveform(), Some(dump.as_path()));

        // Nowhere to be found, the written path stays for the error.
        std::fs::write(&gtkw, "[dumpfile] \"/gone/sim.vcd\"\n").unwrap();
        let gone = absolute_path(Path::new("/gone/sim.vcd"), &dir);
        assert_eq!(read(&gtkw).unwrap().waveform(), Some(gone.as_path()));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn knows_its_extension() {
        assert!(is_gtkw(Path::new("/a/view.gtkw")));
        assert!(is_gtkw(Path::new("VIEW.GTKW")));
        assert!(!is_gtkw(Path::new("view.weft")));
        assert!(!is_gtkw(Path::new("gtkw")));
    }
}
