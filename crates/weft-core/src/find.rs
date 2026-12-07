//! Finding the next or previous time a signal goes high, goes low or takes
//! a value: the cursor jumps of rising and falling edges and of value search.
//!
//! Every search looks for the start of a run of changes that pass a test,
//! where the change before failed it. A binary search finds where to start,
//! then the scan visits changes one by one. Values have no index, so a
//! value that comes rarely costs a walk over the changes in between. The
//! scan runs off the UI thread and gives up when told to.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::format::{Format, FormatContext, ValueNames, format_value};
use crate::model::{EnumMap, Time};
use crate::source::SignalData;
use crate::timefmt::TimeFormat;
use crate::value::{Bits, Logic, Radix, Unknown, Value, format_bits};

/// How many changes the scan visits between looks at the cancel flag.
const CANCEL_CHECK: usize = 4096;

/// How many changes past one whose name is still coming the scan asks a
/// filter about at once, so the program answers them in one go.
const LOOKAHEAD: usize = 1024;

/// What a search looks for.
#[derive(Clone, Debug)]
pub enum Seek {
    /// A one bit row going to 1. `invert` is the row's inversion, so the
    /// search follows the drawn level.
    Rising { invert: bool },
    /// A one bit row going to 0.
    Falling { invert: bool },
    /// The row taking a value, as typed in its format.
    Value(Box<ValueQuery>),
}

/// The search was told to stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cancelled;

impl Seek {
    /// Whether the change's value passes. `None` while a filter still owes
    /// the name the answer depends on.
    fn test(&self, value: &Value) -> Option<bool> {
        let level = |invert: bool| value.as_logic().and_then(|l| l.as_bool()).map(|high| high != invert);
        match self {
            Seek::Rising { invert } => Some(level(*invert) == Some(true)),
            Seek::Falling { invert } => Some(level(*invert) == Some(false)),
            Seek::Value(q) => q.test(value),
        }
    }

    /// Whether a run that starts with the signal's first change counts. A
    /// value does, but the first level is no edge.
    fn first_counts(&self) -> bool {
        matches!(self, Seek::Value(_))
    }
}

/// The time of the first match strictly after `from`, or of the last one
/// strictly before it when not `forward`. A match is a change, the last of
/// its time, whose value passes the test while the value before it did not.
/// For a value search a passing value is a match after another passing one
/// too, when it differs from it or is an event.
pub fn find(
    signal: &dyn SignalData,
    seek: &Seek,
    from: Time,
    forward: bool,
    cancel: &AtomicBool,
) -> Result<Option<Time>, Cancelled> {
    let scan = Scan { signal, seek, cancel };
    if forward {
        scan.forward(from)
    } else {
        scan.backward(from)
    }
}

struct Scan<'a> {
    signal: &'a dyn SignalData,
    seek: &'a Seek,
    cancel: &'a AtomicBool,
}

impl Scan<'_> {
    fn forward(&self, from: Time) -> Result<Option<Time>, Cancelled> {
        let s = self.signal;
        let n = s.change_count();
        let Some(mut k) = s.change_after(from) else {
            return Ok(None);
        };
        // Change `k - 1` is the last at or before `from`, so its value is
        // the one in effect there.
        let mut before = match k.checked_sub(1) {
            Some(p) => Some((p, self.test(p)?)),
            None => None,
        };
        let mut visited = 0;
        while k < n {
            // Of several changes at one time only the last is ever seen.
            let t = s.time_at(k);
            if k + 1 < n && s.time_at(k + 1) == t {
                k += 1;
                continue;
            }
            let pass = self.test(k)?;
            if self.starts(k, pass, before) {
                return Ok(Some(t));
            }
            before = Some((k, pass));
            k += 1;
            visited += 1;
            if visited % CANCEL_CHECK == 0 && self.cancel.load(Ordering::Relaxed) {
                return Err(Cancelled);
            }
        }
        Ok(None)
    }

    fn backward(&self, from: Time) -> Result<Option<Time>, Cancelled> {
        let s = self.signal;
        if from == 0 {
            return Ok(None);
        }
        // The last change before `from`, which is the last of its time.
        let Some(mut k) = s.change_at(from - 1) else {
            return Ok(None);
        };
        let mut pass = self.test(k)?;
        let mut visited = 0;
        loop {
            let t = s.time_at(k);
            let mut first = k;
            while first > 0 && s.time_at(first - 1) == t {
                first -= 1;
            }
            let before = match first.checked_sub(1) {
                Some(p) => Some((p, self.test(p)?)),
                None => None,
            };
            if self.starts(k, pass, before) {
                return Ok(Some(t));
            }
            let Some((p, b)) = before else {
                return Ok(None);
            };
            k = p;
            pass = b;
            visited += 1;
            if visited % CANCEL_CHECK == 0 && self.cancel.load(Ordering::Relaxed) {
                return Err(Cancelled);
            }
        }
    }

    /// Whether change `k`, whose test gave `pass`, is a match after the
    /// change `before` names with its test. A value search also stops at
    /// a new value that passes, like the next name a wildcard takes, and at
    /// every event, as nothing tells two events apart.
    fn starts(&self, k: usize, pass: bool, before: Option<(usize, bool)>) -> bool {
        match before {
            _ if !pass => false,
            None => self.seek.first_counts(),
            Some((_, false)) => true,
            Some((p, true)) => {
                let (now, then) = (self.signal.value(k), self.signal.value(p));
                matches!(self.seek, Seek::Value(_)) && (matches!(now, Value::Event) || !same(&now, &then))
            }
        }
    }

    /// Tests change `k`. Where a filter has yet to name its value, asks it
    /// about the changes ahead as well and waits for the answer.
    fn test(&self, k: usize) -> Result<bool, Cancelled> {
        if let Some(pass) = self.seek.test(&self.signal.value(k)) {
            return Ok(pass);
        }
        // Asking is what the test does for a value without an answer.
        let n = self.signal.change_count();
        for j in (k + 1..n).take(LOOKAHEAD).chain((0..k).rev().take(LOOKAHEAD)) {
            self.seek.test(&self.signal.value(j));
        }
        loop {
            if self.cancel.load(Ordering::Relaxed) {
                return Err(Cancelled);
            }
            std::thread::sleep(Duration::from_millis(2));
            // A filter that stops answers every value with no name, so
            // this ends once its timeout passes.
            if let Some(pass) = self.seek.test(&self.signal.value(k)) {
                return Ok(pass);
            }
        }
    }
}

