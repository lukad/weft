//! The waveform area: signal names, values at the cursor and the canvas.
//!
//! The three columns share one vertical scroll offset (`Document::scroll_y`),
//! so rows line up without syncing separate scroll containers.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use anyhow::Context as _;

use gpui_kit::component::input::{Input, InputState, NumberInput};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::*;
use weft_core::analog::{Analog, Interpolation, Scale};
use weft_core::derive::{self, DecoderSpec};
use weft_core::format::{Gray, MAX_FRAC_BITS};
use weft_core::format::{format_value, value_label};
use weft_core::model::{Encoding, Time};
use weft_core::value::Unknown;
use weft_core::{FilterSpec, Format, Radix, VarId};

use crate::actions::*;
use crate::document::{
    DecodeState, Document, EditStart, FilterState, NamesChoice, Row, RowId, SelectMode, SignalRow, Source, map_name,
};
use crate::layout::Line;
use crate::outline::Slot;
use crate::settings::Store;
use crate::theme::{SIGNAL_COLOR_NAMES, WaveColors};

use crate::ui::export::{self, ImageFormat, NameRow, Sheet, SheetColors};
use crate::ui::hierarchy::{DecoderDrag, VarDrag};
use crate::ui::paint::{self, AnalogLane, Frame, GroupLane, MAX_ACTIVITY, RULER_HEIGHT, RowPaint};
use crate::ui::scroll_gesture::{ScrollGesture, ScrollMode};
use crate::ui::scrollbar::{Extent, ScrollAxis, Scrollbars};
use crate::ui::surface::WindowSurface;
use crate::ui::{decoder_dialog, filter_dialog, jump_dialog};

const MIN_NAMES: f32 = 90.0;
const MIN_VALUES: f32 = 60.0;
const CANVAS_FONT_SIZE: f32 = 12.0;
/// The heights the row menu offers, in row units.
const ROW_HEIGHTS: [u8; 6] = [1, 2, 3, 4, 6, 8];
/// Left padding of a name, and the indent of each group level.
const NAME_PAD: f32 = 8.0;
/// Longest a picture waits for rows out of view to load and decode.
const PICTURE_WAIT: Duration = Duration::from_secs(60);
const INDENT: f32 = 14.0;

/// Where dragged rows or signals would land.
#[derive(Clone, Copy, Debug, PartialEq)]
struct DropTarget {
    /// The line boundary, for drawing.
    boundary: usize,
    slot: Slot,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum CanvasDrag {
    Cursor,
    Zoom {
        start_x: f32,
        x: f32,
    },
    Marker {
        id: u32,
    },
    Baseline,
    Pan {
        last_x: f32,
    },
    /// A scrollbar thumb held `grab` pixels from its start.
    Scroll {
        axis: ScrollAxis,
        grab: f32,
    },
}

#[derive(Clone, Copy)]
enum Column {
    Names,
    Values,
}

#[derive(Clone)]
struct ColumnResize(Column);

/// Rows being dragged to a new position.
#[derive(Clone)]
pub struct RowDrag {
    ids: Vec<RowId>,
    label: SharedString,
}

struct DragLabel(SharedString);

impl Render for DragLabel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .px_2()
            .py_1()
            .rounded(theme.radius)
            .bg(theme.popover)
            .border_1()
            .border_color(theme.border)
            .text_xs()
            .text_color(theme.popover_foreground)
            .shadow_md()
            .child(self.0.clone())
    }
}

struct Empty;

impl Render for Empty {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

pub struct WaveView {
    doc: Entity<Document>,
    focus: FocusHandle,
    names_width: f32,
    values_width: f32,
    /// Canvas bounds from the last prepaint, in window coordinates.
    canvas_bounds: Rc<Cell<Bounds<Pixels>>>,
    scroll_gesture: ScrollGesture,
    drag: Option<CanvasDrag>,
    /// The state before a marker or baseline drag, so the whole drag is one
    /// undo step.
    drag_edit: Option<EditStart>,
    hover_x: Option<f32>,
    /// The scrollbar under the mouse, drawn wider.
    hover_bar: Option<ScrollAxis>,
    drop: Option<DropTarget>,
    /// Left edge of the view, from the last drag over it.
    view_left: f32,
    menu_row: Option<RowId>,
    _subscriptions: Vec<Subscription>,
}

impl WaveView {
    pub fn new(doc: Entity<Document>, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![cx.observe(&doc, |_, _, cx| cx.notify())];
        Self {
            doc,
            focus: cx.focus_handle(),
            names_width: 200.0,
            values_width: 110.0,
            canvas_bounds: Rc::new(Cell::new(Bounds::default())),
            scroll_gesture: ScrollGesture::default(),
            drag: None,
            drag_edit: None,
            hover_x: None,
            hover_bar: None,
            drop: None,
            view_left: 0.0,
            menu_row: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    fn row_height(cx: &App) -> f32 {
        Store::settings(cx).row_height()
    }

    fn rows_height(&self) -> f32 {
        (self.canvas_bounds.get().size.height.as_f32() - RULER_HEIGHT).max(0.0)
    }

    fn update_doc(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Document)) {
        self.doc.update(cx, |doc, cx| {
            f(doc);
            cx.notify();
        });
    }

    // Canvas input -------------------------------------------------------------

    fn time_at(&self, x: f32, cx: &App) -> Time {
        let doc = self.doc.read(cx);
        doc.clamp_time(doc.viewport.time_at(x as f64))
    }

    /// The marker whose flag or line is within a few pixels of `x`.
    fn marker_at(&self, x: f32, cx: &App) -> Option<u32> {
        let doc = self.doc.read(cx);
        doc.markers
            .iter()
            .map(|m| (m.id, (doc.viewport.x_of(m.time as f64) as f32 - x).abs()))
            .filter(|(_, d)| *d <= 5.0)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(id, _)| id)
    }

    /// Whether the baseline is within a few pixels of `x`.
    fn baseline_at(&self, x: f32, cx: &App) -> bool {
        let doc = self.doc.read(cx);
        doc.baseline
            .is_some_and(|b| (doc.viewport.x_of(b as f64) as f32 - x).abs() <= 5.0)
    }

    /// The scrollbars for a canvas of `size`, from the document's scroll
    /// state.
    fn scrollbars(&self, size: Size<Pixels>, cx: &App) -> Scrollbars {
        let doc = self.doc.read(cx);
        let (width, height) = (size.width.as_f32(), size.height.as_f32());
        let view_h = (height - RULER_HEIGHT).max(0.0);
        let rows_h = doc.layout().total() as f32 * Self::row_height(cx);
        let rows = Extent {
            // Rows that fit show no bar, even with the spare row below them.
            content: if rows_h > view_h {
                (doc.max_scroll() + view_h) as f64
            } else {
                0.0
            },
            visible: view_h as f64,
            offset: doc.scroll_y as f64,
        };
        let span = doc.span();
        let time = Extent {
            content: span.len(),
            visible: width as f64 * doc.viewport.ticks_per_px,
            offset: doc.viewport.start - span.start as f64,
        };
        Scrollbars::new(width, height, RULER_HEIGHT, rows, time)
    }

    /// Moves the scrolled content so the `axis` thumb starts at `thumb_start`.
    fn drag_scrollbar(&mut self, axis: ScrollAxis, thumb_start: f32, cx: &mut Context<Self>) {
        let size = self.canvas_bounds.get().size;
        let Some(bar) = self.scrollbars(size, cx).get(axis) else {
            return;
        };
        let offset = bar.offset_at(thumb_start);
        match axis {
            ScrollAxis::Rows => self.update_doc(cx, |d| d.scroll_to(offset as f32)),
            ScrollAxis::Time => self.update_doc(cx, |d| {
                let start = d.span().start as f64;
                d.pan_to(start + offset);
            }),
        }
    }

    fn canvas_mouse_down(
        &mut self,
        e: &MouseDownEvent,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let x = (e.position.x - bounds.left()).as_f32();
        let y = (e.position.y - bounds.top()).as_f32();
        self.focus.focus(window, cx);
        let bar = self
            .scrollbars(bounds.size, cx)
            .hit(x, y, bounds.size.width.as_f32(), bounds.size.height.as_f32());
        match (e.button, bar) {
            (MouseButton::Left, Some((axis, bar))) => {
                let pos = match axis {
                    ScrollAxis::Rows => y,
                    ScrollAxis::Time => x,
                };
                let grab = bar.grab(pos);
                self.drag = Some(CanvasDrag::Scroll { axis, grab });
                self.hover_x = None;
                self.drag_scrollbar(axis, pos - grab, cx);
            }
            (MouseButton::Left, None) => {
                if y < RULER_HEIGHT {
                    // The baseline is drawn over the markers, so it wins a tie.
                    let drag = if self.baseline_at(x, cx) {
                        CanvasDrag::Baseline
                    } else if let Some(id) = self.marker_at(x, cx) {
                        CanvasDrag::Marker { id }
                    } else {
                        CanvasDrag::Zoom { start_x: x, x }
                    };
                    if !matches!(drag, CanvasDrag::Zoom { .. }) {
                        self.drag_edit = Some(self.doc.read(cx).start_edit());
                    }
                    self.drag = Some(drag);
                } else if e.modifiers.shift {
                    // Shift-click on the baseline removes it, anywhere else moves it.
                    let t = (!self.baseline_at(x, cx)).then(|| self.time_at(x, cx));
                    self.update_doc(cx, |d| d.set_baseline(t));
                } else {
                    let t = self.time_at(x, cx);
                    self.update_doc(cx, |d| d.set_cursor(t));
                    self.drag = Some(CanvasDrag::Cursor);
                }
            }
            (MouseButton::Middle, _) => self.drag = Some(CanvasDrag::Pan { last_x: x }),
            _ => {}
        }
        cx.notify();
    }

