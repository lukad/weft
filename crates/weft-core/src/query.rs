//! Turning a signal into drawable segments for the visible time span.
//!
//! This is the render hot path. The cost per row is bounded by the number of
//! pixels, not the number of changes: runs of changes closer together than
//! `min_dt` collapse into one [`Segment::Dense`] using binary searches.

use crate::model::Time;
use crate::source::SignalData;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Segment {
    /// The value of change `change` holds from `start` to `end`.
    Stable { start: Time, end: Time, change: usize },
    /// Several changes fall within less than `min_dt` of each other.
    Dense { start: Time, end: Time },
}

impl Segment {
    pub fn start(&self) -> Time {
        match *self {
            Segment::Stable { start, .. } | Segment::Dense { start, .. } => start,
        }
    }

    pub fn end(&self) -> Time {
        match *self {
            Segment::Stable { end, .. } | Segment::Dense { end, .. } => end,
        }
    }
}

/// Segments covering `[t0, t1]`. `end_time` closes the last value.
/// `min_dt` is the time of one pixel (or whatever resolution the caller wants).
pub fn segments(signal: &dyn SignalData, t0: Time, t1: Time, end_time: Time, min_dt: f64) -> Segments<'_> {
    let k = signal.change_at(t0).unwrap_or(0);
    Segments {
        signal,
        k,
        t1,
        end_time,
        min_dt: min_dt.max(0.0),
        n: signal.change_count(),
    }
}

pub struct Segments<'a> {
    signal: &'a dyn SignalData,
    k: usize,
    t1: Time,
    end_time: Time,
    min_dt: f64,
    n: usize,
}

impl Segments<'_> {
    fn next_time(&self, k: usize) -> Time {
        if k + 1 < self.n {
            self.signal.time_at(k + 1)
        } else {
            self.end_time.max(self.signal.time_at(k))
        }
    }

    fn close(&self, a: Time, b: Time) -> bool {
        ((b - a) as f64) < self.min_dt
    }

    /// The last change at or before `t`, never before `k`.
    fn last_at_or_before(&self, t: f64, k: usize) -> usize {
        let t = if t >= u64::MAX as f64 { u64::MAX } else { t as Time };
        change_at_from(self.signal, t, k)
    }
}

impl Iterator for Segments<'_> {
    type Item = Segment;

    fn next(&mut self) -> Option<Segment> {
        if self.k >= self.n {
            return None;
        }
        let start = self.signal.time_at(self.k);
        if start > self.t1 {
            return None;
        }
        let end = self.next_time(self.k);
        if !self.close(start, end) || self.k + 1 >= self.n {
            let seg = Segment::Stable {
                start,
                end,
                change: self.k,
            };
            self.k += 1;
            return Some(seg);
        }

        // Dense run: hop to the last change within `min_dt` of the current one
        // until a gap of at least `min_dt` follows. Two hops advance at least
        // `min_dt`, so this costs O(log n) per pixel.
        let mut k = self.k;
        loop {
            let t = self.signal.time_at(k);
            let j = self.last_at_or_before(t as f64 + self.min_dt, k);
            if j == k {
                break;
            }
            k = j;
            if self.signal.time_at(k) > self.t1 {
                break;
            }
        }
        let dense_end = self.signal.time_at(k);
        // `k` is the last change of the run. Its value starts a stable segment
        // that the next call emits.
        self.k = k;
        if dense_end == start {
            // Several changes at one time (delta cycles). The last one wins.
            self.k = k + 1;
            return Some(Segment::Stable {
                start,
                end: self.next_time(k),
                change: k,
            });
        }
        Some(Segment::Dense { start, end: dense_end })
    }
}

