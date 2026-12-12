//! Painting the waveform canvas: ruler, grid, rows, cursor, baseline and markers.
//!
//! Everything here works from a [`Frame`], a snapshot taken in prepaint, so
//! painting never borrows the document. Within one layer GPUI draws quads, then
//! paths, then text, so the overlay (cursor, markers) goes in a second layer.

use std::sync::Arc;

use gpui_kit::*;
use weft_core::analog::{self, Analog, Envelope, Interpolation, Scale, to_f64};
use weft_core::format::{format_value, value_label};
use weft_core::model::{Encoding, EnumMap, Time};
use weft_core::query::{Segment, change_at_from, change_at_near, segments};
use weft_core::timefmt::TimeFormat;
use weft_core::value::{Logic, Unknown, format_real};
use weft_core::{Format, FormatContext, SignalData, Span, ValueNames, Viewport};

use crate::document::Marker;
use crate::theme::WaveColors;
use crate::ui::scrollbar::{BAR_SIZE, Bar, ScrollAxis, Scrollbars};

pub const RULER_HEIGHT: f32 = 28.0;
/// Most ruler ticks drawn in one frame, a guard against bad zoom states.
const MAX_TICKS: usize = 400;

pub struct RowPaint {
    /// Top of the row relative to the top of the rows area, after scrolling.
    pub top: f32,
    /// Height in pixels, a whole number of row units.
    pub height: f32,
    pub signal: Option<Arc<dyn SignalData>>,
    pub encoding: Encoding,
    pub format: Format,
    pub enum_map: Option<Arc<EnumMap>>,
    pub names: Option<ValueNames>,
    pub color: Hsla,
    pub selected: bool,
    /// Set for a group header.
    pub group: Option<GroupLane>,
    /// Set for a signal drawn as a trace of its values.
    pub analog: Option<AnalogLane>,
}

/// How an analog row draws.
pub struct AnalogLane {
    pub settings: Analog,
    /// `None` while it is being built.
    pub envelope: Option<Arc<Envelope>>,
}

/// What a group header's lane shows.
pub struct GroupLane {
    pub collapsed: bool,
    /// Signals whose changes a folded group shows, at most `MAX_ACTIVITY`.
    pub members: Vec<Arc<dyn SignalData>>,
}

/// Most signals a folded group combines into its activity lane. Each costs
/// about as much as drawing its own row.
pub const MAX_ACTIVITY: usize = 256;

pub struct Frame {
    pub viewport: Viewport,
    pub span: Span,
    pub time_format: TimeFormat,
    pub rows: Vec<RowPaint>,
    /// Height of one row unit.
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
    /// Where dragged rows would land, relative to the top of the rows area
    /// after scrolling.
    pub drop_y: Option<f32>,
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

    /// Window x of time `t`, unclamped, for callers that clip themselves.
    fn raw_x(&self, t: Time) -> f64 {
        self.left as f64 + self.f.viewport.x_of(t as f64)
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
    /// Width of a chip holding `text`.
    fn chip_width(&self, text: &str) -> f32 {
        self.text_width(text.chars().count()) * 0.9 + 2.0 * CHIP_PAD
    }

    /// A chip in the ruler lane: its fills painted in order, then its text.
    fn chip(&self, window: &mut Window, cx: &mut App, chip: Chip, text: String, fills: &[Hsla], color: Hsla) {
        let top = self.bounds.top().as_f32() + LANE_TOP;
        let (round, square) = (px(3.), px(0.));
        let corners = match chip.hang {
            Hang::Right => Corners {
                top_left: square,
                top_right: round,
                bottom_right: round,
                bottom_left: square,
            },
            Hang::Left => Corners {
                top_left: round,
                top_right: square,
                bottom_right: square,
                bottom_left: round,
            },
            Hang::Free => Corners::all(px(4.)),
        };
        let x = self.px.snap(chip.x);
        for &f in fills {
            window.paint_quad(fill(rect(x, top, chip.w, LANE_HEIGHT), f).corner_radii(corners));
        }
        let size = self.f.font_size * 0.9;
        self.text(
            window,
            cx,
            text,
            (self.px.snap(chip.x + CHIP_PAD), top + 0.5),
            color,
            size,
        );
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

    let chips = ruler_chips(&c);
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
        paint_ruler(&c, &chips, window, cx);
        window.with_content_mask(Some(ContentMask { bounds: rows_bounds }), |window| {
            paint_grid(&c, rows_top, window);
            for row in &frame.rows {
                let y = rows_top + row.top;
                if row.selected {
                    c.quad(window, left, y, width, row.height, colors.row_selected.opacity(0.45));
                }
                // Row separator, very faint.
                c.hline(window, left, c.right, y + row.height, 1.0, colors.grid.opacity(0.35));
                paint_row(&c, row, y, window, cx);
            }
        });
    });

    window.paint_layer(|window| {
        paint_overlay(&c, &chips, rows_top, window, cx);
    });
    // The zoom drag label gets a layer of its own, so its backing covers
    // the text of everything under it.
    if let Some((a, b)) = frame.zoom_drag {
        window.paint_layer(|window| paint_zoom_label(&c, a + left, b + left, window, cx));
    }
}

fn visible_times(c: &Ctx) -> (Time, Time) {
    let vp = &c.f.viewport;
    let t0 = vp.start.floor().max(c.f.span.start as f64) as Time;
    let t1 = vp.end(c.width as f64).ceil().min(c.f.span.end as f64).max(t0 as f64) as Time;
    (t0, t1)
}

// Ruler and grid --------------------------------------------------------------

fn ruler_step(c: &Ctx) -> f64 {
    c.f.time_format.ruler_step(c.f.viewport.ticks_per_px)
}

/// Times on the canvas, in the unit of the ruler.
fn view_time(c: &Ctx) -> TimeFormat {
    c.f.time_format.at_zoom(c.f.viewport.ticks_per_px)
}

