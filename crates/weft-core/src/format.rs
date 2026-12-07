//! A row's display format: a radix or number interpretation plus the bit
//! transforms of GTKWave's Data Format menu. The transforms run first, in a
//! fixed order (reverse, invert, Gray code), then the interpretation.

use std::borrow::Cow;
use std::fmt::Write as _;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::filter::Filter;
use crate::mapping::{Label, ValueMap};
use crate::model::EnumMap;
use crate::timefmt::TimeFormat;
use crate::value::{self, Bits, Logic, Radix, Value};

/// Most fraction bits a fixed point format may have.
pub const MAX_FRAC_BITS: u8 = 64;

/// Fraction digits printed for a fixed point value before it is cut short.
const MAX_FRACTION_DIGITS: usize = 16;

/// Gray code conversion, applied after the other transforms.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Gray {
    #[default]
    None,
    /// The signal carries Gray code. Show the binary value it stands for.
    Decode,
    /// Show the Gray code of the value.
    Encode,
}

/// Where a row's value names come from.
#[derive(Clone, Debug)]
pub enum ValueNames {
    Map(Arc<ValueMap>),
    Filter(Arc<Filter>),
}

impl ValueNames {
    /// The map's or the filter's name, for badges and menus.
    pub fn name(&self) -> &str {
        match self {
            ValueNames::Map(m) => &m.name,
            ValueNames::Filter(f) => f.name(),
        }
    }

    /// The name for `bits`. A filter asks its program when it has no answer
    /// yet, and has one later.
    pub fn label(&self, bits: &Bits) -> Option<Label> {
        match self {
            ValueNames::Map(m) => m.label(bits).cloned(),
            ValueNames::Filter(f) => f.label(bits),
        }
    }

    /// The name for `bits`, or `None` while a filter's answer is still to
    /// come. See [`Filter::lookup`].
    pub fn lookup(&self, bits: &Bits) -> Option<Option<Label>> {
        match self {
            ValueNames::Map(m) => Some(m.label(bits).cloned()),
            ValueNames::Filter(f) => f.lookup(bits),
        }
    }
}

/// How one row shows its values.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Format {
    pub radix: Radix,
    /// Fraction bits for fixed point, used with the unsigned and signed radixes.
    pub frac_bits: u8,
    pub invert: bool,
    pub reverse: bool,
    pub gray: Gray,
}

/// What formatting needs from outside the value.
#[derive(Clone, Copy, Default)]
pub struct FormatContext<'a> {
    /// Names for the values of an enum typed variable.
    pub enum_map: Option<&'a EnumMap>,
    /// Names from a value map file or a filter. They win over the enum's.
    pub names: Option<&'a ValueNames>,
    /// The waveform's timescale, for values shown as a time.
    pub time: Option<TimeFormat>,
}

impl Format {
    pub fn new(radix: Radix) -> Self {
        Self {
            radix,
            ..Self::default()
        }
    }

    pub fn has_transforms(&self) -> bool {
        self.invert || self.reverse || self.gray != Gray::None
    }

    /// The fraction bits in effect for a bus `width` bits wide. Zero when the
    /// format is not fixed point or the bus is too narrow or too wide for it,
    /// which can happen when a saved view meets a changed design.
    pub fn frac_bits_for(&self, width: u32) -> u32 {
        let frac = self.frac_bits.min(MAX_FRAC_BITS) as u32;
        let fixed = matches!(self.radix, Radix::Unsigned | Radix::Signed);
        if fixed && frac <= width && width <= 128 {
            frac
        } else {
            0
        }
    }

    /// The short tag shown next to a row's name, like `hex`, `~f32` or
    /// `rev sq8.8`. One bit rows get one only when they are inverted.
    pub fn badge(&self, width: u32) -> Option<String> {
        if width <= 1 {
            return self.invert.then(|| "~".to_string());
        }
        let frac = self.frac_bits_for(width);
        let core: Cow<str> = match self.radix {
            Radix::Float if matches!(width, 16 | 32 | 64) => format!("f{width}").into(),
            // No float layout for this width, so the value shows as hex.
            Radix::Float => Radix::Hex.short().into(),
            Radix::Unsigned | Radix::Signed if frac > 0 => {
                let sign = if self.radix == Radix::Signed { 's' } else { 'u' };
                format!("{sign}q{}.{frac}", width - frac).into()
            }
            r => r.short().into(),
        };
        let mut out = String::new();
        if self.reverse {
            out.push_str("rev ");
        }
        match self.gray {
            Gray::None => {}
            Gray::Decode => out.push_str("g2b "),
            Gray::Encode => out.push_str("b2g "),
        }
        if self.invert {
            out.push('~');
        }
        out.push_str(&core);
        Some(out)
    }

