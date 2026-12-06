//! Analog display of buses and reals: reading a value as a number, and a
//! min/max pyramid that gives the range of any run of changes in a few reads.

use serde::{Deserialize, Serialize};

use crate::format::Format;
use crate::source::SignalData;
use crate::value::{self, Bits, Radix, Value};

/// Changes per base block of an [`Envelope`].
const BASE: usize = 16;

/// Blocks of one level that make up a block of the level above.
const FANOUT: usize = 4;

/// How an analog row draws its signal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct Analog {
    pub interpolation: Interpolation,
    pub scale: Scale,
}

/// How the trace gets from one value to the next.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Interpolation {
    /// Each value holds until the next change.
    #[default]
    Step,
    /// A straight line from each value to the next.
    Linear,
}

/// Which values set the vertical scale of a row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scale {
    /// Every value of the signal, so the scale stays put while scrolling.
    #[default]
    Signal,
    /// Only the values in view.
    Visible,
}

/// A value as a number to plot, read the way `format` shows it: after the
/// bit transforms, by radix, then scaled for fixed point.
///
/// Reals come back as they are, infinities included. Signed buses are two's
/// complement. Float buses of 16, 32 or 64 bits are IEEE 754, and other
/// widths read as unsigned. Popcount counts the ones. Every other radix
/// reads the bits as unsigned. Buses over 128 bits give the nearest f64,
/// which is infinite past about 1024 bits.
///
/// `None` for any `x` or `z` bit, NaN, strings and events.
pub fn to_f64(value: &Value, format: &Format) -> Option<f64> {
    match value {
        Value::Real(v) => (!v.is_nan()).then_some(*v),
        Value::Bits(bits) => {
            let transformed = format.transform(bits);
            bits_to_f64(transformed.as_ref().unwrap_or(bits), format)
        }
        Value::Str(_) | Value::Event | Value::Gap => None,
    }
}

/// Bits that have already been transformed.
fn bits_to_f64(bits: &Bits, format: &Format) -> Option<f64> {
    let width = bits.width();
    if width == 0 {
        return None;
    }
    let v = match format.radix {
        Radix::Float if matches!(width, 16 | 32 | 64) => value::decode_float(bits).filter(|v| !v.is_nan())?,
        Radix::Popcount => popcount(bits)? as f64,
        radix => integer(bits, radix == Radix::Signed)?,
    };
    let frac = format.frac_bits_for(width);
    Some(if frac == 0 { v } else { v * 2f64.powi(-(frac as i32)) })
}

fn popcount(bits: &Bits) -> Option<u32> {
    match bits {
        Bits::Word { value, .. } => Some(value.count_ones()),
        _ => Some(bits.to_limbs()?.iter().map(|l| l.count_ones()).sum()),
    }
}

/// The bits as an unsigned or two's complement integer.
fn integer(bits: &Bits, signed: bool) -> Option<f64> {
    let width = bits.width();
    if width <= 128 {
        let raw = bits.to_u128()?;
        if !signed {
            return Some(raw as f64);
        }
        // Shift the sign bit to the top, then back down with sign extension.
        let shift = 128 - width;
        return Some((((raw << shift) as i128) >> shift) as f64);
    }
    let mut limbs = bits.to_limbs()?;
    let top = width - 1;
    let negative = signed && (limbs[(top / 64) as usize] >> (top % 64)) & 1 == 1;
    if negative {
        // The magnitude is the two's complement within `width` bits.
        for limb in &mut limbs {
            *limb = !*limb;
        }
        if !width.is_multiple_of(64) {
            let last = limbs.len() - 1;
            limbs[last] &= (1 << (width % 64)) - 1;
        }
        for limb in &mut limbs {
            let (v, carry) = limb.overflowing_add(1);
            *limb = v;
            if !carry {
                break;
            }
        }
    }
    const LIMB: f64 = (1u128 << 64) as f64;
    let magnitude = limbs.iter().rev().fold(0.0, |acc, &l| acc * LIMB + l as f64);
    Some(if negative { -magnitude } else { magnitude })
}

