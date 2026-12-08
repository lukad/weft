//! Bit rows: one bit of a vector, shown as a signal of its own.
//!
//! A row knows a bit by the path `(i)vector`, as GTKWave's save files do,
//! where `i` counts from the vector's left index. So `(0)top.bus[7:0]` is
//! `top.bus[7]` and `(0)top.v[0:7]` is `top.v[0]`. The bit's changes are
//! worked out once from the vector's, see [`extract`], and draw as those of
//! any one bit signal.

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

/// The changes of bits `bits` of a vector `width` bits wide, one signal for
/// each, in that order. A bit changes only where its own level does, and
/// of several changes at one time the last counts, as when drawing.
/// Returns `None` once `cancel` is set.
pub fn extract(vector: &dyn SignalData, width: u32, bits: &[u32], cancel: &AtomicBool) -> Option<Vec<DerivedSignal>> {
    let mut out: Vec<(DerivedBuilder, Option<Logic>)> = bits.iter().map(|_| (DerivedBuilder::new(), None)).collect();
    let n = vector.change_count();
    for k in 0..n {
        if k % 65_536 == 0 && cancel.load(Ordering::Relaxed) {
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
}