/// Whether two values are the same, however each is stored.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Bits(a), Value::Bits(b)) => a.width() == b.width() && (0..a.width()).all(|i| a.bit(i) == b.bit(i)),
        _ => a == b,
    }
}

/// A value to search for, read in a row's format.
#[derive(Clone, Debug)]
pub struct ValueQuery {
    /// What was typed, trimmed.
    text: String,
    /// What names, strings and ASCII text are compared with.
    words: Glob,
    /// What other text the row shows is compared with, see [`plain`].
    plain: Glob,
    /// The text as a number of the row's radix.
    number: Option<Number>,
    /// The text as digits of the row's radix.
    digits: Option<Digits>,
    /// The text as a float, for float and real values.
    real: Option<f64>,
    /// The text as a decimal, for fixed point values, see [`decimal`].
    decimal: Option<String>,
    unknown: Option<Unknown>,
    format: Format,
    enum_map: Option<Arc<EnumMap>>,
    names: Option<ValueNames>,
    time: Option<TimeFormat>,
}

/// The typed value as the number the row's radix reads.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Number {
    /// The bits as an unsigned number, after the row's transforms.
    Bits(u128),
    /// The bits as a two's complement number.
    Signed(i128),
}

impl ValueQuery {
    /// Reads `text` as a value of a row shown in `format`, with the row's
    /// enum names and value names. An empty text is an error.
    pub fn new(
        text: &str,
        format: Format,
        enum_map: Option<Arc<EnumMap>>,
        names: Option<ValueNames>,
        time: Option<TimeFormat>,
    ) -> Result<Self, String> {
        let text = text.trim().to_string();
        if text.is_empty() {
            return Err("Type a value to look for.".into());
        }
        let ascii = format.radix == Radix::Ascii;
        let flat = plain(&text);
        let radix = digit_radix(format.radix);
        let unknown = match flat.as_str() {
            _ if ascii => None,
            "x" => Some(Unknown::X),
            "z" => Some(Unknown::HighZ),
            _ => None,
        };
        Ok(Self {
            words: if ascii { Glob::exact(&text) } else { Glob::folded(&text) },
            plain: Glob::folded(&strip_zeros(&flat)),
            number: number(&text, &flat, radix, time.as_ref()),
            digits: Digits::read(&flat, radix),
            real: flat.parse().ok(),
            decimal: decimal(&flat),
            unknown,
            text,
            format,
            enum_map,
            names,
            time,
        })
    }

    /// The value as typed.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Whether the row shows `value` as the typed value: as its number in
    /// the row's radix, its value name or enum name, or its text. `x` and
    /// `z` find any unknown or high impedance value, `?` stands for any
    /// digit and, in names and text, `*` for any run of characters. `None`
    /// while the row's filter has not named the value yet.
    pub fn test(&self, value: &Value) -> Option<bool> {
        if let Some(u) = self.unknown
            && value.unknown() == Some(u)
        {
            return Some(true);
        }
        Some(match value {
            Value::Bits(bits) => return self.test_bits(bits),
            Value::Real(v) => {
                // The number, or the number as shown, so 36.6 finds a value
                // shown as 36.6 that is not quite 36.6.
                let shown = self.shown_text(value);
                self.real.is_some_and(|q| *v == q || shown.parse() == Ok(q)) || self.plain.matches(&plain(&shown))
            }
            Value::Str(s) => self.words.matches(s.trim()),
            Value::Event => self.plain.matches("event"),
            Value::Gap => false,
        })
    }