/// The values of a run of changes, from [`Envelope::range`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Range {
    /// The smallest known value. Greater than `max` when there is none.
    pub min: f64,
    /// The largest known value.
    pub max: f64,
    /// Whether any value in the run is unknown, so [`to_f64`] gave `None`.
    pub unknown: bool,
}

impl Range {
    /// No values at all.
    pub const EMPTY: Range = Range {
        min: f64::INFINITY,
        max: f64::NEG_INFINITY,
        unknown: false,
    };

    /// True when the run holds no known value. It may still hold unknowns.
    pub fn is_empty(&self) -> bool {
        self.min > self.max
    }

    fn add(&mut self, v: Option<f64>) {
        match v {
            Some(v) => {
                self.min = self.min.min(v);
                self.max = self.max.max(v);
            }
            None => self.unknown = true,
        }
    }

    fn merge(&mut self, other: Range) {
        self.min = self.min.min(other.min);
        self.max = self.max.max(other.max);
        self.unknown |= other.unknown;
    }
}

/// A min/max pyramid over the values of one signal read in one format, so
/// the range of any run of changes takes a handful of reads.
///
/// Level 0 has a block per 16 changes and each level above merges 4 blocks
/// of the one below, up to a single block for the whole signal. A block
/// stores the min and max of its known values, plus a bit that says whether
/// it holds an unknown value. That comes to about 1.3 bytes per change.
pub struct Envelope {
    len: usize,
    format: Format,
    levels: Vec<Level>,
}

struct Level {
    /// Min and max per block. A block with no known value has min > max.
    bounds: Vec<[f64; 2]>,
    /// A bit per block, set when the block holds an unknown value.
    unknown: Vec<u64>,
}

impl Level {
    fn with_capacity(blocks: usize) -> Level {
        Level {
            bounds: Vec::with_capacity(blocks),
            unknown: Vec::with_capacity(blocks.div_ceil(64)),
        }
    }

    fn len(&self) -> usize {
        self.bounds.len()
    }

    fn push(&mut self, r: Range) {
        let b = self.bounds.len();
        if b.is_multiple_of(64) {
            self.unknown.push(0);
        }
        if r.unknown {
            self.unknown[b / 64] |= 1 << (b % 64);
        }
        self.bounds.push([r.min, r.max]);
    }

    fn get(&self, b: usize) -> Range {
        let [min, max] = self.bounds[b];
        Range {
            min,
            max,
            unknown: (self.unknown[b / 64] >> (b % 64)) & 1 == 1,
        }
    }
}

impl Envelope {
    /// Reads every value of `signal` once, so run it off the UI thread.
    pub fn build(signal: &dyn SignalData, format: &Format) -> Envelope {
        let len = signal.change_count();
        let mut base = Level::with_capacity(len.div_ceil(BASE));
        for k0 in (0..len).step_by(BASE) {
            base.push(decode(signal, format, k0, (k0 + BASE).min(len)));
        }
        let mut levels = vec![base];
        loop {
            let below = levels.last().unwrap();
            if below.len() <= 1 {
                break;
            }
            let mut above = Level::with_capacity(below.len().div_ceil(FANOUT));
            for b0 in (0..below.len()).step_by(FANOUT) {
                let mut r = Range::EMPTY;
                for b in b0..(b0 + FANOUT).min(below.len()) {
                    r.merge(below.get(b));
                }
                above.push(r);
            }
            levels.push(above);
        }
        Envelope {
            len,
            format: *format,
            levels,
        }
    }

    /// The smallest and largest known value of the whole signal, or `None`
    /// when it has none.
    pub fn whole(&self) -> Option<(f64, f64)> {
        let top = self.levels.last().filter(|l| l.len() > 0)?.get(0);
        (!top.is_empty()).then_some((top.min, top.max))
    }

