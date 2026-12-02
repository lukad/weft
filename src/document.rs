//! One open waveform: its data plus everything the user set up around it.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::{AppContext as _, Context, EventEmitter, SharedString, Task};
use weft_core::model::{Encoding, EnumMap, Time, VarId};
use weft_core::query::{next_edge, prev_edge};
use weft_core::search::SearchIndex;
use weft_core::timefmt::TimeFormat;
use weft_core::view_file::{MarkerEntry, SignalEntry, ViewFile};
use weft_core::{Format, FormatContext, Radix, SignalData, SignalId, Span, Viewport, Waveform};

use crate::history::{History, Weight};
use crate::layout::{Layout, MAX_UNITS};

/// Undo keeps at most this many steps.
const UNDO_STEPS: usize = 200;
/// And at most this many rows and markers across all of its states, about
/// 30 MB, so a long session with thousands of rows stays bounded.
const UNDO_BUDGET: usize = 200_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RowId(pub u64);

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: RowId,
    /// The variable, or `None` when it vanished after a reload.
    pub var: Option<VarId>,
    pub signal: Option<SignalId>,
    pub path: String,
    pub name: SharedString,
    pub encoding: Encoding,
    pub enum_map: Option<Arc<EnumMap>>,
    pub format: Format,
    pub color: u8,
    pub alias: Option<SharedString>,
    /// Height in row units, 1 to `MAX_UNITS`.
    pub height: u8,
    pub selected: bool,
}

impl Row {
    pub fn label(&self) -> SharedString {
        self.alias.clone().unwrap_or_else(|| self.name.clone())
    }

