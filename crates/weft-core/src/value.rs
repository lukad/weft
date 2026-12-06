//! Signal values and how they are formatted for display.

use std::borrow::Cow;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

/// One bit of a nine valued logic vector.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Logic {
    Zero,
    One,
    X,
    Z,
    /// Weak one.
    H,
    /// Uninitialized.
    U,
    /// Weak unknown.
    W,
    /// Weak zero.
    L,
    DontCare,
}

impl Logic {
    pub fn from_char(c: char) -> Logic {
        match c {
            '0' => Logic::Zero,
            '1' => Logic::One,
            'z' | 'Z' => Logic::Z,
            'h' | 'H' => Logic::H,
            'u' | 'U' => Logic::U,
            'w' | 'W' => Logic::W,
            'l' | 'L' => Logic::L,
            '-' => Logic::DontCare,
            _ => Logic::X,
        }
    }

    pub fn to_char(self) -> char {
        match self {
            Logic::Zero => '0',
            Logic::One => '1',
            Logic::X => 'x',
            Logic::Z => 'z',
            Logic::H => 'h',
            Logic::U => 'u',
            Logic::W => 'w',
            Logic::L => 'l',
            Logic::DontCare => '-',
        }
    }

    /// The boolean value of a known bit. Weak `h` and `l` count as known.
    pub fn as_bool(self) -> Option<bool> {
        match self {
            Logic::Zero | Logic::L => Some(false),
            Logic::One | Logic::H => Some(true),
            _ => None,
        }
    }

    pub fn is_weak(self) -> bool {
        matches!(self, Logic::H | Logic::L | Logic::W)
    }
}

/// A bit vector value.
#[derive(Clone, Debug, PartialEq)]
pub enum Bits<'a> {
    /// Two state bits, at most 128 of them, held inline.
    Word { width: u32, value: u128 },
    /// Two state bits packed big endian. The first byte holds the top
    /// `width % 8` bits when the width is not a multiple of eight.
    Packed { width: u32, bytes: Cow<'a, [u8]> },
    /// One entry per bit, most significant first.
    Logic(Cow<'a, [Logic]>),
}

impl<'a> Bits<'a> {
    pub fn from_str_msb(s: &str) -> Bits<'static> {
        Bits::Logic(Cow::Owned(s.chars().map(Logic::from_char).collect()))
    }

    /// Builds a two state value from big endian bytes.
    pub fn from_be_bytes(width: u32, bytes: &[u8]) -> Bits<'static> {
        if width <= 128 {
            let value = bytes.iter().fold(0u128, |acc, &b| (acc << 8) | b as u128);
            let mask = if width == 128 { u128::MAX } else { (1u128 << width) - 1 };
            Bits::Word {
                width,
                value: value & mask,
            }
        } else {
            Bits::Packed {
                width,
                bytes: Cow::Owned(bytes.to_vec()),
            }
        }
    }

    pub fn width(&self) -> u32 {
        match self {
            Bits::Word { width, .. } | Bits::Packed { width, .. } => *width,
            Bits::Logic(bits) => bits.len() as u32,
        }
    }

    /// Bit `i`, counted from the least significant bit.
    pub fn bit(&self, i: u32) -> Logic {
        match self {
            Bits::Word { value, .. } => {
                if (value >> i) & 1 == 1 {
                    Logic::One
                } else {
                    Logic::Zero
                }
            }
            Bits::Packed { bytes, .. } => {
                let byte = bytes[bytes.len() - 1 - (i / 8) as usize];
                if (byte >> (i % 8)) & 1 == 1 {
                    Logic::One
                } else {
                    Logic::Zero
                }
            }
            Bits::Logic(bits) => bits[bits.len() - 1 - i as usize],
        }
    }

    pub fn iter_msb(&self) -> impl Iterator<Item = Logic> + '_ {
        (0..self.width()).rev().map(move |i| self.bit(i))
    }

    pub fn to_bit_string(&self) -> String {
        self.iter_msb().map(Logic::to_char).collect()
    }

    pub fn unknown(&self) -> Option<Unknown> {
        match self {
            Bits::Word { .. } | Bits::Packed { .. } => None,
            Bits::Logic(bits) => classify_unknown(bits.iter().copied()),
        }
    }

    /// Little endian 64 bit limbs, if every bit is known.
    pub fn to_limbs(&self) -> Option<Vec<u64>> {
        let width = self.width();
        let mut limbs = vec![0u64; width.div_ceil(64).max(1) as usize];
        for i in 0..width {
            if self.bit(i).as_bool()? {
                limbs[(i / 64) as usize] |= 1 << (i % 64);
            }
        }
        Some(limbs)
    }

    pub fn to_u128(&self) -> Option<u128> {
        if let Bits::Word { value, .. } = self {
            return Some(*value);
        }
        if self.width() > 128 {
            return None;
        }
        let limbs = self.to_limbs()?;
        let lo = limbs[0] as u128;
        let hi = limbs.get(1).copied().unwrap_or(0) as u128;
        Some(lo | (hi << 64))
    }

    pub fn into_owned(self) -> Bits<'static> {
        match self {
            Bits::Word { width, value } => Bits::Word { width, value },
            Bits::Packed { width, bytes } => Bits::Packed {
                width,
                bytes: Cow::Owned(bytes.into_owned()),
            },
            Bits::Logic(bits) => Bits::Logic(Cow::Owned(bits.into_owned())),
        }
    }
}

