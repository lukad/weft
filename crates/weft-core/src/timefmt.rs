//! Time to text, ruler tick spacing and parsing of typed times.

use crate::model::{Time, TimeUnit, Timescale};

/// Formats tick counts as human times for one timescale.
#[derive(Clone, Copy, Debug)]
pub struct TimeFormat {
    ts: Option<Timescale>,
    /// The unit every time is written in, or `None` to pick one per time.
    unit: Option<TimeUnit>,
}

/// The least room between two labelled ruler ticks, in pixels.
const RULER_TICK_PX: f64 = 96.0;

/// The most decimals a time is written with. A ruler unit that would need
/// more gives way to the time's own unit, which needs fewer.
const MAX_DECIMALS: i32 = 9;

impl TimeFormat {
    pub fn new(ts: Option<Timescale>) -> Self {
        Self { ts, unit: None }
    }

    /// This format with every time in the unit of the ruler at `ticks_per_px`,
    /// so the cursor, markers and deltas read like the ruler above them.
    pub fn at_zoom(self, ticks_per_px: f64) -> Self {
        let unit = self.ts.map(|ts| Self::unit_for(ts, self.ruler_step(ticks_per_px)));
        Self { unit, ..self }
    }

    /// The step between labelled ruler ticks at `ticks_per_px`.
    pub fn ruler_step(&self, ticks_per_px: f64) -> f64 {
        self.tick_step(ticks_per_px, RULER_TICK_PX)
    }

    /// Power of ten of one tick in seconds, including the factor.
    fn tick_exponent(ts: Timescale) -> i32 {
        ts.unit.exponent() + (ts.factor.max(1) as f64).log10().round() as i32
    }

    fn in_unit(ts: Timescale, ticks: f64, unit: TimeUnit) -> f64 {
        ticks * ts.factor as f64 * 10f64.powi(ts.unit.exponent() - unit.exponent())
    }

    /// The largest unit in which `ticks` is at least 1.
    fn unit_for(ts: Timescale, ticks: f64) -> TimeUnit {
        let ticks = ticks.abs();
        if ticks == 0.0 {
            return ts.unit;
        }
        TimeUnit::ALL
            .iter()
            .rev()
            .copied()
            .find(|&u| Self::in_unit(ts, ticks, u) >= 1.0 - 1e-9)
            .unwrap_or(TimeUnit::Zs)
    }

    /// An exact rendering of an integer time, like `123.456 ns`.
    pub fn format(&self, t: Time) -> String {
        self.format_f(t as f64)
    }

    pub fn format_f(&self, t: f64) -> String {
        let Some(ts) = self.ts else {
            return trim(format!("{t:.3}"));
        };
        let decimals_in = |unit: TimeUnit| unit.exponent() - Self::tick_exponent(ts);
        let unit = match self.unit {
            Some(unit) if decimals_in(unit) <= MAX_DECIMALS => unit,
            _ => Self::unit_for(ts, t),
        };
        let decimals = decimals_in(unit).clamp(0, MAX_DECIMALS) as usize;
        let v = Self::in_unit(ts, t, unit);
        format!("{} {}", trim(format!("{v:.decimals$}")), unit.label())
    }

    /// A signed difference, like `+12 ns`.
    pub fn format_delta(&self, d: i128) -> String {
        let sign = match d.signum() {
            -1 => "-",
            0 => "",
            _ => "+",
        };
        format!("{sign}{}", self.format_f(d.unsigned_abs() as f64))
    }

    /// A nice ruler step in ticks (1, 2 or 5 times a power of ten), at least
    /// `min_px` apart and never below one tick.
    pub fn tick_step(&self, ticks_per_px: f64, min_px: f64) -> f64 {
        let raw = (ticks_per_px * min_px).max(1.0);
        let pow = 10f64.powf(raw.log10().floor());
        for m in [1.0, 2.0, 5.0, 10.0] {
            if m * pow >= raw {
                return m * pow;
            }
        }
        10.0 * pow
    }

    /// Ruler label for `t`. All labels of one ruler share the unit of `step`.
    pub fn format_tick(&self, t: f64, step: f64) -> String {
        let Some(ts) = self.ts else {
            return trim(format!("{t:.0}"));
        };
        let unit = Self::unit_for(ts, step);
        let step_in_unit = Self::in_unit(ts, step, unit);
        let decimals = if (step_in_unit - step_in_unit.round()).abs() < 1e-6 {
            0
        } else {
            3
        };
        let v = Self::in_unit(ts, t, unit);
        format!("{} {}", trim(format!("{v:.decimals$}")), unit.label())
    }