    /// The bus width, or `None` for reals, strings and events.
    pub fn width(&self) -> Option<u32> {
        match self.encoding {
            Encoding::Bits(w) => Some(w),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Marker {
    pub id: u32,
    pub name: SharedString,
    pub time: Time,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectMode {
    Replace,
    Toggle,
    Extend,
}

/// What undo brings back: the rows and how they look, the markers and the
/// baseline. Cursor, zoom and scrolling are navigation and stay as they are.
#[derive(Clone, PartialEq)]
struct Snapshot {
    rows: Vec<Row>,
    markers: Vec<Marker>,
    baseline: Option<Time>,
    next_color: u8,
    /// Which load of the file the rows were resolved against.
    wave_gen: u64,
}

impl Weight for Snapshot {
    fn weight(&self) -> usize {
        self.rows.len() + self.markers.len() + 1
    }
}

/// The state before an edit that spans many events, such as a marker drag.
/// Hand it to `Document::finish_edit` when the edit is over.
pub struct EditStart(Snapshot);

pub enum DocumentEvent {
    /// The waveform was replaced by a fresh load of the same file.
    Reloaded,
    /// The search index finished building.
    SearchReady,
}

pub struct Document {
    pub path: PathBuf,
    pub wave: Arc<Waveform>,
    pub search: Option<Arc<SearchIndex>>,
    pub rows: Vec<Row>,
    /// Where the rows sit, rebuilt after every change to them.
    layout: Layout,
    pub viewport: Viewport,
    /// Width of the waveform area in pixels, as last laid out.
    pub wave_width: f64,
    pub scroll_y: f32,
    pub cursor: Option<Time>,
    pub baseline: Option<Time>,
    pub markers: Vec<Marker>,
    pub default_radix: Radix,
    /// Saved view file, if the view came from or was saved to one.
    pub view_path: Option<PathBuf>,
    fit_pending: bool,
    anchor: Option<usize>,
    /// The moving end of a keyboard selection.
    lead: Option<usize>,
    /// Height of the rows area and of one row, as last laid out.
    view_height: f32,
    row_height: f32,
    next_row: u64,
    next_marker: u32,
    next_color: u8,
    history: History<Snapshot>,
    /// Nesting of undoable edits. Only the outermost one records a step.
    edit_depth: u32,
    edit_start: Option<Snapshot>,
    /// Counts reloads, so undo knows when rows need resolving again.
    wave_gen: u64,
    loading: Option<Task<()>>,
    _search_task: Option<Task<()>>,
}

impl EventEmitter<DocumentEvent> for Document {}

impl Document {
    pub fn new(path: PathBuf, wave: Arc<Waveform>, default_radix: Radix, cx: &mut Context<Self>) -> Self {
        let mut doc = Self {
            path,
            viewport: Viewport::fit(span_of(&wave), 1000.0),
            wave,
            search: None,
            rows: Vec::new(),
            layout: Layout::default(),
            wave_width: 0.0,
            scroll_y: 0.0,
            cursor: None,
            baseline: None,
            markers: Vec::new(),
            default_radix,
            view_path: None,
            fit_pending: true,
            anchor: None,
            lead: None,
            view_height: 0.0,
            row_height: 26.0,
            next_row: 0,
            next_marker: 1,
            next_color: 0,
            history: History::new(UNDO_STEPS, UNDO_BUDGET),
            edit_depth: 0,
            edit_start: None,
            wave_gen: 0,
            loading: None,
            _search_task: None,
        };
        doc.build_search(cx);
        doc
    }

    fn build_search(&mut self, cx: &mut Context<Self>) {
        let wave = self.wave.clone();
        self._search_task = Some(cx.spawn(async move |this, cx| {
            let index = cx
                .background_spawn(async move { Arc::new(SearchIndex::new(&wave.hierarchy)) })
                .await;
            this.update(cx, |this, cx| {
                this.search = Some(index);
                cx.emit(DocumentEvent::SearchReady);
                cx.notify();
            })
            .ok();
        }));
    }

    pub fn span(&self) -> Span {
        span_of(&self.wave)
    }

    pub fn time_format(&self) -> TimeFormat {
        TimeFormat::new(self.wave.meta.timescale)
    }

    /// What formatting a row's values needs besides the value.
    pub fn format_context<'a>(&self, row: &'a Row) -> FormatContext<'a> {
        FormatContext {
            enum_map: row.enum_map.as_deref(),
            time: Some(self.time_format()),
        }
    }

    pub fn file_name(&self) -> SharedString {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default()
            .into()
    }

    pub fn signal(&self, row: &Row) -> Option<Arc<dyn SignalData>> {
        row.signal.and_then(|s| self.wave.signal(s))
    }

    // Layout -------------------------------------------------------------

    /// Called with the laid out width of the waveform area. Fits the view
    /// the first time a width is known.
    pub fn set_wave_width(&mut self, width: f64) {
        if width <= 0.0 || (width - self.wave_width).abs() < 0.5 && !self.fit_pending {
            return;
        }
        self.wave_width = width;
        if self.fit_pending {
            self.viewport = Viewport::fit(self.span(), width);
            self.fit_pending = false;
        } else {
            self.viewport.clamp(width, self.span());
        }
    }

    /// Called with the laid out height of the rows area and the row height.
    pub fn set_row_layout(&mut self, view_height: f32, row_height: f32) {
        self.view_height = view_height;
        self.row_height = row_height;
    }

    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    /// Lays the rows out again. Every edit of the rows ends with this.
    fn relayout(&mut self) {
        self.layout = Layout::build(self.rows.iter().enumerate().map(|(i, r)| (i, r.height as u32)));
    }

    /// Height of all rows in pixels.
    pub fn content_height(&self) -> f32 {
        self.layout.total() as f32 * self.row_height
    }

    /// How far the rows scroll. One spare row past the last keeps it clear
    /// of the bottom edge.
    pub fn max_scroll(&self) -> f32 {
        (self.content_height() - self.view_height + self.row_height).max(0.0)
    }

    pub fn scroll_by(&mut self, dy: f32) {
        self.scroll_to(self.scroll_y - dy);
    }

    pub fn scroll_to(&mut self, y: f32) {
        self.scroll_y = y.clamp(0.0, self.max_scroll());
    }

    /// Scrolls the least amount that shows row `ix` in full, or its top
    /// when it is taller than the view.
    fn reveal_row(&mut self, ix: usize) {
        let Some(line) = self.layout.line_of_row(ix).and_then(|l| self.layout.get(l)) else {
            return;
        };
        let top = line.top as f32 * self.row_height;
        let bottom = line.bottom() as f32 * self.row_height;
        if top < self.scroll_y {
            self.scroll_y = top;
        } else if self.view_height > 0.0 && bottom > self.scroll_y + self.view_height {
            self.scroll_y = (bottom - self.view_height).min(top).min(self.max_scroll());
        }
    }

    // Rows ---------------------------------------------------------------

    /// Adds variables as rows at `at` (or the end), skipping ones already shown.
    pub fn add_vars(&mut self, vars: &[VarId], at: Option<usize>, cx: &mut Context<Self>) {
        self.undoable(|d| d.insert_vars(vars, at, cx));
    }

    fn insert_vars(&mut self, vars: &[VarId], at: Option<usize>, cx: &mut Context<Self>) {
        let shown: HashSet<VarId> = self.rows.iter().filter_map(|r| r.var).collect();
        let mut new_rows = Vec::new();
        for &var in vars {
            if shown.contains(&var) || new_rows.iter().any(|r: &Row| r.var == Some(var)) {
                continue;
            }
            let color = self.next_color;
            self.next_color = (self.next_color + 1) % 7;
            new_rows.push(self.make_row(var, Format::new(self.default_radix), color, None));
        }
        if new_rows.is_empty() {
            return;
        }
        let at = at.unwrap_or(self.rows.len()).min(self.rows.len());
        for r in self.rows.iter_mut() {
            r.selected = false;
        }
        let count = new_rows.len();
        self.rows.splice(at..at, new_rows);
        for r in &mut self.rows[at..at + count] {
            r.selected = true;
        }
        self.anchor = Some(at);
        self.load_signals(cx);
        cx.notify();
    }

    fn make_row(&mut self, var: VarId, format: Format, color: u8, alias: Option<SharedString>) -> Row {
        let h = &self.wave.hierarchy;
        let v = h.var(var);
        self.next_row += 1;
        Row {
            id: RowId(self.next_row),
            var: Some(var),
            signal: Some(v.signal),
            path: h.var_path(var),
            name: v.display_name().into(),
            encoding: v.encoding,
            enum_map: v.enum_map.clone(),
            format,
            color,
            alias,
            height: 1,
            selected: false,
        }
    }

    /// Loads every shown signal that is not in memory yet, off the UI thread.
    fn load_signals(&mut self, cx: &mut Context<Self>) {
        let missing: Vec<SignalId> = self
            .rows
            .iter()
            .filter_map(|r| r.signal)
            .filter(|&s| !self.wave.is_loaded(s))
            .collect();
        if missing.is_empty() {
            return;
        }
        let wave = self.wave.clone();
        let previous = self.loading.take();
        self.loading = Some(cx.spawn(async move |this, cx| {
            if let Some(previous) = previous {
                previous.await;
            }
            cx.background_spawn(async move { wave.ensure_loaded(&missing) }).await;
            this.update(cx, |_, cx| cx.notify()).ok();
        }));
    }

    pub fn is_loading_signals(&self) -> bool {
        self.rows
            .iter()
            .filter_map(|r| r.signal)
            .any(|s| !self.wave.is_loaded(s))
    }

    pub fn select_row(&mut self, ix: usize, mode: SelectMode) {
        if ix >= self.rows.len() {
            return;
        }
        self.lead = Some(ix);
        match mode {
            SelectMode::Replace => {
                for (i, r) in self.rows.iter_mut().enumerate() {
                    r.selected = i == ix;
                }
                self.anchor = Some(ix);
            }
            SelectMode::Toggle => {
                self.rows[ix].selected = !self.rows[ix].selected;
                self.anchor = Some(ix);
            }
            SelectMode::Extend => {
                let a = self.anchor.unwrap_or(ix).min(self.rows.len() - 1);
                let (lo, hi) = if a <= ix { (a, ix) } else { (ix, a) };
                for (i, r) in self.rows.iter_mut().enumerate() {
                    r.selected = (lo..=hi).contains(&i);
                }
            }
        }
    }

    pub fn select_all(&mut self) {
        for r in self.rows.iter_mut() {
            r.selected = true;
        }
    }

    pub fn remove_selected(&mut self) {
        self.undoable(|d| {
            let first = d.rows.iter().position(|r| r.selected);
            d.rows.retain(|r| !r.selected);
            d.anchor = None;
            d.lead = None;
            // Keep a selection where the removed rows were, so Backspace can repeat.
            if let Some(ix) = first.filter(|_| !d.rows.is_empty()) {
                d.select_row(ix.min(d.rows.len() - 1), SelectMode::Replace);
            }
            d.relayout();
            d.scroll_y = d.scroll_y.min(d.max_scroll());
        });
    }

    /// Moves the selection one row, or grows it from the anchor with `extend`.
    pub fn step_selection(&mut self, forward: bool, extend: bool) {
        let Some(last) = self.rows.len().checked_sub(1) else {
            return;
        };
        let next = match self.lead.or(self.anchor) {
            None if forward => 0,
            None => last,
            Some(i) if forward => (i + 1).min(last),
            Some(i) => i.saturating_sub(1),
        };
        let mode = if extend {
            SelectMode::Extend
        } else {
            SelectMode::Replace
        };
        self.select_row(next, mode);
        self.reveal_row(next);
    }

    /// Moves the selected rows one place up or down as a block.
    pub fn move_selected(&mut self, up: bool) {
        self.undoable(|d| d.shift_selected(up));
    }

    fn shift_selected(&mut self, up: bool) {
        let selected: Vec<usize> = (0..self.rows.len()).filter(|&i| self.rows[i].selected).collect();
        let (Some(&first), Some(&last)) = (selected.first(), selected.last()) else {
            return;
        };
        if up {
            if first == 0 {
                return;
            }
            for &i in &selected {
                self.rows.swap(i - 1, i);
            }
        } else {
            if last + 1 >= self.rows.len() {
                return;
            }
            for &i in selected.iter().rev() {
                self.rows.swap(i, i + 1);
            }
        }
        let shift = |i: usize| if up { i - 1 } else { i + 1 };
        self.anchor = self.anchor.map(shift);
        self.lead = self.lead.map(shift);
        self.relayout();
        self.reveal_row(if up { first - 1 } else { last + 1 });
    }

    pub fn remove_row(&mut self, id: RowId) {
        self.undoable(|d| d.rows.retain(|r| r.id != id));
    }

    /// Moves the rows with `ids` so they start at index `to` of the current list.
    pub fn move_rows(&mut self, ids: &[RowId], to: usize) {
        self.undoable(|d| {
            let to_id = d.rows.get(to).map(|r| r.id);
            let (moving, mut rest): (Vec<Row>, Vec<Row>) = d.rows.drain(..).partition(|r| ids.contains(&r.id));
            let at = to_id
                .and_then(|id| rest.iter().position(|r| r.id == id))
                .unwrap_or(rest.len());
            rest.splice(at..at, moving);
            d.rows = rest;
        });
    }

    /// Applies `f` to the selected rows, or to `row` when it is not selected.
    pub fn edit_rows(&mut self, row: RowId, mut f: impl FnMut(&mut Row)) {
        self.undoable(|d| {
            let row_selected = d.rows.iter().any(|r| r.id == row && r.selected);
            for r in d.rows.iter_mut() {
                if r.id == row || (row_selected && r.selected) {
                    f(r);
                }
            }
        });
    }

    // Time ---------------------------------------------------------------

    pub fn zoom(&mut self, factor: f64, anchor_x: Option<f64>) {
        let width = self.wave_width.max(1.0);
        let anchor = anchor_x.unwrap_or_else(|| {
            self.cursor
                .map(|t| self.viewport.x_of(t as f64))
                .filter(|x| (0.0..=width).contains(x))
                .unwrap_or(width / 2.0)
        });
        let span = self.span();
        self.viewport.zoom(factor, anchor, width, span);
    }

    pub fn pan(&mut self, dx: f64) {
        let span = self.span();
        self.viewport.pan(dx, self.wave_width.max(1.0), span);
    }

    /// Moves the view so it starts at time `t`, zoom unchanged.
    pub fn pan_to(&mut self, t: f64) {
        let span = self.span();
        self.viewport.start = t;
        self.viewport.clamp(self.wave_width.max(1.0), span);
    }

    pub fn zoom_fit(&mut self) {
        self.viewport = Viewport::fit(self.span(), self.wave_width.max(1.0));
    }

    pub fn show_range(&mut self, a: f64, b: f64) {
        let span = self.span();
        self.viewport.show_range(a, b, self.wave_width.max(1.0), span);
    }

    fn reveal(&mut self, t: Time) {
        let span = self.span();
        self.viewport.reveal(t as f64, 40.0, self.wave_width.max(1.0), span);
    }

    pub fn clamp_time(&self, t: f64) -> Time {
        let span = self.span();
        (t.round().max(0.0) as Time).clamp(span.start, span.end)
    }

    pub fn set_cursor(&mut self, t: Time) {
        self.cursor = Some(t);
    }

    pub fn set_baseline(&mut self, t: Option<Time>) {
        self.undoable(|d| d.baseline = t);
    }

    pub fn move_cursor_to(&mut self, t: Time) {
        self.cursor = Some(t);
        self.reveal(t);
    }

    /// Moves the cursor to the next or previous edge of the selected rows,
    /// or of all rows when none is selected.
    pub fn jump_edge(&mut self, forward: bool) {
        let any_selected = self.rows.iter().any(|r| r.selected);
        let signals: Vec<Arc<dyn SignalData>> = self
            .rows
            .iter()
            .filter(|r| r.selected || !any_selected)
            .filter_map(|r| self.signal(r))
            .collect();
        let refs = signals.iter().map(|s| s.as_ref());
        let from = self.cursor.unwrap_or(self.span().start);
        let target = if forward {
            next_edge(refs, from)
        } else {
            prev_edge(refs, from)
        };
        if let Some(t) = target {
            self.move_cursor_to(t);
        }
    }

    // Markers ------------------------------------------------------------

    /// Drops a marker at `t`. A marker already there is reused, since a
    /// second one on the same time would only hide the first.
    pub fn add_marker(&mut self, t: Time) -> u32 {
        if let Some(m) = self.markers.iter().find(|m| m.time == t) {
            return m.id;
        }
        self.undoable(|d| {
            let id = d.next_marker;
            d.next_marker += 1;
            d.markers.push(Marker {
                id,
                name: format!("M{id}").into(),
                time: t,
            });
            d.markers.sort_by_key(|m| m.time);
            id
        })
    }

    /// Moves a marker without recording an undo step. A drag calls this
    /// for every mouse move between `start_edit` and `finish_edit`.
    pub fn move_marker(&mut self, id: u32, t: Time) {
        if let Some(m) = self.markers.iter_mut().find(|m| m.id == id) {
            m.time = t;
        }
        self.markers.sort_by_key(|m| m.time);
    }

    pub fn rename_marker(&mut self, id: u32, name: SharedString) {
        self.undoable(|d| {
            if let Some(m) = d.markers.iter_mut().find(|m| m.id == id) {
                m.name = name;
            }
        });
    }

    pub fn remove_marker(&mut self, id: u32) {
        self.undoable(|d| d.markers.retain(|m| m.id != id));
    }

    pub fn clear_markers(&mut self) {
        self.undoable(|d| d.markers.clear());
    }

    pub fn jump_marker(&mut self, forward: bool) {
        let from = self.cursor.unwrap_or(self.span().start);
        let target = if forward {
            self.markers.iter().map(|m| m.time).find(|&t| t > from)
        } else {
            self.markers.iter().rev().map(|m| m.time).find(|&t| t < from)
        };
        if let Some(t) = target {
            self.move_cursor_to(t);
        }
    }

    // Views and reload ---------------------------------------------------

    pub fn to_view_file(&self) -> ViewFile {
        let mut v = ViewFile::new();
        v.viewport = (!self.fit_pending).then_some(self.viewport);
        v.cursor = self.cursor;
        v.baseline = self.baseline;
        v.signals = self
            .rows
            .iter()
            .map(|r| {
                let mut entry = SignalEntry {
                    path: r.path.clone(),
                    color: Some(r.color),
                    alias: r.alias.as_ref().map(|a| a.to_string()),
                    height: (r.height > 1).then_some(r.height),
                    ..Default::default()
                };
                entry.set_format(&r.format);
                entry
            })
            .collect();
        v.markers = self
            .markers
            .iter()
            .map(|m| MarkerEntry {
                name: m.name.to_string(),
                time: m.time,
            })
            .collect();
        v
    }

    pub fn apply_view(&mut self, view: &ViewFile, cx: &mut Context<Self>) {
        self.rows.clear();
        for entry in &view.signals {
            let format = entry.format(self.default_radix);
            let color = entry.color.unwrap_or(0);
            let alias = entry.alias.clone().map(SharedString::from);
            let mut row = match self.wave.hierarchy.resolve_path(&entry.path) {
                Some(var) => self.make_row(var, format, color, alias),
                None => self.missing_row(entry.path.clone(), format, color, alias),
            };
            row.height = entry.height.unwrap_or(1).clamp(1, MAX_UNITS);
            self.rows.push(row);
        }
        self.relayout();
        self.next_color = (self.rows.len() % 7) as u8;
        self.markers.clear();
        for m in &view.markers {
            let id = self.add_marker(m.time);
            self.rename_marker(id, m.name.clone().into());
        }
        self.cursor = view.cursor;
        self.baseline = view.baseline;
        if let Some(vp) = view.viewport {
            self.viewport = vp;
            self.fit_pending = false;
            if self.wave_width > 0.0 {
                let span = self.span();
                self.viewport.clamp(self.wave_width, span);
            }
        }
        // A view opened with the file is where editing starts, not a step.
        self.history.clear();
        self.load_signals(cx);
        cx.notify();
    }

    fn missing_row(&mut self, path: String, format: Format, color: u8, alias: Option<SharedString>) -> Row {
        self.next_row += 1;
        let name = path.rsplit('.').next().unwrap_or(&path).to_string();
        Row {
            id: RowId(self.next_row),
            var: None,
            signal: None,
            path,
            name: name.into(),
            encoding: Encoding::Bits(1),
            enum_map: None,
            format,
            color,
            alias,
            height: 1,
            selected: false,
        }
    }

    /// Swaps in a fresh load of the file, keeping rows, markers and zoom.
    pub fn replace_wave(&mut self, wave: Arc<Waveform>, cx: &mut Context<Self>) {
        self.wave = wave;
        self.wave_gen += 1;
        let old = std::mem::take(&mut self.rows);
        self.rows = self.resolve_rows(old);
        self.relayout();
        if self.wave_width > 0.0 {
            let span = self.span();
            self.viewport.clamp(self.wave_width, span);
        }
        self.search = None;
        self.build_search(cx);
        self.load_signals(cx);
        cx.emit(DocumentEvent::Reloaded);
        cx.notify();
    }
}

impl Document {
    // Undo ---------------------------------------------------------------

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            rows: self.rows.clone(),
            markers: self.markers.clone(),
            baseline: self.baseline,
            next_color: self.next_color,
            wave_gen: self.wave_gen,
        }
    }