    fn canvas_mouse_move(&mut self, e: &MouseMoveEvent, bounds: Bounds<Pixels>, hovered: bool, cx: &mut Context<Self>) {
        let x = (e.position.x - bounds.left()).as_f32();
        let y = (e.position.y - bounds.top()).as_f32();
        let width = bounds.size.width.as_f32();
        match self.drag {
            Some(CanvasDrag::Scroll { axis, grab }) => {
                let pos = match axis {
                    ScrollAxis::Rows => y,
                    ScrollAxis::Time => x,
                };
                self.drag_scrollbar(axis, pos - grab, cx);
            }
            Some(CanvasDrag::Cursor) => {
                let t = self.time_at(x.clamp(0.0, width), cx);
                self.update_doc(cx, |d| d.set_cursor(t));
            }
            Some(CanvasDrag::Zoom { start_x, .. }) => {
                self.drag = Some(CanvasDrag::Zoom {
                    start_x,
                    x: x.clamp(0.0, width),
                });
                cx.notify();
            }
            Some(CanvasDrag::Marker { id }) => {
                let t = self.time_at(x.clamp(0.0, width), cx);
                self.update_doc(cx, |d| d.move_marker(id, t));
            }
            Some(CanvasDrag::Baseline) => {
                let t = self.time_at(x.clamp(0.0, width), cx);
                self.update_doc(cx, |d| d.move_baseline(t));
            }
            Some(CanvasDrag::Pan { last_x }) => {
                self.drag = Some(CanvasDrag::Pan { last_x: x });
                self.update_doc(cx, |d| d.pan((last_x - x) as f64));
            }
            None => {
                let bar = hovered
                    .then(|| {
                        let height = bounds.size.height.as_f32();
                        self.scrollbars(bounds.size, cx).hit(x, y, width, height)
                    })
                    .flatten()
                    .map(|(axis, _)| axis);
                let hover = (hovered && bar.is_none()).then_some(x);
                if hover != self.hover_x || bar != self.hover_bar {
                    self.hover_x = hover;
                    self.hover_bar = bar;
                    cx.notify();
                }
            }
        }
    }

    fn canvas_mouse_up(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.take() else {
            return;
        };
        if let Some(start) = self.drag_edit.take() {
            self.update_doc(cx, |d| d.finish_edit(start));
        }
        if let CanvasDrag::Zoom { start_x, x } = drag {
            if (x - start_x).abs() > 4.0 {
                let (a, b) = (start_x.min(x), start_x.max(x));
                self.update_doc(cx, |d| {
                    let (ta, tb) = (d.viewport.time_at(a as f64), d.viewport.time_at(b as f64));
                    d.show_range(ta, tb);
                });
            } else {
                let t = self.time_at(start_x, cx);
                self.update_doc(cx, |d| d.set_cursor(t));
            }
        }
        cx.notify();
    }

    fn on_scroll(&mut self, e: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let row_h = Self::row_height(cx);
        let d = e.delta.pixel_delta(px(row_h));
        let (dx, dy) = (d.x.as_f32(), d.y.as_f32());
        let bounds = self.canvas_bounds.get();
        let mouse = window.mouse_position();
        let anchor = (bounds.contains(&mouse)).then(|| (mouse.x - bounds.left()).as_f32() as f64);
        let mode = self
            .scroll_gesture
            .mode(e.touch_phase, e.delta.precise(), e.modifiers, (dx, dy), Instant::now());
        match mode {
            Some(ScrollMode::Zoom) => {
                let factor = (dy as f64 * 0.01).exp();
                self.update_doc(cx, |doc| doc.zoom(factor, anchor));
            }
            Some(ScrollMode::Pan { vertical }) => {
                let d = if vertical { dy } else { dx };
                self.update_doc(cx, |doc| doc.pan(-d as f64));
            }
            Some(ScrollMode::Rows) => self.update_doc(cx, |doc| doc.scroll_by(dy)),
            None => {}
        }
    }

    fn on_pinch(&mut self, e: &PinchEvent, cx: &mut Context<Self>) {
        let bounds = self.canvas_bounds.get();
        let anchor = (bounds.contains(&e.position)).then(|| (e.position.x - bounds.left()).as_f32() as f64);
        let factor = (1.0 + e.delta as f64).max(0.1);
        self.update_doc(cx, |doc| doc.zoom(factor, anchor));
    }

    // Rows -----------------------------------------------------------------------

    /// The line boundary nearest to a window position, for dropping.
    fn drop_index_at(&self, pos: Point<Pixels>, cx: &App) -> usize {
        let doc = self.doc.read(cx);
        let row_h = Self::row_height(cx);
        let top = self.canvas_bounds.get().top().as_f32() + RULER_HEIGHT;
        let y = pos.y.as_f32() - top + doc.scroll_y;
        doc.layout().boundary_at(y / row_h)
    }

    /// Where a drop at a window position lands. Over the names the depth
    /// follows the mouse, elsewhere a drop at the end of a group goes into it.
    fn drop_target(&self, pos: Point<Pixels>, cx: &App) -> DropTarget {
        let boundary = self.drop_index_at(pos, cx);
        let x = pos.x.as_f32() - self.view_left;
        let depth = (x < self.names_width).then(|| ((x - NAME_PAD) / INDENT).floor().max(0.0) as u8);
        DropTarget {
            boundary,
            slot: self.doc.read(cx).slot_at(boundary, depth),
        }
    }

    fn drag_over(&mut self, pos: Point<Pixels>, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        self.view_left = bounds.left().as_f32();
        let target = bounds.contains(&pos).then(|| self.drop_target(pos, cx));
        if target != self.drop {
            self.drop = target;
            cx.notify();
        }
    }

    fn drop_vars(&mut self, drag: &VarDrag, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.drop_target(window.mouse_position(), cx).slot;
        self.drop = None;
        let items = drag.items.clone();
        self.doc.update(cx, |doc, cx| {
            doc.add_outline(&items, Some(at), cx);
            cx.notify();
        });
        self.focus.focus(window, cx);
    }

    fn drop_decoder(&mut self, drag: &DecoderDrag, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.drop_target(window.mouse_position(), cx).slot;
        self.drop = None;
        let spec = drag.spec.clone();
        self.doc.update(cx, |doc, cx| {
            if let Err(e) = doc.add_decoder(spec, Some(at), cx) {
                log::warn!("cannot add the project's decoder: {e:#}");
            }
        });
        self.focus.focus(window, cx);
    }

    fn drop_rows(&mut self, drag: &RowDrag, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.drop_target(window.mouse_position(), cx).slot;
        self.drop = None;
        let ids = drag.ids.clone();
        self.update_doc(cx, |doc| doc.move_rows(&ids, at));
    }

    fn row_mouse_down(&mut self, ix: usize, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        let m = e.modifiers;
        let selected = self.doc.read(cx).rows.get(ix).is_some_and(|r| r.selected);
        let mode = if m.shift {
            SelectMode::Extend
        } else if m.platform || m.control {
            SelectMode::Toggle
        } else if selected {
            // Keep a multi selection so it can be dragged. A plain click
            // narrows it on mouse up.
            return;
        } else {
            SelectMode::Replace
        };
        self.update_doc(cx, |d| d.select_row(ix, mode));
    }

    fn row_right_down(&mut self, ix: usize, cx: &mut Context<Self>) {
        let doc = self.doc.read(cx);
        let Some(row) = doc.rows.get(ix) else {
            return;
        };
        let (id, selected) = (row.id, row.selected);
        self.menu_row = Some(id);
        if !selected {
            self.update_doc(cx, |d| d.select_row(ix, SelectMode::Replace));
        }
    }