    /// A one bit level after the transforms. Only inversion changes one bit.
    pub fn bit(&self, l: Logic) -> Logic {
        if self.invert { invert(l) } else { l }
    }

    /// The bits after the transforms, or `None` when there are none to apply.
    pub fn transform(&self, bits: &Bits) -> Option<Bits<'static>> {
        let width = bits.width();
        if !self.has_transforms() || width == 0 {
            return None;
        }
        if let Bits::Word { value, .. } = *bits {
            let mask = if width == 128 { u128::MAX } else { (1 << width) - 1 };
            let mut v = value;
            if self.reverse {
                v = v.reverse_bits() >> (128 - width);
            }
            if self.invert {
                v = !v & mask;
            }
            match self.gray {
                Gray::None => {}
                Gray::Decode => {
                    // Prefix XOR from the top bit down, in log2(width) steps.
                    let mut s = 1;
                    while s < width {
                        v ^= v >> s;
                        s <<= 1;
                    }
                }
                Gray::Encode => v ^= v >> 1,
            }
            return Some(Bits::Word { width, value: v });
        }
        let mut out: Vec<Logic> = bits.iter_msb().collect();
        if self.reverse {
            out.reverse();
        }
        if self.invert {
            for l in &mut out {
                *l = invert(*l);
            }
        }
        match self.gray {
            Gray::None => {}
            Gray::Decode => {
                // Each binary bit is the XOR of the Gray bits at and above
                // it, so one unknown bit makes every lower bit unknown.
                let mut acc = Some(false);
                for l in &mut out {
                    acc = acc.zip(l.as_bool()).map(|(a, b)| a ^ b);
                    *l = from_bool(acc);
                }
            }
            Gray::Encode => {
                let mut above = Some(false);
                for l in &mut out {
                    let here = l.as_bool();
                    *l = from_bool(above.zip(here).map(|(a, b)| a ^ b));
                    above = here;
                }
            }
        }
        Some(compact(out))
    }

    /// Whether mapped labels replace the number. Only plain radixes show them,
    /// binary included, since a transformed or reinterpreted value is no
    /// longer the encoded literal. Value Names None shows the number.
    pub fn shows_names(&self, width: u32) -> bool {
        !self.has_transforms()
            && self.frac_bits_for(width) == 0
            && matches!(
                self.radix,
                Radix::Bin | Radix::Hex | Radix::Oct | Radix::Unsigned | Radix::Signed | Radix::Ascii
            )
    }

    /// Text for bits that have already been transformed.
    fn format_bits(&self, bits: &Bits, ctx: &FormatContext) -> String {
        let width = bits.width();
        match self.radix {
            Radix::Unsigned | Radix::Signed if self.frac_bits_for(width) > 0 => {
                fixed(bits, self.frac_bits_for(width), self.radix == Radix::Signed)
            }
            Radix::Time => match (ctx.time, bits.to_u128().map(u64::try_from)) {
                (Some(tf), Some(Ok(t))) => tf.format(t),
                _ => value::format_bits(bits, Radix::Unsigned),
            },
            r => value::format_bits(bits, r),
        }
    }
}

/// The label a value map or filter gives this value, when the row's format
/// shows names. Unknown bits have none, and so do values wider than 128 bits
/// in a map.
pub fn value_label(value: &Value, format: &Format, ctx: &FormatContext) -> Option<Label> {
    let (Value::Bits(bits), Some(names)) = (value, ctx.names) else {
        return None;
    };
    if !format.shows_names(bits.width()) {
        return None;
    }
    names.label(bits)
}

