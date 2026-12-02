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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RowId(pub u64);

#[derive(Clone, Debug)]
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

    fn max_scroll(&self) -> f32 {
        let content = self.rows.len() as f32 * self.row_height;
        (content - self.view_height + self.row_height).max(0.0)
    }

    pub fn scroll_by(&mut self, dy: f32) {
        self.scroll_y = (self.scroll_y - dy).clamp(0.0, self.max_scroll());
    }

    /// Scrolls the least amount that shows row `ix` in full.
    fn reveal_row(&mut self, ix: usize) {
        let top = ix as f32 * self.row_height;
        let bottom = top + self.row_height;
        if top < self.scroll_y {
            self.scroll_y = top;
        } else if self.view_height > 0.0 && bottom > self.scroll_y + self.view_height {
            self.scroll_y = (bottom - self.view_height).min(self.max_scroll());
        }
    }

    // Rows ---------------------------------------------------------------

    /// Adds variables as rows at `at` (or the end), skipping ones already shown.
    pub fn add_vars(&mut self, vars: &[VarId], at: Option<usize>, cx: &mut Context<Self>) {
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
        let first = self.rows.iter().position(|r| r.selected);
        self.rows.retain(|r| !r.selected);
        self.anchor = None;
        self.lead = None;
        // Keep a selection where the removed rows were, so Backspace can repeat.
        if let Some(ix) = first.filter(|_| !self.rows.is_empty()) {
            self.select_row(ix.min(self.rows.len() - 1), SelectMode::Replace);
        }
        self.scroll_y = self.scroll_y.min(self.max_scroll());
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
        self.reveal_row(if up { first - 1 } else { last + 1 });
    }

    pub fn remove_row(&mut self, id: RowId) {
        self.rows.retain(|r| r.id != id);
    }

    /// Moves the rows with `ids` so they start at index `to` of the current list.
    pub fn move_rows(&mut self, ids: &[RowId], to: usize) {
        let to_id = self.rows.get(to).map(|r| r.id);
        let (moving, mut rest): (Vec<Row>, Vec<Row>) = self.rows.drain(..).partition(|r| ids.contains(&r.id));
        let at = to_id
            .and_then(|id| rest.iter().position(|r| r.id == id))
            .unwrap_or(rest.len());
        rest.splice(at..at, moving);
        self.rows = rest;
    }

    /// Applies `f` to the selected rows, or to `row` when it is not selected.
    pub fn edit_rows(&mut self, row: RowId, mut f: impl FnMut(&mut Row)) {
        let row_selected = self.rows.iter().any(|r| r.id == row && r.selected);
        for r in self.rows.iter_mut() {
            if r.id == row || (row_selected && r.selected) {
                f(r);
            }
        }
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
        self.baseline = t;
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
        let id = self.next_marker;
        self.next_marker += 1;
        self.markers.push(Marker {
            id,
            name: format!("M{id}").into(),
            time: t,
        });
        self.markers.sort_by_key(|m| m.time);
        id
    }

    pub fn move_marker(&mut self, id: u32, t: Time) {
        if let Some(m) = self.markers.iter_mut().find(|m| m.id == id) {
            m.time = t;
        }
        self.markers.sort_by_key(|m| m.time);
    }

    pub fn rename_marker(&mut self, id: u32, name: SharedString) {
        if let Some(m) = self.markers.iter_mut().find(|m| m.id == id) {
            m.name = name;
        }
    }

    pub fn remove_marker(&mut self, id: u32) {
        self.markers.retain(|m| m.id != id);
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
            match self.wave.hierarchy.resolve_path(&entry.path) {
                Some(var) => {
                    let row = self.make_row(var, format, color, alias);
                    self.rows.push(row);
                }
                None => {
                    let row = self.missing_row(entry.path.clone(), format, color, alias);
                    self.rows.push(row);
                }
            }
        }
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
            selected: false,
        }
    }

    /// Swaps in a fresh load of the file, keeping rows, markers and zoom.
    pub fn replace_wave(&mut self, wave: Arc<Waveform>, cx: &mut Context<Self>) {
        self.wave = wave;
        let old = std::mem::take(&mut self.rows);
        for r in old {
            let row = match self.wave.hierarchy.resolve_path(&r.path) {
                Some(var) => {
                    let mut row = self.make_row(var, r.format, r.color, r.alias.clone());
                    row.id = r.id;
                    row.selected = r.selected;
                    row
                }
                None => {
                    let mut row = self.missing_row(r.path.clone(), r.format, r.color, r.alias.clone());
                    row.id = r.id;
                    row
                }
            };
            self.rows.push(row);
        }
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

fn span_of(wave: &Waveform) -> Span {
    Span {
        start: wave.start_time(),
        end: wave.end_time().max(wave.start_time() + 1),
    }
}