    /// The values of changes `k0..k1`. The end is exclusive, so `k0 == k1`
    /// gives [`Range::EMPTY`], and `k1` is clamped to the change count.
    /// `signal` and `format` must be the ones the envelope was built from.
    ///
    /// Runs of at most 16 changes are decoded exactly. Longer runs read the
    /// coarsest level whose blocks are no longer than the run, at most five
    /// blocks of it. The result then takes in the values of less than one
    /// such block before `k0` and after `k1`, which is fewer changes than the
    /// run itself. The cost does not grow with the run.
    pub fn range(&self, signal: &dyn SignalData, format: &Format, k0: usize, k1: usize) -> Range {
        debug_assert_eq!(signal.change_count(), self.len, "envelope of another signal");
        debug_assert_eq!(*format, self.format, "envelope of another format");
        let k1 = k1.min(self.len);
        if k0 >= k1 {
            return Range::EMPTY;
        }
        let span = k1 - k0;
        if span <= BASE {
            return decode(signal, format, k0, k1);
        }
        let (mut level, mut size) = (0, BASE);
        while level + 1 < self.levels.len() && size * FANOUT <= span {
            level += 1;
            size *= FANOUT;
        }
        let blocks = &self.levels[level];
        let mut r = Range::EMPTY;
        for b in k0 / size..=(k1 - 1) / size {
            r.merge(blocks.get(b));
        }
        r
    }
}

