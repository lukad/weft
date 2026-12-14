//! Bit rows: one bit of a vector, shown as a signal of its own, and vectors
//! combined from single bits.
//!
//! A row knows a bit by the path `(i)vector`, as GTKWave's save files do,
//! where `i` counts from the vector's left index. So `(0)top.bus[7:0]` is
//! `top.bus[7]` and `(0)top.v[0:7]` is `top.v[0]`. The bit's changes are
//! worked out once from the vector's, see [`extract`], and draw as those of
//! any one bit signal.
//!
//! A combined vector is known by GTKWave's `#{name} bit bit ...`, its bits
//! from the left, each a one bit signal or a bit as above. Its changes are
//! worked out once from theirs, see [`combine`].

use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::derive::{DerivedBuilder, DerivedSignal};
use crate::model::Var;
use crate::source::SignalData;
use crate::value::{Bits, Logic, Value};

/// The path rows know bit `i` of the vector at `vector` by.
pub fn path(vector: &str, i: u32) -> String {
    format!("({i}){vector}")
}

/// The bit and the vector's path a bit row's path names, or `None` for the
/// path of any other row.
pub fn split_path(path: &str) -> Option<(u32, &str)> {
    let (i, vector) = path.strip_prefix('(')?.split_once(')')?;
    if i.is_empty() || !i.bytes().all(|b| b.is_ascii_digit()) || vector.is_empty() {
        return None;
    }
    Some((i.parse().ok()?, vector))
}

/// The bit's name with its index, `bus[5]` for `(2)` of `bus[7:0]`.
pub fn name(var: &Var, i: u32) -> String {
    let i = i64::from(i);
    let index = match var.range {
        Some((left, right)) if right > left => left + i,
        Some((left, _)) => left - i,
        None => var.width().map_or(i, |w| i64::from(w) - 1 - i),
    };
    format!("{}[{index}]", var.name)
}

/// A slice as people write it: `7:4`, `[7:4]`, or `5` for one bit. The
/// indexes are the vector's own, in the order given.
pub fn parse_slice(text: &str) -> Option<(i64, i64)> {
    let text = text.trim();
    let text = text.strip_prefix('[').and_then(|t| t.strip_suffix(']')).unwrap_or(text);
    let index = |s: &str| s.trim().parse::<i64>().ok();
    match text.split_once(':') {
        Some((from, to)) => Some((index(from)?, index(to)?)),
        None => index(text).map(|i| (i, i)),
    }
}

/// The bits, counted from the left, of the slice `[from:to]` of `var`, in
/// the order it names them, so `[0:3]` of `bus[3:0]` has them reversed.
/// `None` when an index is outside the vector.
pub fn slice(var: &Var, from: i64, to: i64) -> Option<Vec<u32>> {
    let (a, b) = (left_index(var, from)?, left_index(var, to)?);
    Some(if a <= b {
        (a..=b).collect()
    } else {
        (b..=a).rev().collect()
    })
}

/// The bit, counted from the left, that has the index `index` in `var`.
fn left_index(var: &Var, index: i64) -> Option<u32> {
    let width = i64::from(var.width()?);
    let i = match var.range {
        Some((left, right)) if right > left => index - left,
        Some((left, _)) => left - index,
        None => width - 1 - index,
    };
    u32::try_from(i).ok().filter(|&i| i64::from(i) < width)
}

/// The bit, counted from the left, that `path` names in `var` when it names
/// one bit, like `top.n[0]` of `top.n[3:0]`. A dump that declares the bits
/// of a bus one by one, as gate level simulations write them, may come in
/// as a vector of them. The index must follow the vector's name, so an
/// array element like `top.regs.[5]` is never a bit of itself, while
/// `top.regs.[5][3]` and `top.regs[5][3]` are bit 3 of it.
pub fn bit_of(var: &Var, path: &str) -> Option<u32> {
    let (vector, index) = path.strip_suffix(']')?.rsplit_once('[')?;
    let before = vector.strip_suffix(&*var.name)?;
    if !(before.is_empty() || before.ends_with('.') || var.name.starts_with('[')) {
        return None;
    }
    let index: i64 = index.parse().ok()?;
    let (left, right) = var.range?;
    let i = if left >= right { left - index } else { index - left };
    let width = var.width()?;
    (width > 1 && (0..i64::from(width)).contains(&i)).then_some(i as u32)
}