fn paint_ruler(c: &Ctx, chips: &RulerChips, window: &mut Window, cx: &mut App) {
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
        let extent = Chip {
            x: x + 4.0,
            w: c.text_width(label.chars().count()) * 0.9,
            hang: Hang::Free,
        };
        // A label half under the cursor pill or a flag reads as noise.
        if !chips.covers(extent) {
            c.text(window, cx, label, (c.px.snap(x + 4.0), top + 4.0), colors.muted, size);
        }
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

/// The top and bottom of what a row at `y` draws, inside its padding. Tall
/// rows keep the padding of a one unit row.
fn padded(c: &Ctx, y: f32, height: f32) -> (f32, f32) {
    let pad = (c.f.row_height * 0.2).round().max(3.0);
    (y + pad, y + height - pad)
}

fn paint_row(c: &Ctx, row: &RowPaint, y: f32, window: &mut Window, cx: &mut App) {
    if let Some(group) = &row.group {
        paint_group(c, row, group, y, window);
        return;
    }
    let Some(signal) = &row.signal else {
        return;
    };
    if signal.change_count() == 0 {
        return;
    }
    if let Some(lane) = &row.analog {
        paint_analog(c, row, lane, signal.as_ref(), y, window, cx);
        return;
    }
    let (top, bottom) = padded(c, y, row.height);
    let (t0, t1) = visible_times(c);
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

/// A group header lane: a faint band in the group color, and for a folded
/// group a tick wherever one of its signals changes, or a dense band where
/// changes crowd together.
fn paint_group(c: &Ctx, row: &RowPaint, group: &GroupLane, y: f32, window: &mut Window) {
    c.quad(window, c.left, y, c.width, row.height, row.color.opacity(0.06));
    if !group.collapsed || group.members.is_empty() {
        return;
    }
    let (top, bottom) = padded(c, y, row.height);
    let columns = c.width.ceil().max(0.0) as usize + 1;
    let marks = activity(&c.f.viewport, c.f.span, visible_times(c), &group.members, columns);
    // Runs of three or more marked columns read as one dense band.
    let mut i = 0;
    while i < columns {
        if marks[i] == 0 {
            i += 1;
            continue;
        }
        let start = i;
        while i < columns && marks[i] != 0 {
            i += 1;
        }
        let dense = i - start >= 3 || marks[start..i].contains(&2);
        if dense {
            c.dense(window, c.left + start as f32, c.left + i as f32, top, bottom, row.color);
        } else {
            for col in start..i {
                c.vline(window, c.left + col as f32 + 0.5, top, bottom, 1.5, row.color);
            }
        }
    }
}

/// Where the `members` of a folded group change, one cell per pixel column:
/// 0 quiet, 1 a change, 2 changes crowding together. Signals skip the
/// columns whose look is already settled, so a lane full of activity costs
/// about as much as one signal rather than all of them.
fn activity(
    vp: &Viewport,
    span: Span,
    (t0, t1): (Time, Time),
    members: &[Arc<dyn SignalData>],
    columns: usize,
) -> Vec<u8> {
    // The first value of a trace is where it starts, not a change.
    let earliest = t0.max(span.start + 1);
    let crowd = vp.ticks_per_px * 1.5;
    let column_of = |t: Time| vp.x_of(t as f64).floor().max(0.0) as usize;
    let mut cols = Columns::new(columns);
    for signal in members {
        let signal = signal.as_ref();
        let n = signal.change_count();
        let mut col = cols.open(0);
        let mut k = 0;
        while col < columns && n > 0 {
            // The first change in column `col` or after it.
            let t = (vp.time_at(col as f64).ceil().max(0.0) as Time).max(earliest);
            let i = change_at_from(signal, t - 1, k);
            let i = if signal.time_at(i) >= t { i } else { i + 1 };
            if i >= n || signal.time_at(i) > t1 {
                break;
            }
            k = i;
            let at = signal.time_at(i);
            // Rounding can put a change on a column's left edge into the
            // column before. It was searched from `col`, so it belongs to
            // `col` or later, and the walk has to move on from there.
            let ci = column_of(at).max(col);
            if ci >= columns {
                break;
            }
            if cols.settled(ci) {
                col = cols.open(ci);
                continue;
            }
            let next = (i + 1 < n).then(|| signal.time_at(i + 1));
            match next.filter(|&t| ((t - at) as f64) < crowd) {
                Some(t) => {
                    let last = column_of(t).clamp(ci, columns - 1);
                    for j in ci..=last {
                        cols.mark(j, 2);
                    }
                    col = cols.open(last + 1);
                }
                None => {
                    cols.mark(ci, 1);
                    col = cols.open(ci + 1);
                }
            }
        }
        if cols.open(0) == columns {
            break;
        }
    }
    cols.marks
}

/// Activity marks per pixel column, and which columns can still change how
/// they draw. A column is settled once it holds crowded changes or sits in a
/// run of three marked columns, since runs that long draw as one band.
struct Columns {
    marks: Vec<u8>,
    /// Union find links from each settled column toward the next column that
    /// is not, ending at the column count.
    next: Vec<u32>,
}

impl Columns {
    fn new(columns: usize) -> Self {
        Columns {
            marks: vec![0; columns],
            next: (0..=columns as u32).collect(),
        }
    }

    fn settled(&self, col: usize) -> bool {
        self.next[col] as usize != col
    }

    /// The first column at or after `col` that is not settled.
    fn open(&mut self, col: usize) -> usize {
        let mut i = col;
        while self.settled(i) {
            let skip = self.next[self.next[i] as usize];
            self.next[i] = skip;
            i = skip as usize;
        }
        i
    }

    fn settle(&mut self, col: usize) {
        if !self.settled(col) {
            self.next[col] = col as u32 + 1;
        }
    }

    fn mark(&mut self, col: usize, mark: u8) {
        if self.marks[col] >= mark {
            return;
        }
        self.marks[col] = mark;
        if mark == 2 {
            self.settle(col);
        }
        for start in col.saturating_sub(2)..=col {
            if start + 3 > self.marks.len() {
                break;
            }
            if self.marks[start..start + 3].iter().all(|&m| m != 0) {
                (start..start + 3).for_each(|j| self.settle(j));
            }
        }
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
                let value = signal.value(change);
                if value.is_gap() {
                    prev = None;
                    continue;
                }
                let logic = row.format.bit(value.as_logic().unwrap_or(Logic::X));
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
    // Values a value map gives a color, one set of paths per color.
    let mut tinted: Vec<(Hsla, BusPaths)> = Vec::new();
    let mut labels: Vec<(String, f32, Hsla)> = Vec::new();
    let text_size = c.f.font_size;
    let text_h = text_size.as_f32() * 1.25;
    let ctx = FormatContext {
        enum_map: row.enum_map.as_deref(),
        names: row.names.as_ref(),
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
                // Between transactions there is nothing to draw.
                if value.is_gap() {
                    continue;
                }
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
                        match value_label(&value, &row.format, &ctx).and_then(|l| l.color) {
                            Some(mc) => {
                                let tint = colors.map_color(mc);
                                match tinted.iter_mut().find(|(t, _)| *t == tint) {
                                    Some((_, paths)) => paths.add(&pts),
                                    None => {
                                        let mut paths = BusPaths::new();
                                        paths.add(&pts);
                                        tinted.push((tint, paths));
                                    }
                                }
                            }
                            None => normal.add(&pts),
                        }
                        colors.text
                    }
                };
                // Center the label in the visible part of the value.
                let vx0 = (x0 + slant).max(c.left) + 3.0;
                let vx1 = (x1 - slant).min(c.right) - 3.0;
                if vx1 - vx0 < c.f.char_width {
                    continue;
                }
                if let Some((text, x)) = fit_label(c, format_value(&value, &row.format, &ctx), vx0, vx1) {
                    labels.push((text, x, color));
                }
            }
        }
    }
    let alpha = if colors.dark { 0.14 } else { 0.10 };
    normal.paint(window, row.color, alpha);
    for (tint, paths) in tinted {
        paths.paint(window, tint, alpha);
    }
    unknown_x.paint(window, colors.x, 0.22);
    unknown_z.paint(window, colors.z, 0.12);
    let ty = mid - text_h / 2.0;
    for (text, x, color) in labels {
        c.text(window, cx, text, (c.px.snap(x), ty), color, text_size);
    }
}