    fn test_bits(&self, bits: &Bits) -> Option<bool> {
        let width = bits.width();
        let transformed = self.format.transform(bits);
        let shown = transformed.as_ref().unwrap_or(bits);
        let fixed = self.format.frac_bits_for(width) > 0;
        let float = self.format.radix == Radix::Float && matches!(width, 16 | 32 | 64);
        let matched = if fixed {
            let text = self.shown_text(&Value::Bits(bits.clone()));
            self.decimal.as_ref().is_some_and(|q| same_decimal(&text, q))
        } else if float {
            // The text is in the bus's own precision, so 0.1 finds the
            // single precision 0.1, which is no double 0.1. NaN and inf
            // match as text.
            let text = self.shown_text(&Value::Bits(bits.clone()));
            self.real.is_some_and(|q| text.parse() == Ok(q)) || self.plain.matches(&plain(&text))
        } else {
            match self.format.radix {
                Radix::Bin | Radix::Hex | Radix::Oct | Radix::Float => self.test_digits(shown),
                Radix::Unsigned | Radix::Signed | Radix::Time => match self.number {
                    Some(n) => equals(shown, n),
                    None => self.test_text(&Value::Bits(bits.clone())),
                },
                Radix::Ascii => self.words.matches(&self.shown_text(&Value::Bits(bits.clone()))),
                Radix::Popcount => self.test_text(&Value::Bits(bits.clone())),
            }
        };
        if matched {
            return Some(true);
        }
        if self.format.shows_names(width) {
            // A name hides the enum literal and the number behind it.
            if let Some(names) = &self.names
                && let Some(label) = names.lookup(bits)?
            {
                return Some(self.words.matches(&label.text));
            }
            if let Some(map) = &self.enum_map
                && self.format.radix != Radix::Bin
                && let Some(name) = map.lookup(&shown.to_bit_string())
            {
                return Some(self.words.matches(name));
            }
        }
        Some(false)
    }

    /// For hex, binary and octal: the typed number, or else the typed
    /// digits against the digits shown, or else the text.
    fn test_digits(&self, shown: &Bits) -> bool {
        if let Some(n) = self.number {
            return equals(shown, n);
        }
        let text = format_bits(shown, digit_radix(self.format.radix));
        match &self.digits {
            Some(d) => d.matches(&text),
            None => self.plain.matches(&strip_zeros(&text)),
        }
    }

    /// Whether the value's text in the row's format, without names, is the
    /// typed text, leading zeros aside.
    fn test_text(&self, value: &Value) -> bool {
        self.plain.matches(&strip_zeros(&plain(&self.shown_text(value))))
    }

    fn shown_text(&self, value: &Value) -> String {
        let ctx = FormatContext {
            enum_map: None,
            names: None,
            time: self.time,
        };
        format_value(value, &self.format, &ctx)
    }
}

/// The radix whose digits a row of `radix` shows. A float row whose width
/// is no float layout shows hex.
fn digit_radix(radix: Radix) -> Radix {
    match radix {
        Radix::Float => Radix::Hex,
        r => r,
    }
}

/// Whether `shown`, transformed already, is the number `n`, at any width.
/// Bits past the 128 of the number must repeat its sign.
fn equals(shown: &Bits, n: Number) -> bool {
    let width = shown.width();
    if width == 0 {
        return false;
    }
    if width <= 128 {
        return match (shown.to_u128(), n) {
            (Some(raw), Number::Bits(v)) => raw == v,
            (Some(raw), Number::Signed(v)) => sign_extend(raw, width) == v,
            (None, _) => false,
        };
    }
    let (low, high) = match n {
        Number::Bits(v) => (v, Logic::Zero),
        Number::Signed(v) => (v as u128, if v < 0 { Logic::One } else { Logic::Zero }),
    };
    (0..width).all(|i| {
        let want = match i {
            0..128 if (low >> i) & 1 == 1 => Logic::One,
            0..128 => Logic::Zero,
            _ => high,
        };
        shown.bit(i) == want
    })
}

/// Typed digits of a hex, binary or octal row, lowercase. `?` stands for
/// any digit, `x` and `z` for unknown and high impedance digits.
#[derive(Clone, Debug)]
struct Digits(Vec<u8>);

impl Digits {
    /// The digits in `flat`, after a prefix that names the row's base.
    /// `None` for anything else, like a prefix of another base.
    fn read(flat: &str, radix: Radix) -> Option<Self> {
        let (base, letter, prefix) = match radix {
            Radix::Bin => (2, 'b', "0b"),
            Radix::Oct => (8, 'o', "0o"),
            Radix::Hex => (16, 'h', "0x"),
            _ => return None,
        };
        let digits = match flat.split_once('\'') {
            Some((_, rest)) => rest.strip_prefix('s').unwrap_or(rest).strip_prefix(letter)?,
            // On a hex row 0b is a number, not a prefix.
            None => flat.strip_prefix(prefix).unwrap_or(flat),
        };
        let valid = |c: char| c.is_digit(base) || matches!(c, 'x' | 'z' | '?');
        (!digits.is_empty() && digits.chars().all(valid)).then(|| Self(digits.bytes().collect()))
    }

    /// Whether `shown`, the digits the row shows, match. The two line up
    /// at their last digit, and a missing digit counts as 0.
    fn matches(&self, shown: &str) -> bool {
        let shown = shown.as_bytes();
        let at = |d: &[u8], i: usize| d.len().checked_sub(i + 1).map_or(b'0', |j| d[j].to_ascii_lowercase());
        (0..self.0.len().max(shown.len())).all(|i| {
            let want = at(&self.0, i);
            want == b'?' || want == at(shown, i)
        })
    }
}