/// Formats a value for display. A value map's or filter's label wins over
/// an enum literal, which wins over the number.
pub fn format_value(value: &Value, format: &Format, ctx: &FormatContext) -> String {
    match value {
        Value::Bits(bits) => {
            let transformed = format.transform(bits);
            let bits = transformed.as_ref().unwrap_or(bits);
            if let Some(label) = value_label(value, format, ctx) {
                return label.text.to_string();
            }
            // Enum names have no off switch, so binary shows their bits.
            if let Some(map) = ctx.enum_map
                && format.radix != Radix::Bin
                && format.shows_names(bits.width())
                && let Some(name) = map.lookup(&bits.to_bit_string())
            {
                return name.to_string();
            }
            format.format_bits(bits, ctx)
        }
        Value::Real(v) => value::format_real(*v),
        Value::Str(s) => s.to_string(),
        Value::Event => "event".to_string(),
        Value::Gap => String::new(),
    }
}

fn invert(l: Logic) -> Logic {
    match l {
        Logic::Zero => Logic::One,
        Logic::One => Logic::Zero,
        Logic::L => Logic::H,
        Logic::H => Logic::L,
        other => other,
    }
}

fn from_bool(b: Option<bool>) -> Logic {
    match b {
        Some(true) => Logic::One,
        Some(false) => Logic::Zero,
        None => Logic::X,
    }
}

/// Logic bits back to a word when they are all plain 0 or 1, so the radix
/// code takes its fast path.
fn compact(bits: Vec<Logic>) -> Bits<'static> {
    if bits.len() <= 128 && bits.iter().all(|l| matches!(l, Logic::Zero | Logic::One)) {
        let value = bits
            .iter()
            .fold(0u128, |acc, &l| (acc << 1) | (l == Logic::One) as u128);
        return Bits::Word {
            width: bits.len() as u32,
            value,
        };
    }
    Bits::Logic(Cow::Owned(bits))
}