/// `text` centered between `x0` and `x1`, cut short with an ellipsis when it
/// is too long, or `None` when there is no room for that either.
fn fit_label(c: &Ctx, text: String, x0: f32, x1: f32) -> Option<(String, f32)> {
    let avail = x1 - x0;
    let fits = (avail / c.f.char_width).floor().max(0.0) as usize;
    let count = text.chars().count();
    let text = if count <= fits {
        text
    } else if fits >= 3 {
        let mut t: String = text.chars().take(fits - 1).collect();
        t.push('\u{2026}');
        t
    } else {
        return None;
    };
    let w = c.text_width(text.chars().count());
    Some((text, x0 + (avail - w) / 2.0))
}

// Analog -----------------------------------------------------------------------

/// Width of an analog trace.
const TRACE_WIDTH: f32 = 1.5;

/// Interpolated pieces narrower than this many pixels are drawn as columns.
/// Their slope does not show at that width, and a path with thousands of
/// points takes milliseconds to tessellate.
const NARROW_SLOPE: f64 = 2.0;

/// Where values land between the top and bottom of an analog row.
#[derive(Clone, Copy)]
struct Plot {
    lo: f64,
    hi: f64,
    top: f32,
    bottom: f32,
}

impl Plot {
    fn y(&self, v: f64) -> f32 {
        let f = ((v - self.lo) / (self.hi - self.lo)).clamp(0.0, 1.0);
        self.bottom - f as f32 * (self.bottom - self.top)
    }
}

/// How the values of an analog row map to its lane, or `None` while its
/// envelope is being built.
fn analog_plot(
    c: &Ctx,
    row: &RowPaint,
    lane: &AnalogLane,
    signal: &dyn SignalData,
    top: f32,
    bottom: f32,
) -> Option<Plot> {
    let envelope = lane.envelope.as_ref()?;
    // A signal without a single known value still draws its x spans.
    let whole = envelope.whole().unwrap_or((0.0, 1.0));
    let (lo, hi) = match lane.settings.scale {
        Scale::Signal => whole,
        Scale::Visible => {
            let (t0, t1) = visible_times(c);
            let k0 = signal.change_at(t0).unwrap_or(0);
            let k1 = signal.change_at(t1).map_or(0, |k| k + 1);
            let r = envelope.range(signal, &row.format, k0, k1);
            if r.is_empty() { whole } else { (r.min, r.max) }
        }
    };
    // Infinities pin to the edges rather than flatten everything else.
    let limit = f64::MAX / 4.0;
    let (lo, hi) = (lo.clamp(-limit, limit), hi.clamp(-limit, limit));
    let (lo, hi) = if lo < hi {
        (lo, hi)
    } else {
        // A signal that holds one value draws it across the middle.
        let d = if lo == 0.0 { 1.0 } else { lo.abs() / 2.0 };
        (lo - d, hi + d)
    };
    Some(Plot { lo, hi, top, bottom })
}