/// The changes of bits `bits` of a vector `width` bits wide, one signal for
/// each, in that order. A bit changes only where its own level does, and
/// of several changes at one time the last counts, as when drawing.
/// Returns `None` once `cancel` is set.
pub fn extract(vector: &dyn SignalData, width: u32, bits: &[u32], cancel: &AtomicBool) -> Option<Vec<DerivedSignal>> {
    let mut out: Vec<(DerivedBuilder, Option<Logic>)> = bits.iter().map(|_| (DerivedBuilder::new(), None)).collect();
    let n = vector.change_count();
    for k in 0..n {
        if k.is_multiple_of(65_536) && cancel.load(Ordering::Relaxed) {
            return None;
        }
        let t = vector.time_at(k);
        if k + 1 < n && vector.time_at(k + 1) == t {
            continue;
        }
        let Value::Bits(value) = vector.value(k) else {
            continue;
        };
        for (&i, (builder, last)) in bits.iter().zip(&mut out) {
            let level = level(&value, width, i);
            if *last != Some(level) {
                *last = Some(level);
                builder.push(t, one_bit(level));
            }
        }
    }
    Some(out.into_iter().map(|(b, _)| b.finish()).collect())
}

/// The name and the bit paths, from the left, of a vector combined from
/// single bits, which a row knows by GTKWave's `#{name} bit bit ...`. A bit
/// is the path of a one bit signal or of a bit row. `None` for the path of
/// any other row.
pub fn split_combined(path: &str) -> Option<(&str, Vec<&str>)> {
    let (name, bits) = path.strip_prefix("#{")?.split_once('}')?;
    let bits: Vec<&str> = bits.split_whitespace().collect();
    (!name.is_empty() && !bits.is_empty()).then_some((name, bits))
}

/// The path rows know the vector `name` combined from `bits` by.
pub fn combined_path(name: &str, bits: &[&str]) -> String {
    let mut path = format!("#{{{name}}}");
    for bit in bits {
        path.push(' ');
        path.push_str(bit);
    }
    path
}

/// The vector the bits of a combined vector were taken from, when they are
/// `bus[i]` down or up to `bus[j]`, as `bus[i:j]`. GTKWave shows that vector
/// when the dump has none of the bits, as a dump of the same design from
/// another tool might.
pub fn whole_vector(bits: &[&str]) -> Option<String> {
    let index = |p: &str| -> Option<(String, i64)> {
        let (base, i) = p.strip_suffix(']')?.rsplit_once('[')?;
        Some((base.to_string(), i.parse().ok()?))
    };
    let (base, first) = index(bits.first()?)?;
    let (last_base, last) = index(bits.last()?)?;
    (bits.len() > 1 && base == last_base && first.abs_diff(last) + 1 == bits.len() as u64)
        .then(|| format!("{base}[{first}:{last}]"))
}

/// One bit of a combined vector: bit `i` from the left of a signal `width`
/// bits wide, or `None` for a bit the file lacks, which reads as x.
pub type BitSource<'a> = Option<(&'a dyn SignalData, u32, u32)>;

/// The changes of the vector combined from `bits`, from the left. It
/// changes where any of its bits does, and of several changes of a bit at
/// one time the last counts. Returns `None` once `cancel` is set.
pub fn combine(bits: &[BitSource], cancel: &AtomicBool) -> Option<DerivedSignal> {
    let mut next = vec![0usize; bits.len()];
    let mut levels = vec![Logic::X; bits.len()];
    let mut out = DerivedBuilder::new();
    let mut last: Option<Vec<Logic>> = None;
    let mut steps = 0usize;
    loop {
        if steps.is_multiple_of(65_536) && cancel.load(Ordering::Relaxed) {
            return None;
        }
        steps += 1;
        // The earliest change still to come, of any bit.
        let t = bits
            .iter()
            .zip(&next)
            .filter_map(|(b, &k)| b.and_then(|(s, _, _)| (k < s.change_count()).then(|| s.time_at(k))))
            .min();
        let Some(t) = t else {
            break;
        };
        for ((b, k), level) in bits.iter().zip(&mut next).zip(&mut levels) {
            let Some((s, width, i)) = *b else {
                continue;
            };
            let n = s.change_count();
            if *k >= n || s.time_at(*k) != t {
                continue;
            }
            while *k + 1 < n && s.time_at(*k + 1) == t {
                *k += 1;
            }
            if let Value::Bits(value) = s.value(*k) {
                *level = self::level(&value, width, i);
            }
            *k += 1;
        }
        if last.as_ref() != Some(&levels) {
            out.push(t, word(&levels));
            last = Some(levels.clone());
        }
    }
    Some(out.finish())
}

/// A value of the bits `levels`, from the left, as a file holds one.
fn word(levels: &[Logic]) -> Value<'static> {
    let two_state: Option<u128> = (levels.len() <= 128)
        .then(|| {
            levels.iter().try_fold(0u128, |acc, l| {
                let b = l.as_bool().filter(|_| !l.is_weak())?;
                Some(acc << 1 | u128::from(b))
            })
        })
        .flatten();
    match two_state {
        Some(value) => Value::Bits(Bits::Word {
            width: levels.len() as u32,
            value,
        }),
        None => Value::Bits(Bits::Logic(Cow::Owned(levels.to_vec()))),
    }
}