    /// Runs an edit and records the state before it as one undo step, if
    /// anything changed. Edits nested inside it fold into the same step.
    fn undoable<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        if self.edit_depth == 0 {
            self.edit_start = Some(self.snapshot());
        }
        self.edit_depth += 1;
        let result = f(self);
        self.relayout();
        self.edit_depth -= 1;
        if self.edit_depth == 0
            && let Some(before) = self.edit_start.take()
        {
            self.record(before);
        }
        result
    }

    fn record(&mut self, before: Snapshot) {
        if before != self.snapshot() {
            self.history.push(before);
        }
    }

    /// Starts an edit that spans many events. Edits made until the matching
    /// `finish_edit` become one undo step.
    pub fn start_edit(&self) -> EditStart {
        EditStart(self.snapshot())
    }

    pub fn finish_edit(&mut self, start: EditStart) {
        self.record(start.0);
    }

    pub fn undo(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.history.can_undo() {
            return false;
        }
        let current = self.snapshot();
        let Some(before) = self.history.undo(current) else {
            return false;
        };
        self.restore(before, cx);
        true
    }

    pub fn redo(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.history.can_redo() {
            return false;
        }
        let current = self.snapshot();
        let Some(after) = self.history.redo(current) else {
            return false;
        };
        self.restore(after, cx);
        true
    }

    fn restore(&mut self, s: Snapshot, cx: &mut Context<Self>) {
        self.rows = if s.wave_gen == self.wave_gen {
            s.rows
        } else {
            self.resolve_rows(s.rows)
        };
        self.relayout();
        self.markers = s.markers;
        self.baseline = s.baseline;
        self.next_color = s.next_color;
        let first = self.rows.iter().position(|r| r.selected);
        self.anchor = first;
        self.lead = None;
        self.scroll_y = self.scroll_y.min(self.max_scroll());
        // Show what came back or changed: the edited rows are the selected ones.
        if let Some(ix) = first {
            self.reveal_row(ix);
        }
        self.load_signals(cx);
        cx.notify();
    }

    /// Rows from an earlier load of the file, matched again by path.
    fn resolve_rows(&mut self, rows: Vec<Row>) -> Vec<Row> {
        rows.into_iter()
            .map(|r| {
                let mut row = match self.wave.hierarchy.resolve_path(&r.path) {
                    Some(var) => self.make_row(var, r.format, r.color, r.alias.clone()),
                    None => self.missing_row(r.path.clone(), r.format, r.color, r.alias.clone()),
                };
                row.id = r.id;
                row.height = r.height;
                row.selected = r.selected;
                row
            })
            .collect()
    }
}