/// A bus or real drawn as a trace of its values. Values that hold for a
/// pixel or more are drawn exactly. Where changes crowd closer, each pixel
/// column spans the smallest to the largest value under it, read from the
/// envelope. Columns are logical pixels: device pixel columns cost twice the
/// quads on a Retina screen for little to see.
fn paint_analog(
    c: &Ctx,
    row: &RowPaint,
    lane: &AnalogLane,
    signal: &dyn SignalData,
    y: f32,
    window: &mut Window,
    cx: &mut App,
) {
    let (top, bottom) = padded(c, y, row.height);
    let (Some(envelope), Some(plot)) = (&lane.envelope, analog_plot(c, row, lane, signal, top, bottom)) else {
        // Still building: show where the signal has values, as a dense run.
        c.dense(window, c.x(signal.time_at(0) as f64), c.right, top, bottom, row.color);
        return;
    };
    let colors = c.f.colors;
    let has_zero = plot.lo < 0.0 && plot.hi > 0.0;
    let base = if has_zero { plot.y(0.0) } else { bottom };
    if has_zero {
        c.hline(window, c.left, c.right, base, 1.0, colors.grid);
    }
    let mut trace = Trace {
        c,
        plot,
        base,
        color: row.color,
        fill: row.color.opacity(if colors.dark { 0.12 } else { 0.09 }),
        last: None,
        run: None,
        line: PathBuilder::stroke(px(TRACE_WIDTH)).with_style(PathStyle::Stroke(StrokeOptions {
            line_width: TRACE_WIDTH,
            line_join: LineJoin::Round,
            ..Default::default()
        })),
        area: PathBuilder::fill(),
        pen: None,
        used: false,
        next_column: 0,
    };
    let linear = lane.settings.interpolation == Interpolation::Linear;
    let n = signal.change_count();
    let (t0, t1) = visible_times(c);
    // The changes are walked here rather than through `segments`, which
    // would search the dense runs once more only to find where they end.
    let column_dt = c.f.viewport.ticks_per_px;
    let ctx = FormatContext {
        enum_map: row.enum_map.as_deref(),
        names: row.names.as_ref(),
        time: Some(c.f.time_format),
    };
    // An x label is centered on its band. A z is a line through the
    // middle, so its label sits above it.
    let size = c.f.font_size;
    let text_h = size.as_f32() * 1.25;
    let mid = (plot.top + plot.bottom) / 2.0;
    let mut labels: Vec<(String, (f32, f32), Hsla)> = Vec::new();
    let mut k = signal.change_at(t0).unwrap_or(0);
    while k < n {
        let start = signal.time_at(k);
        if start > t1 {
            break;
        }
        let end = if k + 1 < n {
            signal.time_at(k + 1)
        } else {
            c.f.span.end.max(start)
        };
        if k + 1 < n && ((end - start) as f64) < column_dt {
            k = trace.dense(window, signal, envelope, &row.format, k);
            continue;
        }
        let value = signal.value(k);
        match to_f64(&value, &row.format) {
            None if value.is_gap() => trace.gap(window),
            None => {
                let kind = value.unknown();
                if let Some((a, b)) = trace.unknown(window, c.x(start as f64), c.x(end as f64), kind) {
                    // Named like the bus rows name it, so it reads as a value
                    // and not as a smudge. Just the letter when that is too long.
                    let (letter, color, y) = match kind {
                        Some(Unknown::HighZ) => ("z", colors.z, mid - text_h - 1.0),
                        _ => ("x", colors.x, mid - text_h / 2.0),
                    };
                    let (a, b) = (a + 1.5, b - 1.5);
                    let label = (b - a >= c.f.char_width)
                        .then(|| fit_label(c, format_value(&value, &row.format, &ctx), a, b))
                        .flatten()
                        .or_else(|| fit_label(c, letter.to_string(), a, b));
                    if let Some((text, x)) = label {
                        labels.push((text, (c.px.snap(x), y), color));
                    }
                }
            }
            Some(v) if linear => {
                // Toward the next value. An unknown one holds this value
                // until it starts.
                let next = (k + 1 < n)
                    .then(|| to_f64(&signal.value(k + 1), &row.format))
                    .flatten()
                    .unwrap_or(v);
                trace.slope(window, c.raw_x(start), v, c.raw_x(end), next);
            }
            Some(v) => trace.step(window, c.x(start as f64), c.x(end as f64), v),
        }
        k += 1;
    }
    trace.finish(window);
    for (text, at, color) in labels {
        c.text(window, cx, text, at, color, size);
    }
}

/// The top and bottom of the scale of each analog row tall enough to spare
/// the room. They go in the overlay, so the traces never cross them.
fn paint_analog_scales(c: &Ctx, rows_top: f32, window: &mut Window, cx: &mut App) {
    let size = c.f.font_size * 0.85;
    let text_h = size.as_f32() * 1.25;
    for row in &c.f.rows {
        let (Some(lane), Some(signal)) = (&row.analog, &row.signal) else {
            continue;
        };
        if row.height < 2.0 * c.f.row_height - 0.5 {
            continue;
        }
        let y = rows_top + row.top;
        let (top, bottom) = padded(c, y, row.height);
        let Some(plot) = analog_plot(c, row, lane, signal.as_ref(), top, bottom) else {
            continue;
        };
        for (v, ty) in [(plot.hi, y + 1.0), (plot.lo, y + row.height - 1.0 - text_h)] {
            let text = format_real(v);
            let x = c.px.snap(c.left + 2.0);
            let w = c.text_width(text.chars().count()) * 0.85 + 6.0;
            window.paint_quad(fill(rect(x, ty, w, text_h), c.f.colors.bg.opacity(0.8)).corner_radii(px(3.)));
            c.text(window, cx, text, (x + 3.0, ty), c.f.colors.muted, size);
        }
    }
}

/// The pieces of one row's analog trace. Steps and dense columns are quads,
/// interpolated lines one path, with a faint area under the trace.
struct Trace<'a> {
    c: &'a Ctx<'a>,
    plot: Plot,
    /// Where the area under the trace ends: zero, or the bottom of the lane.
    base: f32,
    color: Hsla,
    fill: Hsla,
    /// The top and bottom of the last piece, so the next one can join it.
    /// `None` after an unknown value.
    last: Option<(f32, f32)>,
    /// Dense columns waiting to be drawn, merged while they match.
    run: Option<Column>,
    line: PathBuilder,
    area: PathBuilder,
    /// The end of the line so far.
    pen: Option<Point<Pixels>>,
    used: bool,
    /// The first pixel column after the dense columns drawn so far.
    /// Values that follow start no further left.
    next_column: i64,
}

#[derive(Clone, Copy, PartialEq)]
struct Column {
    x0: f32,
    x1: f32,
    top: f32,
    bottom: f32,
    /// Whether the column holds a known value, drawn from `top` to `bottom`.
    known: bool,
    /// Whether it holds an x or z.
    unknown: bool,
}