/// Bit `i` from the left of `value`. A value narrower than the vector, which
/// a file should not hold, reads as x where it has no bit.
fn level(value: &Bits, width: u32, i: u32) -> Logic {
    let w = value.width().min(width);
    match (w - 1).checked_sub(i + width - w) {
        Some(from_lsb) if i < width => value.bit(from_lsb),
        _ => Logic::X,
    }
}

/// A one bit value as a file holds one.
fn one_bit(level: Logic) -> Value<'static> {
    match level.as_bool() {
        Some(b) if !level.is_weak() => Value::Bits(Bits::Word {
            width: 1,
            value: u128::from(b),
        }),
        _ => Value::Bits(Bits::Logic(Cow::Owned(vec![level]))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Direction, Encoding, SignalId, Time, VarKind};

    struct Changes(Vec<(Time, &'static str)>);

    impl SignalData for Changes {
        fn change_count(&self) -> usize {
            self.0.len()
        }

        fn time_at(&self, k: usize) -> Time {
            self.0[k].0
        }

        fn value(&self, k: usize) -> Value<'_> {
            Value::Bits(Bits::from_str_msb(self.0[k].1))
        }
    }

    fn levels(s: &DerivedSignal) -> Vec<(Time, char)> {
        (0..s.change_count())
            .map(|k| (s.time_at(k), s.value(k).as_logic().unwrap().to_char()))
            .collect()
    }

    fn var(range: Option<(i64, i64)>) -> Var {
        Var {
            name: "bus".into(),
            scope: None,
            kind: VarKind::Wire,
            direction: Direction::Unknown,
            encoding: Encoding::Bits(4),
            range,
            signal: SignalId(0),
            enum_map: None,
        }
    }

    #[test]
    fn slices_take_bits_by_the_vectors_own_indexes() {
        assert_eq!(parse_slice("7:4"), Some((7, 4)));
        assert_eq!(parse_slice(" [ 0 : 3 ] "), Some((0, 3)));
        assert_eq!(parse_slice("5"), Some((5, 5)));
        assert_eq!(parse_slice("7:"), None);
        assert_eq!(parse_slice("a:b"), None);

        let down = var(Some((3, 0)));
        assert_eq!(slice(&down, 3, 2), Some(vec![0, 1]));
        assert_eq!(slice(&down, 1, 0), Some(vec![2, 3]));
        assert_eq!(slice(&down, 0, 1), Some(vec![3, 2]), "the order given");
        assert_eq!(slice(&down, 2, 2), Some(vec![1]));
        assert_eq!(slice(&down, 4, 0), None);
        assert_eq!(slice(&down, 0, -1), None);
        let up = var(Some((0, 3)));
        assert_eq!(slice(&up, 0, 1), Some(vec![0, 1]));
        let offset = var(Some((7, 4)));
        assert_eq!(slice(&offset, 5, 4), Some(vec![2, 3]));
        assert_eq!(slice(&offset, 3, 0), None);
        assert_eq!(
            slice(&var(None), 3, 3),
            Some(vec![0]),
            "no range counts down from width - 1"
        );
    }

    #[test]
    fn paths_name_a_bit_from_the_left() {
        assert_eq!(path("top.bus[7:0]", 3), "(3)top.bus[7:0]");
        assert_eq!(split_path("(3)top.bus[7:0]"), Some((3, "top.bus[7:0]")));
        assert_eq!(split_path("top.bus[7:0]"), None);
        assert_eq!(split_path("(x)top.bus"), None);
        assert_eq!(split_path("()top.bus"), None);
        assert_eq!(split_path("(3)"), None);
        assert_eq!(name(&var(Some((7, 0))), 0), "bus[7]");
        assert_eq!(name(&var(Some((7, 0))), 2), "bus[5]");
        assert_eq!(name(&var(Some((0, 7))), 2), "bus[2]");
        assert_eq!(name(&var(Some((4, 1))), 3), "bus[1]");
        assert_eq!(name(&var(None), 0), "bus[3]", "four bits wide, bit 0 is the top one");
    }

    #[test]
    fn a_bit_by_its_index_in_a_vector() {
        assert_eq!(bit_of(&var(Some((3, 0))), "top.bus[0]"), Some(3));
        assert_eq!(bit_of(&var(Some((3, 0))), "top.bus[3]"), Some(0));
        assert_eq!(bit_of(&var(Some((4, 7))), "top.bus[5]"), Some(1));
        assert_eq!(bit_of(&var(Some((3, 0))), "top.bus[4]"), None);
        assert_eq!(bit_of(&var(Some((3, 0))), "top.bus[3:0]"), None, "the whole vector");
        assert_eq!(bit_of(&var(Some((3, 0))), "top.bus"), None);
        assert_eq!(bit_of(&var(None), "top.bus[0]"), None);
        assert_eq!(bit_of(&var(Some((3, 0))), "top.xbus[0]"), None, "another name");
        let element = Var {
            name: "[5]".into(),
            ..var(Some((3, 0)))
        };
        assert_eq!(bit_of(&element, "top.regs.[5]"), None, "the whole element");
        assert_eq!(bit_of(&element, "top.regs.[5][3]"), Some(0));
        assert_eq!(bit_of(&element, "top.regs[5][0]"), Some(3));
    }

    #[test]
    fn a_bit_changes_only_where_its_level_does() {
        let v = Changes(vec![(0, "0000"), (5, "0001"), (7, "0011"), (9, "1x11"), (12, "0z10")]);
        let never = AtomicBool::new(false);
        let s = extract(&v, 4, &[0, 1, 3], &never).unwrap();
        assert_eq!(levels(&s[0]), [(0, '0'), (9, '1'), (12, '0')]);
        assert_eq!(levels(&s[1]), [(0, '0'), (9, 'x'), (12, 'z')]);
        assert_eq!(levels(&s[2]), [(0, '0'), (5, '1'), (12, '0')]);
    }

    #[test]
    fn the_last_change_at_a_time_counts() {
        // A glitch within one time step leaves the bit as it was.
        let v = Changes(vec![(0, "00"), (4, "01"), (4, "00"), (6, "01")]);
        let s = extract(&v, 2, &[1], &AtomicBool::new(false)).unwrap();
        assert_eq!(levels(&s[0]), [(0, '0'), (6, '1')]);
    }

    #[test]
    fn stops_when_told() {
        let v = Changes(vec![(0, "0")]);
        assert!(extract(&v, 1, &[0], &AtomicBool::new(true)).is_none());
    }

    #[test]
    fn combined_paths_name_their_bits() {
        let path = "#{nibble} top.a[1] (2)top.b[3:0] top.c";
        assert_eq!(
            split_combined(path),
            Some(("nibble", vec!["top.a[1]", "(2)top.b[3:0]", "top.c"]))
        );
        assert_eq!(combined_path("nibble", &["top.a[1]", "(2)top.b[3:0]", "top.c"]), path);
        assert_eq!(split_combined("#{nibble}"), None, "no bits");
        assert_eq!(split_combined("#{} top.a"), None);
        assert_eq!(split_combined("top.a"), None);
        assert_eq!(
            whole_vector(&["t.b[3]", "t.b[2]", "t.b[1]", "t.b[0]"]).as_deref(),
            Some("t.b[3:0]")
        );
        assert_eq!(whole_vector(&["t.b[0]", "t.b[1]"]).as_deref(), Some("t.b[0:1]"));
        assert_eq!(whole_vector(&["t.b[3]", "t.b[0]"]), None, "bits left out");
        assert_eq!(whole_vector(&["t.b[1]", "t.c[0]"]), None);
        assert_eq!(whole_vector(&["t.b[1]"]), None);
    }

    #[test]
    fn a_combined_vector_changes_where_any_bit_does() {
        let text = |v: Value| match v {
            Value::Bits(b) => (0..b.width()).rev().map(|i| b.bit(i).to_char()).collect::<String>(),
            _ => unreachable!(),
        };
        let a = Changes(vec![(0, "0"), (4, "1"), (4, "0"), (6, "1")]);
        let bus = Changes(vec![(0, "10"), (5, "11"), (6, "x1")]);
        let never = AtomicBool::new(false);
        // a, then the left bit of bus, then a bit the file lacks.
        let s = combine(&[Some((&a, 1, 0)), Some((&bus, 2, 0)), None], &never).unwrap();
        let changes: Vec<(Time, String)> = (0..s.change_count())
            .map(|k| (s.time_at(k), text(s.value(k))))
            .collect();
        assert_eq!(
            changes,
            [(0, "01x".into()), (6, "1xx".into())],
            "the glitch at 4 and the right bit of bus change nothing"
        );
        let two_state = combine(&[Some((&a, 1, 0)), Some((&bus, 2, 1))], &never).unwrap();
        assert!(matches!(
            two_state.value(0),
            Value::Bits(Bits::Word { width: 2, value: 0 })
        ));
        assert!(combine(&[Some((&a, 1, 0))], &AtomicBool::new(true)).is_none());
    }
}