/// Why a value has no definite number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unknown {
    /// Every bit is high impedance.
    HighZ,
    /// At least one bit is unknown, uninitialized or a mix with `z`.
    X,
}

fn classify_unknown(bits: impl Iterator<Item = Logic>) -> Option<Unknown> {
    let mut all_z = true;
    let mut any_bad = false;
    for b in bits {
        match b {
            Logic::Z => {}
            Logic::Zero | Logic::One | Logic::H | Logic::L => all_z = false,
            _ => {
                all_z = false;
                any_bad = true;
            }
        }
        if any_bad {
            return Some(Unknown::X);
        }
    }
    if all_z { Some(Unknown::HighZ) } else { None }
}

/// A value of a signal at one point in time.
#[derive(Clone, Debug, PartialEq)]
pub enum Value<'a> {
    Bits(Bits<'a>),
    Real(f64),
    Str(Cow<'a, str>),
    Event,
    /// No value: the time between two transactions of a derived signal.
    /// Files never hold one.
    Gap,
}

impl Value<'_> {
    pub fn unknown(&self) -> Option<Unknown> {
        match self {
            Value::Bits(b) => {
                let u = b.unknown();
                // A partly driven bus with some bits z and others known shows as x.
                if u.is_none() && b.iter_msb().any(|l| l == Logic::Z) {
                    return Some(Unknown::X);
                }
                u
            }
            Value::Real(v) if v.is_nan() => Some(Unknown::X),
            _ => None,
        }
    }

    /// The level of a one bit value, if it has one.
    pub fn as_logic(&self) -> Option<Logic> {
        match self {
            Value::Bits(b) if b.width() == 1 => Some(b.bit(0)),
            _ => None,
        }
    }

    pub fn into_owned(self) -> Value<'static> {
        match self {
            Value::Bits(b) => Value::Bits(b.into_owned()),
            Value::Real(v) => Value::Real(v),
            Value::Str(s) => Value::Str(Cow::Owned(s.into_owned())),
            Value::Event => Value::Event,
            Value::Gap => Value::Gap,
        }
    }

    /// The value, borrowing what it owns.
    pub fn borrowed(&self) -> Value<'_> {
        match self {
            Value::Bits(Bits::Word { width, value }) => Value::Bits(Bits::Word {
                width: *width,
                value: *value,
            }),
            Value::Bits(Bits::Packed { width, bytes }) => Value::Bits(Bits::Packed {
                width: *width,
                bytes: Cow::Borrowed(bytes),
            }),
            Value::Bits(Bits::Logic(bits)) => Value::Bits(Bits::Logic(Cow::Borrowed(bits))),
            Value::Real(v) => Value::Real(*v),
            Value::Str(s) => Value::Str(Cow::Borrowed(s)),
            Value::Event => Value::Event,
            Value::Gap => Value::Gap,
        }
    }

    pub fn is_gap(&self) -> bool {
        matches!(self, Value::Gap)
    }
}

/// How bit vectors are shown: a radix, or a reading of the bits as a number
/// of another kind. See `format::Format` for fixed point and bit transforms.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Radix {
    Bin,
    #[default]
    Hex,
    Oct,
    Unsigned,
    Signed,
    Ascii,
    /// IEEE 754 half, single or double precision, by bus width.
    Float,
    /// The unsigned value as a time in the waveform's timescale.
    Time,
    /// The number of bits set.
    Popcount,
}

