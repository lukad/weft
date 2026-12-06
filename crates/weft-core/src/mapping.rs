//! Value maps: names, and optionally colors, for the values of a bus.
//!
//! A map is read from a GTKWave translate filter file. Each line is a key, a
//! run of whitespace and a label, and lines starting with `#` are comments.
//! Weft adds directives in comment lines, so GTKWave still reads the files:
//!
//! ```text
//! # signals: top.**.state, top.cpu.fsm_q
//! # radix: hex
//! 0     IDLE
//! 0B    LOAD
//! 3f    ?red?ERROR
//! ```
//!
//! GTKWave matches a key against the text a row shows. Weft parses keys to
//! numbers instead, so a map keeps working when the row's radix changes.

use std::collections::HashMap;
use std::fmt;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context as _, Result};

use crate::control::path_matches;
use crate::value::Bits;

/// The names of the signal palette's colors, in palette order.
pub const SIGNAL_COLOR_NAMES: [&str; 8] = ["Green", "Blue", "Cyan", "Yellow", "Orange", "Pink", "Purple", "Gray"];

/// A color for a mapped value. The app's theme decides the exact shade.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MapColor {
    /// An index into the signal palette.
    Signal(u8),
    Red,
    Rgb(u8, u8, u8),
}

impl MapColor {
    /// Parses a palette name, `red` or `#rrggbb`, ignoring case.
    pub fn parse(name: &str) -> Option<Self> {
        let name = name.trim();
        if let Some(hex) = name.strip_prefix('#') {
            if hex.len() != 6 || !hex.is_ascii() {
                return None;
            }
            let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
            return Some(MapColor::Rgb(byte(0)?, byte(2)?, byte(4)?));
        }
        if name.eq_ignore_ascii_case("red") {
            return Some(MapColor::Red);
        }
        SIGNAL_COLOR_NAMES
            .iter()
            .position(|n| n.eq_ignore_ascii_case(name))
            .map(|i| MapColor::Signal(i as u8))
    }
}

/// What a mapped value shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Label {
    pub text: Arc<str>,
    pub color: Option<MapColor>,
}

/// A line of a map file that was skipped or only partly understood.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Warning {
    /// One based.
    pub line: usize,
    pub message: String,
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ValueMap {
    /// The file's stem, shown in menus and badges.
    pub name: String,
    /// Globs of the signal paths the map attaches itself to.
    pub signals: Vec<String>,
    entries: HashMap<u128, Label>,
    /// Labels for negative keys, by magnitude. They match by the value's
    /// two's complement at its own width.
    negatives: HashMap<u128, Label>,
}

impl ValueMap {
    /// Reads a map file. Lines it cannot use come back as warnings. Bytes
    /// that are not UTF-8, as in older files with Latin-1 labels, show as
    /// replacement characters.
    pub fn load(path: &Path) -> Result<(Self, Vec<Warning>)> {
        let bytes = std::fs::read(path).with_context(|| format!("could not read {}", path.display()))?;
        let text = String::from_utf8_lossy(&bytes);
        let name = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        Ok(Self::parse(&text, &name))
    }