    /// Parses `12.5ns`, `12.5 ns` or a bare tick count.
    pub fn parse(&self, s: &str) -> Option<Time> {
        let s = s.trim();
        let split = s.find(char::is_alphabetic).unwrap_or(s.len());
        let (num, unit) = s.split_at(split);
        let num: f64 = num.trim().parse().ok()?;
        if num < 0.0 {
            return None;
        }
        // The micro sign and the Greek mu both stand for u.
        let unit = unit.trim().replace(['\u{b5}', '\u{3bc}'], "u").to_ascii_lowercase();
        if unit.is_empty() {
            return Some(num.round() as Time);
        }
        let ts = self.ts?;
        let unit = TimeUnit::ALL.iter().copied().find(|u| u.label() == unit)?;
        let ticks = num / Self::in_unit(ts, 1.0, unit);
        Some(ticks.round() as Time)
    }
}

fn trim(s: String) -> String {
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ps() -> TimeFormat {
        TimeFormat::new(Some(Timescale {
            factor: 1,
            unit: TimeUnit::Ps,
        }))
    }

    #[test]
    fn exact_formatting() {
        assert_eq!(ps().format(0), "0 ps");
        assert_eq!(ps().format(999), "999 ps");
        assert_eq!(ps().format(123_456), "123.456 ns");
        assert_eq!(ps().format(123_000), "123 ns");
        assert_eq!(ps().format(5_000_000_000_000), "5 s");
        let ten_ns = TimeFormat::new(Some(Timescale {
            factor: 10,
            unit: TimeUnit::Ns,
        }));
        assert_eq!(ten_ns.format(15), "150 ns");
        assert_eq!(ten_ns.format(250), "2.5 us");
    }

    #[test]
    fn deltas() {
        assert_eq!(ps().format_delta(-1500), "-1.5 ns");
        assert_eq!(ps().format_delta(20), "+20 ps");
        assert_eq!(ps().format_delta(0), "0 ps");
    }

    #[test]
    fn steps_are_nice() {
        let f = ps();
        assert_eq!(f.tick_step(1.0, 80.0), 100.0);
        assert_eq!(f.tick_step(3.0, 80.0), 500.0);
        assert_eq!(f.tick_step(0.01, 80.0), 1.0);
        assert_eq!(f.tick_step(13.0, 80.0), 2000.0);
    }

    #[test]
    fn tick_labels_share_a_unit() {
        let f = ps();
        assert_eq!(f.format_tick(1500.0, 500.0), "1500 ps");
        assert_eq!(f.format_tick(15000.0, 5000.0), "15 ns");
    }

    #[test]
    fn times_at_a_zoom_take_the_ruler_unit() {
        let ns = TimeFormat::new(Some(Timescale {
            factor: 1,
            unit: TimeUnit::Ns,
        }));
        // The review's case: a ruler in ns, a cursor that read 2.571 us.
        let zoomed = ns.at_zoom(5.0);
        assert_eq!(zoomed.format_tick(2500.0, zoomed.ruler_step(5.0)), "2500 ns");
        assert_eq!(zoomed.format(2571), "2571 ns");
        assert_eq!(zoomed.format_delta(-1500), "-1500 ns");
        // Zoomed out to a ruler in us, short times stay exact.
        let wide = ns.at_zoom(50.0);
        assert_eq!(wide.format_tick(5000.0, wide.ruler_step(50.0)), "5 us");
        assert_eq!(wide.format(3), "0.003 us");
        assert_eq!(wide.format(0), "0 us");
        // A unit that would need more than nine decimals is not used.
        assert_eq!(ps().at_zoom(1e10).format(1_500), "1.5 ns");
        assert_eq!(TimeFormat::new(None).at_zoom(5.0).format(7), "7");
    }

    #[test]
    fn parsing() {
        let f = ps();
        assert_eq!(f.parse("12.5ns"), Some(12_500));
        assert_eq!(f.parse("3 us"), Some(3_000_000));
        assert_eq!(f.parse("3\u{b5}s"), Some(3_000_000));
        assert_eq!(f.parse("3 \u{3bc}s"), Some(3_000_000));
        assert_eq!(f.parse("42"), Some(42));
        assert_eq!(f.parse("abc"), None);
        assert_eq!(f.parse("1 parsec"), None);
    }
}