impl Radix {
    /// The plain radixes, the choices for how new buses start out.
    pub const ALL: [Radix; 6] = [
        Radix::Bin,
        Radix::Hex,
        Radix::Oct,
        Radix::Unsigned,
        Radix::Signed,
        Radix::Ascii,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Radix::Bin => "Binary",
            Radix::Hex => "Hexadecimal",
            Radix::Oct => "Octal",
            Radix::Unsigned => "Unsigned Decimal",
            Radix::Signed => "Signed Decimal",
            Radix::Ascii => "ASCII",
            Radix::Float => "Floating Point",
            Radix::Time => "Simulation Time",
            Radix::Popcount => "Population Count",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Radix::Bin => "bin",
            Radix::Hex => "hex",
            Radix::Oct => "oct",
            Radix::Unsigned => "dec",
            Radix::Signed => "sdec",
            Radix::Ascii => "ascii",
            Radix::Float => "float",
            Radix::Time => "time",
            Radix::Popcount => "pop",
        }
    }
}

/// Bits in one radix, with no fixed point, transforms or timescale. Use
/// `format::format_value` for a row's full format.
pub fn format_bits(bits: &Bits, radix: Radix) -> String {
    if bits.width() == 0 {
        return String::new();
    }
    match radix {
        Radix::Bin => bits.to_bit_string(),
        Radix::Hex => grouped(bits, 4),
        Radix::Oct => grouped(bits, 3),
        Radix::Unsigned | Radix::Time => decimal(bits, false),
        Radix::Signed => decimal(bits, true),
        Radix::Ascii => ascii(bits),
        Radix::Float => float(bits),
        Radix::Popcount => popcount(bits),
    }
}

const DIGITS: &[u8; 16] = b"0123456789abcdef";

/// Hex or octal digits. A digit with every bit `z` prints `z`, a digit with
/// any other non 0/1 bit prints `x`.
fn grouped(bits: &Bits, group: u32) -> String {
    let width = bits.width();
    let groups = width.div_ceil(group);
    let mut out = String::with_capacity(groups as usize);
    for g in (0..groups).rev() {
        let lo = g * group;
        let hi = (lo + group).min(width);
        let mut digit = 0usize;
        let mut known = true;
        let mut all_z = true;
        for i in (lo..hi).rev() {
            let b = bits.bit(i);
            all_z &= b == Logic::Z;
            match b.as_bool() {
                Some(v) => digit = (digit << 1) | v as usize,
                None => known = false,
            }
        }
        out.push(if known {
            DIGITS[digit] as char
        } else if all_z {
            'z'
        } else {
            'x'
        });
    }
    out
}

/// `z` when every bit is high impedance, otherwise `x`.
fn unknown_text(bits: &Bits) -> String {
    match classify_unknown(bits.iter_msb()) {
        Some(Unknown::HighZ) => "z".to_string(),
        _ => "x".to_string(),
    }
}

fn decimal(bits: &Bits, signed: bool) -> String {
    let Some(mut limbs) = bits.to_limbs() else {
        return unknown_text(bits);
    };
    let width = bits.width();
    let negative = signed && bits.bit(width - 1) == Logic::One;
    if negative {
        // Two's complement within `width` bits.
        for limb in limbs.iter_mut() {
            *limb = !*limb;
        }
        let top_bits = width % 64;
        if top_bits != 0 {
            let last = limbs.len() - 1;
            limbs[last] &= (1u64 << top_bits) - 1;
        }
        let mut carry = true;
        for limb in limbs.iter_mut() {
            if !carry {
                break;
            }
            let (v, c) = limb.overflowing_add(1);
            *limb = v;
            carry = c;
        }
    }
    let digits = limbs_to_decimal(limbs);
    if negative { format!("-{digits}") } else { digits }
}

fn limbs_to_decimal(mut limbs: Vec<u64>) -> String {
    if limbs.len() <= 2 {
        let v = limbs[0] as u128 | ((limbs.get(1).copied().unwrap_or(0) as u128) << 64);
        return v.to_string();
    }
    // Repeated division by 10^19 for very wide buses.
    const BASE: u64 = 10_000_000_000_000_000_000;
    let mut chunks = Vec::new();
    while limbs.iter().any(|&l| l != 0) {
        let mut rem: u128 = 0;
        for limb in limbs.iter_mut().rev() {
            let cur = (rem << 64) | *limb as u128;
            *limb = (cur / BASE as u128) as u64;
            rem = cur % BASE as u128;
        }
        chunks.push(rem as u64);
    }
    let mut out = String::new();
    match chunks.pop() {
        Some(first) => write!(out, "{first}").unwrap(),
        None => return "0".to_string(),
    }
    for c in chunks.iter().rev() {
        write!(out, "{c:019}").unwrap();
    }
    out
}