impl Trace<'_> {
    /// Where the next piece may start: the canvas edge, or the end of the
    /// dense columns before it.
    fn drawn_to(&self) -> f32 {
        self.c.left + self.next_column as f32
    }

    /// A vertical stroke at `x` from the last piece to `y`, so the trace has
    /// no gaps.
    fn join(&self, window: &mut Window, x: f32, y: f32) {
        let Some((a, b)) = self.last else {
            return;
        };
        if (a..=b).contains(&y) || x < self.c.left - 1.0 {
            return;
        }
        let from = y.clamp(a, b);
        let w = TRACE_WIDTH / 2.0;
        self.c
            .vline(window, x, from.min(y) - w, from.max(y) + w, TRACE_WIDTH, self.color);
    }

    /// A value held from `x0` to `x1`.
    fn step(&mut self, window: &mut Window, x0: f32, x1: f32, v: f64) {
        self.flush(window);
        let c = self.c;
        let y = self.plot.y(v);
        let (a, b) = (c.px.snap(x0.max(self.drawn_to())), c.px.snap(x1.min(c.right + 2.0)));
        if b > a {
            c.quad(window, a, y.min(self.base), b - a, (self.base - y).abs(), self.fill);
            c.hline(window, a, b, y, TRACE_WIDTH, self.color);
            self.join(window, a, y);
        }
        self.last = Some((y, y));
    }

    /// A straight line from `va` at `xa` to `vb` at `xb`.
    fn slope(&mut self, window: &mut Window, xa: f64, va: f64, xb: f64, vb: f64) {
        let c = self.c;
        let (ya, yb) = (self.plot.y(va), self.plot.y(vb));
        // Clipped just outside the canvas, so far off points never reach
        // the tessellator.
        if xb - xa < NARROW_SLOPE {
            let (x0, x1) = (
                xa.max(self.drawn_to() as f64) as f32,
                xb.min(c.right as f64 + 2.0) as f32,
            );
            if x1 > x0 {
                self.push_column(window, x0, x1, Some((ya.min(yb), ya.max(yb))), false);
            }
            self.pen = None;
            return;
        }
        self.flush(window);
        let Some((xa, ya, xb, yb)) = clip(xa, ya, xb, yb, self.drawn_to() as f64, c.right as f64 + 2.0) else {
            self.last = Some((yb, yb));
            return;
        };
        self.join(window, xa, ya);
        let (pa, pb) = (point(px(xa), px(ya)), point(px(xb), px(yb)));
        if self.pen != Some(pa) {
            self.line.move_to(pa);
        }
        self.line.line_to(pb);
        self.pen = Some(pb);
        let (ba, bb) = (point(px(xb), px(self.base)), point(px(xa), px(self.base)));
        self.area.add_polygon(&[pa, pb, ba, bb], true);
        self.used = true;
        self.last = Some((yb, yb));
    }

    /// Lifts the pen over a gap between transactions, which draws nothing.
    fn gap(&mut self, window: &mut Window) {
        self.flush(window);
        self.last = None;
        self.pen = None;
    }

    /// An x or z value from `x0` to `x1`. The trace breaks there. Returns
    /// the part that is drawn, if any.
    fn unknown(&mut self, window: &mut Window, x0: f32, x1: f32, kind: Option<Unknown>) -> Option<(f32, f32)> {
        self.flush(window);
        self.last = None;
        self.pen = None;
        let c = self.c;
        let colors = c.f.colors;
        let (a, b) = (x0.max(self.drawn_to()), x1.min(c.right));
        if b <= a {
            return None;
        }
        let (top, bottom) = (self.plot.top, self.plot.bottom);
        if matches!(kind, Some(Unknown::HighZ)) {
            c.hline(window, a, b, (top + bottom) / 2.0, TRACE_WIDTH, colors.z);
        } else {
            c.quad(window, a, top, b - a, bottom - top, colors.x.opacity(0.22));
            c.hline(window, a, b, top, 1.0, colors.x);
            c.hline(window, a, b, bottom, 1.0, colors.x);
        }
        Some((a, b))
    }

    /// Changes too close to draw one by one, from change `k` on: a column
    /// per pixel from the smallest to the largest value under it,
    /// until a value holds across a whole column. Returns the change to go
    /// on from, which never makes the caller draw a column twice.
    fn dense(
        &mut self,
        window: &mut Window,
        signal: &dyn SignalData,
        envelope: &Envelope,
        format: &Format,
        k: usize,
    ) -> usize {
        let c = self.c;
        let vp = &c.f.viewport;
        let column_x = |i: i64| c.left + i as f32;
        let time = |x: f32| (vp.start + (x - c.left) as f64 * vp.ticks_per_px).max(0.0);
        let last = (c.right - c.left).ceil() as i64;
        let mut i = ((c.x(signal.time_at(k) as f64) - c.left).floor() as i64).max(self.next_column);
        // Each column runs from the value in effect at its left edge through
        // the last change before its right edge. Neighbouring columns share
        // an edge, so each search starts near where the one before ended.
        let mut k0 = change_at_near(signal, time(column_x(i)) as Time, 0, k);
        let mut width = 0;
        while i < last {
            let right = time(column_x(i + 1));
            // Columns tend to hold as many changes as the one before.
            let k1 = change_at_near(signal, (right.ceil() as Time).saturating_sub(1), k0, k0 + width);
            let r = envelope.range(signal, format, k0, k1 + 1);
            self.column(window, column_x(i), column_x(i + 1), r);
            i += 1;
            self.next_column = i;
            if k1 == k0 {
                return k0;
            }
            width = k1 - k0;
            k0 = change_at_from(signal, right as Time, k1);
        }
        signal.change_count()
    }

    fn column(&mut self, window: &mut Window, x0: f32, x1: f32, r: analog::Range) {
        let ys = (!r.is_empty()).then(|| (self.plot.y(r.max), self.plot.y(r.min)));
        self.push_column(window, x0, x1, ys, r.unknown);
    }

    /// A column from `x0` to `x1` spanning `ys`, top and bottom, or no known
    /// value. Columns that match the one before merge into one quad.
    fn push_column(&mut self, window: &mut Window, x0: f32, x1: f32, ys: Option<(f32, f32)>, unknown: bool) {
        // On device pixels, so neighbouring columns meet without a seam.
        let px = self.c.px;
        let (x0, x1) = (px.snap(x0), px.snap(x1).max(px.snap(x0) + px.line(1.0)));
        let mut col = Column {
            x0,
            x1,
            top: 0.0,
            bottom: 0.0,
            known: ys.is_some(),
            unknown,
        };
        if let Some((top, bottom)) = ys {
            // Reach back to the last piece so the trace stays connected.
            let (mut a, mut b) = self
                .last
                .map_or((top, bottom), |(pa, pb)| (top.min(pb), bottom.max(pa)));
            // At least as thick as the trace elsewhere.
            if b - a < TRACE_WIDTH {
                let mid = (a + b) / 2.0;
                (a, b) = (mid - TRACE_WIDTH / 2.0, mid + TRACE_WIDTH / 2.0);
            }
            (col.top, col.bottom) = (self.c.px.snap(a), self.c.px.snap(b));
            self.last = Some((top, bottom));
        } else {
            self.last = None;
        }
        match &mut self.run {
            Some(run)
                if run.x1 == x0
                    && (run.top, run.bottom, run.known, run.unknown)
                        == (col.top, col.bottom, col.known, col.unknown) =>
            {
                run.x1 = x1;
            }
            _ => {
                self.flush(window);
                self.run = Some(col);
            }
        }
    }

    fn flush(&mut self, window: &mut Window) {
        let Some(col) = self.run.take() else {
            return;
        };
        let c = self.c;
        let w = col.x1 - col.x0;
        let (top, bottom) = (self.plot.top, self.plot.bottom);
        if col.unknown {
            c.quad(window, col.x0, top, w, bottom - top, c.f.colors.x.opacity(0.22));
        }
        if col.known {
            let (a, b) = (col.top.min(self.base), col.bottom.max(self.base));
            c.quad(window, col.x0, a, w, b - a, self.fill);
            c.quad(window, col.x0, col.top, w, col.bottom - col.top, self.color);
        }
    }

    fn finish(mut self, window: &mut Window) {
        self.flush(window);
        if !self.used {
            return;
        }
        if let Ok(p) = self.area.build() {
            window.paint_path(p, self.fill);
        }
        if let Ok(p) = self.line.build() {
            window.paint_path(p, self.color);
        }
    }
}