/// Text to compare with, where `*` stands for any run of characters and
/// `?` for any one.
#[derive(Clone, Debug)]
struct Glob {
    pattern: Vec<char>,
    /// Whether case is ignored. The pattern is lowercase then.
    folded: bool,
}

impl Glob {
    fn exact(text: &str) -> Self {
        Self {
            pattern: text.chars().collect(),
            folded: false,
        }
    }

    fn folded(text: &str) -> Self {
        Self {
            pattern: text.to_lowercase().chars().collect(),
            folded: true,
        }
    }

    fn matches(&self, text: &str) -> bool {
        let text: Vec<char> = if self.folded {
            text.to_lowercase().chars().collect()
        } else {
            text.chars().collect()
        };
        glob(&self.pattern, &text)
    }
}

/// Whether `text` matches `pattern`, where `*` is any run of characters
/// and `?` any one character.
fn glob(pattern: &[char], text: &[char]) -> bool {
    let (mut p, mut t) = (0, 0);
    // The last `*` seen and where in the text its run ends for now.
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        match pattern.get(p) {
            Some('*') => {
                star = Some((p, t));
                p += 1;
            }
            Some(&c) if c == '?' || c == text[t] => {
                p += 1;
                t += 1;
            }
            // Let the last `*` take one more character and try again.
            _ => match star {
                Some((sp, st)) => {
                    star = Some((sp, st + 1));
                    p = sp + 1;
                    t = st + 1;
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

/// `text` lowercase, without `_` and white space.
fn plain(text: &str) -> String {
    text.chars()
        .filter(|c| *c != '_' && !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

/// `text` without the leading zeros of a number, so `007` is `7` but `0.5`
/// and `0x1` stay.
fn strip_zeros(text: &str) -> String {
    let (sign, mut digits) = match text.strip_prefix('-') {
        Some(d) => ("-", d),
        None => ("", text),
    };
    while digits.len() > 1 && digits.starts_with('0') && digits.as_bytes()[1].is_ascii_digit() {
        digits = &digits[1..];
    }
    format!("{sign}{digits}")
}

/// A decimal number written one way only: no `+`, no leading zeros, no
/// trailing zeros after the point, no point without a fraction. A mark of
/// a number cut short, `...` or the ellipsis character, is dropped. `None`
/// when `text` is no such number.
fn decimal(text: &str) -> Option<String> {
    let text = text
        .strip_suffix("...")
        .or_else(|| text.strip_suffix('\u{2026}'))
        .unwrap_or(text);
    let (negative, digits) = match text.strip_prefix('-') {
        Some(d) => (true, d),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let (int, frac) = digits.split_once('.').unwrap_or((digits, ""));
    let all_digits = |s: &str| s.bytes().all(|c| c.is_ascii_digit());
    if (int.is_empty() && frac.is_empty()) || !all_digits(int) || !all_digits(frac) {
        return None;
    }
    let int = int.trim_start_matches('0');
    let frac = frac.trim_end_matches('0');
    let mut out = String::new();
    if negative && !(int.is_empty() && frac.is_empty()) {
        out.push('-');
    }
    out.push_str(if int.is_empty() { "0" } else { int });
    if !frac.is_empty() {
        out.push('.');
        out.push_str(frac);
    }
    Some(out)
}

/// Whether a fixed point value shown as `shown` is the decimal `typed`. A
/// value cut short, which the row marks with an ellipsis, matches every
/// decimal that starts with the digits it shows.
fn same_decimal(shown: &str, typed: &str) -> bool {
    let Some(value) = decimal(shown) else {
        return false;
    };
    if shown.ends_with('\u{2026}') {
        typed.starts_with(&value)
    } else {
        *typed == value
    }
}

/// The typed text as the number the row's radix reads, if it is one.
fn number(text: &str, flat: &str, radix: Radix, time: Option<&TimeFormat>) -> Option<Number> {
    match radix {
        Radix::Bin => literal(flat, 2).map(Number::Bits),
        Radix::Hex => literal(flat, 16).map(Number::Bits),
        Radix::Oct => literal(flat, 8).map(Number::Bits),
        Radix::Unsigned => literal(flat, 10).map(Number::Bits),
        Radix::Signed => match flat.parse::<i128>() {
            Ok(v) => Some(Number::Signed(v)),
            Err(_) => prefixed(flat, 10).map(Number::Bits),
        },
        Radix::Time => time
            .and_then(|tf| tf.parse(text))
            .map(u128::from)
            .or_else(|| prefixed(flat, 10))
            .map(Number::Bits),
        Radix::Float | Radix::Ascii | Radix::Popcount => None,
    }
}

/// A number in `base`, or in the base its prefix names, see [`prefixed`].
fn literal(s: &str, base: u32) -> Option<u128> {
    prefixed(s, base).or_else(|| u128::from_str_radix(s, base).ok())
}

/// A number with a prefix that names its base: `0x`, `0b`, `0o`, or a
/// Verilog literal like `'hff` or `8'shff`. On a hex row `0b` is a number
/// of its own, not a prefix.
fn prefixed(s: &str, base: u32) -> Option<u128> {
    let (base, digits) = if let Some((_, rest)) = s.split_once('\'') {
        let rest = rest.strip_prefix('s').unwrap_or(rest);
        let mut chars = rest.chars();
        let base = match chars.next()? {
            'h' => 16,
            'b' => 2,
            'o' => 8,
            'd' => 10,
            _ => return None,
        };
        (base, chars.as_str())
    } else if let Some(d) = s.strip_prefix("0x") {
        (16, d)
    } else if let Some(d) = s.strip_prefix("0o") {
        (8, d)
    } else if let Some(d) = s.strip_prefix("0b")
        && base != 16
    {
        (2, d)
    } else {
        return None;
    };
    if digits.is_empty() {
        return None;
    }
    u128::from_str_radix(digits, base).ok()
}

/// `raw`, `width` bits wide, as a two's complement number.
fn sign_extend(raw: u128, width: u32) -> i128 {
    if width >= 128 {
        return raw as i128;
    }
    let shift = 128 - width;
    ((raw << shift) as i128) >> shift
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use super::*;
    use crate::format::Gray;
    use crate::mapping::ValueMap;
    use crate::model::{TimeUnit, Timescale};

    /// A signal with the given changes.
    struct Changes(Vec<(Time, Value<'static>)>);

    impl SignalData for Changes {
        fn change_count(&self) -> usize {
            self.0.len()
        }
        fn time_at(&self, k: usize) -> Time {
            self.0[k].0
        }
        fn value(&self, k: usize) -> Value<'_> {
            self.0[k].1.borrowed()
        }
    }

    fn bits(s: &str) -> Value<'static> {
        Value::Bits(Bits::from_str_msb(s))
    }

    fn word(width: u32, value: u128) -> Value<'static> {
        Value::Bits(Bits::Word { width, value })
    }

    fn levels(changes: &[(Time, &str)]) -> Changes {
        Changes(changes.iter().map(|&(t, v)| (t, bits(v))).collect())
    }

    fn words(width: u32, changes: &[(Time, u128)]) -> Changes {
        Changes(changes.iter().map(|&(t, v)| (t, word(width, v))).collect())
    }

    fn go(signal: &dyn SignalData, seek: &Seek, from: Time, forward: bool) -> Option<Time> {
        find(signal, seek, from, forward, &AtomicBool::new(false)).unwrap()
    }

    /// Every match from the start forward, and from past the end backward.
    fn all(signal: &dyn SignalData, seek: &Seek) -> (Vec<Time>, Vec<Time>) {
        // Forward from 0 skips 0, so a match there is found looking back.
        let mut fwd: Vec<Time> = go(signal, seek, 1, false).filter(|&m| m == 0).into_iter().collect();
        let mut t = 0;
        while let Some(m) = go(signal, seek, t, true) {
            fwd.push(m);
            t = m;
        }
        let mut back = Vec::new();
        let mut t = Time::MAX;
        while let Some(m) = go(signal, seek, t, false) {
            back.push(m);
            t = m;
        }
        back.reverse();
        (fwd, back)
    }

    fn query(text: &str, format: Format) -> Seek {
        Seek::Value(Box::new(ValueQuery::new(text, format, None, None, None).unwrap()))
    }

    fn hex(text: &str) -> Seek {
        query(text, Format::new(Radix::Hex))
    }

    const RISE: Seek = Seek::Rising { invert: false };
    const FALL: Seek = Seek::Falling { invert: false };

    #[test]
    fn edges_go_to_the_level() {
        let clk = levels(&[
            (0, "1"),
            (10, "0"),
            (20, "1"),
            (30, "0"),
            (40, "x"),
            (50, "1"),
            (60, "z"),
            (70, "0"),
        ]);
        // The first level is no edge. From x or z to 1 is one.
        let (fwd, back) = all(&clk, &RISE);
        assert_eq!(fwd, [20, 50]);
        assert_eq!(back, fwd);
        let (fwd, back) = all(&clk, &FALL);
        assert_eq!(fwd, [10, 30, 70]);
        assert_eq!(back, fwd);
        // Strictly after and strictly before.
        assert_eq!(go(&clk, &RISE, 20, true), Some(50));
        assert_eq!(go(&clk, &RISE, 19, true), Some(20));
        assert_eq!(go(&clk, &RISE, 20, false), None);
        assert_eq!(go(&clk, &RISE, 21, false), Some(20));
        assert_eq!(go(&clk, &FALL, 0, false), None);
        // An inverted row searches the level it draws.
        let (fwd, _) = all(&clk, &Seek::Rising { invert: true });
        assert_eq!(fwd, [10, 30, 70]);
    }

    #[test]
    fn delta_cycles_show_only_their_last_value() {
        // A glitch to 1 within time 10 is never drawn, the rise at 20 is.
        let s = levels(&[(0, "0"), (10, "1"), (10, "0"), (20, "0"), (20, "1"), (30, "0")]);
        assert_eq!(all(&s, &RISE), (vec![20], vec![20]));
        assert_eq!(all(&s, &FALL), (vec![30], vec![30]));
        // The first time may hold several changes too.
        let s = levels(&[(0, "1"), (0, "0"), (5, "1")]);
        assert_eq!(all(&s, &RISE), (vec![5], vec![5]));
    }

    #[test]
    fn values_match_where_a_run_starts() {
        let s = words(8, &[(0, 3), (10, 3), (20, 7), (30, 3), (40, 0x1f), (50, 3)]);
        // A run of changes to the same value is one match, and the first
        // value counts.
        assert_eq!(all(&s, &hex("3")), (vec![0, 30, 50], vec![0, 30, 50]));
        assert_eq!(all(&s, &hex("1F")), (vec![40], vec![40]));
        // From inside a run, the next one.
        assert_eq!(go(&s, &hex("3"), 15, true), Some(30));
        assert_eq!(go(&s, &hex("3"), 15, false), Some(0));
        assert_eq!(go(&s, &hex("3"), 50, true), None);
        assert_eq!(go(&s, &hex("42"), 0, true), None);
    }

    #[test]
    fn numbers_read_in_the_rows_radix() {
        let s = words(8, &[(0, 0), (10, 0x1f), (20, 0xb1), (30, 0xff)]);
        let at = |text: &str, radix: Radix| go(&s, &query(text, Format::new(radix)), 0, true);
        // Hex, with or without a prefix, any case, leading zeros or `_`.
        for text in ["1f", "1F", "0x1f", "001f", "'h1f", "8'h1f", "0_01f"] {
            assert_eq!(at(text, Radix::Hex), Some(10), "{text}");
        }
        // On a hex row `0b` is a number. Elsewhere it is a prefix.
        assert_eq!(at("0b1", Radix::Hex), Some(20));
        assert_eq!(at("0b11111", Radix::Unsigned), Some(10));
        assert_eq!(at("00011111", Radix::Bin), Some(10));
        assert_eq!(at("37", Radix::Oct), Some(10));
        assert_eq!(at("31", Radix::Unsigned), Some(10));
        assert_eq!(at("255", Radix::Unsigned), Some(30));
        assert_eq!(at("-1", Radix::Signed), Some(30));
        assert_eq!(at("31", Radix::Signed), Some(10));
        assert_eq!(at("255", Radix::Signed), None);
        assert_eq!(at("0xff", Radix::Signed), Some(30));
        assert_eq!(at("5", Radix::Popcount), Some(10));
        // Too wide for the bus.
        assert_eq!(at("1ff", Radix::Hex), None);
    }

    #[test]
    fn transforms_apply_before_the_comparison() {
        let s = words(4, &[(0, 0b0001), (10, 0b1000)]);
        let reversed = Format {
            reverse: true,
            ..Format::new(Radix::Hex)
        };
        assert_eq!(go(&s, &query("8", reversed), 0, false), None);
        assert_eq!(go(&s, &query("8", reversed), 5, false), Some(0));
        let gray = Format {
            gray: Gray::Decode,
            ..Format::new(Radix::Bin)
        };
        // Gray 1000 is binary 1111.
        assert_eq!(go(&s, &query("1111", gray), 0, true), Some(10));
    }

    #[test]
    fn unknown_values_match_x_and_z() {
        let s = Changes(vec![
            (0, bits("0000")),
            (10, bits("01x0")),
            (20, bits("zzzz")),
            (30, bits("1x1x")),
        ]);
        assert_eq!(all(&s, &hex("x")).0, [10, 30]);
        assert_eq!(all(&s, &hex("z")).0, [20]);
        // Anything else that is no number compares as the row shows it.
        assert_eq!(all(&s, &hex("X")).0, [10, 30]);
        assert_eq!(all(&s, &query("01x0", Format::new(Radix::Bin))).0, [10]);
        assert_eq!(all(&s, &hex("0")).0, [0]);
    }

    #[test]
    fn names_from_maps_and_enums_match() {
        let (map, _) = ValueMap::parse("0 IDLE\n1 LOAD\n2 ?red?ERROR\n", "fsm");
        let names = Some(ValueNames::Map(Arc::new(map)));
        let s = words(4, &[(0, 0), (10, 1), (20, 2), (30, 5), (40, 1)]);
        let seek = |text: &str, format: Format| {
            Seek::Value(Box::new(
                ValueQuery::new(text, format, None, names.clone(), None).unwrap(),
            ))
        };
        let hex = Format::new(Radix::Hex);
        assert_eq!(all(&s, &seek("LOAD", hex)).0, [10, 40]);
        assert_eq!(all(&s, &seek("error", hex)).0, [20]);
        // The number behind a name still finds it, and an unnamed value
        // goes by its number.
        assert_eq!(all(&s, &seek("1", hex)).0, [10, 40]);
        assert_eq!(all(&s, &seek("5", hex)).0, [30]);
        // A transformed row shows no names.
        let inverted = Format { invert: true, ..hex };
        assert_eq!(all(&s, &seek("LOAD", inverted)).0, [] as [Time; 0]);

        let enums = Arc::new(EnumMap {
            name: "state".into(),
            literals: vec![("00".into(), "Reset".into()), ("01".into(), "Run".into())],
        });
        let s = words(2, &[(0, 0), (10, 1), (20, 0)]);
        let seek = |text: &str, radix: Radix| {
            let q = ValueQuery::new(text, Format::new(radix), Some(enums.clone()), None, None).unwrap();
            Seek::Value(Box::new(q))
        };
        assert_eq!(all(&s, &seek("run", Radix::Hex)).0, [10]);
        assert_eq!(all(&s, &seek("Reset", Radix::Hex)).0, [0, 20]);
        // Binary shows the bits, not the names.
        assert_eq!(all(&s, &seek("Run", Radix::Bin)).0, [] as [Time; 0]);
    }

    #[test]
    fn other_formats_compare_their_text_or_number() {
        // ASCII as typed, case and spaces included.
        let s = words(16, &[(0, 0x4869), (10, 0x6869), (20, 0x2041)]);
        let ascii = Format::new(Radix::Ascii);
        assert_eq!(all(&s, &query("Hi", ascii)).0, [0]);
        assert_eq!(all(&s, &query("hi", ascii)).0, [10]);
        assert_eq!(
            all(&s, &query(" A", ascii)).0,
            [] as [Time; 0],
            "the typed text is trimmed"
        );

        // Floats by number: 1.5 and 1.50 are one value.
        let s = words(
            32,
            &[
                (0, 0),
                (10, 1.5f32.to_bits() as u128),
                (20, (-2.0f32).to_bits() as u128),
            ],
        );
        let float = Format::new(Radix::Float);
        assert_eq!(all(&s, &query("1.50", float)).0, [10]);
        assert_eq!(all(&s, &query("-2", float)).0, [20]);

        // Fixed point with 4 fraction bits.
        let s = words(8, &[(0, 0x18), (10, 0xe8)]);
        let fixed = |radix| Format {
            frac_bits: 4,
            ..Format::new(radix)
        };
        assert_eq!(all(&s, &query("1.5", fixed(Radix::Unsigned))).0, [0]);
        assert_eq!(all(&s, &query("-1.5", fixed(Radix::Signed))).0, [10]);

        // Times read with their unit.
        let tf = TimeFormat::new(Some(Timescale {
            factor: 1,
            unit: TimeUnit::Ns,
        }));
        let s = words(16, &[(0, 0), (10, 1500)]);
        let q = ValueQuery::new("1.5us", Format::new(Radix::Time), None, None, Some(tf)).unwrap();
        assert_eq!(all(&s, &Seek::Value(Box::new(q))).0, [10]);

        // Reals, strings and events.
        let s = Changes(vec![
            (0, Value::Real(0.25)),
            (10, Value::Str(Cow::Borrowed("Fetch"))),
            (20, Value::Event),
            (30, Value::Gap),
        ]);
        assert_eq!(all(&s, &hex("0.25")).0, [0]);
        assert_eq!(all(&s, &hex("fetch")).0, [10]);
        assert_eq!(all(&s, &hex("event")).0, [20]);
    }

    #[test]
    fn wide_buses_match_by_number_and_digits() {
        // 200 bits: 1 followed by 199 zeros, then all ones, then 5.
        let one_high = format!("1{}", "0".repeat(199));
        let s = Changes(vec![
            (0, bits(&one_high)),
            (10, bits(&"1".repeat(200))),
            (20, bits(&format!("{}101", "0".repeat(197)))),
            (30, bits(&format!("x{}", "0".repeat(199)))),
        ]);
        let at = |text: &str, radix: Radix| all(&s, &query(text, Format::new(radix))).0;
        assert_eq!(at("5", Radix::Hex), [20]);
        assert_eq!(at("5", Radix::Unsigned), [20]);
        assert_eq!(at("-1", Radix::Signed), [10]);
        assert_eq!(at("5", Radix::Signed), [20]);
        // Too big for a number, so it goes by its digits.
        let top = format!("8{}", "0".repeat(49));
        assert_eq!(at(&top, Radix::Hex), [0]);
        assert_eq!(at(&"f".repeat(50), Radix::Hex), [10]);
        assert_eq!(at(&format!("0x{top}"), Radix::Hex), [0]);
        // An unknown top digit, and any top digit.
        assert_eq!(at(&format!("x{}", "0".repeat(49)), Radix::Hex), [30]);
        assert_eq!(at(&format!("?{}", "0".repeat(49)), Radix::Hex), [0, 30]);
    }

    #[test]
    fn question_marks_stand_for_any_digit() {
        let s = words(16, &[(0, 0x1200), (10, 0x12ff), (20, 0x1300), (30, 0x0012)]);
        let hexes = |text: &str| all(&s, &hex(text)).0;
        // Each new value that matches is a match, not only the first.
        assert_eq!(hexes("12??"), [0, 10]);
        assert_eq!(hexes("0x12??"), [0, 10]);
        assert_eq!(hexes("0x1??"), [] as [Time; 0]);
        assert_eq!(hexes("??00"), [0, 20]);
        // Missing digits are zeros, so this is 00??.
        assert_eq!(hexes("??"), [30]);
        let bin = Format::new(Radix::Bin);
        assert_eq!(all(&s, &query("00010010????????", bin)).0, [0, 10]);
    }

    #[test]
    fn floats_compare_in_their_own_precision() {
        let s = words(
            32,
            &[
                (0, 0.1f32.to_bits() as u128),
                (10, f32::NAN.to_bits() as u128),
                (20, f32::INFINITY.to_bits() as u128),
                (30, (1.0f32 / 3.0).to_bits() as u128),
            ],
        );
        let float = Format::new(Radix::Float);
        let at = |text: &str| all(&s, &query(text, float)).0;
        assert_eq!(at("0.1"), [0]);
        assert_eq!(at("NaN"), [10]);
        assert_eq!(at("inf"), [20]);
        assert_eq!(at("0.33333334"), [30]);
        // Half precision too.
        let s = words(16, &[(0, 0x2e66), (10, 0x3c00)]);
        assert_eq!(all(&s, &query("0.1", float)).0, [0]);
        assert_eq!(all(&s, &query("1", float)).0, [10]);
        // A float row of no float width shows hex and reads it.
        let s = words(24, &[(0, 0x123), (10, 0x99)]);
        assert_eq!(all(&s, &query("123", float)).0, [0]);
        assert_eq!(all(&s, &query("99", float)).0, [10]);
    }

    #[test]
    fn fixed_point_compares_its_decimal() {
        let q31 = Format {
            frac_bits: 31,
            ..Format::new(Radix::Signed)
        };
        // 1, the smallest step, shows as 0.0000000004656612 cut short.
        let s = words(32, &[(0, 0), (10, 1), (20, 1 << 30), (30, 2)]);
        let at = |text: &str| all(&s, &query(text, q31)).0;
        assert_eq!(at("0.5"), [20]);
        assert_eq!(at("0.50"), [20]);
        assert_eq!(at("0"), [0]);
        assert_eq!(at("0.0000000004656612"), [10]);
        assert_eq!(at("0.0000000004656612..."), [10]);
        assert_eq!(at("0.000000000465661287"), [10]);
        assert_eq!(at("0.0000000009313225"), [30]);
        // Too wide for a double to tell apart from its neighbour.
        let q8 = Format {
            frac_bits: 8,
            ..Format::new(Radix::Unsigned)
        };
        let big = 1u128 << 70;
        let s = words(80, &[(0, big), (10, big + 1)]);
        let text = format!("{}.00390625", big >> 8);
        assert_eq!(all(&s, &query(&text, q8)).0, [10]);
    }

    #[test]
    fn reals_match_by_number_or_as_shown() {
        let s = Changes(vec![
            (0, Value::Real(1.5)),
            (10, Value::Real(1.0 / 3.0)),
            (20, Value::Real(f64::NAN)),
        ]);
        let at = |text: &str| all(&s, &hex(text)).0;
        assert_eq!(at("1.50"), [0]);
        assert_eq!(at("0.333333"), [10]);
        assert_eq!(at("nan"), [20]);
    }

    #[test]
    fn names_and_text_take_wildcards() {
        let (map, _) = ValueMap::parse(
            "0 IDLE
1 READ_REQ
2 WRITE_REQ
3 READ_ACK
",
            "fsm",
        );
        let names = Some(ValueNames::Map(Arc::new(map)));
        let s = words(4, &[(0, 0), (10, 1), (20, 2), (30, 3)]);
        let at = |text: &str| {
            let q = ValueQuery::new(text, Format::new(Radix::Hex), None, names.clone(), None).unwrap();
            all(&s, &Seek::Value(Box::new(q))).0
        };
        assert_eq!(at("read_*"), [10, 30]);
        assert_eq!(at("*_req"), [10, 20]);
        assert_eq!(at("*_ack"), [30]);
        assert_eq!(at("i???"), [0]);
        assert_eq!(at("*"), [0, 10, 20, 30]);

        let s = Changes(vec![
            (0, Value::Str(Cow::Borrowed("Fetch"))),
            (10, Value::Str(Cow::Borrowed("Decode"))),
            (20, Value::Str(Cow::Borrowed("Execute"))),
        ]);
        assert_eq!(all(&s, &hex("*e?e*")).0, [20]);
        assert_eq!(all(&s, &hex("*e")).0, [10, 20]);
        // ASCII keeps its case.
        let s = words(16, &[(0, 0x4869), (10, 0x6869)]);
        assert_eq!(all(&s, &query("H*", Format::new(Radix::Ascii))).0, [0]);
    }

    #[test]
    fn every_event_is_a_match() {
        let s = Changes(vec![
            (0, Value::Event),
            (10, Value::Event),
            (10, Value::Event),
            (20, Value::Event),
        ]);
        assert_eq!(all(&s, &hex("event")), (vec![0, 10, 20], vec![0, 10, 20]));
    }

    #[test]
    fn an_empty_value_is_an_error() {
        assert!(ValueQuery::new("  ", Format::default(), None, None, None).is_err());
    }

    #[test]
    fn a_long_scan_can_be_cancelled() {
        let s = words(8, &(0..100_000).map(|t| (t, 1)).collect::<Vec<_>>());
        let cancel = AtomicBool::new(true);
        assert_eq!(find(&s, &hex("2"), 0, true, &cancel), Err(Cancelled));
        assert_eq!(find(&s, &hex("2"), 200_000, false, &cancel), Err(Cancelled));
        // A short one finishes before it looks.
        assert_eq!(find(&s, &hex("1"), 5, false, &cancel), Ok(Some(0)));
    }
}