    pub fn rename_row(&mut self, id: RowId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.doc.read(cx).rows.iter().find(|r| r.id == id).cloned() else {
            return;
        };
        if row.is_group() {
            self.rename_group(id, row.name, window, cx);
            return;
        }
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(row.name.clone())
                .default_value(row.alias.clone().unwrap_or_default())
        });
        let field = input.clone();
        let doc = self.doc.downgrade();
        window.open_dialog(cx, move |dialog, _, _| {
            let input = input.clone();
            let doc = doc.clone();
            dialog
                .title("Rename Signal")
                .width(px(380.))
                .child(
                    v_flex().gap_2().child(Input::new(&input)).child(
                        div()
                            .text_xs()
                            .opacity(0.7)
                            .child("Leave empty to show the original name."),
                    ),
                )
                .on_ok(move |_, _, cx| {
                    let name = input.read(cx).value().trim().to_string();
                    doc.update(cx, |doc, cx| {
                        doc.edit_rows(id, |r| {
                            r.alias = (!name.is_empty()).then(|| name.clone().into());
                        });
                        cx.notify();
                    })
                    .ok();
                    true
                })
        });
        focus_field(&field, window, cx);
    }

    fn rename_group(&mut self, id: RowId, name: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).default_value(name));
        let field = input.clone();
        let doc = self.doc.downgrade();
        window.open_dialog(cx, move |dialog, _, _| {
            let input = input.clone();
            let doc = doc.clone();
            dialog
                .title("Rename Group")
                .width(px(380.))
                .child(Input::new(&input))
                .on_ok(move |_, _, cx| {
                    let name = input.read(cx).value().trim().to_string();
                    if !name.is_empty() {
                        doc.update(cx, |doc, cx| {
                            doc.rename_group(id, name.into());
                            cx.notify();
                        })
                        .ok();
                    }
                    true
                })
        });
        focus_field(&field, window, cx);
    }

    /// Puts the selected rows into a new group and asks for its name.
    pub fn group_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.doc.update(cx, |d, cx| {
            cx.notify();
            d.group_selected()
        });
        if let Some(id) = id {
            self.rename_row(id, window, cx);
        }
    }

    fn toggle_fold(&mut self, id: RowId, cx: &mut Context<Self>) {
        self.update_doc(cx, |d| d.toggle_collapsed(id));
    }

    /// Asks for the fraction bits of a fixed point format, then applies it
    /// to the row and the rows selected with it.
    fn fixed_point_dialog(&mut self, id: RowId, signed: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.doc.read(cx).rows.iter().find(|r| r.id == id).cloned() else {
            return;
        };
        let Some(sig) = row.as_signal() else {
            return;
        };
        let width = sig.width().unwrap_or(1).max(1);
        let max = width.min(MAX_FRAC_BITS as u32);
        let current = sig.format.frac_bits_for(width);
        let start = if current > 0 { current } else { width / 2 }.clamp(1, max);
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(start.to_string())
                .step(1.0)
                .min(1.0)
                .max(max as f64)
        });
        let field = input.clone();
        let doc = self.doc.downgrade();
        let radix = if signed { Radix::Signed } else { Radix::Unsigned };
        let title = if signed {
            "Signed Fixed Point"
        } else {
            "Unsigned Fixed Point"
        };
        let hint = format!("Fraction bits, 1 to {max}. With 8 of them, 0x180 shows as 1.5.");
        window.open_dialog(cx, move |dialog, _, _| {
            let input = input.clone();
            let doc = doc.clone();
            dialog
                .title(title)
                .width(px(380.))
                .child(
                    v_flex()
                        .gap_2()
                        .child(NumberInput::new(&input).accessibility_label("Fraction bits"))
                        .child(div().text_xs().opacity(0.7).child(hint.clone())),
                )
                .on_ok(move |_, _, cx| {
                    let Ok(frac) = input.read(cx).value().trim().parse::<u32>() else {
                        return false;
                    };
                    let frac = frac.clamp(1, max) as u8;
                    doc.update(cx, |doc, cx| {
                        doc.edit_signals(id, |s| {
                            s.format.radix = radix;
                            s.format.frac_bits = frac;
                        });
                        cx.notify();
                    })
                    .ok();
                    true
                })
        });
        focus_field(&field, window, cx);
    }

    // Frame -------------------------------------------------------------------------

    /// The frame to paint. For a picture it holds every row, unscrolled,
    /// and leaves out what only the screen shows: selection, drags and
    /// scrollbars.
    fn build_frame(&self, bounds: Bounds<Pixels>, picture: bool, window: &mut Window, cx: &App) -> Frame {
        let doc = self.doc.read(cx);
        let theme = cx.theme();
        let colors = WaveColors::new(cx);
        let row_h = Self::row_height(cx);
        let rows_h = (bounds.size.height.as_f32() - RULER_HEIGHT).max(0.0);
        let layout = doc.layout();
        let scroll_y = if picture { 0.0 } else { doc.scroll_y };
        let shown = layout.visible(scroll_y / row_h, (scroll_y + rows_h) / row_h);
        let rows = layout.lines()[shown]
            .iter()
            .map(|line| (line, &doc.rows[line.row]))
            .map(|(line, r)| RowPaint {
                top: line.top as f32 * row_h - scroll_y,
                height: line.units as f32 * row_h,
                signal: doc.signal(r),
                encoding: r.as_signal().map_or(Encoding::Bits(1), |s| s.encoding),
                format: r.as_signal().map(|s| s.format).unwrap_or_default(),
                enum_map: r.as_signal().and_then(|s| s.enum_map.clone()),
                names: r.as_signal().and_then(|s| s.names.0.clone()),
                color: colors.signal(r.color),
                selected: r.selected && !picture,
                group: r.is_group().then(|| GroupLane {
                    collapsed: doc.is_collapsed(r.id),
                    members: if doc.is_collapsed(r.id) {
                        doc.members(line.row)
                            .filter_map(|m| doc.signal(m))
                            .take(MAX_ACTIVITY)
                            .collect()
                    } else {
                        Vec::new()
                    },
                }),
                analog: r.as_signal().and_then(|s| {
                    Some(AnalogLane {
                        settings: s.analog_in_effect()?,
                        envelope: doc.envelope(s),
                    })
                }),
            })
            .collect();
        let mono = font(theme.mono_font_family.clone());
        let font_size = px(CANVAS_FONT_SIZE);
        let font_id = window.text_system().resolve_font(&mono);
        let char_width = window
            .text_system()
            .advance(font_id, font_size, '0')
            .map(|s| s.width.as_f32())
            .unwrap_or(CANVAS_FONT_SIZE * 0.6);
        Frame {
            viewport: doc.viewport,
            span: doc.span(),
            time_format: doc.time_format(),
            rows,
            row_height: row_h,
            cursor: doc.cursor,
            baseline: doc.baseline,
            markers: doc.markers.clone(),
            colors,
            mono,
            font_size,
            char_width,
            zoom_drag: match self.drag {
                Some(CanvasDrag::Zoom { start_x, x }) if !picture => Some((start_x, x)),
                _ => None,
            },
            drop_y: self
                .drop
                .filter(|_| !picture)
                .map(|d| layout.boundary_top(d.boundary) as f32 * row_h - doc.scroll_y),
            scrollbars: if picture {
                Scrollbars { rows: None, time: None }
            } else {
                self.scrollbars(bounds.size, cx)
            },
            active_bar: match self.drag {
                _ if picture => None,
                Some(CanvasDrag::Scroll { axis, .. }) => Some(axis),
                Some(_) => None,
                None => self.hover_bar,
            },
            hover_x: if self.drag.is_none() && !picture {
                self.hover_x
            } else {
                None
            },
        }
    }

    /// Saves a picture of the view, as SVG or PNG by the file's extension:
    /// every row, and the time range on screen. Rows out of view build what
    /// they need first.
    pub fn export(&self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Task<anyhow::Result<()>> {
        let format = ImageFormat::of(&path);
        let doc = self.doc.clone();
        cx.spawn_in(window, async move |this, cx| {
            let format = format.map_err(anyhow::Error::msg)?;
            let deadline = Instant::now() + PICTURE_WAIT;
            while !doc.update(cx, |d, cx| d.prepare_picture(cx)) {
                if Instant::now() > deadline {
                    anyhow::bail!("the rows took too long to load");
                }
                cx.background_executor().timer(Duration::from_millis(20)).await;
            }
            let svg = this.update_in(cx, |this, window, cx| this.picture(window, cx))?;
            cx.background_spawn(async move {
                let bytes = match format {
                    ImageFormat::Svg => svg.into_bytes(),
                    ImageFormat::Png => export::png(&svg)?,
                };
                std::fs::write(&path, bytes).with_context(|| format!("cannot write {}", path.display()))
            })
            .await
        })
    }

    /// The view as SVG.
    fn picture(&self, window: &mut Window, cx: &App) -> String {
        let doc = self.doc.read(cx);
        let row_h = Self::row_height(cx);
        let wave_width = if doc.wave_width > 0.0 {
            doc.wave_width as f32
        } else {
            800.0
        };
        let rows_height = doc.layout().total() as f32 * row_h;
        let bounds = Bounds::new(
            point(px(0.), px(0.)),
            size(px(wave_width), px(RULER_HEIGHT + rows_height)),
        );
        let frame = self.build_frame(bounds, true, window, cx);
        export::svg(&self.sheet(cx), &frame, wave_width, rows_height, window)
    }

    /// The names and values columns of every row, for a picture.
    fn sheet(&self, cx: &App) -> Sheet {
        let theme = cx.theme();
        let colors = WaveColors::new(cx);
        let doc = self.doc.read(cx);
        let row_h = Self::row_height(cx);
        let prefixes = doc.name_prefixes();
        let rows = doc
            .layout()
            .lines()
            .iter()
            .map(|line| {
                let ix = line.row;
                let row = &doc.rows[ix];
                let sig = row.as_signal();
                let missing = sig.is_some_and(|s| s.source.is_none());
                let badge = if row.is_group() {
                    Some((doc.signal_count(ix).to_string(), theme.muted_foreground))
                } else if missing {
                    Some(("missing".to_string(), colors.x))
                } else {
                    sig.and_then(|s| {
                        let shift = (s.shift != 0).then(|| doc.shift_text(s.shift));
                        let badge = row_badge(s);
                        let text: Vec<String> = shift.into_iter().chain(badge).collect();
                        (!text.is_empty()).then(|| (text.join("  "), theme.muted_foreground))
                    })
                };
                NameRow {
                    top: line.top as f32 * row_h,
                    depth: row.depth,
                    prefix: prefixes[ix].as_ref().map(|p| p.to_string()),
                    label: row.label().to_string(),
                    color: colors.signal(row.color),
                    bold: row.is_group() || row.alias.is_some(),
                    missing,
                    folded: row.is_group().then(|| doc.is_collapsed(row.id)),
                    badge,
                    value: cursor_value(doc, row, &colors, theme.foreground),
                }
            })
            .collect();
        Sheet {
            names_width: self.names_width,
            values_width: self.values_width,
            row_height: row_h,
            signal_count: doc.rows.iter().filter(|r| !r.is_group()).count(),
            rows,
            colors: SheetColors {
                background: theme.background,
                foreground: theme.foreground,
                muted: theme.muted_foreground,
                border: theme.border,
                header: theme.title_bar,
            },
            ui_font: theme.font_family.clone(),
        }
    }

    // Rendering -------------------------------------------------------------------------

    fn render_canvas(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        let doc = self.doc.clone();
        let shared_bounds = self.canvas_bounds.clone();
        let prepaint_view = view.clone();
        canvas(
            move |bounds, window, cx| {
                let width = bounds.size.width.as_f32() as f64;
                let old = shared_bounds.get();
                shared_bounds.set(bounds);
                let row_h = Store::settings(cx).row_height();
                let rows_h = (bounds.size.height.as_f32() - RULER_HEIGHT).max(0.0);
                doc.update(cx, |d, cx| {
                    d.set_wave_width(width);
                    d.set_row_layout(rows_h, row_h);
                    d.build_envelopes(cx);
                });
                if old.size.height != bounds.size.height {
                    // The names column sizes itself from the canvas height.
                    prepaint_view.update(cx, |_, cx| cx.notify());
                }
                let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
                let started = Instant::now();
                let frame = prepaint_view.read(cx).build_frame(bounds, false, window, cx);
                let bar_hitboxes = paint::scrollbar_strips(&frame.scrollbars, bounds)
                    .into_iter()
                    .map(|strip| window.insert_hitbox(strip, HitboxBehavior::Normal))
                    .collect::<Vec<_>>();
                (hitbox, bar_hitboxes, frame, started.elapsed())
            },
            move |bounds, (hitbox, bar_hitboxes, frame, build_time), window, cx| {
                let started = Instant::now();
                paint::paint(&frame, bounds, &mut WindowSurface { window, cx });
                let paint_time = started.elapsed();
                // RUST_LOG=weft=debug shows frames slow enough to drop below 120 Hz.
                if build_time + paint_time > Duration::from_millis(8) {
                    log::debug!(
                        "slow wave frame: {} rows, build {:.1} ms, paint {:.1} ms",
                        frame.rows.len(),
                        build_time.as_secs_f64() * 1e3,
                        paint_time.as_secs_f64() * 1e3
                    );
                }
                let dragging = view.read(cx).drag;
                let style = match dragging {
                    Some(
                        CanvasDrag::Zoom { .. }
                        | CanvasDrag::Marker { .. }
                        | CanvasDrag::Baseline
                        | CanvasDrag::Pan { .. },
                    ) => CursorStyle::ResizeLeftRight,
                    Some(CanvasDrag::Scroll { .. }) => CursorStyle::Arrow,
                    _ => CursorStyle::Crosshair,
                };
                window.set_cursor_style(style, &hitbox);
                if dragging.is_none() {
                    for bar in &bar_hitboxes {
                        window.set_cursor_style(CursorStyle::Arrow, bar);
                    }
                }
                register_canvas_mouse(view, hitbox, bounds, window);
            },
        )
        .size_full()
    }

    /// The lines the names and values columns render. Before the canvas
    /// has a height, enough for a typical window.
    fn shown_lines(&self, cx: &App) -> Vec<Line> {
        let doc = self.doc.read(cx);
        let row_h = Self::row_height(cx);
        let height = self.rows_height().max(400.0);
        let layout = doc.layout();
        let range = layout.visible(doc.scroll_y / row_h, (doc.scroll_y + height) / row_h);
        layout.lines()[range].to_vec()
    }

    fn render_names(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let colors = WaveColors::new(cx);
        let doc = self.doc.read(cx);
        let row_h = Self::row_height(cx);
        let scroll_y = doc.scroll_y;
        let selected_count = doc.rows.iter().filter(|r| r.selected).count();
        let selected_noun = if doc.rows.iter().any(|r| r.selected && r.is_group()) {
            "rows"
        } else {
            "signals"
        };
        let prefixes = doc.name_prefixes();
        let mut rows: Vec<AnyElement> = self
            .shown_lines(cx)
            .into_iter()
            .map(|line| {
                let ix = line.row;
                let row = &doc.rows[ix];
                let missing = row.as_signal().is_some_and(|s| s.source.is_none());
                let label = row.label();
                let drag = if row.selected && selected_count > 1 {
                    RowDrag {
                        ids: doc.rows.iter().filter(|r| r.selected).map(|r| r.id).collect(),
                        label: format!("{selected_count} {selected_noun}").into(),
                    }
                } else {
                    RowDrag {
                        ids: vec![row.id],
                        label: label.clone(),
                    }
                };
                // A row showing value names is badged with the map's or
                // filter's name.
                let badge = row.as_signal().and_then(row_badge);
                let shift = row
                    .as_signal()
                    .filter(|s| s.shift != 0)
                    .map(|s| doc.shift_text(s.shift));
                let names_error = row.as_signal().and_then(|s| {
                    let mark = match s.names_choice {
                        NamesChoice::Filter(_) | NamesChoice::ProjectFilter(_) => "filter?",
                        _ => "map?",
                    };
                    doc.names_error(s).map(|e| (mark, SharedString::from(e)))
                });
                // A derived row says when its decoder runs or could not:
                // its badge, the badge's tooltip, and whether it is an error.
                // So does the group of a program with no rows yet.
                let decoder = row
                    .as_signal()
                    .and_then(|s| s.decoder())
                    .or_else(|| doc.pending_decoder(row));
                let decoder = decoder.and_then(|name| {
                    let state = doc.decode_state(name)?;
                    Some(match state {
                        DecodeState::Running => ("decoding", None, false),
                        DecodeState::Failed(e) => ("decoder?", Some(SharedString::from(e.clone())), true),
                        DecodeState::Blocked { .. } => (
                            "not run",
                            Some(SharedString::from(
                                "Restricted mode: Weft runs the decoder's program once you trust the folder. \
                                 Click to choose.",
                            )),
                            false,
                        ),
                        DecodeState::Done(_) => return None,
                    })
                });
                let id = row.id;
                let decoder = decoder.map(|(badge, tip, failed)| {
                    let restricted = badge == "not run";
                    div()
                        .id(("decoder-state", id.0))
                        .flex_none()
                        .text_xs()
                        .text_color(if failed { colors.x } else { theme.muted_foreground })
                        .child(badge)
                        // A program that did not run asks about its folder.
                        .when(restricted, |d| {
                            d.cursor_pointer().on_click(|_, window, cx| {
                                cx.stop_propagation();
                                window.dispatch_action(Box::new(FolderTrust), cx);
                            })
                        })
                        .when_some(tip, |d, tip| {
                            d.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                        })
                });
                // A tall row keeps its name in its first unit.
                let content = h_flex()
                    .h(px(row_h))
                    .pl(px(NAME_PAD + row.depth as f32 * INDENT))
                    .pr_2()
                    .gap_2()
                    .items_center();
                let content = if row.is_group() {
                    let chevron = if doc.is_collapsed(id) {
                        IconName::ChevronRight
                    } else {
                        IconName::ChevronDown
                    };
                    content
                        .child(
                            div()
                                .id(("fold", id.0))
                                .flex_none()
                                .w(px(14.))
                                .ml(px(-5.))
                                .mr(px(-3.))
                                .cursor_pointer()
                                .child(Icon::new(chevron).xsmall().text_color(colors.signal(row.color)))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_fold(id, cx))),
                        )
                        .child(div().flex_1().min_w_0().truncate().font_semibold().child(label))
                        .children(decoder)
                        .child(
                            div()
                                .flex_none()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(doc.signal_count(ix).to_string()),
                        )
                } else {
                    content
                        .child(
                            div()
                                .flex_none()
                                .w(px(3.))
                                .h(px((row_h * 0.55).round()))
                                .rounded_full()
                                .bg(colors.signal(row.color)),
                        )
                        .child(
                            div()
                                .id(("name", id.0))
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .when_some(doc.full_name(row), |d, name| {
                                    d.tooltip(move |window, cx| Tooltip::new(name.clone()).build(window, cx))
                                })
                                .when(missing, |d| d.text_color(theme.muted_foreground).italic())
                                .when(row.alias.is_some(), |d| d.font_semibold())
                                .child(with_prefix(prefixes[ix].as_ref(), label, theme.muted_foreground)),
                        )
                        .when(missing, |r| {
                            r.child(div().flex_none().text_xs().text_color(colors.x).child("missing"))
                        })
                        .when_some(shift, |r, s| {
                            r.child(div().flex_none().text_xs().text_color(theme.muted_foreground).child(s))
                        })
                        .children(decoder)
                        .when_some(names_error, |r, (mark, e)| {
                            r.child(
                                div()
                                    .id(("names-error", id.0))
                                    .flex_none()
                                    .text_xs()
                                    .text_color(colors.x)
                                    .child(mark)
                                    .tooltip(move |window, cx| Tooltip::new(e.clone()).build(window, cx)),
                            )
                        })
                        .when_some(badge, |r, b| {
                            r.child(div().flex_none().text_xs().text_color(theme.muted_foreground).child(b))
                        })
                };
                // A faint line for each group the row is in.
                let guides = (0..row.depth).map(|d| {
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(px(NAME_PAD + d as f32 * INDENT + 1.0))
                        .w(px(1.))
                        .bg(theme.border)
                });
                let is_group = row.is_group();
                div()
                    .id(("name-row", row.id.0))
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(px(line.top as f32 * row_h - scroll_y))
                    .h(px(line.units as f32 * row_h))
                    .text_sm()
                    .when(row.selected, |r| r.bg(colors.row_selected))
                    .when(!row.selected, |r| r.hover(|s| s.bg(colors.row_hover)))
                    .children(guides)
                    .child(content)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, e: &MouseDownEvent, window, cx| this.row_mouse_down(ix, e, window, cx)),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, _: &MouseDownEvent, _, cx| this.row_right_down(ix, cx)),
                    )
                    .on_click(cx.listener(move |this, e: &ClickEvent, _, cx| {
                        let m = e.modifiers();
                        if !(m.shift || m.platform || m.control) {
                            this.update_doc(cx, |d| d.select_row(ix, SelectMode::Replace));
                        }
                        if is_group && e.click_count() == 2 {
                            this.toggle_fold(id, cx);
                        }
                    }))
                    .on_drag(drag, |d: &RowDrag, _, _, cx| cx.new(|_| DragLabel(d.label.clone())))
                    .into_any_element()
            })
            .collect();
        // The drop line, indented to the depth the drop lands at.
        if let Some(drop) = self.drop {
            let y = doc.layout().boundary_top(drop.boundary) as f32 * row_h - scroll_y;
            rows.push(
                div()
                    .absolute()
                    .top(px(y - 1.0))
                    .left(px(NAME_PAD + drop.slot.depth as f32 * INDENT))
                    .right_0()
                    .h(px(2.))
                    .bg(colors.cursor)
                    .into_any_element(),
            );
        }
        let view = cx.entity();
        let signals = doc.rows.iter().filter(|r| !r.is_group()).count();
        let header = header_cell(&theme, format!("Signals ({signals})"));
        v_flex()
            .w(px(self.names_width))
            .flex_none()
            .h_full()
            .child(header)
            .child(
                div()
                    .id("names-body")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .children(rows)
                    .context_menu(move |menu, window, cx| {
                        let (doc, row) = {
                            let this = view.read(cx);
                            (this.doc.clone(), this.menu_row)
                        };
                        match row {
                            Some(row) => row_menu(menu, doc, row, view.clone(), window, cx),
                            None => menu,
                        }
                    }),
            )
    }

    fn render_values(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let colors = WaveColors::new(cx);
        let doc = self.doc.read(cx);
        let row_h = Self::row_height(cx);
        let scroll_y = doc.scroll_y;
        let rows: Vec<AnyElement> = self
            .shown_lines(cx)
            .into_iter()
            .map(|line| {
                let row = &doc.rows[line.row];
                let value = cursor_value(doc, row, &colors, theme.foreground);
                let (text, color) = value.unwrap_or_else(|| (String::new(), theme.muted_foreground));
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(px(line.top as f32 * row_h - scroll_y))
                    .h(px(line.units as f32 * row_h))
                    .font_family(theme.mono_font_family.clone())
                    .text_size(px(12.))
                    .text_color(color)
                    .when(row.selected, |r| r.bg(colors.row_selected))
                    .child(
                        div()
                            .h(px(row_h))
                            .px_2()
                            .flex()
                            .items_center()
                            .child(div().truncate().child(text)),
                    )
                    .into_any_element()
            })
            .collect();
        let header = header_cell(&theme, "Value".to_string());
        v_flex()
            .w(px(self.values_width))
            .flex_none()
            .h_full()
            .child(header)
            .child(div().relative().flex_1().min_h_0().overflow_hidden().children(rows))
    }

    fn render_splitter(&self, id: &'static str, column: Column, cx: &mut Context<Self>) -> impl IntoElement {
        let border = cx.theme().border;
        div()
            .id(id)
            .flex_none()
            .w(px(5.))
            .h_full()
            .ml(px(-2.))
            .mr(px(-2.))
            .cursor_col_resize()
            .flex()
            .justify_center()
            .child(div().w(px(1.)).h_full().bg(border))
            .on_drag(ColumnResize(column), |_, _, _, cx| cx.new(|_| Empty))
    }

    fn render_empty_hint(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .absolute()
            .top(px(RULER_HEIGHT))
            .left_0()
            .right_0()
            .bottom_0()
            .flex()
            .items_center()
            .justify_center()
            .child(
                v_flex()
                    .items_center()
                    .gap_1()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child("No signals yet")
                    .child(
                        div()
                            .text_xs()
                            .child("Double-click a signal in the signal browser, or drag it here."),
                    ),
            )
    }
}