    pub fn parse(text: &str, name: &str) -> (Self, Vec<Warning>) {
        let mut map = ValueMap {
            name: name.to_string(),
            ..Self::default()
        };
        let mut warnings = Vec::new();
        let mut radix = 16;
        // Some editors on Windows start a UTF-8 file with a byte order mark.
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        // The line each key came from, to point at the first one on a repeat.
        let mut first_line: HashMap<(bool, u128), usize> = HashMap::new();
        for (i, line) in text.lines().enumerate() {
            let n = i + 1;
            let mut warn = |message: String| warnings.push(Warning { line: n, message });
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if let Some(comment) = line.strip_prefix('#') {
                let Some((key, value)) = comment.split_once(':') else {
                    continue;
                };
                match key.trim().to_ascii_lowercase().as_str() {
                    "signals" => map.signals.extend(split_globs(value)),
                    "radix" => match radix_named(value.trim()) {
                        Some(r) => radix = r,
                        None => warn(format!("unknown radix \"{}\", use hex, bin, oct or dec", value.trim())),
                    },
                    // Any other comment that happens to hold a colon.
                    _ => {}
                }
                continue;
            }
            let (key, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
            let Some((negative, value)) = parse_signed_key(key, radix) else {
                warn(format!("\"{key}\" is not a number"));
                continue;
            };
            let (color, text) = match split_color(rest.trim()) {
                Some((name, text)) => {
                    let color = MapColor::parse(name);
                    if color.is_none() {
                        warn(format!("unknown color \"{name}\""));
                    }
                    (color, text)
                }
                None => (None, rest.trim()),
            };
            if text.is_empty() {
                warn(format!("no label for {key}"));
                continue;
            }
            if let Some(first) = first_line.get(&(negative, value)) {
                warn(format!("{key} is already named on line {first}"));
                continue;
            }
            first_line.insert((negative, value), n);
            let entries = if negative { &mut map.negatives } else { &mut map.entries };
            entries.insert(
                value,
                Label {
                    text: text.into(),
                    color,
                },
            );
        }
        (map, warnings)
    }

    /// The label for an unsigned value. Negative keys need the width, see
    /// [`ValueMap::label`].
    pub fn get(&self, value: u128) -> Option<&Label> {
        self.entries.get(&value)
    }

    /// The label for `bits`. A key for the value read unsigned wins over a
    /// negative key, which matches when the top bit is set.
    pub fn label(&self, bits: &Bits) -> Option<&Label> {
        let value = bits.to_u128()?;
        if let Some(label) = self.entries.get(&value) {
            return Some(label);
        }
        let width = bits.width();
        if self.negatives.is_empty() || width == 0 || width > 128 || value >> (width - 1) == 0 {
            return None;
        }
        // The magnitude of the two's complement, 2^width - value.
        let magnitude = if width == 128 {
            value.wrapping_neg()
        } else {
            (1 << width) - value
        };
        self.negatives.get(&magnitude)
    }

    pub fn len(&self) -> usize {
        self.entries.len() + self.negatives.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.negatives.is_empty()
    }

    /// Whether the map's `signals` globs take in this signal path.
    pub fn applies_to(&self, path: &str) -> bool {
        self.signals.iter().any(|p| path_matches(p, path))
    }
}

/// The signal paths and globs in a list like `top.**.state, top.cpu.fsm_q`,
/// separated by commas or whitespace.
pub fn split_globs(text: &str) -> Vec<String> {
    text.split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn radix_named(name: &str) -> Option<u32> {
    match name.to_ascii_lowercase().as_str() {
        "hex" => Some(16),
        "bin" => Some(2),
        "oct" => Some(8),
        "dec" => Some(10),
        _ => None,
    }
}

/// A key that may start with `-`, as `(negative, magnitude)`. `-0` is 0, and
/// a magnitude over 2^127 fits no signal Weft reads.
fn parse_signed_key(key: &str, radix: u32) -> Option<(bool, u128)> {
    let Some(rest) = key.strip_prefix('-') else {
        return parse_key(key, radix).map(|v| (false, v));
    };
    match parse_key(rest, radix)? {
        0 => Some((false, 0)),
        m if m <= 1 << 127 => Some((true, m)),
        _ => None,
    }
}

/// A key as a number in `radix`. A key that is not one can name its own
/// radix with `0x`, `0b`, `0o` or `0d`. So in hex, where `0b` and `0d` are
/// digits, `0B10` is 0xb10, while `0x1f` works in every radix. Underscores
/// are ignored.
fn parse_key(key: &str, radix: u32) -> Option<u128> {
    let key = key.to_ascii_lowercase().replace('_', "");
    let number = |digits: &str, radix: u32| {
        // from_str_radix takes a leading sign, which a key never has.
        if digits.is_empty() || digits.starts_with(['+', '-']) {
            return None;
        }
        u128::from_str_radix(digits, radix).ok()
    };
    if let Some(v) = number(&key, radix) {
        return Some(v);
    }
    let prefixed = match key.get(..2)? {
        "0x" => 16,
        "0b" => 2,
        "0o" => 8,
        "0d" => 10,
        _ => return None,
    };
    number(&key[2..], prefixed)
}

/// Splits `?name?text` into the color name and the text.
pub(crate) fn split_color(label: &str) -> Option<(&str, &str)> {
    let rest = label.strip_prefix('?')?;
    let (name, text) = rest.split_once('?')?;
    (!name.is_empty()).then(|| (name, text.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(map: &ValueMap, v: u128) -> Option<&str> {
        map.get(v).map(|l| &*l.text)
    }

    #[test]
    fn reads_gtkwave_example_with_a_radix() {
        // The example from GTKWave's manual, written against a binary display.
        let src = "#\n# this is a comment\n#\n# radix: bin\n00 Idle\n01 Advance\n10 Stop\n11 Reset\n";
        let (map, warnings) = ValueMap::parse(src, "fsm");
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(map.len(), 4);
        assert_eq!(text(&map, 2), Some("Stop"));
        assert_eq!(text(&map, 3), Some("Reset"));
        assert_eq!(map.name, "fsm");
    }

    #[test]
    fn keys_default_to_hex_and_take_prefixes() {
        let src = "10 sixteen\n0x1F thirty-one\n0o17 fifteen\nDEAD_BEEF dead beef\n";
        let (map, warnings) = ValueMap::parse(src, "m");
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(text(&map, 16), Some("sixteen"));
        assert_eq!(text(&map, 31), Some("thirty-one"));
        assert_eq!(text(&map, 15), Some("fifteen"));
        // The label is everything after the first run of whitespace.
        assert_eq!(text(&map, 0xdead_beef), Some("dead beef"));
    }

    #[test]
    fn hex_keys_that_look_like_prefixes_stay_hex() {
        // Padded opcodes, as GTKWave shows a byte in hex.
        let (map, warnings) = ValueMap::parse("0B LOAD\n0D STORE\n0D1 X\n0b10 Y\n", "m");
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(text(&map, 0x0b), Some("LOAD"));
        assert_eq!(text(&map, 0x0d), Some("STORE"));
        assert_eq!(text(&map, 0xd1), Some("X"));
        assert_eq!(text(&map, 0xb10), Some("Y"));
        // In the other radixes the prefixes work.
        let (dec, warnings) = ValueMap::parse("# radix: dec\n0b101 five\n0d99 ninety-nine\n0x1f thirty-one\n", "m");
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(text(&dec, 5), Some("five"));
        assert_eq!(text(&dec, 99), Some("ninety-nine"));
        assert_eq!(text(&dec, 31), Some("thirty-one"));
        let (bin, _) = ValueMap::parse("# radix: bin\n0d12 twelve\n0o7 seven\n", "m");
        assert_eq!(text(&bin, 12), Some("twelve"));
        assert_eq!(text(&bin, 7), Some("seven"));
    }

    #[test]
    fn byte_order_marks_and_latin1_bytes() {
        let (map, warnings) = ValueMap::parse("\u{feff}# signals: top.x\n1 a\n", "m");
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(map.applies_to("top.x"));
        let path = std::env::temp_dir().join(format!("weft-mapping-{}-latin1.txt", std::process::id()));
        std::fs::write(&path, b"1 Zustand \xe4\n2 ok\n").unwrap();
        let (map, warnings) = ValueMap::load(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(text(&map, 1), Some("Zustand \u{fffd}"));
        assert_eq!(text(&map, 2), Some("ok"));
    }

    #[test]
    fn the_radix_directive_applies_to_later_lines() {
        let (map, _) = ValueMap::parse("10 a\n# radix: dec\n10 b\n", "m");
        assert_eq!(text(&map, 16), Some("a"));
        assert_eq!(text(&map, 10), Some("b"));
    }

    #[test]
    fn signals_directives_add_up() {
        let (map, _) = ValueMap::parse("# signals: top.**.state, top.cpu.fsm\n#Signals:top.x\n0 a\n", "m");
        assert_eq!(map.signals, ["top.**.state", "top.cpu.fsm", "top.x"]);
        assert!(map.applies_to("top.uart.state[1:0]"));
        assert!(map.applies_to("top.cpu.fsm"));
        assert!(!map.applies_to("top.cpu.pc"));
        let (none, _) = ValueMap::parse("0 a\n", "m");
        assert!(!none.applies_to("top.state"));
        assert_eq!(split_globs(" top.a,top.b  top.c ,,"), ["top.a", "top.b", "top.c"]);
    }

    #[test]
    fn colors() {
        let src = "0 ?red?ERROR\n1 ?blue? ok\n2 ?#FF8000?warm\n3 ?CadetBlue?isync\n4 ?? odd\n";
        let (map, warnings) = ValueMap::parse(src, "m");
        assert_eq!(map.get(0).unwrap().color, Some(MapColor::Red));
        assert_eq!(text(&map, 0), Some("ERROR"));
        assert_eq!(map.get(1).unwrap().color, Some(MapColor::Signal(1)));
        assert_eq!(text(&map, 1), Some("ok"));
        assert_eq!(map.get(2).unwrap().color, Some(MapColor::Rgb(0xff, 0x80, 0)));
        // An unknown name drops the color and keeps the label.
        assert_eq!(map.get(3).unwrap().color, None);
        assert_eq!(text(&map, 3), Some("isync"));
        // An empty name is no color prefix at all.
        assert_eq!(text(&map, 4), Some("?? odd"));
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].to_string(), "line 4: unknown color \"CadetBlue\"");
    }

    #[test]
    fn bad_lines_are_skipped_with_their_line_numbers() {
        let src = "0 IDLE\nxyz what\n+1 plus\nIDLE\n\n0 again\n1 ?red?\n# radix: base64\n";
        let (map, warnings) = ValueMap::parse(src, "m");
        assert_eq!(map.len(), 1);
        assert_eq!(text(&map, 0), Some("IDLE"));
        let lines: Vec<usize> = warnings.iter().map(|w| w.line).collect();
        assert_eq!(lines, [2, 3, 4, 6, 7, 8]);
        assert_eq!(warnings[3].message, "0 is already named on line 1");
    }

    #[test]
    fn negative_keys_match_the_twos_complement_at_the_signals_width() {
        let src = "# radix: dec\n-1 minus one\n-8 lowest\n15 fifteen\n-0 zero\n-0x80 also lowest\n-1 again\n";
        let (map, warnings) = ValueMap::parse(src, "m");
        let at = |bits: &str| map.label(&Bits::from_str_msb(bits)).map(|l| l.text.to_string());
        assert_eq!(at("1111").as_deref(), Some("fifteen"), "an unsigned key wins");
        assert_eq!(at("111").as_deref(), Some("minus one"));
        assert_eq!(at("11111111").as_deref(), Some("minus one"));
        assert_eq!(at("1000").as_deref(), Some("lowest"));
        assert_eq!(at("10000000").as_deref(), Some("also lowest"));
        assert_eq!(at("0000").as_deref(), Some("zero"));
        // Without the top bit set a value is not negative.
        assert_eq!(at("0111"), None);
        assert_eq!(at(&"1".repeat(128)).as_deref(), Some("minus one"));
        let lines: Vec<usize> = warnings.iter().map(|w| w.line).collect();
        assert_eq!(lines, [7]);
        assert_eq!(map.len(), 5);
    }

    #[test]
    fn keys_up_to_128_bits() {
        let max = format!("0x{}", "f".repeat(32));
        let (map, warnings) = ValueMap::parse(&format!("{max} all ones\n0x1{} too wide\n", "0".repeat(32)), "m");
        assert_eq!(text(&map, u128::MAX), Some("all ones"));
        assert_eq!(warnings.len(), 1);
    }
}