/// The part of the line from (`xa`, `ya`) to (`xb`, `yb`) between `x = lo`
/// and `x = hi`.
fn clip(xa: f64, ya: f32, xb: f64, yb: f32, lo: f64, hi: f64) -> Option<(f32, f32, f32, f32)> {
    if xb < lo || xa > hi || xb < xa {
        return None;
    }
    let at = |x: f64| {
        if xb > xa {
            ya + ((x - xa) / (xb - xa)) as f32 * (yb - ya)
        } else {
            ya
        }
    };
    let (x0, x1) = (xa.max(lo), xb.min(hi));
    Some((x0 as f32, at(x0), x1 as f32, at(x1)))
}

/// A dot where the cursor crosses each analog trace.
fn paint_analog_dots(c: &Ctx, rows_top: f32, cursor: Time, window: &mut Window) {
    let x = c.x(cursor as f64);
    for row in &c.f.rows {
        let (Some(lane), Some(signal)) = (&row.analog, &row.signal) else {
            continue;
        };
        let (top, bottom) = padded(c, rows_top + row.top, row.height);
        let Some(plot) = analog_plot(c, row, lane, signal.as_ref(), top, bottom) else {
            continue;
        };
        let Some(v) = analog_value_at(signal.as_ref(), &row.format, lane.settings, cursor) else {
            continue;
        };
        let y = plot.y(v);
        let r = 3.5;
        let ring = r + 1.5;
        window.paint_quad(fill(rect(x - ring, y - ring, 2.0 * ring, 2.0 * ring), c.f.colors.bg).corner_radii(px(ring)));
        window.paint_quad(fill(rect(x - r, y - r, 2.0 * r, 2.0 * r), row.color).corner_radii(px(r)));
    }
}

/// The value an analog trace shows at `t`: the value in effect, or for an
/// interpolated trace the point on the line toward the next one.
fn analog_value_at(signal: &dyn SignalData, format: &Format, settings: Analog, t: Time) -> Option<f64> {
    let k = signal.change_at(t)?;
    let v = to_f64(&signal.value(k), format)?;
    if settings.interpolation == Interpolation::Step || k + 1 >= signal.change_count() {
        return Some(v);
    }
    let Some(next) = to_f64(&signal.value(k + 1), format) else {
        return Some(v);
    };
    let (ta, tb) = (signal.time_at(k), signal.time_at(k + 1));
    let f = if tb > ta {
        (t - ta) as f64 / (tb - ta) as f64
    } else {
        0.0
    };
    Some(v + (next - v) * f)
}

// Overlay ----------------------------------------------------------------------

fn paint_overlay(c: &Ctx, chips: &RulerChips, rows_top: f32, window: &mut Window, cx: &mut App) {
    let colors = c.f.colors;
    let top = c.bounds.top().as_f32();
    let bottom = c.bounds.bottom().as_f32();
    let in_view = |x: f32| x >= c.left - 1.0 && x <= c.right + 1.0;
    let rows = Bounds::new(
        point(c.bounds.left(), px(rows_top)),
        size(px(c.width), px(bottom - rows_top)),
    );
    window.with_content_mask(Some(ContentMask { bounds: rows }), |window| {
        paint_analog_scales(c, rows_top, window, cx);
    });

    // Ruler drag: the range that will be zoomed to. Its label comes later.
    if let Some((a, b)) = c.f.zoom_drag {
        let (a, b) = (a.min(b) + c.left, a.max(b) + c.left);
        c.quad(window, a, top, b - a, bottom - top, colors.zoom_region);
        c.vline(window, a, top, bottom, 1.0, colors.muted);
        c.vline(window, b, top, bottom, 1.0, colors.muted);
    }

    // Baseline to cursor span in the ruler, with the delta.
    if let (Some(base), Some(cur)) = (c.f.baseline, c.f.cursor) {
        let xa = c.x(base as f64);
        let xb = c.x(cur as f64);
        let (a, b) = (xa.min(xb).max(c.left), xa.max(xb).min(c.right));
        if b > a {
            c.quad(window, a, top, b - a, RULER_HEIGHT, colors.baseline.opacity(0.14));
        }
    }
    if let Some((chip, text)) = &chips.delta {
        let fills = [colors.ruler_bg, colors.baseline.opacity(0.22)];
        c.chip(window, cx, *chip, text.clone(), &fills, colors.baseline);
    }

    // Markers, each line with its flag when the lane has room for it.
    for flag in &chips.flags {
        c.vline(window, flag.line, rows_top, bottom, 1.0, colors.marker.opacity(0.75));
        c.vline(window, flag.line, top + LANE_TOP, rows_top, 1.0, colors.marker);
        if let Some(chip) = flag.chip {
            c.chip(
                window,
                cx,
                chip,
                flag.text.clone(),
                &[colors.marker],
                colors.cursor_text,
            );
        }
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
    if let Some(dy) = c.f.drop_y {
        let y = rows_top + dy;
        if y >= rows_top - 1.0 && y <= bottom {
            c.quad(window, c.left, y - 1.0, c.width, 2.0, colors.cursor);
        }
    }

    // Cursor and its time pill, and where it crosses analog traces.
    if let Some(cur) = c.f.cursor {
        let x = c.x(cur as f64);
        if in_view(x) {
            c.vline(window, x, top, bottom, 1.0, colors.cursor);
            window.with_content_mask(Some(ContentMask { bounds: rows }), |window| {
                paint_analog_dots(c, rows_top, cur, window);
            });
        }
    }
    if let Some((chip, text)) = &chips.pill {
        c.chip(window, cx, *chip, text.clone(), &[colors.cursor], colors.cursor_text);
    }

    // Scrollbars last, so nothing covers the thumbs.
    if let Some(bar) = c.f.scrollbars.rows {
        paint_scrollbar(c, ScrollAxis::Rows, bar, window);
    }
    if let Some(bar) = c.f.scrollbars.time {
        paint_scrollbar(c, ScrollAxis::Time, bar, window);
    }
}

fn paint_zoom_label(c: &Ctx, a: f32, b: f32, window: &mut Window, cx: &mut App) {
    let (a, b) = (a.min(b), a.max(b));
    let dt = (b - a) as f64 * c.f.viewport.ticks_per_px;
    let text = view_time(c).format_delta(dt.round() as i128);
    let w = c.chip_width(&text);
    if w + 4.0 < b - a {
        let chip = Chip {
            x: (a + b - w) / 2.0,
            w,
            hang: Hang::Free,
        };
        let colors = c.f.colors;
        c.chip(
            window,
            cx,
            chip,
            text,
            &[colors.ruler_bg, colors.zoom_region],
            colors.text,
        );
    }
}

// Ruler chips -------------------------------------------------------------------

/// The label lane along the top of the ruler, relative to the ruler's top.
const LANE_TOP: f32 = 3.0;
const LANE_HEIGHT: f32 = 16.0;
/// Space between a chip's edge and its text.
const CHIP_PAD: f32 = 5.0;
/// Space kept between chips, and between chips and tick labels.
const CHIP_GAP: f32 = 3.0;

/// Which side of its line a chip hangs on. A free chip is centered on its
/// line or moved off it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Hang {
    Right,
    Left,
    Free,
}