fn row_menu(
    menu: PopupMenu,
    doc_entity: Entity<Document>,
    id: RowId,
    view: Entity<WaveView>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let doc = doc_entity.read(cx);
    let Some(row) = doc.rows.iter().find(|r| r.id == id).cloned() else {
        return menu;
    };
    let selected = doc.rows.iter().filter(|r| r.selected).count();
    let count = if row.selected { selected.max(1) } else { 1 };
    let cursor = doc.cursor;
    let value_text = cursor.and_then(|t| {
        let sig = row.as_signal()?;
        let signal = doc.signal(&row)?;
        let v = signal.value_at(t)?;
        Some(format_value(&v, &sig.format, &doc.format_context(sig)))
    });
    let width = row.width().unwrap_or(0);
    let format = row.as_signal().map(|s| s.format).unwrap_or_default();
    let loaded = doc.maps.clone();
    let blocked = |f: &FilterSpec| matches!(doc.filter_state(f), Some(FilterState::Blocked { .. }));
    let filters: Vec<(FilterSpec, bool)> = doc.filters.iter().map(|f| (f.clone(), blocked(f))).collect();
    // The project's, with whether each is blocked once it is in use.
    let project_maps = doc.project_maps();
    let project_filters: Vec<(FilterSpec, Option<bool>)> = doc
        .project_filters()
        .into_iter()
        .map(|f| {
            let state = doc.filter_state(&f).map(|_| blocked(&f));
            (f, state)
        })
        .collect();
    // A new decoder's inputs start from the selection when the row is part
    // of it, else from the row.
    let decoder_inputs: Vec<VarId> = if row.selected {
        doc.selected_signals().iter().filter_map(|r| r.var()).collect()
    } else {
        row.var().into_iter().collect()
    };
    let decoder_name = row
        .as_signal()
        .and_then(|s| s.decoder())
        .or_else(|| doc.index_of(id).and_then(|ix| doc.group_decoder(ix)))
        .or_else(|| doc.pending_decoder(&row))
        .filter(|n| doc.decoder(n).is_some())
        .map(str::to_string);
    // A vector's bits, or the bits of the vector a bit row belongs to.
    let ix = doc.index_of(id);
    let is_bit = matches!(row.as_signal().and_then(|s| s.source.as_ref()), Some(Source::Bit(..)));
    let collapses_bits = is_bit || ix.is_some_and(|ix| doc.bit_rows_after(ix) > 0);
    let expands_bits = !collapses_bits && ix.is_some_and(|ix| doc.can_expand(ix));
    let mut menu = menu;
    if row.is_group() {
        let folded = doc.is_collapsed(id);
        let fold_view = view.clone();
        menu = menu
            .item(
                PopupMenuItem::new(if folded { "Expand" } else { "Collapse" }).on_click(move |_, _, cx| {
                    fold_view.update(cx, |this, cx| this.toggle_fold(id, cx));
                }),
            )
            .separator();
    }
    if width > 1 {
        let format_doc = doc_entity.clone();
        let view = view.clone();
        menu = menu.submenu("Format", window, cx, move |mut menu, _, _| {
            let doc_entity = &format_doc;
            let fixed = format.frac_bits_for(width);
            for radix in Radix::ALL {
                let checked = radix == format.radix && fixed == 0;
                menu = menu.item(format_item(radix.label(), checked, doc_entity, id, move |f| {
                    f.radix = radix;
                    f.frac_bits = 0;
                }));
            }
            menu = menu.separator();
            for signed in [false, true] {
                let radix = if signed { Radix::Signed } else { Radix::Unsigned };
                let kind = if signed { "Signed" } else { "Unsigned" };
                let checked = fixed > 0 && format.radix == radix;
                let label = if checked {
                    format!("{kind} Fixed Point, {fixed} Fraction Bits...")
                } else {
                    format!("{kind} Fixed Point...")
                };
                let view = view.clone();
                menu = menu.item(
                    PopupMenuItem::new(label)
                        .checked(checked)
                        .on_click(move |_, window, cx| {
                            // After the menu closes, so the dialog gives focus
                            // back to the view, see `filter_dialog::open`.
                            let view = view.clone();
                            window.defer(cx, move |window, cx| {
                                view.update(cx, |this, cx| this.fixed_point_dialog(id, signed, window, cx));
                            });
                        }),
                );
            }
            menu = menu.separator();
            let has_float = matches!(width, 16 | 32 | 64);
            let float_label = if has_float {
                Radix::Float.label().to_string()
            } else {
                format!("{} (16, 32 or 64 bits)", Radix::Float.label())
            };
            for (radix, label) in [
                (Radix::Float, float_label),
                (Radix::Time, Radix::Time.label().to_string()),
                (Radix::Popcount, Radix::Popcount.label().to_string()),
            ] {
                let item = format_item(label, format.radix == radix, doc_entity, id, move |f| {
                    f.radix = radix;
                    f.frac_bits = 0;
                });
                menu = menu.item(item.disabled(radix == Radix::Float && !has_float));
            }
            menu
        });
        let bits_doc = doc_entity.clone();
        menu = menu.submenu("Bits", window, cx, move |menu, _, _| {
            let doc_entity = &bits_doc;
            // Picking the active Gray conversion again turns it off.
            let gray = move |to: Gray| if format.gray == to { Gray::None } else { to };
            menu.item(format_item("Invert", format.invert, doc_entity, id, move |f| {
                f.invert = !format.invert
            }))
            .item(format_item(
                "Reverse Bit Order",
                format.reverse,
                doc_entity,
                id,
                move |f| f.reverse = !format.reverse,
            ))
            .separator()
            .item(format_item(
                "Gray to Binary",
                format.gray == Gray::Decode,
                doc_entity,
                id,
                move |f| f.gray = gray(Gray::Decode),
            ))
            .item(format_item(
                "Binary to Gray",
                format.gray == Gray::Encode,
                doc_entity,
                id,
                move |f| f.gray = gray(Gray::Encode),
            ))
        });
        let map_doc = doc_entity.clone();
        let sig = row.as_signal();
        let choice = sig.map(|s| s.names_choice.clone()).unwrap_or_default();
        // Which map automatic picked, to name it in the menu.
        let auto_map = sig
            .and_then(|s| s.names.0.as_ref())
            .filter(|_| choice == NamesChoice::Auto)
            .map(|m| m.name().to_string());
        menu = menu.submenu("Value Names", window, cx, move |mut menu, _, _| {
            let auto = match &auto_map {
                Some(name) => format!("Automatic ({name})"),
                None => "Automatic".to_string(),
            };
            menu = menu
                .item(names_item(
                    auto,
                    choice == NamesChoice::Auto,
                    &map_doc,
                    id,
                    NamesChoice::Auto,
                ))
                .item(names_item(
                    "None",
                    choice == NamesChoice::Off,
                    &map_doc,
                    id,
                    NamesChoice::Off,
                ));
            if !loaded.is_empty() || !filters.is_empty() {
                menu = menu.separator();
            }
            for path in &loaded {
                let file = NamesChoice::File(path.clone());
                menu = menu.item(names_item(map_name(path), choice == file, &map_doc, id, file));
            }
            for (spec, _) in &filters {
                let filter = NamesChoice::Filter(Box::new(spec.clone()));
                menu = menu.item(names_item(spec.name(), choice == filter, &map_doc, id, filter));
            }
            // The project file's come from there each time, so they can
            // be chosen but not edited or unloaded here.
            if !project_maps.is_empty() || !project_filters.is_empty() {
                menu = menu.separator().label(PROJECT_LABEL);
            }
            for path in &project_maps {
                let file = NamesChoice::File(path.clone());
                menu = menu.item(names_item(map_name(path), choice == file, &map_doc, id, file));
            }
            for (spec, _) in &project_filters {
                let filter = NamesChoice::ProjectFilter(spec.name());
                menu = menu.item(names_item(spec.name(), choice == filter, &map_doc, id, filter));
            }
            let (map_load_doc, filter_load_doc) = (map_doc.clone(), map_doc.clone());
            menu = menu
                .separator()
                .item(PopupMenuItem::new("Load File...").on_click(move |_, _, cx| {
                    let then = move |d: &mut Document, p: &std::path::Path, _: &mut Context<Document>| {
                        d.set_names_choice(id, NamesChoice::File(p.to_path_buf()));
                        true
                    };
                    load_map_dialog(map_load_doc.clone(), then, cx);
                }))
                .item(PopupMenuItem::new("Load Filter...").on_click(move |_, window, cx| {
                    let then = move |d: &mut Document, spec: FilterSpec, _: &mut Context<Document>| {
                        d.set_names_choice(id, NamesChoice::Filter(Box::new(spec)));
                        true
                    };
                    load_filter_dialog(filter_load_doc.clone(), false, then, window, cx);
                }));
            for (spec, _) in &filters {
                let edit_doc = map_doc.clone();
                let spec = spec.clone();
                menu = menu.item(PopupMenuItem::new(format!("Edit {}...", spec.name())).on_click(
                    move |_, window, cx| {
                        edit_filter_dialog(edit_doc.clone(), spec.clone(), window, cx);
                    },
                ));
            }
            // In use, a project filter is one more to allow or restart.
            let in_use = project_filters
                .iter()
                .filter_map(|(spec, blocked)| Some((spec.clone(), (*blocked)?)));
            let all: Vec<(FilterSpec, bool)> = filters.iter().cloned().chain(in_use).collect();
            // A filter that came with a view or the project runs once the
            // user trusts its folder.
            if all.iter().any(|(_, blocked)| *blocked) {
                menu = menu.item(
                    PopupMenuItem::new("Trust Folder to Run Filters...").on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(FolderTrust), cx);
                    }),
                );
            }
            // A filter that stopped, or reads a file that changed, starts
            // over from here.
            for (spec, _) in all.iter().filter(|(_, blocked)| !*blocked) {
                let restart_doc = map_doc.clone();
                let spec = spec.clone();
                menu = menu.item(
                    PopupMenuItem::new(format!("Restart {}", spec.name())).on_click(move |_, _, cx| {
                        restart_doc.update(cx, |d, cx| d.restart_filter(&spec, cx));
                    }),
                );
            }
            // Every map and filter of the view can leave it from here, also
            // a map that applies only on its own or one that failed.
            for path in &loaded {
                let unload_doc = map_doc.clone();
                let path = path.clone();
                menu = menu.item(PopupMenuItem::new(format!("Unload {}", map_name(&path))).on_click(
                    move |_, _, cx| {
                        unload_doc.update(cx, |d, cx| d.unload_map(&path, cx));
                    },
                ));
            }
            for (spec, _) in &filters {
                let unload_doc = map_doc.clone();
                let spec = spec.clone();
                menu = menu.item(
                    PopupMenuItem::new(format!("Unload {}", spec.name())).on_click(move |_, _, cx| {
                        unload_doc.update(cx, |d, cx| d.unload_filter(&spec, cx));
                    }),
                );
            }
            menu
        });
    } else if width == 1 {
        menu = menu.item(format_item("Invert", format.invert, &doc_entity, id, move |f| {
            f.invert = !format.invert
        }));
    }
    if let Some(sig) = row.as_signal().filter(|s| s.can_be_analog()) {
        let doc_entity = doc_entity.clone();
        let current = sig.analog;
        menu = menu.submenu("Analog", window, cx, move |menu, _, _| {
            let drawn = |i: Interpolation| current.is_some_and(|a| a.interpolation == i);
            let fit = |s: Scale| current.is_some_and(|a| a.scale == s);
            let with = |a: Option<Analog>| a.unwrap_or_default();
            menu.item(analog_item("Off", current.is_none(), &doc_entity, id, |_| None))
                .item(analog_item(
                    "Step",
                    drawn(Interpolation::Step),
                    &doc_entity,
                    id,
                    move |a| {
                        Some(Analog {
                            interpolation: Interpolation::Step,
                            ..with(a)
                        })
                    },
                ))
                .item(analog_item(
                    "Interpolated",
                    drawn(Interpolation::Linear),
                    &doc_entity,
                    id,
                    move |a| {
                        Some(Analog {
                            interpolation: Interpolation::Linear,
                            ..with(a)
                        })
                    },
                ))
                .separator()
                .item(analog_item(
                    "Fit Whole Signal",
                    fit(Scale::Signal),
                    &doc_entity,
                    id,
                    move |a| {
                        Some(Analog {
                            scale: Scale::Signal,
                            ..with(a)
                        })
                    },
                ))
                .item(analog_item(
                    "Fit Visible Range",
                    fit(Scale::Visible),
                    &doc_entity,
                    id,
                    move |a| {
                        Some(Analog {
                            scale: Scale::Visible,
                            ..with(a)
                        })
                    },
                ))
        });
    }
    {
        let doc_entity = doc_entity.clone();
        let current = row.color;
        menu = menu.submenu("Color", window, cx, move |mut menu, _, _| {
            for (i, name) in SIGNAL_COLOR_NAMES.iter().enumerate() {
                let doc = doc_entity.clone();
                let i = i as u8;
                let name: &'static str = name;
                // Rendered when the menu draws, so the swatch follows the theme.
                let swatch = move |_: &mut Window, cx: &mut App| {
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(div().size(px(10.)).rounded_full().bg(WaveColors::new(cx).signal(i)))
                        .child(name)
                };
                menu = menu.item(
                    PopupMenuItem::element(swatch)
                        .accessibility_label(name)
                        .checked(i == current)
                        .on_click(move |_, _, cx| {
                            doc.update(cx, |d, cx| {
                                d.edit_deep(id, |r| r.color = i);
                                cx.notify();
                            });
                        }),
                );
            }
            menu
        });
    }
    if let Some(current) = row.as_signal().map(|s| s.height) {
        let doc_entity = doc_entity.clone();
        menu = menu.submenu("Height", window, cx, move |mut menu, _, _| {
            for units in ROW_HEIGHTS {
                let doc = doc_entity.clone();
                let label = if units == 1 {
                    "1 Row".to_string()
                } else {
                    format!("{units} Rows")
                };
                menu = menu.item(
                    PopupMenuItem::new(label)
                        .checked(units == current)
                        .on_click(move |_, _, cx| {
                            doc.update(cx, |d, cx| {
                                d.edit_signals(id, |s| s.height = units);
                                cx.notify();
                            });
                        }),
                );
            }
            menu
        });
    }
    let rename_view = view.clone();
    let group_view = view.clone();
    menu = menu
        .item(PopupMenuItem::new("Rename...").on_click(move |_, window, cx| {
            rename_view.update(cx, |this, cx| this.rename_row(id, window, cx));
        }))
        .item(PopupMenuItem::new("Group...").on_click(move |_, window, cx| {
            group_view.update(cx, |this, cx| this.group_selection(window, cx));
        }));
    if collapses_bits {
        let doc = doc_entity.clone();
        menu = menu.item(PopupMenuItem::new("Collapse Bits").on_click(move |_, _, cx| {
            doc.update(cx, |d, cx| {
                d.collapse_bits(id);
                cx.notify();
            });
        }));
    } else if expands_bits {
        let doc = doc_entity.clone();
        menu = menu.item(PopupMenuItem::new("Expand Bits").on_click(move |_, _, cx| {
            doc.update(cx, |d, cx| {
                d.expand_bits(id);
                cx.notify();
            });
        }));
    }
    if collapses_bits || expands_bits {
        let doc = doc_entity.clone();
        menu = menu.item(PopupMenuItem::new("Slice Bus...").on_click(move |_, window, cx| {
            jump_dialog::slice_bus(doc.clone(), Some(id), window, cx);
        }));
    }
    if row.as_signal().is_some() {
        let doc = doc_entity.clone();
        menu = menu.item(PopupMenuItem::new("Time Shift...").on_click(move |_, window, cx| {
            jump_dialog::time_shift(doc.clone(), Some(id), window, cx);
        }));
    }
    if row.is_group() {
        let doc = doc_entity.clone();
        menu = menu.item(PopupMenuItem::new("Ungroup").on_click(move |_, _, cx| {
            doc.update(cx, |d, cx| {
                d.ungroup(id);
                cx.notify();
            });
        }));
    }
    if row.as_signal().is_some() {
        menu = menu.separator();
        let add_doc = doc_entity.clone();
        menu = menu.item(PopupMenuItem::new("Add Decoder...").on_click(move |_, window, cx| {
            add_decoder_dialog(add_doc.clone(), decoder_inputs.clone(), window, cx);
        }));
    } else if decoder_name.is_some() {
        menu = menu.separator();
    }
    if let Some(name) = decoder_name {
        let edit_doc = doc_entity.clone();
        menu = menu.item(
            PopupMenuItem::new(format!("Edit Decoder {name}...")).on_click(move |_, window, cx| {
                edit_decoder_dialog(edit_doc.clone(), name.clone(), window, cx);
            }),
        );
    }
    if let Some(path) = row.as_signal().map(|s| s.path.clone()) {
        menu = menu.item(PopupMenuItem::new("Copy Path").on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(path.clone()));
        }));
    }
    if let Some(value) = value_text {
        menu = menu.item(PopupMenuItem::new("Copy Value at Cursor").on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(value.clone()));
        }));
    }
    let label = if count > 1 {
        format!("Remove {count} Rows")
    } else if row.is_group() {
        "Remove Group and Signals".to_string()
    } else {
        "Remove".to_string()
    };
    menu.separator()
        .item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
            doc_entity.update(cx, |d, cx| {
                if count > 1 {
                    d.remove_selected(false);
                } else {
                    d.remove_row(id);
                }
                cx.notify();
            });
        }))
}

