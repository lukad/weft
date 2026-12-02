//! Mapping between time and horizontal pixels, with zoom and pan.

use serde::{Deserialize, Serialize};

use crate::model::Time;

/// The visible time window. `start` is the time at x = 0.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Viewport {
    pub start: f64,
    pub ticks_per_px: f64,
}

/// The time span of the loaded waveform.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Span {
    pub start: Time,
    pub end: Time,
}

impl Span {
    pub fn len(&self) -> f64 {
        self.end.saturating_sub(self.start) as f64
    }

    pub fn is_empty(&self) -> bool {
        self.end <= self.start
    }
}

impl Viewport {
    /// The most zoomed in view shows 64 px per tick.
    pub const MIN_TICKS_PER_PX: f64 = 1.0 / 64.0;

    pub fn fit(span: Span, width: f64) -> Self {
        Viewport {
            start: span.start as f64,
            ticks_per_px: Self::max_ticks_per_px(span, width),
        }
    }

    fn max_ticks_per_px(span: Span, width: f64) -> f64 {
        (span.len() / width.max(1.0)).max(Self::MIN_TICKS_PER_PX)
    }

    pub fn x_of(&self, t: f64) -> f64 {
        (t - self.start) / self.ticks_per_px
    }

    pub fn time_at(&self, x: f64) -> f64 {
        self.start + x * self.ticks_per_px
    }

    pub fn end(&self, width: f64) -> f64 {
        self.time_at(width)
    }

    /// Zooms by `factor` (above 1 zooms in) keeping the time under `anchor_x` fixed.
    pub fn zoom(&mut self, factor: f64, anchor_x: f64, width: f64, span: Span) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let anchor = self.time_at(anchor_x);
        self.ticks_per_px =
            (self.ticks_per_px / factor).clamp(Self::MIN_TICKS_PER_PX, Self::max_ticks_per_px(span, width));
        self.start = anchor - anchor_x * self.ticks_per_px;
        self.clamp(width, span);
    }

    /// Moves the view by `dx` pixels. Positive moves later in time.
    pub fn pan(&mut self, dx: f64, width: f64, span: Span) {
        self.start += dx * self.ticks_per_px;
        self.clamp(width, span);
    }

    /// Shows `[a, b]` across the full width.
    pub fn show_range(&mut self, a: f64, b: f64, width: f64, span: Span) {
        let (a, b) = if a <= b { (a, b) } else { (b, a) };
        self.ticks_per_px =
            ((b - a) / width.max(1.0)).clamp(Self::MIN_TICKS_PER_PX, Self::max_ticks_per_px(span, width));
        self.start = (a + b) / 2.0 - width / 2.0 * self.ticks_per_px;
        self.clamp(width, span);
    }

    /// Scrolls the least amount needed to keep `t` at least `margin` px inside.
    pub fn reveal(&mut self, t: f64, margin: f64, width: f64, span: Span) {
        let margin = margin.min(width / 4.0);
        let x = self.x_of(t);
        if x < margin {
            self.start = t - margin * self.ticks_per_px;
        } else if x > width - margin {
            self.start = t - (width - margin) * self.ticks_per_px;
        }
        self.clamp(width, span);
    }

    /// Follows a change of the view's width from `old_width`. A view showing
    /// the whole span keeps showing all of it, any other keeps its zoom.
    pub fn resize(&mut self, old_width: f64, width: f64, span: Span) {
        let fitted = old_width > 0.0 && self.ticks_per_px >= Self::max_ticks_per_px(span, old_width) * (1.0 - 1e-9);
        if fitted {
            *self = Self::fit(span, width);
        } else {
            self.clamp(width, span);
        }
    }

    pub fn clamp(&mut self, width: f64, span: Span) {
        self.ticks_per_px = self
            .ticks_per_px
            .clamp(Self::MIN_TICKS_PER_PX, Self::max_ticks_per_px(span, width));
        let visible = width * self.ticks_per_px;
        let lo = span.start as f64;
        let hi = (span.end as f64 - visible).max(lo);
        self.start = self.start.clamp(lo, hi);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPAN: Span = Span { start: 0, end: 1000 };

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn fit_shows_everything() {
        let v = Viewport::fit(SPAN, 100.0);
        assert!(close(v.ticks_per_px, 10.0));
        assert!(close(v.end(100.0), 1000.0));
    }

    #[test]
    fn resize_keeps_a_fitted_view_fitted() {
        let mut v = Viewport::fit(SPAN, 100.0);
        v.resize(100.0, 200.0, SPAN);
        assert_eq!(v, Viewport::fit(SPAN, 200.0));
        v.resize(200.0, 100.0, SPAN);
        assert_eq!(v, Viewport::fit(SPAN, 100.0));

        // A zoomed in view keeps its zoom and start.
        v.zoom(4.0, 50.0, 100.0, SPAN);
        let zoomed = v;
        v.resize(100.0, 150.0, SPAN);
        assert_eq!(v, zoomed);
        v.resize(150.0, 100.0, SPAN);
        assert_eq!(v, zoomed);
    }

    #[test]
    fn zoom_keeps_anchor() {
        let mut v = Viewport::fit(SPAN, 100.0);
        let before = v.time_at(30.0);
        v.zoom(2.0, 30.0, 100.0, SPAN);
        assert!(close(v.ticks_per_px, 5.0));
        assert!(close(v.time_at(30.0), before));
    }

    #[test]
    fn zoom_out_stops_at_fit() {
        let mut v = Viewport::fit(SPAN, 100.0);
        v.zoom(0.1, 50.0, 100.0, SPAN);
        assert!(close(v.ticks_per_px, 10.0));
        assert!(close(v.start, 0.0));
    }

    #[test]
    fn pan_is_clamped() {
        let mut v = Viewport::fit(SPAN, 100.0);
        v.zoom(10.0, 0.0, 100.0, SPAN);
        v.pan(-50.0, 100.0, SPAN);
        assert!(close(v.start, 0.0));
        v.pan(10_000.0, 100.0, SPAN);
        assert!(close(v.end(100.0), 1000.0));
    }

    #[test]
    fn show_range_and_reveal() {
        let mut v = Viewport::fit(SPAN, 100.0);
        v.show_range(200.0, 300.0, 100.0, SPAN);
        assert!(close(v.start, 200.0));
        assert!(close(v.ticks_per_px, 1.0));
        v.reveal(350.0, 10.0, 100.0, SPAN);
        assert!(close(v.x_of(350.0), 90.0));
        v.reveal(320.0, 10.0, 100.0, SPAN);
        assert!(close(v.x_of(350.0), 90.0), "inside the margin, no scroll");
    }
}