/// A fixed point number with `frac` fraction bits, 1 to 64 of them, on a bus
/// of at most 128 bits. The fraction is exact up to `MAX_FRACTION_DIGITS`
/// digits and marked when cut short.
fn fixed(bits: &Bits, frac: u32, signed: bool) -> String {
    let width = bits.width();
    let Some(raw) = bits.to_u128() else {
        // Unknown bits: let the decimal code say x or z.
        return value::format_bits(bits, Radix::Unsigned);
    };
    let negative = signed && (raw >> (width - 1)) & 1 == 1;
    let mask = if width == 128 { u128::MAX } else { (1 << width) - 1 };
    let magnitude = if negative { (!raw).wrapping_add(1) & mask } else { raw };
    // For a 128 bit signed minimum the magnitude is 2^127 and the mask above
    // would keep it, so nothing overflows.
    let frac_mask = (1u128 << frac) - 1;
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    write!(out, "{}", magnitude >> frac).unwrap();
    let mut f = magnitude & frac_mask;
    if f != 0 {
        out.push('.');
        // f < 2^64, so f * 10 fits easily.
        for _ in 0..MAX_FRACTION_DIGITS {
            f *= 10;
            out.push((b'0' + (f >> frac) as u8) as char);
            f &= frac_mask;
            if f == 0 {
                break;
            }
        }
        if f != 0 {
            out.push('\u{2026}');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{TimeUnit, Timescale};

    fn b(s: &str) -> Bits<'static> {
        Bits::from_str_msb(s)
    }

    fn word(width: u32, value: u128) -> Bits<'static> {
        Bits::Word { width, value }
    }

    fn show(bits: Bits, format: Format) -> String {
        format_value(&Value::Bits(bits), &format, &FormatContext::default())
    }

    fn with(radix: Radix, f: impl FnOnce(&mut Format)) -> Format {
        let mut format = Format::new(radix);
        f(&mut format);
        format
    }

    #[test]
    fn invert_and_reverse() {
        let inv = with(Radix::Bin, |f| f.invert = true);
        let rev = with(Radix::Bin, |f| f.reverse = true);
        assert_eq!(show(word(6, 0b110100), inv), "001011");
        assert_eq!(show(word(6, 0b110100), rev), "001011");
        assert_eq!(show(word(128, 1), rev), format!("1{}", "0".repeat(127)));
        // Unknown bits stay put and keep their kind, weak levels flip.
        assert_eq!(show(b("1xz0hl"), inv), "0xz1lh");
        assert_eq!(show(b("1xz0hl"), rev), "lh0zx1");
        // Both together on a word and on logic bits agree.
        let both = with(Radix::Hex, |f| {
            f.invert = true;
            f.reverse = true;
        });
        assert_eq!(show(word(8, 0x0f), both), "0f");
        assert_eq!(show(b("00001111"), both), "0f");
    }

    #[test]
    fn gray_code_round_trips() {
        let decode = with(Radix::Unsigned, |f| f.gray = Gray::Decode);
        let encode = with(Radix::Unsigned, |f| f.gray = Gray::Encode);
        for n in 0u128..64 {
            let gray = n ^ (n >> 1);
            assert_eq!(show(word(6, n), encode), gray.to_string());
            assert_eq!(show(word(6, gray), decode), n.to_string());
            // The logic path gives the same answers.
            let gray_bits = b(&format!("{gray:06b}"));
            assert_eq!(show(gray_bits, decode), n.to_string());
        }
        let wide = word(128, u128::MAX ^ (u128::MAX >> 1));
        assert_eq!(show(wide, with(Radix::Hex, |f| f.gray = Gray::Decode)), "f".repeat(32));
        // An unknown bit spoils every binary bit below it.
        let dec_bin = with(Radix::Bin, |f| f.gray = Gray::Decode);
        assert_eq!(show(b("11x01"), dec_bin), "10xxx");
        let enc_bin = with(Radix::Bin, |f| f.gray = Gray::Encode);
        assert_eq!(show(b("11x01"), enc_bin), "10xx1");
    }

    #[test]
    fn floats() {
        let float = Format::new(Radix::Float);
        assert_eq!(show(word(32, 1.5f32.to_bits() as u128), float), "1.5");
        assert_eq!(show(word(32, 0.1f32.to_bits() as u128), float), "0.1");
        assert_eq!(show(word(32, (-2.5e-7f32).to_bits() as u128), float), "-2.5e-7");
        assert_eq!(show(word(32, f32::INFINITY.to_bits() as u128), float), "inf");
        assert_eq!(show(word(32, f32::NAN.to_bits() as u128), float), "NaN");
        assert_eq!(show(word(64, 1e300f64.to_bits() as u128), float), "1e300");
        assert_eq!(show(word(64, (-0.0f64).to_bits() as u128), float), "-0");
        // Half precision: 0x3c00 is 1, 0x2e66 is the nearest half to 0.1,
        // 0x7bff the largest finite half and 0x0001 the smallest subnormal.
        assert_eq!(show(word(16, 0x3c00), float), "1");
        assert_eq!(show(word(16, 0x2e66), float), "0.1");
        assert_eq!(show(word(16, 0xc500), float), "-5");
        assert_eq!(show(word(16, 0x7bff), float), "65500");
        assert_eq!(show(word(16, 0x0001), float), "6e-8");
        assert_eq!(show(word(16, 0xfc00), float), "-inf");
        // Unknown bits and widths with no float layout.
        assert_eq!(show(b(&format!("x{}", "0".repeat(31))), float), "x");
        assert_eq!(show(word(12, 0xabc), float), "abc");
        assert_eq!(float.badge(12).as_deref(), Some("hex"));
        assert_eq!(float.badge(64).as_deref(), Some("f64"));
    }

    #[test]
    fn fixed_point() {
        let uq = with(Radix::Unsigned, |f| f.frac_bits = 4);
        let sq = with(Radix::Signed, |f| f.frac_bits = 4);
        assert_eq!(show(word(8, 0x28), uq), "2.5");
        assert_eq!(show(word(8, 0x20), uq), "2");
        assert_eq!(show(word(8, 0x01), uq), "0.0625");
        assert_eq!(show(word(8, 0xf8), uq), "15.5");
        assert_eq!(show(word(8, 0xf8), sq), "-0.5");
        assert_eq!(show(word(8, 0x80), sq), "-8");
        assert_eq!(show(b("0001x000"), sq), "x");
        assert_eq!(uq.badge(8).as_deref(), Some("uq4.4"));
        assert_eq!(sq.badge(8).as_deref(), Some("sq4.4"));
        // Every fraction bit of a Q1.31 value: cut after 16 digits.
        let q31 = with(Radix::Signed, |f| f.frac_bits = 31);
        assert_eq!(show(word(32, 1), q31), "0.0000000004656612\u{2026}");
        assert_eq!(show(word(32, 1 << 31), q31), "-1");
        // A 128 bit signed minimum.
        let s64 = with(Radix::Signed, |f| f.frac_bits = 64);
        assert_eq!(show(word(128, 1 << 127), s64), format!("-{}", 1u128 << 63));
        // More fraction bits than the bus has falls back to plain decimal.
        assert_eq!(show(word(4, 0xf), uq), "0.9375");
        assert_eq!(show(word(3, 0x7), uq), "7");
        assert_eq!(uq.badge(3).as_deref(), Some("dec"));
    }

    #[test]
    fn time_and_popcount() {
        let ctx = FormatContext {
            time: Some(TimeFormat::new(Some(Timescale {
                factor: 1,
                unit: TimeUnit::Ns,
            }))),
            ..Default::default()
        };
        let time = Format::new(Radix::Time);
        let v = Value::Bits(word(16, 1500));
        assert_eq!(format_value(&v, &time, &ctx), "1.5 us");
        assert_eq!(format_value(&v, &time, &FormatContext::default()), "1500");
        let pop = Format::new(Radix::Popcount);
        assert_eq!(show(word(16, 0xf0f1), pop), "9");
        assert_eq!(show(b("1101h"), pop), "4");
        assert_eq!(show(b("1x01"), pop), "x");
        assert_eq!(show(b("zzzz"), pop), "z");
    }

    #[test]
    fn enum_names_only_for_plain_radixes() {
        let map = EnumMap {
            name: "state".into(),
            literals: vec![("00".into(), "IDLE".into()), ("01".into(), "RUN".into())],
        };
        let ctx = FormatContext {
            enum_map: Some(&map),
            ..Default::default()
        };
        let v = Value::Bits(b("01"));
        assert_eq!(format_value(&v, &Format::new(Radix::Hex), &ctx), "RUN");
        assert_eq!(format_value(&v, &Format::new(Radix::Bin), &ctx), "01");
        let inverted = with(Radix::Hex, |f| f.invert = true);
        assert_eq!(format_value(&v, &inverted, &ctx), "2");
        assert_eq!(format_value(&v, &Format::new(Radix::Popcount), &ctx), "1");
    }

    #[test]
    fn value_maps_win_over_enums_for_plain_radixes() {
        let enums = EnumMap {
            name: "state".into(),
            literals: vec![("00".into(), "IDLE".into()), ("01".into(), "RUN".into())],
        };
        let (map, _) = ValueMap::parse("1 ?red?Running\n2 Stop\n", "fsm");
        let names = ValueNames::Map(Arc::new(map));
        let ctx = FormatContext {
            enum_map: Some(&enums),
            names: Some(&names),
            ..Default::default()
        };
        let hex = Format::new(Radix::Hex);
        let show = |bits: &str, format: &Format| format_value(&Value::Bits(b(bits)), format, &ctx);
        assert_eq!(show("01", &hex), "Running");
        assert_eq!(show("10", &hex), "Stop");
        // Values the map leaves out fall back to the enum, then the number.
        assert_eq!(show("00", &hex), "IDLE");
        assert_eq!(show("11", &hex), "3");
        // Binary shows mapped names but the bits of enums, and unknown bits
        // are never mapped.
        assert_eq!(show("01", &Format::new(Radix::Bin)), "Running");
        assert_eq!(show("00", &Format::new(Radix::Bin)), "00");
        assert_eq!(show("0x", &hex), "x");
        let label = value_label(&Value::Bits(b("01")), &hex, &ctx).unwrap();
        assert_eq!(label.color, Some(crate::mapping::MapColor::Red));
    }

    #[test]
    fn badges() {
        assert_eq!(Format::new(Radix::Hex).badge(8).as_deref(), Some("hex"));
        assert_eq!(Format::new(Radix::Hex).badge(1), None);
        let f = with(Radix::Unsigned, |f| {
            f.invert = true;
            f.reverse = true;
            f.gray = Gray::Decode;
        });
        assert_eq!(f.badge(8).as_deref(), Some("rev g2b ~dec"));
        assert_eq!(f.badge(1).as_deref(), Some("~"));
        assert_eq!(f.bit(Logic::H), Logic::L);
        assert_eq!(Format::new(Radix::Time).badge(32).as_deref(), Some("time"));
        assert_eq!(Format::new(Radix::Popcount).badge(32).as_deref(), Some("pop"));
    }
}