/// A menu item that edits the format of a row, and of the rows selected
/// with it when it is part of the selection.
fn format_item(
    label: impl Into<SharedString>,
    checked: bool,
    doc: &Entity<Document>,
    id: RowId,
    edit: impl Fn(&mut Format) + 'static,
) -> PopupMenuItem {
    let doc = doc.clone();
    PopupMenuItem::new(label).checked(checked).on_click(move |_, _, cx| {
        doc.update(cx, |d, cx| {
            d.edit_signals(id, |s| edit(&mut s.format));
            cx.notify();
        });
    })
}

/// The heading of the project file's maps and filters in menus.
const PROJECT_LABEL: &str = "From weft.toml";

/// A menu item that picks where a row gets value names, and the rows
/// selected with it when it is part of the selection.
fn names_item(
    label: impl Into<SharedString>,
    checked: bool,
    doc: &Entity<Document>,
    id: RowId,
    choice: NamesChoice,
) -> PopupMenuItem {
    let doc = doc.clone();
    PopupMenuItem::new(label).checked(checked).on_click(move |_, _, cx| {
        doc.update(cx, |d, cx| {
            d.choose_names(id, choice.clone(), cx);
            cx.notify();
        });
    })
}

/// Asks for a value map file and loads it into the document's view. `then`
/// runs in the same undo step once the map is in, with its canonical path,
/// and says whether to keep the map, as in `Document::load_map`.
pub fn load_map_dialog(
    doc: Entity<Document>,
    then: impl FnOnce(&mut Document, &std::path::Path, &mut Context<Document>) -> bool + 'static,
    cx: &mut App,
) {
    let rx = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some("Load".into()),
    });
    cx.spawn(async move |cx| {
        let Ok(Ok(Some(paths))) = rx.await else {
            return;
        };
        let Some(path) = paths.into_iter().next() else {
            return;
        };
        // Problems with the file reach the user as a notification.
        doc.update(cx, |d, cx| d.load_map(path, then, cx).detach());
    })
    .detach();
}