fn ascii(bits: &Bits) -> String {
    let width = bits.width();
    let bytes = width.div_ceil(8);
    let mut out = String::with_capacity(bytes as usize);
    let mut leading = true;
    for byte in (0..bytes).rev() {
        let mut v = 0u8;
        let mut known = true;
        for i in (byte * 8..(byte * 8 + 8).min(width)).rev() {
            match bits.bit(i).as_bool() {
                Some(b) => v = (v << 1) | b as u8,
                None => known = false,
            }
        }
        if leading && known && v == 0 && byte != 0 {
            continue;
        }
        leading = false;
        out.push(if !known {
            '?'
        } else if v.is_ascii_graphic() || v == b' ' {
            v as char
        } else {
            '.'
        });
    }
    out
}

/// IEEE 754 bits as a float, in the shortest form that reads back as the
/// same value. Widths other than 16, 32 and 64 have no layout and show as hex.
fn float(bits: &Bits) -> String {
    if !matches!(bits.width(), 16 | 32 | 64) {
        return grouped(bits, 4);
    }
    match Ieee::decode(bits) {
        Some(Ieee::Half(h)) => half_text(h),
        Some(Ieee::Single(v)) => float_text(v, v.abs() as f64),
        Some(Ieee::Double(v)) => float_text(v, v.abs()),
        None => unknown_text(bits),
    }
}

/// The number that IEEE 754 half, single or double precision bits stand for.
/// `None` for other widths and for unknown bits.
pub fn decode_float(bits: &Bits) -> Option<f64> {
    Some(match Ieee::decode(bits)? {
        Ieee::Half(h) => half_to_f64(h),
        Ieee::Single(v) => v as f64,
        Ieee::Double(v) => v,
    })
}

/// A float bus in its own precision, so text output can print the shortest
/// form of that precision rather than of an f64.
enum Ieee {
    Half(u16),
    Single(f32),
    Double(f64),
}

impl Ieee {
    /// `None` for widths other than 16, 32 and 64 and for unknown bits.
    fn decode(bits: &Bits) -> Option<Ieee> {
        let width = bits.width();
        if !matches!(width, 16 | 32 | 64) {
            return None;
        }
        let raw = bits.to_u128()?;
        Some(match width {
            16 => Ieee::Half(raw as u16),
            32 => Ieee::Single(f32::from_bits(raw as u32)),
            _ => Ieee::Double(f64::from_bits(raw as u64)),
        })
    }
}

/// Plain notation for everyday magnitudes, scientific outside them.
fn float_text<F: std::fmt::Display + std::fmt::LowerExp>(v: F, magnitude: f64) -> String {
    if magnitude == 0.0 || !magnitude.is_finite() || (1e-4..1e15).contains(&magnitude) {
        format!("{v}")
    } else {
        format!("{v:e}")
    }
}

fn half_to_f64(h: u16) -> f64 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = ((h >> 10) & 0x1f) as i32;
    let frac = (h & 0x3ff) as f64;
    match exp {
        0 => sign * frac * 2f64.powi(-24),
        31 if frac == 0.0 => sign * f64::INFINITY,
        31 => f64::NAN,
        e => sign * (1.0 + frac / 1024.0) * 2f64.powi(e - 15),
    }
}

/// A half precision value in as few digits as read back to it: 0x2e66 is
/// 0.0999755859375 exactly but prints as 0.1.
fn half_text(h: u16) -> String {
    let v = half_to_f64(h);
    if v == 0.0 || !v.is_finite() {
        return float_text(v, v.abs());
    }
    // Every decimal strictly between the midpoints to the neighboring halves
    // rounds back to this one. Past the largest finite half the spacing
    // continues as if the exponent went on.
    let m = h & 0x7fff;
    let a = v.abs();
    let below = half_to_f64(m - 1);
    let above = if m == 0x7bff { 65536.0 } else { half_to_f64(m + 1) };
    let (lo, hi) = ((below + a) / 2.0, (a + above) / 2.0);
    for digits in 0..5 {
        let short: f64 = format!("{a:.digits$e}").parse().unwrap_or(a);
        if short > lo && short < hi {
            return float_text(short.copysign(v), short);
        }
    }
    float_text(v, a)
}