/// Index of the last change at or before `t`, searching forward from change
/// `from`. Never returns less than `from`. The search gallops, so its cost
/// grows with the distance from `from` rather than with the signal length.
/// That keeps the reads close together, which matters more than their count
/// on signals too large for the cache.
pub fn change_at_from(signal: &dyn SignalData, t: Time, from: usize) -> usize {
    let n = signal.change_count();
    let (mut lo, mut step) = (from, 1);
    let mut hi = from + 1;
    while hi < n && signal.time_at(hi) <= t {
        lo = hi;
        step *= 2;
        hi = lo + step;
    }
    // Change `lo` is at or before `t`, the one at `hi` after it.
    let mut hi = hi.min(n);
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if signal.time_at(mid) <= t {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo
}

/// Like [`change_at_from`], with a guess at the answer. Where changes come
/// at a steady rate, a guess from the last search takes a few reads.
pub fn change_at_near(signal: &dyn SignalData, t: Time, from: usize, guess: usize) -> usize {
    let guess = guess.min(signal.change_count().saturating_sub(1)).max(from);
    if guess == from || signal.time_at(guess) <= t {
        return change_at_from(signal, t, guess);
    }
    // The answer is before the guess: gallop back toward `from`.
    let (mut hi, mut step) = (guess, 1);
    let mut lo = loop {
        let lo = hi.saturating_sub(step).max(from);
        if lo == from || signal.time_at(lo) <= t {
            break lo;
        }
        hi = lo;
        step *= 2;
    };
    // Change `lo` is at or before `t`, or is `from`. The one at `hi` is after it.
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if signal.time_at(mid) <= t {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo
}

/// Time of the first change of any of `signals` strictly after `t`.
pub fn next_edge<'a>(signals: impl IntoIterator<Item = &'a dyn SignalData>, t: Time) -> Option<Time> {
    signals
        .into_iter()
        .filter_map(|s| s.change_after(t).map(|k| s.time_at(k)))
        .min()
}

/// Time of the last change of any of `signals` strictly before `t`.
pub fn prev_edge<'a>(signals: impl IntoIterator<Item = &'a dyn SignalData>, t: Time) -> Option<Time> {
    if t == 0 {
        return None;
    }
    signals
        .into_iter()
        .filter_map(|s| s.change_at(t - 1).map(|k| s.time_at(k)))
        .max()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::value::{Bits, Value};

    /// A one bit signal toggling at the given times.
    pub struct Toggles(pub Vec<Time>);

    impl SignalData for Toggles {
        fn change_count(&self) -> usize {
            self.0.len()
        }
        fn time_at(&self, k: usize) -> Time {
            self.0[k]
        }
        fn value(&self, k: usize) -> Value<'_> {
            Value::Bits(Bits::from_str_msb(if k.is_multiple_of(2) { "0" } else { "1" }))
        }
    }

    fn collect(sig: &Toggles, t0: Time, t1: Time, end: Time, min_dt: f64) -> Vec<Segment> {
        segments(sig, t0, t1, end, min_dt).collect()
    }

    #[test]
    fn sparse_changes_are_stable() {
        let s = Toggles(vec![0, 10, 20, 30]);
        let segs = collect(&s, 0, 100, 100, 1.0);
        assert_eq!(
            segs,
            vec![
                Segment::Stable {
                    start: 0,
                    end: 10,
                    change: 0
                },
                Segment::Stable {
                    start: 10,
                    end: 20,
                    change: 1
                },
                Segment::Stable {
                    start: 20,
                    end: 30,
                    change: 2
                },
                Segment::Stable {
                    start: 30,
                    end: 100,
                    change: 3
                },
            ]
        );
    }

    #[test]
    fn starts_at_value_in_effect() {
        let s = Toggles(vec![0, 10, 20, 30]);
        let segs = collect(&s, 15, 25, 100, 1.0);
        assert_eq!(
            segs[0],
            Segment::Stable {
                start: 10,
                end: 20,
                change: 1
            }
        );
        assert_eq!(segs.len(), 2);
    }

    #[test]
    fn dense_run_collapses() {
        // A burst of changes 1 apart between 100 and 200, then quiet.
        let mut times = vec![0];
        times.extend(100..=200);
        times.push(500);
        let s = Toggles(times);
        let segs = collect(&s, 0, 1000, 1000, 10.0);
        assert_eq!(
            segs,
            vec![
                Segment::Stable {
                    start: 0,
                    end: 100,
                    change: 0
                },
                Segment::Dense { start: 100, end: 200 },
                Segment::Stable {
                    start: 200,
                    end: 500,
                    change: 101
                },
                Segment::Stable {
                    start: 500,
                    end: 1000,
                    change: 102
                },
            ]
        );
    }

    #[test]
    fn delta_cycles_keep_last_value() {
        let s = Toggles(vec![0, 5, 5, 100]);
        let segs = collect(&s, 0, 200, 200, 1.0);
        assert_eq!(
            segs,
            vec![
                Segment::Stable {
                    start: 0,
                    end: 5,
                    change: 0
                },
                Segment::Stable {
                    start: 5,
                    end: 100,
                    change: 2
                },
                Segment::Stable {
                    start: 100,
                    end: 200,
                    change: 3
                },
            ]
        );
    }

    #[test]
    fn work_is_bounded_by_pixels() {
        // A million changes, 1000 pixels wide: the iterator yields few segments.
        let s = Toggles((0..1_000_000).collect());
        let segs = collect(&s, 0, 1_000_000, 1_000_000, 1000.0);
        assert!(segs.len() <= 2, "{segs:?}");
        let covered: Time = segs.iter().map(|s| s.end() - s.start()).sum();
        assert!(covered >= 999_000);
    }

    #[test]
    fn galloping_matches_binary_search() {
        let s = Toggles((0..2000).map(|k| k * 3 / 2).collect());
        for from in [0, 1, 7, 500, 1999] {
            for t in (0..3100).step_by(7) {
                let want = s.change_at(t).unwrap_or(0).max(from);
                assert_eq!(change_at_from(&s, t, from), want, "t {t} from {from}");
            }
        }
        assert_eq!(change_at_from(&Toggles(vec![5]), 0, 0), 0);
        for from in [0, 3, 900] {
            for guess in [0, 1, 50, 899, 1500, 5000] {
                for t in (0..3100).step_by(13) {
                    let want = s.change_at(t).unwrap_or(0).max(from);
                    assert_eq!(
                        change_at_near(&s, t, from, guess),
                        want,
                        "t {t} from {from} guess {guess}"
                    );
                }
            }
        }
    }

    #[test]
    fn edges() {
        let a = Toggles(vec![0, 10, 30]);
        let b = Toggles(vec![0, 20]);
        let sigs: Vec<&dyn SignalData> = vec![&a, &b];
        assert_eq!(next_edge(sigs.iter().copied(), 10), Some(20));
        assert_eq!(next_edge(sigs.iter().copied(), 30), None);
        assert_eq!(prev_edge(sigs.iter().copied(), 30), Some(20));
        assert_eq!(prev_edge(sigs.iter().copied(), 10), Some(0));
        assert_eq!(prev_edge(sigs.iter().copied(), 0), None);
    }
}