/// Asks for a filter and starts it in the document's view where the folder
/// is trusted, see `Document::load_filter`. `then` runs in the same undo
/// step once the filter is in, and says whether to keep the filter. With `needs_signals`, the filter has to name
/// the signals it is for, as no rows are.
pub fn load_filter_dialog(
    doc: Entity<Document>,
    needs_signals: bool,
    then: impl FnOnce(&mut Document, FilterSpec, &mut Context<Document>) -> bool + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let target = filter_target(&doc, needs_signals, cx);
    let done = move |spec: FilterSpec, cx: &mut App| {
        // Problems with the program reach the user as a notification.
        doc.update(cx, |d, cx| {
            let given = spec.clone();
            d.load_filter(spec, move |d, cx| then(d, given, cx), cx).detach();
        });
    };
    filter_dialog::open(None, target, done, window, cx);
}

/// Asks for a decoder and adds it to the view, with its inputs filled in
/// from the `selected` signals where their names tell.
pub fn add_decoder_dialog(doc: Entity<Document>, selected: Vec<VarId>, window: &mut Window, cx: &mut App) {
    let mut target = decoder_target(&doc, selected, None, cx);
    let project_doc = doc.clone();
    target.add_project = Some(Rc::new(move |name: &str, cx: &mut App| {
        project_doc.update(cx, |d, cx| {
            let spec = d.project_decoders().into_iter().find(|p| p.spec.name == name);
            let spec = spec.ok_or_else(|| anyhow::anyhow!("weft.toml has no decoder {name} any more"))?;
            d.add_decoder(spec.spec, None, cx)
        })
    }));
    let done = move |spec: DecoderSpec, cx: &mut App| doc.update(cx, |d, cx| d.add_decoder(spec, None, cx));
    decoder_dialog::open(None, target, done, window, cx);
}