fn popcount(bits: &Bits) -> String {
    if let Bits::Word { value, .. } = bits {
        return value.count_ones().to_string();
    }
    let mut ones = 0u32;
    for l in bits.iter_msb() {
        match l.as_bool() {
            Some(b) => ones += b as u32,
            None => return unknown_text(bits),
        }
    }
    ones.to_string()
}

pub fn format_real(v: f64) -> String {
    if v.is_nan() {
        return "NaN".to_string();
    }
    if v == 0.0 {
        return "0".to_string();
    }
    let a = v.abs();
    if !(1e-4..1e7).contains(&a) {
        let s = format!("{v:.6e}");
        // Trim trailing zeros in the mantissa: 1.500000e3 becomes 1.5e3.
        if let Some((m, e)) = s.split_once('e') {
            let m = m.trim_end_matches('0').trim_end_matches('.');
            return format!("{m}e{e}");
        }
        return s;
    }
    let s = format!("{v:.6}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(s: &str) -> Bits<'static> {
        Bits::from_str_msb(s)
    }

    #[test]
    fn packed_bits_are_big_endian() {
        let bytes = [0b0000_0010u8, 0b1000_0001];
        let bits = Bits::Packed {
            width: 10,
            bytes: Cow::Borrowed(&bytes),
        };
        assert_eq!(bits.to_bit_string(), "1010000001");
        assert_eq!(bits.to_u128(), Some(0b10_1000_0001));
        let word = Bits::from_be_bytes(10, &[0xfe, 0x81]);
        assert_eq!(word.to_bit_string(), "1010000001");
        assert_eq!(format_bits(&word, Radix::Hex), "281");
    }

    #[test]
    fn hex_and_octal() {
        assert_eq!(
            format_bits(&b("11011110101011011011111011101111"), Radix::Hex),
            "deadbeef"
        );
        assert_eq!(format_bits(&b("101"), Radix::Hex), "5");
        assert_eq!(format_bits(&b("111000"), Radix::Oct), "70");
        assert_eq!(format_bits(&b("1x010000"), Radix::Hex), "x0");
        assert_eq!(format_bits(&b("zzzz0001"), Radix::Hex), "z1");
        assert_eq!(format_bits(&b("zz100001"), Radix::Hex), "x1");
    }

    #[test]
    fn decimal_and_signed() {
        assert_eq!(format_bits(&b("11111111"), Radix::Unsigned), "255");
        assert_eq!(format_bits(&b("11111111"), Radix::Signed), "-1");
        assert_eq!(format_bits(&b("10000000"), Radix::Signed), "-128");
        assert_eq!(format_bits(&b("01111111"), Radix::Signed), "127");
        assert_eq!(format_bits(&b("0x"), Radix::Unsigned), "x");
        assert_eq!(format_bits(&b("zz"), Radix::Unsigned), "z");
    }

    #[test]
    fn wide_decimal() {
        let mut s = "1".to_string();
        s.push_str(&"0".repeat(199));
        // 2^199
        assert_eq!(
            format_bits(&b(&s), Radix::Unsigned),
            "803469022129495137770981046170581301261101496891396417650688"
        );
        let ones = "1".repeat(200);
        assert_eq!(format_bits(&b(&ones), Radix::Signed), "-1");
    }

    #[test]
    fn ascii_trims_leading_nul() {
        let s: String = [0u8, b'H', b'i'].iter().map(|c| format!("{c:08b}")).collect();
        assert_eq!(format_bits(&b(&s), Radix::Ascii), "Hi");
    }

    #[test]
    fn unknown_classification() {
        assert_eq!(Value::Bits(b("zzzz")).unknown(), Some(Unknown::HighZ));
        assert_eq!(Value::Bits(b("z1")).unknown(), Some(Unknown::X));
        assert_eq!(Value::Bits(b("0x")).unknown(), Some(Unknown::X));
        assert_eq!(Value::Bits(b("0101")).unknown(), None);
        assert_eq!(Value::Bits(b("h0l1")).unknown(), None);
    }

    #[test]
    fn reals() {
        assert_eq!(format_real(1.5), "1.5");
        assert_eq!(format_real(-0.25), "-0.25");
        assert_eq!(format_real(1.5e9), "1.5e9");
        assert_eq!(format_real(2.0e-6), "2e-6");
    }
}