/// A box in the label lane, by its left edge and width.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Chip {
    x: f32,
    w: f32,
    hang: Hang,
}

impl Chip {
    fn right(&self) -> f32 {
        self.x + self.w
    }

    /// Whether `other` comes within `CHIP_GAP` of this chip. Half a pixel of
    /// slack lets chips placed exactly one gap apart pass.
    fn hits(&self, other: &Chip) -> bool {
        other.x + 0.5 < self.right() + CHIP_GAP && other.right() - 0.5 > self.x - CHIP_GAP
    }
}

struct Flag {
    /// Window x of the marker line.
    line: f32,
    chip: Option<Chip>,
    text: String,
}

/// What the overlay puts in the ruler's label lane: the cursor pill, marker
/// flags and the baseline delta. Laid out before painting so none of them
/// overlap and tick labels can stay clear of them.
struct RulerChips {
    pill: Option<(Chip, String)>,
    flags: Vec<Flag>,
    delta: Option<(Chip, String)>,
}

impl RulerChips {
    fn covers(&self, extent: Chip) -> bool {
        let flags = self.flags.iter().filter_map(|f| f.chip);
        let mut all = self.pill.iter().chain(&self.delta).map(|p| p.0).chain(flags);
        all.any(|chip| chip.hits(&extent))
    }
}

fn ruler_chips(c: &Ctx) -> RulerChips {
    let lane = (c.left + 1.0, c.right - 1.0);
    let in_view = |x: f32| x >= c.left - 1.0 && x <= c.right + 1.0;

    // The cursor pill comes first and is centered on the cursor.
    let pill =
        c.f.cursor
            .map(|t| (t, c.x(t as f64)))
            .filter(|(_, x)| in_view(*x))
            .map(|(t, x)| {
                let text = view_time(c).format(t);
                let w = c.chip_width(&text);
                let chip = Chip {
                    x: (x - w / 2.0).clamp(lane.0, (lane.1 - w).max(lane.0)),
                    w,
                    hang: Hang::Free,
                };
                (chip, text)
            });
    let pill_chip = pill.as_ref().map(|p| p.0);

    let mut markers: Vec<(f32, &Marker)> =
        c.f.markers
            .iter()
            .map(|m| (c.x(m.time as f64), m))
            .filter(|(x, _)| in_view(*x))
            .collect();
    markers.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut taken: Vec<Chip> = pill_chip.into_iter().collect();
    let flags = markers
        .into_iter()
        .map(|(line, m)| {
            let text = m.name.to_string();
            let chip = place_flag(line, c.chip_width(&text), &taken, pill_chip, lane);
            taken.extend(chip);
            Flag { line, chip, text }
        })
        .collect();

    // The delta between baseline and cursor, centered in the part of their
    // span the pill leaves free, when it fits there.
    let delta = match (c.f.baseline, c.f.cursor) {
        (Some(base), Some(cur)) => {
            let (xa, xb) = (c.x(base as f64), c.x(cur as f64));
            let (mut a, mut b) = (xa.min(xb).max(c.left), xa.max(xb).min(c.right));
            if let Some(p) = pill_chip {
                if xb > xa {
                    b = b.min(p.x);
                } else {
                    a = a.max(p.right());
                }
            }
            let text = view_time(c).format_delta(cur as i128 - base as i128);
            let w = c.chip_width(&text);
            let chip = Chip {
                x: (a + b - w) / 2.0,
                w,
                hang: Hang::Free,
            };
            let fits = b - a >= w + 2.0 * CHIP_GAP + 8.0 && !taken.iter().any(|t| t.hits(&chip));
            fits.then_some((chip, text))
        }
        _ => None,
    };

    RulerChips { pill, flags, delta }
}