/// Asks for changes to the view's decoder `name`, which then takes its place.
fn edit_decoder_dialog(doc: Entity<Document>, name: String, window: &mut Window, cx: &mut App) {
    let Some(editing) = doc.read(cx).decoder(&name).cloned() else {
        return;
    };
    let target = decoder_target(&doc, Vec::new(), Some(&name), cx);
    let done = move |spec: DecoderSpec, cx: &mut App| doc.update(cx, |d, cx| d.replace_decoder(&name, spec, cx));
    decoder_dialog::open(Some(editing), target, done, window, cx);
}

/// What the decoder dialog needs to know about the document. `editing` is
/// the name of the decoder being changed, which its new version may keep.
fn decoder_target(
    doc: &Entity<Document>,
    selected: Vec<VarId>,
    editing: Option<&str>,
    cx: &App,
) -> decoder_dialog::Target {
    let doc = doc.read(cx);
    decoder_dialog::Target {
        wave: doc.wave.clone(),
        selected,
        taken: doc
            .decoders
            .iter()
            .map(|d| d.name.clone())
            .filter(|n| Some(n.as_str()) != editing)
            .collect(),
        free_names: derive::kinds()
            .iter()
            .map(|k| k.key())
            .chain([derive::PROGRAM])
            .map(|key| (key, doc.free_decoder_name(key)))
            .collect(),
        base: doc.path.parent().map(std::path::Path::to_path_buf).unwrap_or_default(),
        failure: editing.and_then(|name| match doc.decode_state(name)? {
            DecodeState::Failed(e) => Some(e.clone()),
            _ => None,
        }),
        project: if editing.is_none() {
            doc.project_decoders()
        } else {
            Vec::new()
        },
        add_project: None,
        from_project: editing
            .and_then(|name| doc.decoder(name))
            .is_some_and(|spec| doc.follows_project(spec)),
    }
}

/// Asks for changes to a filter of the view, which then takes its place.
fn edit_filter_dialog(doc: Entity<Document>, old: FilterSpec, window: &mut Window, cx: &mut App) {
    let target = filter_target(&doc, false, cx);
    let editing = old.clone();
    let done = move |spec: FilterSpec, cx: &mut App| doc.update(cx, |d, cx| d.replace_filter(&old, spec, cx));
    filter_dialog::open(Some(editing), target, done, window, cx);
}

