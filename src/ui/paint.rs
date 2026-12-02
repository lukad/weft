//! Painting the waveform canvas: ruler, grid, rows, cursor, baseline and markers.
//!
//! Everything here works from a [`Frame`], a snapshot taken in prepaint, so
//! painting never borrows the document. Within one layer GPUI draws quads, then
//! paths, then text, so the overlay (cursor, markers) goes in a second layer.

use std::sync::Arc;

use gpui_kit::*;
use weft_core::format::format_value;
use weft_core::model::{Encoding, EnumMap, Time};
use weft_core::query::{Segment, segments};
use weft_core::timefmt::TimeFormat;
use weft_core::value::{Logic, Unknown};
use weft_core::{Format, FormatContext, SignalData, Span, Viewport};

use crate::document::Marker;
use crate::theme::WaveColors;
use crate::ui::scrollbar::{BAR_SIZE, Bar, ScrollAxis, Scrollbars};

pub const RULER_HEIGHT: f32 = 28.0;
/// Most ruler ticks drawn in one frame, a guard against bad zoom states.
const MAX_TICKS: usize = 400;

pub struct RowPaint {
    /// Top of the row relative to the top of the rows area, after scrolling.
    pub top: f32,
    pub signal: Option<Arc<dyn SignalData>>,
    pub encoding: Encoding,
    pub format: Format,
    pub enum_map: Option<Arc<EnumMap>>,
    pub color: Hsla,
    pub selected: bool,
}

pub struct Frame {
    pub viewport: Viewport,
    pub span: Span,
    pub time_format: TimeFormat,
    pub rows: Vec<RowPaint>,
    pub row_height: f32,
    pub cursor: Option<Time>,
    pub baseline: Option<Time>,
    pub markers: Vec<Marker>,
    pub colors: WaveColors,
    pub mono: Font,
    pub font_size: Pixels,
    pub char_width: f32,
    /// A ruler drag in progress, as x positions relative to the canvas.
    pub zoom_drag: Option<(f32, f32)>,
    /// Where dragged rows would land, as a row boundary index.
    pub drop_index: Option<usize>,
    pub scroll_y: f32,
    pub scrollbars: Scrollbars,
    /// The scrollbar under the mouse or being dragged, drawn wider.
    pub active_bar: Option<ScrollAxis>,
    pub hover_x: Option<f32>,
}

/// Device pixel snapping for crisp lines.
#[derive(Clone, Copy)]
struct Px {
    scale: f32,
}

impl Px {
    fn snap(self, v: f32) -> f32 {
        (v * self.scale).round() / self.scale
    }

    /// A line width of `w` logical pixels, at least one device pixel.
    fn line(self, w: f32) -> f32 {
        ((w * self.scale).round().max(1.0)) / self.scale
    }
}

fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
    Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
}

struct Ctx<'a> {
    f: &'a Frame,
    bounds: Bounds<Pixels>,
    left: f32,
    right: f32,
    width: f32,
    px: Px,
}