fn span_of(wave: &Waveform) -> Span {
    Span {
        start: wave.start_time(),
        end: wave.end_time().max(wave.start_time() + 1),
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*` together with a gpui glob: that would shadow `#[test]`.
    use super::{Document, SelectMode};
    use gpui_kit::{AppContext as _, Entity, TestAppContext};
    use std::path::Path;
    use std::sync::Arc;
    use weft_core::{OpenOptions, Progress, Radix, VarId, Waveform};

    fn load() -> Arc<Waveform> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("crates/weft-core/tests/data/basic.vcd");
        Arc::new(Waveform::open(&path, &OpenOptions::default(), &Progress::new()).unwrap())
    }

    fn open(cx: &mut TestAppContext) -> (Entity<Document>, Vec<VarId>) {
        let wave = load();
        let vars = wave.hierarchy.var_ids().collect();
        let doc = cx.new(|cx| Document::new("basic.vcd".into(), wave, Radix::Hex, cx));
        (doc, vars)
    }

    #[gpui_kit::test]
    fn undo_and_redo_walk_the_edits(cx: &mut TestAppContext) {
        let (doc, vars) = open(cx);
        doc.update(cx, |d, cx| {
            d.add_vars(&vars[..3], None, cx);
            // Selecting is not an edit, the removal after it is.
            d.select_row(0, SelectMode::Replace);
            d.remove_selected();
            assert_eq!(d.rows.len(), 2);
            let id = d.rows[0].id;
            d.edit_rows(id, |r| r.color = 5);
            d.add_marker(10);

            assert!(d.undo(cx));
            assert!(d.markers.is_empty());
            assert!(d.undo(cx));
            assert_ne!(d.rows[0].color, 5);
            // The removed row comes back selected, as it was.
            assert!(d.undo(cx));
            assert_eq!(d.rows.len(), 3);
            assert!(d.rows[0].selected && !d.rows[1].selected);
            assert!(d.undo(cx));
            assert!(d.rows.is_empty());
            assert!(!d.undo(cx));

            assert!(d.redo(cx));
            assert_eq!(d.rows.len(), 3);
            // A new edit ends the redo trail.
            let last = d.rows[2].id;
            d.remove_row(last);
            assert!(!d.redo(cx));
        });
    }

    #[gpui_kit::test]
    fn no_op_edits_and_drags(cx: &mut TestAppContext) {
        let (doc, vars) = open(cx);
        doc.update(cx, |d, cx| {
            d.add_vars(&vars[..2], None, cx);
            // Already shown, and already at the top: nothing to undo.
            d.add_vars(&vars[..2], None, cx);
            d.select_row(0, SelectMode::Replace);
            d.move_selected(true);
            assert!(d.undo(cx));
            assert!(d.rows.is_empty());
            assert!(d.redo(cx));

            // A drag of many moves is one step.
            let id = d.add_marker(10);
            let start = d.start_edit();
            d.move_marker(id, 20);
            d.move_marker(id, 30);
            d.finish_edit(start);
            assert_eq!(d.markers[0].time, 30);
            assert!(d.undo(cx));
            assert_eq!(d.markers[0].time, 10);
            assert!(d.undo(cx));
            assert!(d.markers.is_empty());
        });
    }

    #[gpui_kit::test]
    fn tall_rows_lay_out_and_save(cx: &mut TestAppContext) {
        let (doc, vars) = open(cx);
        doc.update(cx, |d, cx| {
            d.add_vars(&vars[..3], None, cx);
            d.select_row(1, SelectMode::Replace);
            let id = d.rows[1].id;
            d.edit_rows(id, |r| r.height = 4);
            assert_eq!(d.layout().total(), 6);
            assert_eq!(d.layout().lines()[2].top, 5);
            assert!(d.undo(cx));
            assert_eq!(d.layout().total(), 3);
            assert!(d.redo(cx));

            let view = d.to_view_file();
            assert_eq!(view.signals[1].height, Some(4));
            assert_eq!(view.signals[0].height, None);
            d.apply_view(&view, cx);
            assert_eq!(d.rows[1].height, 4);
            assert_eq!(d.layout().total(), 6);
        });
    }

    #[gpui_kit::test]
    fn undo_reaches_back_across_a_reload(cx: &mut TestAppContext) {
        let (doc, vars) = open(cx);
        doc.update(cx, |d, cx| {
            d.add_vars(&vars[..3], None, cx);
            let first = d.rows[0].id;
            d.remove_row(first);
            d.replace_wave(load(), cx);
            assert!(d.undo(cx));
            assert_eq!(d.rows.len(), 3);
            assert_eq!(d.rows[0].id, first);
            // Rows from before the reload point into the new load.
            let wave = d.wave.clone();
            for r in &d.rows {
                let var = r.var.expect("resolved");
                assert_eq!(wave.hierarchy.var_path(var), r.path);
                assert_eq!(r.signal, Some(wave.hierarchy.var(var).signal));
            }
        });
    }
}