/// What the filter dialog needs to know about the document.
fn filter_target(doc: &Entity<Document>, needs_signals: bool, cx: &App) -> filter_dialog::Target {
    let doc = doc.read(cx);
    let buses = doc
        .rows
        .iter()
        .filter_map(|r| r.as_signal())
        .filter(|s| s.names_choice == NamesChoice::Auto && s.width().is_some_and(|w| w > 1))
        .map(|s| s.path.clone())
        .collect();
    filter_dialog::Target {
        base: doc.path.parent().map(std::path::Path::to_path_buf).unwrap_or_default(),
        buses,
        needs_signals,
    }
}

/// A menu item that sets how a row draws as a trace, given its current
/// setting. It applies to the rows selected with it as well, where they can
/// be drawn so.
fn analog_item(
    label: &'static str,
    checked: bool,
    doc: &Entity<Document>,
    id: RowId,
    set: impl Fn(Option<Analog>) -> Option<Analog> + 'static,
) -> PopupMenuItem {
    let doc = doc.clone();
    PopupMenuItem::new(label).checked(checked).on_click(move |_, _, cx| {
        doc.update(cx, |d, cx| {
            d.edit_signals(id, |s| s.set_analog(set(s.analog)));
            cx.notify();
        });
    })
}

/// Focuses a dialog's input and selects its text. Call it after
/// `open_dialog`, which remembers what had focus before and gives focus back
/// to it when the dialog closes. Focusing the input first would make the
/// dialog hand focus back to the input, and the wave view would stop
/// hearing keys.
pub(crate) fn focus_field(input: &Entity<InputState>, window: &mut Window, cx: &mut App) {
    input.update(cx, |i, cx| {
        i.focus(window, cx);
        i.select_all(window, cx);
    });
}

/// A row's name, after the scopes that tell it from a twin in a muted color.
/// One run of text, so a narrow column still truncates it at the end.
fn with_prefix(prefix: Option<&SharedString>, name: SharedString, muted: Hsla) -> AnyElement {
    let Some(prefix) = prefix else {
        return name.into_any_element();
    };
    let style = HighlightStyle {
        color: Some(muted),
        ..Default::default()
    };
    StyledText::new(SharedString::from(format!("{prefix}{name}")))
        .with_highlights([(0..prefix.len(), style)])
        .into_any_element()
}

/// What a row shows right of its name: the name of the map or filter that
/// names its values, else its format.
fn row_badge(s: &SignalRow) -> Option<String> {
    let w = s.width()?;
    match &s.names.0 {
        Some(n) if s.format.shows_names(w) => Some(n.name().to_string()),
        _ => s.format.badge(w),
    }
}

/// A row's value at the cursor, as the values column shows it.
fn cursor_value(doc: &Document, row: &Row, colors: &WaveColors, plain: Hsla) -> Option<(String, Hsla)> {
    let t = doc.cursor?;
    let sig = row.as_signal()?;
    let signal = doc.signal(row)?;
    let v = signal.value_at(t)?;
    let ctx = doc.format_context(sig);
    let color = match v.unknown() {
        Some(Unknown::X) => colors.x,
        Some(Unknown::HighZ) => colors.z,
        None => value_label(&v, &sig.format, &ctx)
            .and_then(|l| l.color)
            .map_or(plain, |c| colors.map_color(c)),
    };
    Some((format_value(&v, &sig.format, &ctx), color))
}

fn header_cell(theme: &gpui_kit::component::Theme, text: String) -> impl IntoElement {
    h_flex()
        .flex_none()
        .h(px(RULER_HEIGHT))
        .px_2()
        .items_center()
        .text_xs()
        .font_semibold()
        .text_color(theme.muted_foreground)
        .bg(theme.title_bar)
        .border_b_1()
        .border_color(theme.border)
        .child(text)
}

fn register_canvas_mouse(view: Entity<WaveView>, hitbox: Hitbox, bounds: Bounds<Pixels>, window: &mut Window) {
    {
        let view = view.clone();
        let hitbox = hitbox.clone();
        window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble || !hitbox.is_hovered(window) {
                return;
            }
            if matches!(e.button, MouseButton::Left | MouseButton::Middle) {
                window.capture_pointer(hitbox.id);
            }
            view.update(cx, |this, cx| this.canvas_mouse_down(e, bounds, window, cx));
        });
    }
    {
        let view = view.clone();
        let hitbox = hitbox.clone();
        window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            let hovered = hitbox.is_hovered(window);
            let dragging = view.read(cx).drag.is_some();
            let had_hover = view.read(cx).hover_x.is_some() || view.read(cx).hover_bar.is_some();
            if dragging || hovered || had_hover {
                view.update(cx, |this, cx| this.canvas_mouse_move(e, bounds, hovered, cx));
            }
        });
    }
    window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
        if phase != DispatchPhase::Bubble {
            return;
        }
        if view.read(cx).drag.is_some() {
            view.update(cx, |this, cx| this.canvas_mouse_up(cx));
        }
    });
}

impl Focusable for WaveView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for WaveView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        if !cx.has_active_drag() {
            self.drop = None;
        }
        let empty = self.doc.read(cx).rows.is_empty();
        h_flex()
            .id("wave-view")
            .role(Role::Group)
            .aria_label("Waves")
            .size_full()
            .bg(theme.background)
            .key_context(WAVES_CONTEXT)
            .track_focus(&self.focus)
            .on_scroll(cx.listener(|this, e: &ScrollEvent, window, cx| this.on_scroll(e, window, cx)))
            .on_pinch(cx.listener(|this, e: &PinchEvent, _, cx| this.on_pinch(e, cx)))
            .on_drag_move(cx.listener(|this, e: &DragMoveEvent<ColumnResize>, _, cx| {
                let x = (e.event.position.x - e.bounds.left()).as_f32();
                let total = e.bounds.size.width.as_f32();
                match e.drag(cx).0 {
                    Column::Names => {
                        this.names_width = x.clamp(MIN_NAMES, (total - this.values_width - 200.0).max(MIN_NAMES));
                    }
                    Column::Values => {
                        this.values_width = (x - this.names_width)
                            .clamp(MIN_VALUES, (total - this.names_width - 200.0).max(MIN_VALUES));
                    }
                }
                cx.notify();
            }))
            .on_drag_move(
                cx.listener(|this, e: &DragMoveEvent<VarDrag>, _, cx| this.drag_over(e.event.position, e.bounds, cx)),
            )
            .on_drag_move(
                cx.listener(|this, e: &DragMoveEvent<RowDrag>, _, cx| this.drag_over(e.event.position, e.bounds, cx)),
            )
            .on_drag_move(
                cx.listener(|this, e: &DragMoveEvent<DecoderDrag>, _, cx| {
                    this.drag_over(e.event.position, e.bounds, cx)
                }),
            )
            .on_drop(cx.listener(|this, d: &VarDrag, window, cx| this.drop_vars(d, window, cx)))
            .on_drop(cx.listener(|this, d: &DecoderDrag, window, cx| this.drop_decoder(d, window, cx)))
            .on_drop(cx.listener(|this, d: &RowDrag, window, cx| this.drop_rows(d, window, cx)))
            .child(self.render_names(cx))
            .child(self.render_splitter("split-names", Column::Names, cx))
            .child(self.render_values(cx))
            .child(self.render_splitter("split-values", Column::Values, cx))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(self.render_canvas(cx))
                    .when(empty, |d| d.child(self.render_empty_hint(cx))),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;

    use gpui_kit::{AppContext as _, TestAppContext};
    use weft_core::{OpenOptions, Progress, Radix, Waveform};

    use super::WaveView;
    use crate::document::Document;
    use crate::settings::{AppState, Settings, Store};

    #[gpui_kit::test]
    fn a_picture_shows_every_row_with_its_value(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(Store {
                settings: Settings::default(),
                state: AppState::default(),
                paths: None,
                load_error: None,
            });
        });
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("crates/weft-core/tests/data/basic.vcd");
        let wave = Arc::new(Waveform::open(&path, &OpenOptions::default(), &Progress::new()).unwrap());
        let doc = cx.new(|cx| Document::new("basic.vcd".into(), wave, Radix::Hex, cx));
        doc.update(cx, |d, cx| {
            let h = &d.wave.hierarchy;
            let vars = ["top.clk", "top.count", "top.cpu.pc"].map(|p| h.resolve_path(p).unwrap());
            d.add_vars(&vars, None, cx);
            d.cursor = Some(12);
            d.wave_width = 300.0;
        });
        cx.run_until_parked();
        let window = cx.add_window(|window, cx| WaveView::new(doc.clone(), window, cx));
        let dir = std::env::temp_dir().join(format!("weft-picture-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut tasks = Vec::new();
        for name in ["v.svg", "v.png", "v.gif"] {
            let task = window.update(cx, |view, window, cx| view.export(dir.join(name), window, cx));
            tasks.push(task.unwrap());
        }
        for _ in 0..20 {
            cx.executor().advance_clock(Duration::from_millis(20));
            cx.run_until_parked();
        }
        let results: Vec<_> = tasks.into_iter().map(futures::executor::block_on).collect();
        assert!(results[0].is_ok() && results[1].is_ok(), "{results:?}");
        assert_eq!(
            results[2].as_ref().unwrap_err().to_string(),
            format!("{} is not an .svg or .png file", dir.join("v.gif").display())
        );
        let svg = std::fs::read_to_string(dir.join("v.svg")).unwrap();
        for text in [
            ">Signals (3)</text>",
            ">count[7:0]</text>",
            ">a5</text>",
            ">pc[31:0]</text>",
        ] {
            assert!(svg.contains(text), "no {text} in {svg}");
        }
        let png = std::fs::read(dir.join("v.png")).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