/// Where the flag for a marker line at `x` goes: hanging right of the line,
/// else left of it, else beside the cursor pill when the pill is what is in
/// the way. `None` when there is no room, and the marker shows as its line.
fn place_flag(x: f32, w: f32, taken: &[Chip], pill: Option<Chip>, (lo, hi): (f32, f32)) -> Option<Chip> {
    let mut options = vec![
        Chip {
            x,
            w,
            hang: Hang::Right,
        },
        Chip {
            x: x - w,
            w,
            hang: Hang::Left,
        },
    ];
    if let Some(p) = pill.filter(|p| x > p.x - w - CHIP_GAP && x < p.right() + w + CHIP_GAP) {
        let after = Chip {
            x: p.right() + CHIP_GAP,
            w,
            hang: Hang::Free,
        };
        let before = Chip {
            x: p.x - CHIP_GAP - w,
            w,
            hang: Hang::Free,
        };
        if x >= p.x + p.w / 2.0 {
            options.extend([after, before]);
        } else {
            options.extend([before, after]);
        }
    }
    options
        .into_iter()
        .find(|o| o.x >= lo && o.right() <= hi && !taken.iter().any(|t| t.hits(o)))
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

#[cfg(test)]
mod tests {
    // Not `super::*` together with a gpui glob: that would shadow `#[test]`.
    use super::{CHIP_GAP, Chip, Columns, Hang, activity, place_flag};
    use std::sync::Arc;
    use std::time::Duration;
    use weft_core::model::Time;
    use weft_core::{SignalData, Span, Value, Viewport};

    const LANE: (f32, f32) = (0.0, 500.0);

    fn chip(x: f32, w: f32) -> Chip {
        Chip { x, w, hang: Hang::Free }
    }

    /// Changes at the given times.
    struct Changes(Vec<Time>);

    impl SignalData for Changes {
        fn change_count(&self) -> usize {
            self.0.len()
        }
        fn time_at(&self, k: usize) -> Time {
            self.0[k]
        }
        fn value(&self, _k: usize) -> Value<'_> {
            Value::Event
        }
    }

    #[test]
    fn activity_moves_past_columns_that_round_down() {
        // 30 * 153.3 rounds to 4599, and 4599 / 153.3 to just under 30, so
        // a change at 4599 maps back into column 29. That once stalled the
        // walk on column 30 for good.
        let vp = Viewport {
            start: 0.0,
            ticks_per_px: 153.3,
        };
        let end = 20_000;
        let span = Span { start: 0, end };
        let columns = (end as f64 / vp.ticks_per_px).ceil() as usize + 1;
        let every_tick: Arc<dyn SignalData> = Arc::new(Changes((0..=end).collect()));
        let sparse: Arc<dyn SignalData> = Arc::new(Changes((0..=end).step_by(1000).collect()));
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let crowded = activity(&vp, span, (0, end), &[every_tick], columns);
            let apart = activity(&vp, span, (0, end), &[sparse.clone(), sparse], columns);
            tx.send((crowded, apart)).ok();
        });
        let (crowded, apart) = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("activity never finished");
        assert!(crowded[..columns - 1].iter().all(|&m| m == 2), "{crowded:?}");
        // The first change is where the trace starts, not a change.
        let expected: Vec<usize> = (1000..=end)
            .step_by(1000)
            .map(|t| (t as f64 / 153.3) as usize)
            .collect();
        let marked: Vec<usize> = (0..columns).filter(|&i| apart[i] != 0).collect();
        assert_eq!(marked, expected);
        assert!(expected.iter().all(|&i| apart[i] == 1));
    }

    #[test]
    fn activity_columns_settle() {
        let mut c = Columns::new(10);
        assert_eq!(c.open(0), 0);
        // A lone change can still turn into a band.
        c.mark(1, 1);
        assert!(!c.settled(1));
        // Crowded changes settle at once.
        c.mark(5, 2);
        assert!(c.settled(5));
        assert_eq!(c.open(5), 6);
        // A third column in a row settles the run.
        c.mark(2, 1);
        assert!(!c.settled(2));
        c.mark(3, 1);
        assert!((1..=3).all(|i| c.settled(i)));
        assert_eq!(c.open(1), 4);
        // Filling the gap joins the runs, and the end of the lane is reached.
        c.mark(4, 1);
        assert_eq!(c.open(0), 0);
        assert_eq!(c.open(1), 6);
        for i in [0, 6, 7, 8, 9] {
            c.mark(i, 2);
        }
        assert_eq!(c.open(0), 10);
    }

    #[test]
    fn a_flag_on_the_cursor_sits_beside_the_pill() {
        // The cursor at 200 with its pill centered on it, a marker right there.
        let pill = chip(175.0, 50.0);
        let flag = place_flag(200.0, 30.0, &[pill], Some(pill), LANE).unwrap();
        assert_eq!(flag, chip(225.0 + CHIP_GAP, 30.0));
        // A marker just left of the cursor goes before the pill.
        let flag = place_flag(190.0, 30.0, &[pill], Some(pill), LANE).unwrap();
        assert_eq!(flag, chip(175.0 - CHIP_GAP - 30.0, 30.0));
    }

    #[test]
    fn a_flag_hangs_right_then_left_of_its_line() {
        let flag = place_flag(100.0, 30.0, &[], None, LANE).unwrap();
        assert_eq!(flag.hang, Hang::Right);
        assert_eq!(flag.x, 100.0);
        // At the right edge it flips.
        let flag = place_flag(490.0, 30.0, &[], None, LANE).unwrap();
        assert_eq!((flag.hang, flag.x), (Hang::Left, 460.0));
        // A flag already right of the line pushes the next one left.
        let first = Chip {
            x: 120.0,
            w: 30.0,
            hang: Hang::Right,
        };
        let flag = place_flag(110.0, 30.0, &[first], None, LANE).unwrap();
        assert_eq!((flag.hang, flag.x), (Hang::Left, 80.0));
    }

    #[test]
    fn a_crowded_flag_shows_as_its_line_alone() {
        let taken = [chip(60.0, 40.0), chip(100.0, 40.0)];
        assert_eq!(place_flag(100.0, 30.0, &taken, None, LANE), None);
    }

    #[test]
    fn chips_keep_a_gap() {
        let a = chip(0.0, 10.0);
        assert!(a.hits(&chip(10.0 + CHIP_GAP - 1.0, 5.0)));
        assert!(!a.hits(&chip(10.0 + CHIP_GAP, 5.0)));
        assert!(!a.hits(&chip(-5.0 - CHIP_GAP, 5.0)));
    }
}