/// The exact range of changes `k0..k1`. A gap holds no value, known or not.
fn decode(signal: &dyn SignalData, format: &Format, k0: usize, k1: usize) -> Range {
    let mut r = Range::EMPTY;
    for k in k0..k1 {
        let value = signal.value(k);
        if !value.is_gap() {
            r.add(to_f64(&value, format));
        }
    }
    r
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::format::Gray;
    use crate::model::Time;
    use crate::query::tests::Toggles;

    fn b(s: &str) -> Value<'static> {
        Value::Bits(Bits::from_str_msb(s))
    }

    fn word(width: u32, value: u128) -> Value<'static> {
        Value::Bits(Bits::Word { width, value })
    }

    fn with(radix: Radix, f: impl FnOnce(&mut Format)) -> Format {
        let mut format = Format::new(radix);
        f(&mut format);
        format
    }

    fn num(value: &Value, radix: Radix) -> Option<f64> {
        to_f64(value, &Format::new(radix))
    }

    #[test]
    fn plain_radixes_read_unsigned() {
        for radix in [
            Radix::Bin,
            Radix::Hex,
            Radix::Oct,
            Radix::Unsigned,
            Radix::Ascii,
            Radix::Time,
        ] {
            assert_eq!(num(&word(8, 0xf0), radix), Some(240.0), "{radix:?}");
        }
        assert_eq!(num(&b("0101"), Radix::Hex), Some(5.0));
        // Weak levels count as known.
        assert_eq!(num(&b("h0l1"), Radix::Hex), Some(9.0));
        assert_eq!(num(&word(128, u128::MAX), Radix::Unsigned), Some(2f64.powi(128)));
    }

    #[test]
    fn signed_is_twos_complement() {
        assert_eq!(num(&word(8, 0xf0), Radix::Signed), Some(-16.0));
        assert_eq!(num(&word(8, 0x7f), Radix::Signed), Some(127.0));
        assert_eq!(num(&word(8, 0x80), Radix::Signed), Some(-128.0));
        assert_eq!(num(&word(1, 1), Radix::Signed), Some(-1.0));
        assert_eq!(num(&b("1110"), Radix::Signed), Some(-2.0));
        assert_eq!(num(&b("h110"), Radix::Signed), Some(-2.0));
        assert_eq!(num(&word(128, u128::MAX), Radix::Signed), Some(-1.0));
        assert_eq!(num(&word(128, 1 << 127), Radix::Signed), Some(-(2f64.powi(127))));
    }

    #[test]
    fn floats_and_popcount() {
        let float = |width, raw| num(&word(width, raw), Radix::Float);
        assert_eq!(float(16, 0x3c00), Some(1.0));
        assert_eq!(float(16, 0xc500), Some(-5.0));
        assert_eq!(float(16, 0x2e66), Some(0.0999755859375));
        assert_eq!(float(32, 1.5f32.to_bits() as u128), Some(1.5));
        assert_eq!(float(32, 0.1f32.to_bits() as u128), Some(0.1f32 as f64));
        assert_eq!(float(64, (-2.5e-7f64).to_bits() as u128), Some(-2.5e-7));
        assert_eq!(float(32, f32::NEG_INFINITY.to_bits() as u128), Some(f64::NEG_INFINITY));
        assert_eq!(float(32, f32::NAN.to_bits() as u128), None);
        assert_eq!(num(&b(&format!("x{}", "0".repeat(31))), Radix::Float), None);
        // No float layout for 12 bits, so it reads as unsigned.
        assert_eq!(float(12, 0xabc), Some(2748.0));

        assert_eq!(num(&word(16, 0xf0f1), Radix::Popcount), Some(9.0));
        assert_eq!(num(&b("1101h"), Radix::Popcount), Some(4.0));
        assert_eq!(num(&b("1x01"), Radix::Popcount), None);
    }

    #[test]
    fn fixed_point() {
        let uq = with(Radix::Unsigned, |f| f.frac_bits = 4);
        let sq = with(Radix::Signed, |f| f.frac_bits = 4);
        assert_eq!(to_f64(&word(8, 0x28), &uq), Some(2.5));
        assert_eq!(to_f64(&word(8, 0xf8), &uq), Some(15.5));
        assert_eq!(to_f64(&word(8, 0xf8), &sq), Some(-0.5));
        assert_eq!(to_f64(&word(8, 0x80), &sq), Some(-8.0));
        assert_eq!(to_f64(&b("0001x000"), &sq), None);
        let q31 = with(Radix::Signed, |f| f.frac_bits = 31);
        assert_eq!(to_f64(&word(32, 1 << 31), &q31), Some(-1.0));
        assert_eq!(to_f64(&word(32, 1 << 30), &q31), Some(0.5));
        let s64 = with(Radix::Signed, |f| f.frac_bits = 64);
        assert_eq!(to_f64(&word(128, 1 << 127), &s64), Some(-(2f64.powi(63))));
        // More fraction bits than the bus has reads as a plain integer.
        assert_eq!(to_f64(&word(3, 7), &uq), Some(7.0));
        // Only the unsigned and signed radixes are fixed point.
        let float = with(Radix::Float, |f| f.frac_bits = 4);
        assert_eq!(to_f64(&word(32, 1.5f32.to_bits() as u128), &float), Some(1.5));
    }

    #[test]
    fn transforms_apply_first() {
        let inv = with(Radix::Unsigned, |f| f.invert = true);
        let rev = with(Radix::Unsigned, |f| f.reverse = true);
        assert_eq!(to_f64(&word(8, 0x0f), &inv), Some(240.0));
        assert_eq!(to_f64(&word(8, 0x01), &rev), Some(128.0));
        assert_eq!(to_f64(&b("00000001"), &rev), Some(128.0));
        let inv_signed = with(Radix::Signed, |f| f.invert = true);
        assert_eq!(to_f64(&word(8, 0x0f), &inv_signed), Some(-16.0));
        let inv_fixed = with(Radix::Signed, |f| {
            f.invert = true;
            f.frac_bits = 4;
        });
        assert_eq!(to_f64(&word(8, 0x07), &inv_fixed), Some(-0.5));

        let decode = with(Radix::Unsigned, |f| f.gray = Gray::Decode);
        let encode = with(Radix::Unsigned, |f| f.gray = Gray::Encode);
        for n in 0u128..64 {
            let gray = n ^ (n >> 1);
            assert_eq!(to_f64(&word(6, gray), &decode), Some(n as f64));
            assert_eq!(to_f64(&word(6, n), &encode), Some(gray as f64));
            assert_eq!(to_f64(&b(&format!("{gray:06b}")), &decode), Some(n as f64));
        }
        // An unknown bit stays unknown wherever the transforms put it.
        assert_eq!(to_f64(&b("x001"), &rev), None);
        assert_eq!(to_f64(&b("11x01"), &decode), None);
        assert_eq!(to_f64(&b("z000"), &inv), None);
    }

    #[test]
    fn wide_buses() {
        let pow199 = format!("1{}", "0".repeat(199));
        assert_eq!(num(&b(&pow199), Radix::Unsigned), Some(2f64.powi(199)));
        assert_eq!(num(&b(&pow199), Radix::Signed), Some(-(2f64.powi(199))));
        let ones = "1".repeat(200);
        assert_eq!(num(&b(&ones), Radix::Signed), Some(-1.0));
        assert_eq!(num(&b(&ones), Radix::Unsigned), Some(2f64.powi(200)));
        let five = format!("{}101", "0".repeat(197));
        assert_eq!(num(&b(&five), Radix::Unsigned), Some(5.0));
        assert_eq!(num(&b(&five), Radix::Signed), Some(5.0));
        let minus_five = format!("{}011", "1".repeat(197));
        assert_eq!(num(&b(&minus_five), Radix::Signed), Some(-5.0));
        // Exactly two limbs, where the top limb has no spare bits.
        let minus_two = format!("{}10", "1".repeat(190));
        assert_eq!(num(&b(&minus_two), Radix::Signed), Some(-2.0));
        assert_eq!(num(&b(&format!("x{}", "0".repeat(199))), Radix::Unsigned), None);
        assert_eq!(num(&b(&format!("{}x", "0".repeat(199))), Radix::Popcount), None);
        assert_eq!(num(&b(&ones), Radix::Popcount), Some(200.0));

        let mut bytes = vec![0u8; 17];
        bytes[0] = 0x80;
        let packed = Value::Bits(Bits::Packed {
            width: 136,
            bytes: Cow::Owned(bytes),
        });
        assert_eq!(num(&packed, Radix::Unsigned), Some(2f64.powi(135)));
        assert_eq!(num(&packed, Radix::Signed), Some(-(2f64.powi(135))));
        // Fixed point stops at 128 bits.
        let uq = with(Radix::Unsigned, |f| f.frac_bits = 4);
        assert_eq!(to_f64(&b(&five), &uq), Some(5.0));
        // Past f64's range the value is infinite.
        assert_eq!(num(&b(&"1".repeat(1100)), Radix::Unsigned), Some(f64::INFINITY));
    }

    #[test]
    fn unknowns_and_non_numbers() {
        assert_eq!(num(&b("0x01"), Radix::Hex), None);
        assert_eq!(num(&b("zzzz"), Radix::Hex), None);
        assert_eq!(num(&b("z1"), Radix::Unsigned), None);
        assert_eq!(num(&b("u0"), Radix::Signed), None);
        assert_eq!(num(&b("-1"), Radix::Unsigned), None);
        assert_eq!(num(&Value::Bits(Bits::Logic(Cow::Owned(Vec::new()))), Radix::Hex), None);
        assert_eq!(num(&Value::Real(1.5), Radix::Hex), Some(1.5));
        assert_eq!(num(&Value::Real(f64::INFINITY), Radix::Hex), Some(f64::INFINITY));
        assert_eq!(num(&Value::Real(f64::NAN), Radix::Hex), None);
        // Bit formats leave reals alone.
        assert_eq!(
            to_f64(&Value::Real(-2.0), &with(Radix::Signed, |f| f.invert = true)),
            Some(-2.0)
        );
        assert_eq!(num(&Value::Str("1".into()), Radix::Unsigned), None);
        assert_eq!(num(&Value::Event, Radix::Unsigned), None);
    }

    #[test]
    fn settings_serialize_lowercase() {
        #[derive(Serialize, Deserialize, Debug, PartialEq)]
        struct Row {
            analog: Analog,
        }
        let row = Row {
            analog: Analog {
                interpolation: Interpolation::Linear,
                scale: Scale::Visible,
            },
        };
        let text = toml::to_string(&row).unwrap();
        assert!(text.contains(r#"interpolation = "linear""#), "{text}");
        assert!(text.contains(r#"scale = "visible""#), "{text}");
        assert_eq!(toml::from_str::<Row>(&text).unwrap(), row);
        let partial: Row = toml::from_str(r#"analog = { scale = "visible" }"#).unwrap();
        assert_eq!(partial.analog.interpolation, Interpolation::Step);
        assert_eq!(partial.analog.scale, Scale::Visible);
        assert_eq!(toml::from_str::<Row>("analog = {}").unwrap().analog, Analog::default());
    }

    /// Changes one time unit apart with the given values. Counts the values
    /// read, to check that long runs never decode.
    struct Values {
        values: Vec<Value<'static>>,
        reads: AtomicUsize,
    }

    impl Values {
        fn new(values: Vec<Value<'static>>) -> Values {
            Values {
                values,
                reads: AtomicUsize::new(0),
            }
        }

        fn reads(&self) -> usize {
            self.reads.swap(0, Ordering::Relaxed)
        }
    }

    impl SignalData for Values {
        fn change_count(&self) -> usize {
            self.values.len()
        }
        fn time_at(&self, k: usize) -> Time {
            k as Time
        }
        fn value(&self, k: usize) -> Value<'_> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            self.values[k].clone()
        }
    }

    struct Rng(u64);

    impl Rng {
        fn new(seed: u64) -> Rng {
            Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
        }

        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    /// A 12 bit signed random walk with spikes and the odd x, so the range of
    /// a run depends on where it starts and ends.
    fn random_walk(n: usize, seed: u64) -> Values {
        let mut rng = Rng::new(seed);
        let mut level: i64 = 0;
        let values = (0..n)
            .map(|_| {
                let r = rng.next();
                if r.is_multiple_of(500) {
                    return b("x00000000000");
                }
                level = (level + ((r >> 8) % 41) as i64 - 20).clamp(-2048, 2047);
                let v = if r.is_multiple_of(97) {
                    ((r >> 20) % 4096) as i64 - 2048
                } else {
                    level
                };
                word(12, v as u128 & 0xfff)
            })
            .collect();
        Values::new(values)
    }

    fn brute(values: &[Option<f64>], k0: usize, k1: usize) -> Range {
        let mut r = Range::EMPTY;
        for v in &values[k0..k1] {
            match v {
                Some(v) if *v < r.min || *v > r.max => {
                    r.min = r.min.min(*v);
                    r.max = r.max.max(*v);
                }
                Some(_) => {}
                None => r.unknown = true,
            }
        }
        r
    }

    #[test]
    fn range_matches_brute_force() {
        let format = Format::new(Radix::Signed);
        for (n, seed) in [(1, 1), (15, 2), (16, 3), (17, 4), (64, 5), (1000, 6), (30_000, 7)] {
            let signal = random_walk(n, seed);
            let values: Vec<Option<f64>> = signal.values.iter().map(|v| to_f64(v, &format)).collect();
            let envelope = Envelope::build(&signal, &format);
            let mut rng = Rng::new(seed + 100);
            for _ in 0..1500 {
                let k0 = rng.below(n + 2);
                let span = match rng.below(4) {
                    0 => rng.below(BASE + 3),
                    1 => rng.below(300),
                    2 => rng.below(5000),
                    _ => rng.below(n + 50),
                };
                let k1 = k0 + span;
                let got = envelope.range(&signal, &format, k0, k1);
                let (k0, k1) = (k0.min(n), k1.min(n));
                let truth = brute(&values, k0, k1);
                if k1 - k0 <= BASE {
                    assert_eq!(got, truth, "n {n}, {k0}..{k1}");
                    continue;
                }
                assert!(got.min <= truth.min && got.max >= truth.max, "n {n}, {k0}..{k1}");
                assert!(got.unknown || !truth.unknown, "n {n}, {k0}..{k1}");
                // Anything extra comes from less than one block on each side,
                // and the block is no longer than the run.
                let mut size = BASE;
                for _ in 1..envelope.levels.len() {
                    if size * FANOUT > k1 - k0 {
                        break;
                    }
                    size *= FANOUT;
                }
                assert!(size <= k1 - k0);
                let outer = brute(&values, k0.saturating_sub(size - 1), (k1 + size - 1).min(n));
                assert!(got.min >= outer.min && got.max <= outer.max, "n {n}, {k0}..{k1}");
                assert!(!got.unknown || outer.unknown, "n {n}, {k0}..{k1}");
            }
            let whole = brute(&values, 0, n);
            assert_eq!(envelope.whole(), (!whole.is_empty()).then_some((whole.min, whole.max)));
        }
    }

    #[test]
    fn long_runs_read_no_values() {
        let format = Format::new(Radix::Signed);
        let signal = random_walk(100_000, 9);
        let envelope = Envelope::build(&signal, &format);
        assert_eq!(signal.reads(), 100_000);
        for (k0, k1) in [(0, 100_000), (17, 50_000), (12_345, 12_362), (99_000, 200_000)] {
            envelope.range(&signal, &format, k0, k1);
        }
        assert_eq!(signal.reads(), 0);
        envelope.range(&signal, &format, 100, 116);
        assert_eq!(signal.reads(), 16);
    }

    #[test]
    fn unknown_marks_runs_with_x() {
        let format = Format::new(Radix::Unsigned);
        let mut values: Vec<Value> = (0..10_000).map(|k| word(16, k)).collect();
        values[5000] = b(&"x".repeat(16));
        let signal = Values::new(values);
        let envelope = Envelope::build(&signal, &format);
        let range = |k0, k1| envelope.range(&signal, &format, k0, k1);
        assert!(range(5000, 5001).unknown);
        assert!(range(5000, 5001).is_empty());
        assert!(!range(4990, 5000).unknown);
        assert!(!range(5001, 5010).unknown);
        for (k0, k1) in [(0, 10_000), (4000, 6000), (4999, 5100), (4900, 5001), (4990, 5010)] {
            assert!(range(k0, k1).unknown, "{k0}..{k1}");
        }
        assert!(!range(0, 4000).unknown);
        assert!(!range(6000, 10_000).unknown);
        // A short run is exact around the x. A longer one reads whole blocks.
        let r = range(4995, 5005);
        assert_eq!((r.min, r.max, r.unknown), (4995.0, 5004.0, true));
        let r = range(4990, 5010);
        assert_eq!((r.min, r.max, r.unknown), (4976.0, 5023.0, true));
        assert_eq!(envelope.whole(), Some((0.0, 9999.0)));
    }

    #[test]
    fn edge_cases() {
        let format = Format::new(Radix::Bin);
        let empty = Toggles(Vec::new());
        let envelope = Envelope::build(&empty, &format);
        assert_eq!(envelope.whole(), None);
        assert_eq!(envelope.range(&empty, &format, 0, 10), Range::EMPTY);

        let toggles = Toggles((0..1000).collect());
        let envelope = Envelope::build(&toggles, &format);
        assert_eq!(envelope.whole(), Some((0.0, 1.0)));
        // An empty run, a run past the end and one clamped to the end.
        assert_eq!(envelope.range(&toggles, &format, 7, 7), Range::EMPTY);
        assert_eq!(envelope.range(&toggles, &format, 2000, 3000), Range::EMPTY);
        let last = envelope.range(&toggles, &format, 999, usize::MAX);
        assert_eq!((last.min, last.max, last.unknown), (1.0, 1.0, false));

        let all_x = Values::new(vec![b("xx"); 100]);
        let envelope = Envelope::build(&all_x, &format);
        assert_eq!(envelope.whole(), None);
        let r = envelope.range(&all_x, &format, 0, 100);
        assert!(r.is_empty() && r.unknown);
    }
}