impl Ctx<'_> {
    /// Window x of time `t`, clamped a little outside the canvas so huge
    /// coordinates never reach the tessellator.
    fn x(&self, t: f64) -> f32 {
        let x = self.left as f64 + self.f.viewport.x_of(t);
        x.clamp(self.left as f64 - 50.0, self.right as f64 + 50.0) as f32
    }

    fn quad(&self, window: &mut Window, x: f32, y: f32, w: f32, h: f32, color: Hsla) {
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        window.paint_quad(fill(rect(x, y, w, h), color));
    }

    /// A vertical line, snapped, at least one device pixel wide.
    fn vline(&self, window: &mut Window, x: f32, y0: f32, y1: f32, w: f32, color: Hsla) {
        let w = self.px.line(w);
        let x = self.px.snap(x - w / 2.0);
        self.quad(window, x, y0.min(y1), w, (y1 - y0).abs().max(w), color);
    }

    fn hline(&self, window: &mut Window, x0: f32, x1: f32, y: f32, w: f32, color: Hsla) {
        let w = self.px.line(w);
        let x0 = self.px.snap(x0);
        let x1 = self.px.snap(x1);
        self.quad(
            window,
            x0,
            self.px.snap(y - w / 2.0),
            (x1 - x0).max(self.px.line(1.0)),
            w,
            color,
        );
    }

    /// A run of changes too close to draw one by one: a light band between
    /// both levels, edged at top and bottom.
    fn dense(&self, window: &mut Window, x0: f32, x1: f32, top: f32, bottom: f32, color: Hsla) {
        let x0 = self.px.snap(x0.max(self.left));
        let x1 = x1.min(self.right).max(x0 + self.px.line(1.0));
        self.quad(window, x0, top, x1 - x0, bottom - top, color.opacity(0.22));
        self.hline(window, x0, x1, top, 1.0, color.opacity(0.85));
        self.hline(window, x0, x1, bottom, 1.0, color.opacity(0.85));
    }

    fn text(&self, window: &mut Window, cx: &mut App, text: String, (x, y): (f32, f32), color: Hsla, size: Pixels) {
        if text.is_empty() {
            return;
        }
        let text: SharedString = text.into();
        let run = TextRun {
            len: text.len(),
            font: self.f.mono.clone(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let line = window.text_system().shape_line(text, size, &[run], None);
        let line_height = size * 1.25;
        line.paint(point(px(x), px(y)), line_height, TextAlign::Left, None, window, cx)
            .ok();
    }

    /// A small label in the ruler on a rounded backing, so the tick labels
    /// under it do not show through. `x` is the left edge of the text.
    fn ruler_label(&self, window: &mut Window, cx: &mut App, text: String, x: f32, color: Hsla, tint: Hsla) {
        let size = self.f.font_size * 0.9;
        let w = self.text_width(text.chars().count()) * 0.9;
        let top = self.bounds.top().as_f32();
        let backing = rect(self.px.snap(x - 5.0), top + 3.0, w + 10.0, 16.0);
        window.paint_quad(fill(backing, self.f.colors.ruler_bg).corner_radii(px(4.)));
        window.paint_quad(fill(backing, tint).corner_radii(px(4.)));
        self.text(window, cx, text, (self.px.snap(x), top + 3.5), color, size);
    }

    /// Width of `n` monospace chars at the frame font size.
    fn text_width(&self, n: usize) -> f32 {
        n as f32 * self.f.char_width
    }
}

pub fn paint(frame: &Frame, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
    let left = bounds.left().as_f32();
    let width = bounds.size.width.as_f32();
    let c = Ctx {
        f: frame,
        bounds,
        left,
        right: left + width,
        width,
        px: Px {
            scale: window.scale_factor(),
        },
    };
    let rows_top = bounds.top().as_f32() + RULER_HEIGHT;
    let rows_bounds = Bounds::new(
        point(bounds.left(), px(rows_top)),
        size(bounds.size.width, (bounds.size.height - px(RULER_HEIGHT)).max(px(0.))),
    );

    window.paint_layer(|window| {
        let colors = &frame.colors;
        c.quad(
            window,
            left,
            bounds.top().as_f32(),
            width,
            bounds.size.height.as_f32(),
            colors.bg,
        );
        paint_ruler(&c, window, cx);
        window.with_content_mask(Some(ContentMask { bounds: rows_bounds }), |window| {
            paint_grid(&c, rows_top, window);
            for row in &frame.rows {
                let y = rows_top + row.top;
                if row.selected {
                    c.quad(
                        window,
                        left,
                        y,
                        width,
                        frame.row_height,
                        colors.row_selected.opacity(0.45),
                    );
                }
                // Row separator, very faint.
                c.hline(
                    window,
                    left,
                    c.right,
                    y + frame.row_height,
                    1.0,
                    colors.grid.opacity(0.35),
                );
                paint_row(&c, row, y, window, cx);
            }
        });
    });

    window.paint_layer(|window| {
        paint_overlay(&c, rows_top, window, cx);
    });
}

fn visible_times(c: &Ctx) -> (Time, Time) {
    let vp = &c.f.viewport;
    let t0 = vp.start.floor().max(c.f.span.start as f64) as Time;
    let t1 = vp.end(c.width as f64).ceil().min(c.f.span.end as f64).max(t0 as f64) as Time;
    (t0, t1)
}

// Ruler and grid --------------------------------------------------------------

fn ruler_step(c: &Ctx) -> f64 {
    c.f.time_format.tick_step(c.f.viewport.ticks_per_px, 96.0)
}

fn paint_ruler(c: &Ctx, window: &mut Window, cx: &mut App) {
    let colors = &c.f.colors;
    let top = c.bounds.top().as_f32();
    let bottom = top + RULER_HEIGHT;
    c.quad(window, c.left, top, c.width, RULER_HEIGHT, colors.ruler_bg);
    c.hline(window, c.left, c.right, bottom - 0.5, 1.0, colors.border);

    let step = ruler_step(c);
    let vp = &c.f.viewport;
    let t_start = vp.start;
    let t_end = vp.end(c.width as f64);
    // Minor ticks at a fifth of the major step when they are far enough apart.
    let minor = step / 5.0;
    if minor / vp.ticks_per_px >= 8.0 && minor >= 1.0 {
        let mut t = (t_start / minor).ceil() * minor;
        let mut n = 0;
        while t <= t_end && n < MAX_TICKS * 5 {
            let x = c.x(t);
            c.vline(window, x, bottom - 4.0, bottom, 1.0, colors.muted.opacity(0.45));
            t += minor;
            n += 1;
        }
    }
    let size = c.f.font_size * 0.9;
    let mut t = (t_start / step).ceil() * step;
    let mut n = 0;
    while t <= t_end && n < MAX_TICKS {
        let x = c.x(t);
        c.vline(window, x, bottom - 9.0, bottom, 1.0, colors.muted.opacity(0.8));
        let label = c.f.time_format.format_tick(t, step);
        c.text(window, cx, label, (c.px.snap(x + 4.0), top + 4.0), colors.muted, size);
        t += step;
        n += 1;
    }
}

fn paint_grid(c: &Ctx, rows_top: f32, window: &mut Window) {
    let step = ruler_step(c);
    let vp = &c.f.viewport;
    let mut t = (vp.start / step).ceil() * step;
    let t_end = vp.end(c.width as f64);
    let bottom = c.bounds.bottom().as_f32();
    let mut n = 0;
    while t <= t_end && n < MAX_TICKS {
        c.vline(window, c.x(t), rows_top, bottom, 1.0, c.f.colors.grid.opacity(0.6));
        t += step;
        n += 1;
    }
}

// Rows -------------------------------------------------------------------------

fn paint_row(c: &Ctx, row: &RowPaint, y: f32, window: &mut Window, cx: &mut App) {
    let Some(signal) = &row.signal else {
        return;
    };
    let h = c.f.row_height;
    let pad = (h * 0.2).round().max(3.0);
    let top = y + pad;
    let bottom = y + h - pad;
    let (t0, t1) = visible_times(c);
    if signal.change_count() == 0 {
        return;
    }
    // Values narrower than this many pixels merge into a dense run. Buses
    // need more room than levels before a value reads as one.
    let min_px = match row.encoding {
        Encoding::Bits(w) if w > 1 => 4.0,
        Encoding::Real | Encoding::String => 4.0,
        _ => 1.5,
    };
    let min_dt = c.f.viewport.ticks_per_px * min_px;
    let segs = segments(signal.as_ref(), t0, t1, c.f.span.end, min_dt);
    match row.encoding {
        Encoding::Event => paint_events(c, row, signal.as_ref(), segs, top, bottom, window),
        e if e.is_single_bit() => paint_bit(c, row, signal.as_ref(), segs, top, bottom, window),
        _ => paint_bus(c, row, signal.as_ref(), segs, top, bottom, window, cx),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Level {
    High,
    Low,
    Z,
    X,
}

fn paint_bit<'a>(
    c: &Ctx,
    row: &RowPaint,
    signal: &dyn SignalData,
    segs: impl Iterator<Item = Segment> + 'a,
    top: f32,
    bottom: f32,
    window: &mut Window,
) {
    let colors = &c.f.colors;
    let lw = 1.5;
    let mid = (top + bottom) / 2.0;
    let fill_alpha = if colors.dark { 0.13 } else { 0.10 };
    let mut prev: Option<(Level, f32)> = None;
    for seg in segs {
        let x0 = c.x(seg.start() as f64);
        let x1 = c.x(seg.end() as f64);
        if x1 < c.left || x0 > c.right {
            continue;
        }
        let x0c = x0.max(c.left);
        let x1c = x1.min(c.right);
        match seg {
            Segment::Dense { .. } => {
                c.dense(window, x0c, x1c, top, bottom, row.color);
                prev = None;
            }
            Segment::Stable { change, .. } => {
                let logic = row.format.bit(signal.value(change).as_logic().unwrap_or(Logic::X));
                let level = match logic {
                    Logic::One | Logic::H => Level::High,
                    Logic::Zero | Logic::L => Level::Low,
                    Logic::Z => Level::Z,
                    _ => Level::X,
                };
                let color = if logic.is_weak() {
                    row.color.opacity(0.6)
                } else {
                    row.color
                };
                let ly = match level {
                    Level::High => top,
                    Level::Low => bottom,
                    Level::Z | Level::X => mid,
                };
                match level {
                    Level::High => {
                        c.quad(window, x0c, top, x1c - x0c, bottom - top, row.color.opacity(fill_alpha));
                        c.hline(window, x0c, x1c, top, lw, color);
                    }
                    Level::Low => c.hline(window, x0c, x1c, bottom, lw, color),
                    Level::Z => c.hline(window, x0c, x1c, mid, lw, colors.z),
                    Level::X => {
                        c.quad(window, x0c, top, x1c - x0c, bottom - top, colors.x.opacity(0.22));
                        c.hline(window, x0c, x1c, top, 1.0, colors.x);
                        c.hline(window, x0c, x1c, bottom, 1.0, colors.x);
                    }
                }
                // The edge into this value, when the change is on screen.
                if let Some((plevel, py)) = prev
                    && plevel != level
                    && x0 >= c.left
                {
                    let edge_color = if level == Level::X || plevel == Level::X {
                        colors.x
                    } else if level == Level::Z || plevel == Level::Z {
                        colors.z
                    } else {
                        row.color
                    };
                    let (a, b) = if level == Level::X || plevel == Level::X {
                        (top, bottom)
                    } else {
                        (py, ly)
                    };
                    c.vline(window, x0, a, b, lw, edge_color);
                }
                prev = Some((level, ly));
            }
        }
    }
}

fn paint_events<'a>(
    c: &Ctx,
    row: &RowPaint,
    _signal: &dyn SignalData,
    segs: impl Iterator<Item = Segment> + 'a,
    top: f32,
    bottom: f32,
    window: &mut Window,
) {
    for seg in segs {
        let x = c.x(seg.start() as f64);
        match seg {
            Segment::Dense { .. } => {
                c.dense(window, x, c.x(seg.end() as f64), top, bottom, row.color);
            }
            Segment::Stable { .. } => {
                if x < c.left || x > c.right {
                    continue;
                }
                c.vline(window, x, top, bottom, 1.5, row.color);
                // A small head so single events read as arrows.
                c.quad(window, c.px.snap(x - 2.5), top, 5.0, 2.0, row.color);
            }
        }
    }
}

struct BusPaths {
    stroke: PathBuilder,
    fill: PathBuilder,
    used: bool,
}

impl BusPaths {
    fn new() -> Self {
        Self {
            stroke: PathBuilder::stroke(px(1.0)),
            fill: PathBuilder::fill(),
            used: false,
        }
    }

    fn add(&mut self, pts: &[Point<Pixels>]) {
        self.stroke.add_polygon(pts, true);
        self.fill.add_polygon(pts, true);
        self.used = true;
    }

    fn paint(self, window: &mut Window, color: Hsla, fill_alpha: f32) {
        if !self.used {
            return;
        }
        if let Ok(p) = self.fill.build() {
            window.paint_path(p, color.opacity(fill_alpha));
        }
        if let Ok(p) = self.stroke.build() {
            window.paint_path(p, color);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_bus<'a>(
    c: &Ctx,
    row: &RowPaint,
    signal: &dyn SignalData,
    segs: impl Iterator<Item = Segment> + 'a,
    top: f32,
    bottom: f32,
    window: &mut Window,
    cx: &mut App,
) {
    let colors = c.f.colors;
    let mid = (top + bottom) / 2.0;
    let mut normal = BusPaths::new();
    let mut unknown_x = BusPaths::new();
    let mut unknown_z = BusPaths::new();
    let mut labels: Vec<(String, f32, Hsla)> = Vec::new();
    let text_size = c.f.font_size;
    let text_h = text_size.as_f32() * 1.25;
    let ctx = FormatContext {
        enum_map: row.enum_map.as_deref(),
        time: Some(c.f.time_format),
    };
    for seg in segs {
        let x0 = c.x(seg.start() as f64);
        let x1 = c.x(seg.end() as f64);
        if x1 < c.left - 2.0 || x0 > c.right + 2.0 {
            continue;
        }
        match seg {
            Segment::Dense { .. } => c.dense(window, x0, x1, top, bottom, row.color),
            Segment::Stable { change, .. } => {
                let value = signal.value(change);
                let unknown = value.unknown();
                let slant = ((x1 - x0) / 2.0).min(3.0);
                let pts = [
                    point(px(x0), px(mid)),
                    point(px(x0 + slant), px(top)),
                    point(px(x1 - slant), px(top)),
                    point(px(x1), px(mid)),
                    point(px(x1 - slant), px(bottom)),
                    point(px(x0 + slant), px(bottom)),
                ];
                let color = match unknown {
                    Some(Unknown::HighZ) => {
                        unknown_z.add(&pts);
                        colors.z
                    }
                    Some(Unknown::X) => {
                        unknown_x.add(&pts);
                        colors.x
                    }
                    None => {
                        normal.add(&pts);
                        colors.text
                    }
                };
                // Center the label in the visible part of the value.
                let vx0 = (x0 + slant).max(c.left) + 3.0;
                let vx1 = (x1 - slant).min(c.right) - 3.0;
                let avail = vx1 - vx0;
                let fits = (avail / c.f.char_width).floor() as usize;
                if fits < 1 {
                    continue;
                }
                let text = format_value(&value, &row.format, &ctx);
                let count = text.chars().count();
                let text = if count <= fits {
                    text
                } else if fits >= 3 {
                    let mut t: String = text.chars().take(fits - 1).collect();
                    t.push('\u{2026}');
                    t
                } else {
                    continue;
                };
                let w = c.text_width(text.chars().count());
                labels.push((text, vx0 + (avail - w) / 2.0, color));
            }
        }
    }
    let alpha = if colors.dark { 0.14 } else { 0.10 };
    normal.paint(window, row.color, alpha);
    unknown_x.paint(window, colors.x, 0.22);
    unknown_z.paint(window, colors.z, 0.12);
    let ty = mid - text_h / 2.0;
    for (text, x, color) in labels {
        c.text(window, cx, text, (c.px.snap(x), ty), color, text_size);
    }
}

// Overlay ----------------------------------------------------------------------

fn paint_overlay(c: &Ctx, rows_top: f32, window: &mut Window, cx: &mut App) {
    let colors = c.f.colors;
    let top = c.bounds.top().as_f32();
    let bottom = c.bounds.bottom().as_f32();
    let small = c.f.font_size * 0.9;
    let in_view = |x: f32| x >= c.left - 1.0 && x <= c.right + 1.0;

    // Ruler drag: the range that will be zoomed to.
    if let Some((a, b)) = c.f.zoom_drag {
        let (a, b) = (a.min(b) + c.left, a.max(b) + c.left);
        c.quad(window, a, top, b - a, bottom - top, colors.zoom_region);
        c.vline(window, a, top, bottom, 1.0, colors.muted);
        c.vline(window, b, top, bottom, 1.0, colors.muted);
        let dt = (b - a) as f64 * c.f.viewport.ticks_per_px;
        let label = c.f.time_format.format_delta(dt.round() as i128);
        let w = c.text_width(label.chars().count()) * 0.9;
        if w + 14.0 < b - a {
            c.ruler_label(window, cx, label, (a + b - w) / 2.0, colors.text, colors.zoom_region);
        }
    }

    // Baseline to cursor span in the ruler, with the delta.
    if let (Some(base), Some(cur)) = (c.f.baseline, c.f.cursor) {
        let xa = c.x(base as f64);
        let xb = c.x(cur as f64);
        let (a, b) = (xa.min(xb).max(c.left), xa.max(xb).min(c.right));
        if b > a {
            c.quad(window, a, top, b - a, RULER_HEIGHT, colors.baseline.opacity(0.14));
            // The delta, centered, when it clears the cursor pill at one end.
            let label = c.f.time_format.format_delta(cur as i128 - base as i128);
            let w = c.text_width(label.chars().count()) * 0.9;
            let pill = c.text_width(c.f.time_format.format(cur).chars().count()) + 10.0;
            if b - a > w + pill + 26.0 {
                let x = if xb > xa {
                    a + (b - a - pill / 2.0 - w) / 2.0
                } else {
                    a + pill / 2.0 + (b - a - pill / 2.0 - w) / 2.0
                };
                c.ruler_label(window, cx, label, x, colors.baseline, colors.baseline.opacity(0.22));
            }
        }
    }

    // Markers.
    for m in &c.f.markers {
        let x = c.x(m.time as f64);
        if !in_view(x) {
            continue;
        }
        c.vline(window, x, rows_top, bottom, 1.0, colors.marker.opacity(0.75));
        let label = m.name.to_string();
        let w = c.text_width(label.chars().count()) + 8.0;
        let fx = c.px.snap(x);
        window.paint_quad(
            fill(rect(fx, top + RULER_HEIGHT - 16.0, w, 14.0), colors.marker).corner_radii(Corners {
                top_left: px(0.),
                top_right: px(3.),
                bottom_right: px(3.),
                bottom_left: px(0.),
            }),
        );
        c.vline(window, x, top + RULER_HEIGHT - 16.0, rows_top, 1.0, colors.marker);
        c.text(
            window,
            cx,
            label,
            (fx + 4.0, top + RULER_HEIGHT - 16.0 - 0.5),
            colors.cursor_text,
            small * 0.95,
        );
    }

    // Baseline: dashed.
    if let Some(base) = c.f.baseline {
        let x = c.x(base as f64);
        if in_view(x) {
            let mut y = rows_top;
            while y < bottom {
                c.vline(window, x, y, (y + 4.0).min(bottom), 1.0, colors.baseline);
                y += 7.0;
            }
            c.vline(window, x, top, rows_top, 1.0, colors.baseline);
        }
    }

    // Mouse hover guide.
    if let Some(hx) = c.f.hover_x {
        let x = hx + c.left;
        c.vline(window, x, rows_top, bottom, 1.0, colors.muted.opacity(0.35));
    }

    // Drop indicator for dragged rows.
    if let Some(ix) = c.f.drop_index {
        let y = rows_top + ix as f32 * c.f.row_height - c.f.scroll_y;
        if y >= rows_top - 1.0 && y <= bottom {
            c.quad(window, c.left, y - 1.0, c.width, 2.0, colors.cursor);
        }
    }

    // Cursor and its time pill.
    if let Some(cur) = c.f.cursor {
        let x = c.x(cur as f64);
        if in_view(x) {
            c.vline(window, x, top, bottom, 1.0, colors.cursor);
            let label = c.f.time_format.format(cur);
            let w = c.text_width(label.chars().count()) + 10.0;
            let px0 = (x - w / 2.0).clamp(c.left + 1.0, (c.right - w - 1.0).max(c.left + 1.0));
            window.paint_quad(fill(rect(c.px.snap(px0), top + 3.0, w, 16.0), colors.cursor).corner_radii(px(4.)));
            c.text(
                window,
                cx,
                label,
                (c.px.snap(px0 + 5.0), top + 3.5),
                colors.cursor_text,
                small,
            );
        }
    }

    // Scrollbars last, so nothing covers the thumbs.
    if let Some(bar) = c.f.scrollbars.rows {
        paint_scrollbar(c, ScrollAxis::Rows, bar, window);
    }
    if let Some(bar) = c.f.scrollbars.time {
        paint_scrollbar(c, ScrollAxis::Time, bar, window);
    }
}

/// The strips that take scrollbar clicks, in window coordinates.
pub fn scrollbar_strips(bars: &Scrollbars, bounds: Bounds<Pixels>) -> Vec<Bounds<Pixels>> {
    let (left, top) = (bounds.left().as_f32(), bounds.top().as_f32());
    let (right, bottom) = (bounds.right().as_f32(), bounds.bottom().as_f32());
    let rows = bars
        .rows
        .map(|b| rect(right - BAR_SIZE, top + b.track_start, BAR_SIZE, b.track_len));
    let time = bars
        .time
        .map(|b| rect(left + b.track_start, bottom - BAR_SIZE, b.track_len, BAR_SIZE));
    rows.into_iter().chain(time).collect()
}

/// A thin thumb along the edge, wider over a faint track while hovered or
/// dragged.
fn paint_scrollbar(c: &Ctx, axis: ScrollAxis, bar: Bar, window: &mut Window) {
    let colors = c.f.colors;
    let active = c.f.active_bar == Some(axis);
    let (thickness, inset, alpha) = if active { (8.0, 2.0, 0.65) } else { (4.0, 3.0, 0.4) };
    let (start, len) = bar.thumb();
    // Keep the thumb's rounded ends off the track's ends.
    let (start, len) = (start + 2.0, (len - 4.0).max(thickness));
    let (top, bottom) = (c.bounds.top().as_f32(), c.bounds.bottom().as_f32());
    let (track, thumb) = match axis {
        ScrollAxis::Rows => (
            rect(c.right - BAR_SIZE, top + bar.track_start, BAR_SIZE, bar.track_len),
            rect(c.right - inset - thickness, top + start, thickness, len),
        ),
        ScrollAxis::Time => (
            rect(c.left + bar.track_start, bottom - BAR_SIZE, bar.track_len, BAR_SIZE),
            rect(c.left + start, bottom - inset - thickness, len, thickness),
        ),
    };
    if active {
        window.paint_quad(fill(track, colors.muted.opacity(0.1)));
    }
    window.paint_quad(fill(thumb, colors.muted.opacity(alpha)).corner_radii(px(thickness / 2.0)));
}
