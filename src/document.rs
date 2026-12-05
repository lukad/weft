//! One open waveform: its data plus everything the user set up around it.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result};
use futures::channel::mpsc::{UnboundedReceiver, unbounded};
use gpui_kit::{AppContext as _, Context, EventEmitter, SharedString, Task};
use weft_core::analog::{Analog, Envelope};
use weft_core::control::path_matches;
use weft_core::filter::{Filter, FilterEvent, FilterSpec, StartOptions};
use weft_core::mapping::{ValueMap, Warning};
use weft_core::model::{Encoding, EnumMap, Time, VarId};
use weft_core::project::Project;
use weft_core::query::{next_edge, prev_edge};
use weft_core::search::SearchIndex;
use weft_core::timefmt::TimeFormat;
use weft_core::view_file::{MarkerEntry, SignalEntry, ViewFile};
use weft_core::{Format, FormatContext, Radix, SignalData, SignalId, Span, ValueNames, Viewport, Waveform};

use crate::history::{History, Weight};
use crate::layout::{Layout, MAX_UNITS};
use crate::outline::{self, Node, Slot};
use crate::settings::Store;
use crate::watch::FileWatcher;

/// Undo keeps at most this many steps.
const UNDO_STEPS: usize = 200;
/// And at most this many rows and markers across all of its states, about
/// 30 MB, so a long session with thousands of rows stays bounded.
const UNDO_BUDGET: usize = 200_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RowId(pub u64);

/// One line of the signal list: a signal, or a group header that holds the
/// deeper rows after it.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: RowId,
    /// The signal's own name, or the group's name.
    pub name: SharedString,
    pub alias: Option<SharedString>,
    pub color: u8,
    /// Nesting level, 0 at the top. See `outline`.
    pub depth: u8,
    pub selected: bool,
    pub kind: RowKind,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RowKind {
    Signal(SignalRow),
    Group,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SignalRow {
    /// The variable, or `None` when it vanished after a reload.
    pub var: Option<VarId>,
    pub signal: Option<SignalId>,
    pub path: String,
    pub encoding: Encoding,
    pub enum_map: Option<Arc<EnumMap>>,
    /// Where the row asked to get value names from.
    pub names_choice: NamesChoice,
    /// The value names in effect, worked out from `names_choice` and the
    /// maps and filters in the view.
    pub names: ResolvedNames,
    pub format: Format,
    /// Height in row units, 1 to `MAX_UNITS`.
    pub height: u8,
    /// Drawn as a trace of its values, when set.
    pub analog: Option<Analog>,
}

/// Where a row gets its value names from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum NamesChoice {
    /// The first map or filter whose signals take the row in, in the
    /// order `weft_core::project` gives.
    #[default]
    Auto,
    /// No names, even when a map would apply.
    Off,
    /// This map file, by its canonical path.
    File(PathBuf),
    /// This value filter.
    Filter(FilterSpec),
    /// The project file's filter of this name. By name, so the row follows
    /// edits of the project file.
    ProjectFilter(String),
}

/// The names a row resolved to. They follow from the row's choice and the
/// loaded maps and filters, so they never count as a change for undo.
#[derive(Clone, Debug, Default)]
pub struct ResolvedNames(pub Option<ValueNames>);

impl PartialEq for ResolvedNames {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

/// A map file's contents, as last read.
#[derive(Clone, Debug)]
pub enum MapState {
    Loading,
    Ready(Arc<ValueMap>),
    Failed(String),
}

/// How a value filter in the view is doing.
#[derive(Clone, Debug)]
pub enum FilterState {
    /// The program is being started.
    Starting,
    /// It runs, or ran and stopped, which its `error` tells.
    Running(Arc<Filter>),
    /// It came with a view and the user has not allowed it to run. `asked`
    /// once they were asked.
    Blocked { asked: bool },
    /// The program could not be started.
    Failed(String),
}

/// A value filter `sync_filters` has taken in.
struct FilterEntry {
    state: FilterState,
    /// Counts starts, so a start that a newer one overtook is let go.
    generation: u64,
    /// Turns the filter's events into repaints and problem reports.
    _events: Option<Task<()>>,
    /// The problem last reported, which a start over for a reload does
    /// not report again. A restart the user or a changed file asks for does.
    reported: Option<String>,
    /// Restart the filter when its program or script changes.
    _watchers: Vec<(FileWatcher, Task<()>)>,
}

impl Drop for FilterEntry {
    fn drop(&mut self) {
        // Rows and undo steps may still hold the filter, so stop it here.
        if let FilterState::Running(f) = &self.state {
            f.stop();
        }
    }
}

/// The height a one unit row grows to when it turns analog.
pub const ANALOG_UNITS: u8 = 3;

impl SignalRow {
    /// The bus width, or `None` for reals, strings and events.
    pub fn width(&self) -> Option<u32> {
        match self.encoding {
            Encoding::Bits(w) => Some(w),
            _ => None,
        }
    }

    /// Whether the values can be drawn as an analog trace: buses and reals.
    pub fn can_be_analog(&self) -> bool {
        matches!(self.encoding, Encoding::Bits(w) if w > 1) || self.encoding == Encoding::Real
    }

    /// The analog settings that apply. A row keeps its setting when a reload
    /// turns its signal into one that cannot be plotted, but draws as usual.
    pub fn analog_in_effect(&self) -> Option<Analog> {
        self.analog.filter(|_| self.can_be_analog())
    }

    /// Turns analog display on with `analog`, or off with `None`. A one unit
    /// row grows so the trace has room, and shrinks back when turned off.
    pub fn set_analog(&mut self, analog: Option<Analog>) {
        if !self.can_be_analog() {
            return;
        }
        match (self.analog.is_some(), analog.is_some()) {
            (false, true) if self.height == 1 => self.height = ANALOG_UNITS,
            (true, false) if self.height == ANALOG_UNITS => self.height = 1,
            _ => {}
        }
        self.analog = analog;
    }

    /// What its envelope is cached under, when it is drawn analog.
    fn envelope_key(&self) -> Option<EnvelopeKey> {
        self.analog_in_effect()?;
        Some((self.signal?, self.format))
    }
}

/// Envelopes depend on the signal and on how its values read.
type EnvelopeKey = (SignalId, Format);

impl Row {
    pub fn label(&self) -> SharedString {
        self.alias.clone().unwrap_or_else(|| self.name.clone())
    }

    pub fn as_signal(&self) -> Option<&SignalRow> {
        match &self.kind {
            RowKind::Signal(s) => Some(s),
            RowKind::Group => None,
        }
    }

    pub fn as_signal_mut(&mut self) -> Option<&mut SignalRow> {
        match &mut self.kind {
            RowKind::Signal(s) => Some(s),
            RowKind::Group => None,
        }
    }

    pub fn is_group(&self) -> bool {
        matches!(self.kind, RowKind::Group)
    }

    /// The variable this row shows, if it is a signal that resolved.
    pub fn var(&self) -> Option<VarId> {
        self.as_signal().and_then(|s| s.var)
    }

    /// The bus width, or `None` for groups, reals, strings and events.
    pub fn width(&self) -> Option<u32> {
        self.as_signal().and_then(SignalRow::width)
    }

    /// Height in row units.
    pub fn units(&self) -> u8 {
        self.as_signal().map_or(1, |s| s.height)
    }
}

impl Node for Row {
    fn depth(&self) -> u8 {
        self.depth
    }

    fn set_depth(&mut self, depth: u8) {
        self.depth = depth;
    }

    fn is_group(&self) -> bool {
        Row::is_group(self)
    }
}

/// One thing to add: a group, or a variable. Each comes with its depth
/// relative to where the adding happens.
#[derive(Clone, Debug, PartialEq)]
pub enum OutlineItem {
    Group(SharedString),
    Var(VarId),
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
    maps: Vec<PathBuf>,
    filters: Vec<FilterSpec>,
    /// Which load of the file the rows were resolved against.
    wave_gen: u64,
}

impl Weight for Snapshot {
    fn weight(&self) -> usize {
        self.rows.len() + self.markers.len() + self.maps.len() + self.filters.len() + 1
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
    /// The file changed on disk, and the signals that were just fetched got
    /// no data because of it.
    SourceChanged,
    /// A value map file could not be read, or has lines that were skipped.
    MapProblems { name: String, problems: Vec<String> },
    /// A value filter could not start, or stopped. The message says which
    /// and why.
    FilterProblem { message: String },
    /// A view or the project brought value filters the user has not
    /// allowed to run. See `Document::filters_to_ask`.
    FiltersBlocked,
    /// The project file could not be read. The message says why.
    ProjectProblem { message: String },
}

pub struct Document {
    pub path: PathBuf,
    pub wave: Arc<Waveform>,
    pub search: Option<Arc<SearchIndex>>,
    pub rows: Vec<Row>,
    /// Groups that are folded. Folding is navigation, like scrolling, so it
    /// is not part of undo.
    collapsed: HashSet<RowId>,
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
    /// Value map files loaded into the view, by canonical path, in load order.
    pub maps: Vec<PathBuf>,
    /// What each map file held when last read. It is not part of undo, so
    /// an undo never brings back an older version of an edited map.
    map_store: HashMap<PathBuf, MapState>,
    /// The maps `sync_maps` has taken in, each with the watcher that reads
    /// it again when the file changes. `None` where watching is not possible.
    map_watchers: HashMap<PathBuf, Option<(FileWatcher, Task<()>)>>,
    /// Value filters in the view, in load order.
    pub filters: Vec<FilterSpec>,
    /// The filters `sync_filters` has taken in: those in `filters`, the
    /// project's once a row needs them, and any a row asks for. Leaving it
    /// stops a filter's program.
    filter_entries: HashMap<FilterSpec, FilterEntry>,
    /// The `weft.toml` that applies to the waveform, as last read. It is not
    /// part of the view or of undo: its maps and filters come from the file.
    pub project: Option<Project>,
    /// Reads the project file again when it changes.
    project_watcher: Option<(FileWatcher, Task<()>)>,
    /// What was last said about a project file that could not be read, so
    /// a reload does not say it again while the file stays as it was.
    project_problem: Option<String>,
    fit_pending: bool,
    /// A range to show and a time to reveal, asked for before the waveform
    /// area had a width. The first width applies them.
    pending_range: Option<(f64, f64)>,
    pending_reveal: Option<Time>,
    anchor: Option<RowId>,
    /// The moving end of a keyboard selection.
    lead: Option<RowId>,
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
    /// Envelopes of the analog rows, and the ones being built.
    envelopes: HashMap<EnvelopeKey, Arc<Envelope>>,
    envelope_tasks: HashMap<EnvelopeKey, Task<()>>,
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
            collapsed: HashSet::new(),
            layout: Layout::default(),
            wave_width: 0.0,
            scroll_y: 0.0,
            cursor: None,
            baseline: None,
            markers: Vec::new(),
            default_radix,
            view_path: None,
            maps: Vec::new(),
            map_store: HashMap::new(),
            map_watchers: HashMap::new(),
            filters: Vec::new(),
            filter_entries: HashMap::new(),
            project: None,
            project_watcher: None,
            project_problem: None,
            fit_pending: true,
            pending_range: None,
            pending_reveal: None,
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
            envelopes: HashMap::new(),
            envelope_tasks: HashMap::new(),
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
    pub fn format_context<'a>(&self, row: &'a SignalRow) -> FormatContext<'a> {
        FormatContext {
            enum_map: row.enum_map.as_deref(),
            names: row.names.0.as_ref(),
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
        row.as_signal()?.signal.and_then(|s| self.wave.signal(s))
    }

    // Layout -------------------------------------------------------------

    /// Called with the laid out width of the waveform area. Fits the view
    /// the first time a width is known, then applies what was asked for
    /// before that. Later a view showing the whole file keeps showing it.
    pub fn set_wave_width(&mut self, width: f64) {
        let pending = self.fit_pending || self.pending_range.is_some() || self.pending_reveal.is_some();
        if width <= 0.0 || (width - self.wave_width).abs() < 0.5 && !pending {
            return;
        }
        let old_width = std::mem::replace(&mut self.wave_width, width);
        let span = self.span();
        if std::mem::take(&mut self.fit_pending) {
            self.viewport = Viewport::fit(span, width);
        } else {
            self.viewport.resize(old_width, width, span);
        }
        if let Some((a, b)) = self.pending_range.take() {
            self.viewport.show_range(a, b, width, span);
        }
        if let Some(t) = self.pending_reveal.take() {
            self.viewport.reveal(t as f64, 40.0, width, span);
        }
    }

    /// No width is known yet, so viewport changes have to wait for one.
    fn unlaid(&self) -> bool {
        self.wave_width <= 0.0
    }

    /// Called with the laid out height of the rows area and the row height.
    pub fn set_row_layout(&mut self, view_height: f32, row_height: f32) {
        self.view_height = view_height;
        self.row_height = row_height;
    }

    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    /// Fixes the outline and lays the rows out again. Every edit of the rows
    /// ends with this.
    fn relayout(&mut self) {
        outline::normalize(&mut self.rows);
        let shown = outline::shown(&self.rows, |i| self.is_folded(i));
        self.layout = Layout::build(shown.into_iter().map(|i| (i, self.rows[i].units() as u32)));
        self.prune_envelopes();
    }

    /// Whether the row at `ix` is a folded group.
    pub fn is_folded(&self, ix: usize) -> bool {
        let r = &self.rows[ix];
        r.is_group() && self.collapsed.contains(&r.id)
    }

    /// The index of the row with `id`.
    pub fn index_of(&self, id: RowId) -> Option<usize> {
        self.rows.iter().position(|r| r.id == id)
    }

    /// The signal rows a group holds, at any depth.
    pub fn members(&self, ix: usize) -> impl Iterator<Item = &Row> {
        let end = outline::subtree_end(&self.rows, ix);
        self.rows[ix + 1..end].iter().filter(|r| !r.is_group())
    }

    /// How many signals a group holds, at any depth.
    pub fn signal_count(&self, ix: usize) -> usize {
        self.members(ix).count()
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
    pub fn add_vars(&mut self, vars: &[VarId], at: Option<Slot>, cx: &mut Context<Self>) {
        let items: Vec<(u8, OutlineItem)> = vars.iter().map(|&v| (0, OutlineItem::Var(v))).collect();
        self.add_outline(&items, at, cx);
    }

    /// Adds groups and variables at `at` (or the end). A plain list of
    /// variables skips the ones already shown. Groups bring all of theirs,
    /// so a group always holds what it was made from. The rows added at the
    /// top level of `items` end up selected.
    pub fn add_outline(&mut self, items: &[(u8, OutlineItem)], at: Option<Slot>, cx: &mut Context<Self>) {
        self.undoable(|d| d.insert_outline(items, at, cx));
    }

    fn insert_outline(&mut self, items: &[(u8, OutlineItem)], at: Option<Slot>, cx: &mut Context<Self>) {
        let plain = items.iter().all(|(_, i)| matches!(i, OutlineItem::Var(_)));
        let mut seen: HashSet<VarId> = if plain {
            self.rows.iter().filter_map(Row::var).collect()
        } else {
            HashSet::new()
        };
        let slot = at.unwrap_or(Slot {
            at: self.rows.len(),
            depth: 0,
        });
        let mut new_rows = Vec::new();
        for (depth, item) in items {
            let mut row = match item {
                OutlineItem::Var(var) => {
                    if plain && !seen.insert(*var) {
                        continue;
                    }
                    let color = self.take_color();
                    self.make_row(*var, Format::new(self.default_radix), color, None)
                }
                OutlineItem::Group(name) => {
                    let color = self.take_color();
                    self.group_row(name.clone(), color)
                }
            };
            row.depth = slot.depth.saturating_add(*depth);
            row.selected = *depth == 0;
            new_rows.push(row);
        }
        if new_rows.is_empty() {
            return;
        }
        let at = slot.at.min(self.rows.len());
        for r in self.rows.iter_mut() {
            r.selected = false;
        }
        self.anchor = Some(new_rows[0].id);
        self.lead = None;
        self.rows.splice(at..at, new_rows);
        // A project filter starts once the first row it names is shown.
        self.sync_filters(cx);
        self.load_signals(cx);
        cx.notify();
    }

    fn take_color(&mut self) -> u8 {
        let color = self.next_color;
        self.next_color = (self.next_color + 1) % 7;
        color
    }

    fn next_id(&mut self) -> RowId {
        self.next_row += 1;
        RowId(self.next_row)
    }

    fn make_row(&mut self, var: VarId, format: Format, color: u8, alias: Option<SharedString>) -> Row {
        let id = self.next_id();
        let h = &self.wave.hierarchy;
        let v = h.var(var);
        Row {
            id,
            name: v.display_name().into(),
            alias,
            color,
            depth: 0,
            selected: false,
            kind: RowKind::Signal(SignalRow {
                var: Some(var),
                signal: Some(v.signal),
                path: h.var_path(var),
                encoding: v.encoding,
                enum_map: v.enum_map.clone(),
                names_choice: NamesChoice::Auto,
                names: ResolvedNames::default(),
                format,
                height: 1,
                analog: None,
            }),
        }
    }

    fn group_row(&mut self, name: SharedString, color: u8) -> Row {
        Row {
            id: self.next_id(),
            name,
            alias: None,
            color,
            depth: 0,
            selected: false,
            kind: RowKind::Group,
        }
    }

    /// Loads every shown signal that is not in memory yet, off the UI thread.
    fn load_signals(&mut self, cx: &mut Context<Self>) {
        let missing: Vec<SignalId> = self.signal_ids().filter(|&s| !self.wave.is_loaded(s)).collect();
        if missing.is_empty() {
            return;
        }
        let wave = self.wave.clone();
        let previous = self.loading.take();
        self.loading = Some(cx.spawn(async move |this, cx| {
            if let Some(previous) = previous {
                previous.await;
            }
            let fetched = wave.clone();
            cx.background_spawn(async move { fetched.ensure_loaded(&missing) })
                .await;
            this.update(cx, |this, cx| {
                // A reload may have replaced the waveform in the meantime.
                if wave.source_changed() && Arc::ptr_eq(&this.wave, &wave) {
                    cx.emit(DocumentEvent::SourceChanged);
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn signal_ids(&self) -> impl Iterator<Item = SignalId> + '_ {
        self.rows.iter().filter_map(|r| r.as_signal()?.signal)
    }

    pub fn is_loading_signals(&self) -> bool {
        self.signal_ids().any(|s| !self.wave.is_loaded(s))
    }

    /// The envelope of an analog row, once it is built.
    pub fn envelope(&self, s: &SignalRow) -> Option<Arc<Envelope>> {
        self.envelopes.get(&s.envelope_key()?).cloned()
    }

    /// Builds the envelopes that analog rows in view lack, off the UI
    /// thread. Rows out of view wait until they scroll in. Call it on every
    /// frame. It is cheap when there is nothing to build.
    pub fn build_envelopes(&mut self, cx: &mut Context<Self>) {
        if self.row_height <= 0.0 {
            return;
        }
        let y0 = self.scroll_y / self.row_height;
        let y1 = (self.scroll_y + self.view_height) / self.row_height;
        let wanted: Vec<EnvelopeKey> = self.layout.lines()[self.layout.visible(y0, y1)]
            .iter()
            .filter_map(|l| self.rows[l.row].as_signal()?.envelope_key())
            .filter(|key| !self.envelopes.contains_key(key) && !self.envelope_tasks.contains_key(key))
            .collect();
        for key in wanted {
            // A signal still loading gets its envelope on a later frame.
            let Some(data) = self.wave.signal(key.0) else {
                continue;
            };
            let task = cx.spawn(async move |this, cx| {
                let envelope = cx
                    .background_spawn(async move { Envelope::build(data.as_ref(), &key.1) })
                    .await;
                this.update(cx, |d, cx| {
                    d.envelope_tasks.remove(&key);
                    d.envelopes.insert(key, Arc::new(envelope));
                    cx.notify();
                })
                .ok();
            });
            self.envelope_tasks.insert(key, task);
        }
    }

    /// Drops the envelopes no row draws with any more. Dropping a task
    /// cancels its build.
    fn prune_envelopes(&mut self) {
        if self.envelopes.is_empty() && self.envelope_tasks.is_empty() {
            return;
        }
        let used: HashSet<EnvelopeKey> = self.rows.iter().filter_map(|r| r.as_signal()?.envelope_key()).collect();
        self.envelopes.retain(|k, _| used.contains(k));
        self.envelope_tasks.retain(|k, _| used.contains(k));
    }

    // Selection ------------------------------------------------------------

    /// Selects the row at index `ix`. Extending selects the shown rows
    /// between the anchor and `ix`.
    pub fn select_row(&mut self, ix: usize, mode: SelectMode) {
        let Some(id) = self.rows.get(ix).map(|r| r.id) else {
            return;
        };
        self.lead = Some(id);
        match mode {
            SelectMode::Replace => {
                for r in self.rows.iter_mut() {
                    r.selected = r.id == id;
                }
                self.anchor = Some(id);
            }
            SelectMode::Toggle => {
                self.rows[ix].selected = !self.rows[ix].selected;
                self.anchor = Some(id);
            }
            SelectMode::Extend => {
                let line = |d: &Self, ix: usize| d.layout.line_of_row(ix);
                let to = line(self, ix);
                let from = self.anchor.and_then(|a| self.index_of(a)).and_then(|a| line(self, a));
                let (Some(to), from) = (to, from.or(to)) else {
                    return;
                };
                let from = from.unwrap_or(to);
                let (lo, hi) = (from.min(to), from.max(to));
                for r in self.rows.iter_mut() {
                    r.selected = false;
                }
                for l in &self.layout.lines()[lo..=hi] {
                    self.rows[l.row].selected = true;
                }
            }
        }
    }

    pub fn select_all(&mut self) {
        let shown: Vec<usize> = self.layout.lines().iter().map(|l| l.row).collect();
        for ix in shown {
            self.rows[ix].selected = true;
        }
    }

    /// Moves the selection one shown row, or grows it from the anchor with
    /// `extend`.
    pub fn step_selection(&mut self, forward: bool, extend: bool) {
        let lines = self.layout.lines();
        let Some(last) = lines.len().checked_sub(1) else {
            return;
        };
        let current = self
            .lead
            .or(self.anchor)
            .and_then(|id| self.index_of(id))
            .and_then(|ix| self.layout.line_of_row(ix));
        let next = match current {
            None if forward => 0,
            None => last,
            Some(i) if forward => (i + 1).min(last),
            Some(i) => i.saturating_sub(1),
        };
        let ix = lines[next].row;
        let mode = if extend {
            SelectMode::Extend
        } else {
            SelectMode::Replace
        };
        self.select_row(ix, mode);
        self.reveal_row(ix);
    }

    /// Selects `ix` if a selected row hides inside it, so nothing selected
    /// is out of sight after a fold.
    fn lift_selection(&mut self, ix: usize) {
        let end = outline::subtree_end(&self.rows, ix);
        let mut hidden = false;
        for r in &mut self.rows[ix + 1..end] {
            hidden |= r.selected;
            r.selected = false;
        }
        if hidden {
            self.rows[ix].selected = true;
        }
        let inside = |id: Option<RowId>, rows: &[Row]| {
            id.and_then(|id| rows.iter().position(|r| r.id == id))
                .is_some_and(|i| i > ix && i < end)
        };
        let id = self.rows[ix].id;
        if inside(self.anchor, &self.rows) {
            self.anchor = Some(id);
        }
        if inside(self.lead, &self.rows) {
            self.lead = Some(id);
        }
    }

    // Editing --------------------------------------------------------------

    /// Removes the selected rows, and everything inside selected groups.
    pub fn remove_selected(&mut self) {
        self.undoable(|d| {
            let units = outline::units(&d.rows, |i| d.rows[i].selected);
            let Some(first) = units.first().map(|u| u.start) else {
                return;
            };
            d.remove_units(&units);
            // Keep a selection where the removed rows were, so Backspace can repeat.
            if let Some(ix) = d.layout.lines().iter().map(|l| l.row).find(|&r| r >= first) {
                d.select_row(ix, SelectMode::Replace);
            } else if let Some(l) = d.layout.lines().last() {
                d.select_row(l.row, SelectMode::Replace);
            }
        });
    }

    /// Removes a row, and everything inside it when it is a group.
    pub fn remove_row(&mut self, id: RowId) {
        self.undoable(|d| {
            if let Some(ix) = d.index_of(id) {
                let end = outline::subtree_end(&d.rows, ix);
                d.remove_units(std::slice::from_ref(&(ix..end)));
            }
        });
    }

    /// Removes rows in one undo step, and everything inside the groups
    /// among them.
    pub fn remove_rows(&mut self, ids: &HashSet<RowId>) {
        self.undoable(|d| {
            let units = outline::units(&d.rows, |i| ids.contains(&d.rows[i].id));
            d.remove_units(&units);
        });
    }

    fn remove_units(&mut self, units: &[std::ops::Range<usize>]) {
        let mut keep = vec![true; self.rows.len()];
        for u in units {
            keep[u.clone()].fill(false);
        }
        let mut i = 0;
        self.rows.retain(|_| {
            i += 1;
            keep[i - 1]
        });
        self.anchor = None;
        self.lead = None;
        self.relayout();
        self.scroll_y = self.scroll_y.min(self.max_scroll());
    }

    /// Moves the selected rows one place up or down. A place is a spot
    /// between two shown rows at one depth, so at the edge of a group a row
    /// first moves in or out of it. Rows in a folded group are passed over.
    pub fn move_selected(&mut self, up: bool) {
        self.undoable(|d| d.shift_selected(up));
    }

    fn shift_selected(&mut self, up: bool) {
        let units = outline::units(&self.rows, |i| self.rows[i].selected);
        let Some(first) = units.first().map(|u| u.start) else {
            return;
        };
        let depth = self.rows[first].depth;
        // The places, as they are once the moving rows are out of the way.
        let rest: Vec<Row> = self
            .rows
            .iter()
            .enumerate()
            .filter(|(i, _)| !units.iter().any(|u| u.contains(i)))
            .map(|(_, r)| r.clone())
            .collect();
        let folded = |i: usize| rest[i].is_group() && self.collapsed.contains(&rest[i].id);
        let shown = outline::shown(&rest, folded);
        let slots = outline::slots(&rest, &shown, |i| rest[i].is_group() && !folded(i));
        let here = slots
            .iter()
            .position(|s| s.at == first && s.depth == depth)
            .or_else(|| slots.iter().position(|s| s.at == first));
        let Some(here) = here else {
            return;
        };
        let target = if up {
            here.checked_sub(1)
        } else {
            Some(here + 1).filter(|&t| t < slots.len())
        };
        let Some(target) = target else {
            return;
        };
        let slot = slots[target];
        // Back to an index in the full list: after the rows of `rest`
        // before it, plus the moving rows that sat before those.
        let at = self.full_index(&units, slot.at);
        let start = outline::move_units(&mut self.rows, &units, at, slot.depth);
        self.relayout();
        self.reveal_row(start);
    }

    /// The index in the current rows of the row that is `at` in the rows
    /// left after taking out `units`.
    fn full_index(&self, units: &[std::ops::Range<usize>], at: usize) -> usize {
        let mut left = 0;
        for i in 0..self.rows.len() {
            if units.iter().any(|u| u.contains(&i)) {
                continue;
            }
            if left == at {
                return i;
            }
            left += 1;
        }
        self.rows.len()
    }

    /// Moves the rows with `ids`, and what is inside them, to `slot`. A
    /// group dropped into itself stays where it is.
    pub fn move_rows(&mut self, ids: &[RowId], slot: Slot) {
        self.undoable(|d| {
            let units = outline::units(&d.rows, |i| ids.contains(&d.rows[i].id));
            if units.iter().any(|u| u.start < slot.at && slot.at < u.end) {
                return;
            }
            let start = outline::move_units(&mut d.rows, &units, slot.at, slot.depth);
            d.relayout();
            d.reveal_row(start);
        });
    }

    /// Where a drop at line boundary `b` lands, at `depth` or the nearest
    /// depth allowed there. Without a depth, as deep as allowed.
    pub fn slot_at(&self, b: usize, depth: Option<u8>) -> Slot {
        let lines = self.layout.lines();
        let above = b
            .checked_sub(1)
            .and_then(|a| lines.get(a))
            .map(|l| (l.row, self.rows[l.row].is_group() && !self.is_folded(l.row)));
        let at = lines.get(b).map_or(self.rows.len(), |l| l.row);
        let range = outline::slot_depths(&self.rows, above, at);
        let depth = depth.map_or(*range.end(), |d| d.clamp(*range.start(), *range.end()));
        Slot { at, depth }
    }

    /// The rows an edit of `row` reaches: the selected rows when `row` is one
    /// of them, else `row` alone. With `deep`, everything inside those
    /// that are groups too.
    fn targets(&self, row: RowId, deep: bool) -> Vec<bool> {
        let row_selected = self.rows.iter().any(|r| r.id == row && r.selected);
        let mut hit: Vec<bool> = self
            .rows
            .iter()
            .map(|r| r.id == row || (row_selected && r.selected))
            .collect();
        if deep {
            for u in outline::units(&self.rows, |i| hit[i]) {
                hit[u].fill(true);
            }
        }
        hit
    }

    /// Applies `f` to the selected rows, or to `row` when it is not selected.
    pub fn edit_rows(&mut self, row: RowId, mut f: impl FnMut(&mut Row)) {
        self.undoable(|d| {
            let hit = d.targets(row, false);
            for (r, hit) in d.rows.iter_mut().zip(hit) {
                if hit {
                    f(r);
                }
            }
        });
    }

    /// Like `edit_rows`, and also reaches into selected groups.
    pub fn edit_deep(&mut self, row: RowId, mut f: impl FnMut(&mut Row)) {
        self.undoable(|d| {
            let hit = d.targets(row, true);
            for (r, hit) in d.rows.iter_mut().zip(hit) {
                if hit {
                    f(r);
                }
            }
        });
    }

    /// Applies `f` to the signals `edit_deep` reaches.
    pub fn edit_signals(&mut self, row: RowId, mut f: impl FnMut(&mut SignalRow)) {
        self.edit_deep(row, |r| {
            if let Some(s) = r.as_signal_mut() {
                f(s);
            }
        });
    }

    // Groups ---------------------------------------------------------------

    /// Puts the selected rows into a new group, where the first of them
    /// was. Returns the group.
    pub fn group_selected(&mut self) -> Option<RowId> {
        self.undoable(|d| {
            let units = outline::units(&d.rows, |i| d.rows[i].selected);
            let first = units.first()?.start;
            let depth = d.rows[first].depth;
            let color = d.take_color();
            let mut header = d.group_row(d.free_group_name(), color);
            header.depth = depth;
            header.selected = true;
            let id = header.id;
            let start = outline::move_units(&mut d.rows, &units, first, depth + 1);
            d.rows.insert(start, header);
            for r in d.rows.iter_mut() {
                r.selected = r.id == id;
            }
            d.anchor = Some(id);
            d.lead = Some(id);
            d.relayout();
            d.reveal_row(start);
            Some(id)
        })
    }

    /// "Group N" with the lowest N no group has yet.
    fn free_group_name(&self) -> SharedString {
        let taken: HashSet<&str> = self
            .rows
            .iter()
            .filter(|r| r.is_group())
            .map(|r| r.name.as_ref())
            .collect();
        (1..)
            .map(|n| format!("Group {n}"))
            .find(|n| !taken.contains(n.as_str()))
            .expect("a free name")
            .into()
    }

    /// Takes the selected groups apart. What they held moves up a level and
    /// stays selected.
    pub fn ungroup_selected(&mut self) {
        self.undoable(|d| {
            let groups: Vec<RowId> = d
                .rows
                .iter()
                .filter(|r| r.selected && r.is_group())
                .map(|r| r.id)
                .collect();
            for id in groups {
                d.ungroup_one(id);
            }
        });
    }

    /// Takes one group apart.
    pub fn ungroup(&mut self, id: RowId) {
        self.undoable(|d| d.ungroup_one(id));
    }

    fn ungroup_one(&mut self, id: RowId) {
        let Some(ix) = self.index_of(id).filter(|&ix| self.rows[ix].is_group()) else {
            return;
        };
        let end = outline::subtree_end(&self.rows, ix);
        let depth = self.rows[ix].depth;
        for r in &mut self.rows[ix + 1..end] {
            r.depth -= 1;
            r.selected = r.depth == depth;
        }
        self.rows.remove(ix);
        self.collapsed.remove(&id);
        self.anchor = self.rows.get(ix).filter(|_| end > ix + 1).map(|r| r.id);
        self.lead = None;
    }

    /// Renames a group.
    pub fn rename_group(&mut self, id: RowId, name: SharedString) {
        self.undoable(|d| {
            if let Some(r) = d.rows.iter_mut().find(|r| r.id == id && r.is_group()) {
                r.name = name;
            }
        });
    }

    pub fn is_collapsed(&self, id: RowId) -> bool {
        self.collapsed.contains(&id)
    }

    /// Folds or unfolds a group. Not an undo step.
    pub fn set_collapsed(&mut self, id: RowId, collapsed: bool) {
        let Some(ix) = self.index_of(id).filter(|&ix| self.rows[ix].is_group()) else {
            return;
        };
        if collapsed {
            self.collapsed.insert(id);
            self.lift_selection(ix);
        } else {
            self.collapsed.remove(&id);
        }
        self.relayout();
        self.scroll_y = self.scroll_y.min(self.max_scroll());
        self.reveal_row(ix);
    }

    pub fn toggle_collapsed(&mut self, id: RowId) {
        self.set_collapsed(id, !self.is_collapsed(id));
    }

    /// Folds or unfolds every group.
    pub fn set_all_collapsed(&mut self, collapsed: bool) {
        let groups: Vec<usize> = (0..self.rows.len()).filter(|&i| self.rows[i].is_group()).collect();
        if collapsed {
            // Inner groups first, so a selection lifts to the outermost.
            for &ix in groups.iter().rev() {
                self.collapsed.insert(self.rows[ix].id);
                self.lift_selection(ix);
            }
        } else {
            self.collapsed.clear();
        }
        self.relayout();
        self.scroll_y = self.scroll_y.min(self.max_scroll());
    }

    /// The signal rows of the selection, with what selected groups hold.
    /// All signal rows when nothing is selected.
    pub fn selected_signals(&self) -> Vec<&Row> {
        let any = self.rows.iter().any(|r| r.selected);
        let mut hit = vec![!any; self.rows.len()];
        if any {
            for u in outline::units(&self.rows, |i| self.rows[i].selected) {
                hit[u].fill(true);
            }
        }
        self.rows
            .iter()
            .zip(hit)
            .filter(|(r, hit)| *hit && !r.is_group())
            .map(|(r, _)| r)
            .collect()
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
        if self.unlaid() {
            self.fit_pending = true;
            self.pending_range = None;
            return;
        }
        self.viewport = Viewport::fit(self.span(), self.wave_width);
    }

    pub fn show_range(&mut self, a: f64, b: f64) {
        if self.unlaid() {
            self.pending_range = Some((a, b));
            return;
        }
        let span = self.span();
        self.viewport.show_range(a, b, self.wave_width, span);
    }

    fn reveal(&mut self, t: Time) {
        if self.unlaid() {
            self.pending_reveal = Some(t);
            return;
        }
        let span = self.span();
        self.viewport.reveal(t as f64, 40.0, self.wave_width, span);
    }

    pub fn clamp_time(&self, t: f64) -> Time {
        let span = self.span();
        (t.round().max(0.0) as Time).clamp(span.start, span.end)
    }

    pub fn set_cursor(&mut self, t: Time) {
        self.cursor = Some(t);
    }

    /// The cursor, or the middle of the view when there is none.
    pub fn cursor_or_center(&self) -> Time {
        self.cursor
            .unwrap_or_else(|| self.clamp_time(self.viewport.time_at(self.wave_width / 2.0)))
    }

    pub fn set_baseline(&mut self, t: Option<Time>) {
        self.undoable(|d| d.baseline = t);
    }

    /// Moves the baseline without recording an undo step, for a drag
    /// between `start_edit` and `finish_edit`.
    pub fn move_baseline(&mut self, t: Time) {
        self.baseline = Some(t);
    }

    pub fn move_cursor_to(&mut self, t: Time) {
        self.cursor = Some(t);
        self.reveal(t);
    }

    /// Moves the cursor to the next or previous edge of the selected rows,
    /// or of all rows when none is selected.
    pub fn jump_edge(&mut self, forward: bool) {
        let signals: Vec<Arc<dyn SignalData>> = self
            .selected_signals()
            .into_iter()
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

    /// Puts a marker at `t`, named `name` when given. A marker of that name
    /// moves there instead, so a script that marks the same event on every
    /// run keeps one marker. One undo step.
    pub fn place_marker(&mut self, t: Time, name: Option<SharedString>) -> u32 {
        self.undoable(|d| {
            let Some(name) = name else {
                return d.add_marker(t);
            };
            if let Some(id) = d.markers.iter().find(|m| m.name == name).map(|m| m.id) {
                d.move_marker(id, t);
                return id;
            }
            let id = d.add_marker(t);
            d.rename_marker(id, name);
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
        let settled = !self.fit_pending && self.pending_range.is_none();
        v.viewport = settled.then_some(self.viewport);
        v.cursor = self.cursor;
        v.baseline = self.baseline;
        v.maps = self.maps.clone();
        v.filters = self.filters.clone();
        v.signals = self
            .rows
            .iter()
            .map(|r| {
                let mut entry = SignalEntry {
                    color: Some(r.color),
                    alias: r.alias.as_ref().map(|a| a.to_string()),
                    depth: r.depth,
                    ..Default::default()
                };
                match &r.kind {
                    RowKind::Signal(s) => {
                        entry.path = s.path.clone();
                        entry.height = (s.height > 1).then_some(s.height);
                        entry.analog = s.analog;
                        entry.set_format(&s.format);
                        match &s.names_choice {
                            NamesChoice::Auto => {}
                            NamesChoice::Off => entry.map_off = true,
                            NamesChoice::File(p) => entry.map = Some(p.clone()),
                            NamesChoice::Filter(f) => entry.filter = Some(f.clone()),
                            NamesChoice::ProjectFilter(name) => entry.project_filter = Some(name.clone()),
                        }
                    }
                    RowKind::Group => {
                        entry.group = Some(r.name.to_string());
                        entry.collapsed = self.collapsed.contains(&r.id);
                    }
                }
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
        self.collapsed.clear();
        for entry in &view.signals {
            let color = entry.color.unwrap_or(0);
            let alias = entry.alias.clone().map(SharedString::from);
            let mut row = if let Some(name) = &entry.group {
                let row = self.group_row(name.clone().into(), color);
                if entry.collapsed {
                    self.collapsed.insert(row.id);
                }
                row
            } else {
                let format = entry.format(self.default_radix);
                let mut row = match self.wave.hierarchy.resolve_path(&entry.path) {
                    Some(var) => self.make_row(var, format, color, alias.clone()),
                    None => self.missing_row(entry.path.clone(), format, color, alias.clone()),
                };
                if let Some(s) = row.as_signal_mut() {
                    s.height = entry.height.unwrap_or(1).clamp(1, MAX_UNITS);
                    s.analog = entry.analog;
                    s.names_choice = match (&entry.map, &entry.filter, &entry.project_filter) {
                        _ if entry.map_off => NamesChoice::Off,
                        (_, Some(f), _) => NamesChoice::Filter(f.clone()),
                        (_, None, Some(name)) => NamesChoice::ProjectFilter(name.clone()),
                        (Some(p), None, None) => NamesChoice::File(p.clone()),
                        (None, None, None) => NamesChoice::Auto,
                    };
                }
                row
            };
            row.alias = alias;
            row.depth = entry.depth;
            self.rows.push(row);
        }
        self.anchor = None;
        self.lead = None;
        self.relayout();
        self.next_color = (self.rows.len() % 7) as u8;
        self.markers.clear();
        for m in &view.markers {
            let id = self.add_marker(m.time);
            self.rename_marker(id, m.name.clone().into());
        }
        self.cursor = view.cursor;
        self.baseline = view.baseline;
        // A row may name a map or filter the lists lost, as in a hand edited
        // view. One the project brings stays the project's.
        self.maps = view.maps.clone();
        for p in view.signals.iter().filter_map(|e| e.map.as_ref()) {
            if !self.maps.contains(p) && !self.project.as_ref().is_some_and(|pr| pr.map(p).is_some()) {
                self.maps.push(p.clone());
            }
        }
        self.filters = view.filters.clone();
        for f in view.signals.iter().filter_map(|e| e.filter.as_ref()) {
            if !self.filters.contains(f) && !self.project.as_ref().is_some_and(|pr| pr.filters.contains(f)) {
                self.filters.push(f.clone());
            }
        }
        self.sync_maps(cx);
        self.sync_filters(cx);
        if let Some(vp) = view.viewport {
            self.viewport = vp;
            self.fit_pending = false;
            self.pending_range = None;
            self.pending_reveal = None;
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
        let name = path.rsplit('.').next().unwrap_or(&path).to_string();
        Row {
            id: self.next_id(),
            name: name.into(),
            alias,
            color,
            depth: 0,
            selected: false,
            kind: RowKind::Signal(SignalRow {
                var: None,
                signal: None,
                path,
                encoding: Encoding::Bits(1),
                enum_map: None,
                names_choice: NamesChoice::Auto,
                names: ResolvedNames::default(),
                format,
                height: 1,
                analog: None,
            }),
        }
    }

    /// Swaps in a fresh load of the file, keeping rows, markers and zoom.
    pub fn replace_wave(&mut self, wave: Arc<Waveform>, cx: &mut Context<Self>) {
        self.wave = wave;
        self.wave_gen += 1;
        self.envelopes.clear();
        self.envelope_tasks.clear();
        let old = std::mem::take(&mut self.rows);
        self.rows = self.resolve_rows(old);
        self.resolve_names();
        self.relayout();
        if self.wave_width > 0.0 {
            let span = self.span();
            self.viewport.clamp(self.wave_width, span);
        }
        self.search = None;
        self.build_search(cx);
        self.load_signals(cx);
        // A new simulation run often comes with new files for its filters,
        // such as the firmware a disassembler reads, so they start over.
        // Then rows that resolved only now may start a project filter.
        let started: Vec<FilterSpec> = self.filter_entries.keys().cloned().collect();
        for spec in &started {
            self.start_over(spec, cx);
        }
        self.sync_filters(cx);
        cx.emit(DocumentEvent::Reloaded);
        cx.notify();
    }
}

impl Document {
    // Value maps ---------------------------------------------------------

    /// Reads a map file and adds it to the view, or reads it again when it
    /// is in already. `then` runs in the same undo step once the map is in,
    /// with the map's canonical path, for example to point rows at it. When
    /// it returns false, a map that was not in the view before stays out.
    /// Problems with the file go out as `DocumentEvent::MapProblems`, and the
    /// task ends with the lines that were skipped.
    pub fn load_map(
        &mut self,
        path: PathBuf,
        then: impl FnOnce(&mut Self, &Path, &mut Context<Self>) -> bool + 'static,
        cx: &mut Context<Self>,
    ) -> Task<Result<Vec<Warning>>> {
        let name = map_name(&path);
        let read = cx.background_spawn(async move {
            let path = dunce::canonicalize(&path).with_context(|| format!("could not find {}", path.display()))?;
            let (map, warnings) = ValueMap::load(&path)?;
            anyhow::Ok((path, map, warnings))
        });
        cx.spawn(async move |this, cx| {
            let read = read.await;
            this.update(cx, |d, cx| match read {
                Ok((path, map, warnings)) => {
                    d.map_store.insert(path.clone(), MapState::Ready(Arc::new(map)));
                    d.report_map_problems(name, &warnings, cx);
                    d.undoable(|d| {
                        let added = !d.maps.contains(&path);
                        if added {
                            d.maps.push(path.clone());
                        }
                        if !then(d, &path, cx) && added {
                            d.maps.retain(|p| *p != path);
                        }
                    });
                    // Just read, so `sync_maps` need not read it again.
                    if d.maps.contains(&path) && !d.map_watchers.contains_key(&path) {
                        let watcher = Self::watch_map(&path, cx);
                        d.map_watchers.insert(path, watcher);
                    }
                    d.sync_maps(cx);
                    cx.notify();
                    Ok(warnings)
                }
                Err(e) => {
                    cx.emit(DocumentEvent::MapProblems {
                        name,
                        problems: vec![format!("{e:#}")],
                    });
                    Err(e)
                }
            })?
        })
    }

    /// Takes a map out of the view. Rows that asked for it go back to
    /// automatic.
    pub fn unload_map(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.undoable(|d| {
            d.maps.retain(|p| p != path);
            for row in &mut d.rows {
                if let Some(s) = row.as_signal_mut()
                    && matches!(&s.names_choice, NamesChoice::File(p) if p == path)
                {
                    s.names_choice = NamesChoice::Auto;
                }
            }
        });
        self.sync_maps(cx);
        cx.notify();
    }

    /// Sets where `row`, or the selection it is part of, gets value names.
    /// For a map or filter in the view, as when loading one.
    pub fn set_names_choice(&mut self, row: RowId, choice: NamesChoice) {
        self.edit_signals(row, |s| s.names_choice = choice.clone());
        self.resolve_names();
    }

    /// Sets where `row`, or the selection it is part of, gets value names,
    /// and reads the map or starts the filter it asks for when that is not
    /// in use yet, as a project filter no row needed before.
    pub fn choose_names(&mut self, row: RowId, choice: NamesChoice, cx: &mut Context<Self>) {
        self.edit_signals(row, |s| s.names_choice = choice.clone());
        self.sync_maps(cx);
        self.sync_filters(cx);
    }

    /// Why the map or filter a row asked for shows no names, when it failed
    /// to load, stopped or is not allowed to run.
    pub fn names_error(&self, row: &SignalRow) -> Option<String> {
        let spec = match &row.names_choice {
            NamesChoice::File(p) => {
                return match self.map_store.get(p) {
                    Some(MapState::Failed(e)) => Some(e.clone()),
                    _ => None,
                };
            }
            NamesChoice::Filter(spec) => spec,
            NamesChoice::ProjectFilter(name) => match &self.project {
                Some(project) => match project.filter(name) {
                    Some(spec) => spec,
                    None => return Some(format!("The project file has no value filter named {name}.")),
                },
                None => return Some(format!("No project file with the value filter {name} applies here.")),
            },
            NamesChoice::Auto | NamesChoice::Off => return None,
        };
        match &self.filter_entries.get(spec)?.state {
            FilterState::Failed(e) => Some(e.clone()),
            FilterState::Running(f) => f.error().map(|e| format!("{} {e}", f.name())),
            FilterState::Blocked { .. } => Some(format!(
                "{} is not allowed to run. Allow it under Value Names.",
                spec.name()
            )),
            FilterState::Starting => None,
        }
    }

    /// The map files in use: the view's, the project's, and any a row asks
    /// for that neither has, as one the project file dropped.
    fn map_paths(&self) -> Vec<PathBuf> {
        let mut out = self.maps.clone();
        let project = self.project.iter().flat_map(|p| p.maps.iter().map(|m| &m.path));
        let asked = self.rows.iter().filter_map(|r| match &r.as_signal()?.names_choice {
            NamesChoice::File(p) => Some(p),
            _ => None,
        });
        for path in project.chain(asked) {
            if !out.contains(path) {
                out.push(path.clone());
            }
        }
        out
    }

    /// Brings the store and the watchers in line with the maps in use,
    /// reading the maps that are new to the store, then resolves every row
    /// again.
    fn sync_maps(&mut self, cx: &mut Context<Self>) {
        let paths = self.map_paths();
        for path in paths.clone() {
            if self.map_watchers.contains_key(&path) {
                continue;
            }
            // New to the view, or back after an undo or an unload. The file
            // may have changed while nothing watched it, so read it again.
            // Rows show what the store has until then.
            self.map_store.entry(path.clone()).or_insert(MapState::Loading);
            self.reread_map(path.clone(), cx);
            let watcher = Self::watch_map(&path, cx);
            self.map_watchers.insert(path, watcher);
        }
        self.map_watchers.retain(|p, _| paths.contains(p));
        self.resolve_names();
    }

    /// Reads a map file into the store again, outside of undo.
    fn reread_map(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let read = {
            let path = path.clone();
            cx.background_spawn(async move { ValueMap::load(&path) })
        };
        cx.spawn(async move |this, cx| {
            let read = read.await;
            this.update(cx, |d, cx| {
                let name = map_name(&path);
                let state = match read {
                    Ok((map, warnings)) => {
                        d.report_map_problems(name, &warnings, cx);
                        MapState::Ready(Arc::new(map))
                    }
                    Err(e) => {
                        let e = format!("{e:#}");
                        cx.emit(DocumentEvent::MapProblems {
                            name,
                            problems: vec![e.clone()],
                        });
                        MapState::Failed(e)
                    }
                };
                d.map_store.insert(path, state);
                // A project filter may wait for the maps that come first.
                d.sync_filters(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn watch_map(path: &Path, cx: &mut Context<Self>) -> Option<(FileWatcher, Task<()>)> {
        // gpui's test scheduler fails a test on activity from the watcher's
        // thread. Tests read maps again themselves.
        if cfg!(test) {
            return None;
        }
        let (watcher, mut rx) = match FileWatcher::new(path) {
            Ok(w) => w,
            Err(e) => {
                log::warn!("not watching {}: {e:#}", path.display());
                return None;
            }
        };
        let watched = path.to_path_buf();
        let task = cx.spawn(async move |this, cx| {
            use futures::StreamExt as _;
            while rx.next().await.is_some() {
                if this.update(cx, |d, cx| d.reread_map(watched.clone(), cx)).is_err() {
                    break;
                }
            }
        });
        Some((watcher, task))
    }

    fn report_map_problems(&self, name: String, warnings: &[Warning], cx: &mut Context<Self>) {
        if !warnings.is_empty() {
            let problems = warnings.iter().map(Warning::to_string).collect();
            cx.emit(DocumentEvent::MapProblems { name, problems });
        }
    }

    /// Works out every row's value names from its choice and the maps and
    /// filters in use. Only buses pick one up on their own, from the view
    /// first and then from the project, as `weft_core::project` describes.
    fn resolve_names(&mut self) {
        let store = &self.map_store;
        let ready = |p: &PathBuf| match store.get(p) {
            Some(MapState::Ready(m)) => Some(m.clone()),
            _ => None,
        };
        let filters = &self.filter_entries;
        // A filter that stopped names nothing, so a row on automatic passes
        // it over like one that does not run.
        let running = |spec: &FilterSpec| match filters.get(spec).map(|e| &e.state) {
            Some(FilterState::Running(f)) if f.error().is_none() => Some(f.clone()),
            _ => None,
        };
        // What a row on automatic may take, in order, with the globs a
        // project adds to a map's own.
        let none: &[String] = &[];
        let mut auto: Vec<(ValueNames, &[String])> = Vec::new();
        auto.extend(self.maps.iter().filter_map(ready).map(|m| (ValueNames::Map(m), none)));
        auto.extend(
            self.filters
                .iter()
                .filter_map(running)
                .map(|f| (ValueNames::Filter(f), none)),
        );
        if let Some(project) = &self.project {
            auto.extend(
                project
                    .maps
                    .iter()
                    .filter_map(|m| Some((ValueNames::Map(ready(&m.path)?), m.signals.as_slice()))),
            );
            auto.extend(
                project
                    .filters
                    .iter()
                    .filter_map(running)
                    .map(|f| (ValueNames::Filter(f), none)),
            );
        }
        // A filter a row asked for by hand names its values while it runs,
        // and the row says why it stopped.
        let chosen = |spec: &FilterSpec| match filters.get(spec).map(|e| &e.state) {
            Some(FilterState::Running(f)) => Some(ValueNames::Filter(f.clone())),
            _ => None,
        };
        let project = self.project.as_ref();
        let project_filter = |name: &str| project?.filter(name);
        let takes = |names: &ValueNames, extra: &[String], path: &str| match names {
            ValueNames::Map(m) => m.applies_to(path) || extra.iter().any(|g| path_matches(g, path)),
            ValueNames::Filter(f) => f.spec().applies_to(path),
        };
        for row in &mut self.rows {
            let Some(s) = row.as_signal_mut() else {
                continue;
            };
            let names = match &s.names_choice {
                NamesChoice::Off => None,
                NamesChoice::File(p) => ready(p).map(ValueNames::Map),
                NamesChoice::Filter(spec) => chosen(spec),
                NamesChoice::ProjectFilter(name) => project_filter(name).and_then(chosen),
                NamesChoice::Auto if s.width().is_some_and(|w| w > 1) => auto
                    .iter()
                    .find(|(names, extra)| takes(names, extra, &s.path))
                    .map(|(names, _)| names.clone()),
                NamesChoice::Auto => None,
            };
            s.names = ResolvedNames(names);
        }
    }
}

impl Document {
    // Value filters ------------------------------------------------------

    /// Starts a value filter and adds it to the view, or starts it again
    /// when it is in already. The caller has made sure the user wants it to
    /// run. `then` runs in the same undo step once the filter is in, for
    /// example to point rows at it. When it returns false, a filter that
    /// was not in the view before stays out. A failed start also goes out as
    /// `DocumentEvent::FilterProblem`.
    pub fn load_filter(
        &mut self,
        spec: FilterSpec,
        then: impl FnOnce(&mut Self, &mut Context<Self>) -> bool + 'static,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let (start, events) = self.spawn_filter(&spec, cx);
        cx.spawn(async move |this, cx| {
            let started = start.await;
            this.update(cx, |d, cx| match started {
                Ok(filter) => {
                    // In its entry before `then` runs, so rows that adds find
                    // it running and start no second one. One that runs
                    // already makes way for it.
                    d.filter_entries.remove(&spec);
                    let entry = d.new_filter_entry(&spec, FilterState::Starting, cx);
                    d.filter_entries.insert(spec.clone(), entry);
                    d.install_filter(&spec, filter, events, 0, cx);
                    d.undoable(|d| {
                        let added = !d.filters.contains(&spec);
                        if added {
                            d.filters.push(spec.clone());
                        }
                        if !then(d, cx) && added {
                            d.filters.retain(|f| *f != spec);
                        }
                    });
                    // Stops it again when it stayed out and nothing else
                    // needs it.
                    d.sync_filters(cx);
                    cx.notify();
                    Ok(())
                }
                Err(e) => {
                    cx.emit(DocumentEvent::FilterProblem {
                        message: format!("Value filter {}: {e:#}", spec.name()),
                    });
                    Err(e)
                }
            })?
        })
    }

    /// Takes a filter out of the view and stops it. Rows that asked for it
    /// go back to automatic.
    pub fn unload_filter(&mut self, spec: &FilterSpec, cx: &mut Context<Self>) {
        self.undoable(|d| {
            d.filters.retain(|f| f != spec);
            for row in &mut d.rows {
                if let Some(s) = row.as_signal_mut()
                    && matches!(&s.names_choice, NamesChoice::Filter(f) if f == spec)
                {
                    s.names_choice = NamesChoice::Auto;
                }
            }
        });
        self.sync_filters(cx);
        cx.notify();
    }

    /// Puts `new` in the place of the filter `old`, in one undo step. Rows
    /// that asked for `old` ask for `new`, which starts where it may run.
    /// When `new` is in the view already, the two become one.
    pub fn replace_filter(&mut self, old: &FilterSpec, new: FilterSpec, cx: &mut Context<Self>) {
        if *old == new || !self.filters.contains(old) {
            return;
        }
        self.undoable(|d| {
            let had_new = d.filters.contains(&new);
            for f in &mut d.filters {
                if f == old {
                    *f = new.clone();
                }
            }
            if had_new {
                let mut seen = false;
                d.filters.retain(|f| *f != new || !std::mem::replace(&mut seen, true));
            }
            for row in &mut d.rows {
                if let Some(s) = row.as_signal_mut()
                    && matches!(&s.names_choice, NamesChoice::Filter(f) if f == old)
                {
                    s.names_choice = NamesChoice::Filter(new.clone());
                }
            }
        });
        self.sync_filters(cx);
        cx.notify();
    }

    pub fn filter_state(&self, spec: &FilterSpec) -> Option<&FilterState> {
        self.filter_entries.get(spec).map(|e| &e.state)
    }

    /// The blocked filters the user was not asked about yet. They count as
    /// asked from now on.
    pub fn filters_to_ask(&mut self) -> Vec<FilterSpec> {
        let mut out = Vec::new();
        for spec in self.wanted_filters() {
            if let Some(FilterEntry {
                state: FilterState::Blocked { asked },
                ..
            }) = self.filter_entries.get_mut(&spec)
                && !*asked
            {
                *asked = true;
                out.push(spec);
            }
        }
        out
    }

    /// Whether `spec` is in use because the project file lists it, and not
    /// the view.
    pub fn is_project_filter(&self, spec: &FilterSpec) -> bool {
        !self.filters.contains(spec) && self.project.as_ref().is_some_and(|p| p.filters.contains(spec))
    }

    /// The project's filters the view does not have too, in the project's
    /// order.
    pub fn project_filters(&self) -> Vec<FilterSpec> {
        let Some(project) = &self.project else {
            return Vec::new();
        };
        project
            .filters
            .iter()
            .filter(|f| !self.filters.contains(f))
            .cloned()
            .collect()
    }

    /// The project's maps the view does not have too, in the project's order.
    pub fn project_maps(&self) -> Vec<PathBuf> {
        let Some(project) = &self.project else {
            return Vec::new();
        };
        project
            .maps
            .iter()
            .map(|m| m.path.clone())
            .filter(|p| !self.maps.contains(p))
            .collect()
    }

    /// The filters in use, in order: the view's, then the project's that a
    /// row needs or needed, then any other a row asks for, as one the
    /// project file dropped. A project filter is needed once a row asks for
    /// it or it is the first in line for a bus on automatic, see
    /// `auto_project_filter`. It stays in use from then on, so adding and
    /// removing rows does not start it over and over.
    fn wanted_filters(&self) -> Vec<FilterSpec> {
        let mut out = self.filters.clone();
        let signals = || self.rows.iter().filter_map(Row::as_signal);
        if let Some(project) = &self.project {
            let auto: Vec<&FilterSpec> = signals()
                .filter(|s| s.names_choice == NamesChoice::Auto)
                .filter_map(|s| self.auto_project_filter(s))
                .collect();
            for spec in &project.filters {
                let name = spec.name();
                let asks = || {
                    signals().any(|s| match &s.names_choice {
                        NamesChoice::Filter(f) => f == spec,
                        NamesChoice::ProjectFilter(n) => *n == name,
                        _ => false,
                    })
                };
                let needed = self.filter_entries.contains_key(spec) || auto.contains(&spec) || asks();
                if needed && !out.contains(spec) {
                    out.push(spec.clone());
                }
            }
        }
        for s in signals() {
            if let NamesChoice::Filter(spec) = &s.names_choice
                && !out.contains(spec)
            {
                out.push(spec.clone());
            }
        }
        out
    }

    /// The project filter a bus on automatic would take its names from: the
    /// first in the order of `resolve_names` that takes the bus in, were the
    /// project's filters running. A filter of the view counts while it runs
    /// or starts, or is about to be taken in, and one that cannot run is
    /// passed over. `None` when something else comes first, and while a map
    /// that may come first is still read: its end syncs the filters again.
    fn auto_project_filter(&self, s: &SignalRow) -> Option<&FilterSpec> {
        let project = self.project.as_ref()?;
        if !s.width().is_some_and(|w| w > 1) {
            return None;
        }
        let path = s.path.as_str();
        let live = |spec: &FilterSpec| match self.filter_entries.get(spec).map(|e| &e.state) {
            None | Some(FilterState::Starting) => true,
            Some(FilterState::Running(f)) => f.error().is_none(),
            Some(FilterState::Blocked { .. } | FilterState::Failed(_)) => false,
        };
        // Whether a map takes the bus in, `None` while it is read.
        let map_takes = |map: &PathBuf, extra: &[String]| match self.map_store.get(map) {
            Some(MapState::Ready(m)) => Some(m.applies_to(path) || extra.iter().any(|g| path_matches(g, path))),
            Some(MapState::Failed(_)) => Some(false),
            Some(MapState::Loading) | None => None,
        };
        for map in &self.maps {
            if map_takes(map, &[])? {
                return None;
            }
        }
        if self.filters.iter().any(|f| live(f) && f.applies_to(path)) {
            return None;
        }
        for map in &project.maps {
            if map_takes(&map.path, &map.signals)? {
                return None;
            }
        }
        project.filters.iter().filter(|f| f.applies_to(path)).find(|f| live(f))
    }

    /// Starts a filter again, as the user asks or as a file it reads
    /// changed. One that is not allowed to run stays blocked. A problem it
    /// runs into is reported even when it is the one reported before.
    pub fn restart_filter(&mut self, spec: &FilterSpec, cx: &mut Context<Self>) {
        if let Some(entry) = self.filter_entries.get_mut(spec) {
            entry.reported = None;
        }
        self.start_over(spec, cx);
    }

    /// Starts a filter again, unless it is not allowed to run.
    fn start_over(&mut self, spec: &FilterSpec, cx: &mut Context<Self>) {
        let runs = self
            .filter_state(spec)
            .is_some_and(|s| !matches!(s, FilterState::Blocked { .. }));
        if runs {
            self.start_filter(spec, cx);
            cx.notify();
        }
    }

    /// Tells the user about a filter's problem, unless it is the one told
    /// last, as a reload that starts a broken filter over would repeat it.
    fn report_filter_problem(&mut self, spec: &FilterSpec, message: String, cx: &mut Context<Self>) {
        if let Some(entry) = self.filter_entries.get_mut(spec) {
            if entry.reported.as_ref() == Some(&message) {
                return;
            }
            entry.reported = Some(message.clone());
        }
        cx.emit(DocumentEvent::FilterProblem { message });
    }

    /// Starts blocked filters the user allowed to run.
    pub fn allow_filters(&mut self, specs: &[FilterSpec], cx: &mut Context<Self>) {
        for spec in specs {
            if let Some(FilterEntry {
                state: FilterState::Blocked { .. },
                ..
            }) = self.filter_entries.get(spec)
            {
                self.start_filter(spec, cx);
            }
        }
        cx.notify();
    }

    /// Brings `filter_entries` in line with the filters in use: starts the
    /// filters that are new to it where they may run and blocks the others,
    /// and stops those that left. Then resolves every row again.
    fn sync_filters(&mut self, cx: &mut Context<Self>) {
        let mut blocked = false;
        // A filter of the view that turns out blocked passes its buses on,
        // maybe to a project filter, so another round may want more.
        let wanted = loop {
            let wanted = self.wanted_filters();
            let new: Vec<FilterSpec> = wanted
                .iter()
                .filter(|s| !self.filter_entries.contains_key(*s))
                .cloned()
                .collect();
            if new.is_empty() {
                break wanted;
            }
            blocked |= self.take_in_filters(&new, cx);
        };
        self.filter_entries.retain(|spec, _| wanted.contains(spec));
        if blocked {
            cx.emit(DocumentEvent::FiltersBlocked);
        }
        self.resolve_names();
    }

    /// Gives filters new to `filter_entries` an entry, and starts those
    /// that may run. Returns whether one waits to be allowed.
    fn take_in_filters(&mut self, specs: &[FilterSpec], cx: &mut Context<Self>) -> bool {
        let mut blocked = false;
        for spec in specs {
            let state = cx.try_global::<Store>().map(|s| &s.state);
            let allowed = state.is_some_and(|s| s.allows_filter(spec));
            // One the user chose not to run before is not asked about again.
            let denied = state.is_some_and(|s| s.denies_filter(spec));
            let state = if allowed {
                FilterState::Starting
            } else {
                blocked |= !denied;
                FilterState::Blocked { asked: denied }
            };
            let entry = self.new_filter_entry(spec, state, cx);
            self.filter_entries.insert(spec.clone(), entry);
            if allowed {
                self.start_filter(spec, cx);
            }
        }
        blocked
    }

    fn new_filter_entry(&self, spec: &FilterSpec, state: FilterState, cx: &mut Context<Self>) -> FilterEntry {
        FilterEntry {
            state,
            generation: 0,
            _events: None,
            reported: None,
            _watchers: Self::watch_filter(spec, cx),
        }
    }

    /// Starts the program of a filter in `filter_entries`, in place of any
    /// that runs.
    fn start_filter(&mut self, spec: &FilterSpec, cx: &mut Context<Self>) {
        if !self.filter_entries.contains_key(spec) {
            return;
        }
        let (start, events) = self.spawn_filter(spec, cx);
        let Some(entry) = self.filter_entries.get_mut(spec) else {
            return;
        };
        if let FilterState::Running(old) = &entry.state {
            old.stop();
        }
        entry.state = FilterState::Starting;
        entry._events = None;
        entry.generation += 1;
        let generation = entry.generation;
        let spec = spec.clone();
        cx.spawn(async move |this, cx| {
            let started = start.await;
            this.update(cx, |d, cx| {
                let current = d.filter_entries.get(&spec).is_some_and(|e| e.generation == generation);
                match started {
                    Ok(filter) if current => d.install_filter(&spec, filter, events, generation, cx),
                    Ok(filter) => filter.stop(),
                    Err(e) if current => {
                        let message = format!("{e:#}");
                        d.report_filter_problem(&spec, format!("Value filter {}: {message}", spec.name()), cx);
                        if let Some(entry) = d.filter_entries.get_mut(&spec) {
                            entry.state = FilterState::Failed(message);
                        }
                    }
                    Err(_) => {}
                }
                // Rows on automatic may take a project filter in its place.
                d.sync_filters(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
        self.resolve_names();
    }

    /// Starts a filter's program off the UI thread. The receiver gets the
    /// filter's events. Tests get a filter that runs nothing.
    fn spawn_filter(
        &self,
        spec: &FilterSpec,
        cx: &mut Context<Self>,
    ) -> (Task<Result<Filter>>, UnboundedReceiver<FilterEvent>) {
        let (tx, rx) = unbounded();
        if cfg!(test) {
            let filter = Filter::inert(spec, move |event| {
                let _ = tx.unbounded_send(event);
            });
            return (Task::ready(Ok(filter)), rx);
        }
        // Filters find files next to the waveform through it, as a
        // simulation run leaves its outputs together.
        let options = StartOptions {
            waveform: Some(self.path.clone()),
            ..Default::default()
        };
        let spec = spec.clone();
        let task = cx.background_spawn(async move {
            Filter::start(&spec, &options, move |event| {
                let _ = tx.unbounded_send(event);
            })
        });
        (task, rx)
    }

    /// Puts a started filter in its entry, unless the entry moved on to a
    /// newer start, and listens to its events.
    fn install_filter(
        &mut self,
        spec: &FilterSpec,
        filter: Filter,
        mut events: UnboundedReceiver<FilterEvent>,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.filter_entries.get_mut(spec).filter(|e| e.generation == generation) else {
            filter.stop();
            return;
        };
        let filter = Arc::new(filter);
        entry.state = FilterState::Running(filter.clone());
        let weak = Arc::downgrade(&filter);
        let spec = spec.clone();
        entry._events = Some(cx.spawn(async move |this, cx| {
            use futures::StreamExt as _;
            while let Some(first) = events.next().await {
                // A burst of answers is one repaint.
                let mut stopped = first == FilterEvent::Stopped;
                while let Ok(event) = events.try_recv() {
                    stopped |= event == FilterEvent::Stopped;
                }
                let reported = this.update(cx, |d, cx| {
                    if stopped {
                        let problem = weak
                            .upgrade()
                            .and_then(|f| Some(format!("Value filter {} {}", f.name(), f.error()?)));
                        if let Some(problem) = problem {
                            d.report_filter_problem(&spec, problem, cx);
                        }
                        // Rows on automatic pass it over from now on, to the
                        // next map or filter, which may be one of the
                        // project's not running yet.
                        d.sync_filters(cx);
                    }
                    cx.notify();
                });
                if reported.is_err() {
                    break;
                }
            }
        }));
        self.resolve_names();
    }

    /// Watches the files of a filter and starts it again when one changes,
    /// so an edited filter script takes effect.
    fn watch_filter(spec: &FilterSpec, cx: &mut Context<Self>) -> Vec<(FileWatcher, Task<()>)> {
        // See `watch_map`.
        if cfg!(test) {
            return Vec::new();
        }
        let mut out = Vec::new();
        for file in spec.files() {
            let (watcher, mut rx) = match FileWatcher::new(&file) {
                Ok(w) => w,
                Err(e) => {
                    log::warn!("not watching {}: {e:#}", file.display());
                    continue;
                }
            };
            let spec = spec.clone();
            let task = cx.spawn(async move |this, cx| {
                use futures::StreamExt as _;
                while rx.next().await.is_some() {
                    let restarted = this.update(cx, |d, cx| d.restart_filter(&spec, cx));
                    if restarted.is_err() {
                        break;
                    }
                }
            });
            out.push((watcher, task));
        }
        out
    }
}

impl Document {
    // Project ------------------------------------------------------------

    /// Takes in the project file that applies to the waveform, or that
    /// none does. Its maps are read now, and its filters start once a row
    /// needs them.
    pub fn set_project(&mut self, project: Option<Project>, cx: &mut Context<Self>) {
        // Read, or not there, the file has no problem now.
        self.project_problem = None;
        if self.project == project {
            return;
        }
        let path = project.as_ref().map(|p| p.path.clone());
        if self.project.as_ref().map(|p| &p.path) != path.as_ref() {
            self.project_watcher = path.as_deref().and_then(|p| Self::watch_project(p, cx));
        }
        self.project = project;
        self.sync_maps(cx);
        self.sync_filters(cx);
        cx.notify();
    }

    /// Reads the project file again, after an edit. One that cannot be read
    /// leaves the project as it was, and the reason goes out as
    /// `DocumentEvent::ProjectProblem`. One that went away counts from the
    /// next reload, which looks for the project file again.
    fn reread_project(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let read = {
            let path = path.clone();
            cx.background_spawn(async move { path.exists().then(|| Project::load(&path)) })
        };
        cx.spawn(async move |this, cx| {
            let Some(read) = read.await else {
                return;
            };
            this.update(cx, |d, cx| {
                // A reload may have found another project file meanwhile.
                if d.project.as_ref().map(|p| &p.path) != Some(&path) {
                    return;
                }
                match read {
                    Ok(project) => d.set_project(Some(project), cx),
                    // It changed, so a problem is news even when it is the
                    // one said before.
                    Err(e) => {
                        let message = project_problem(&path, &e);
                        d.project_problem = Some(message.clone());
                        cx.emit(DocumentEvent::ProjectProblem { message });
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// Notes that the project file could not be read on a load, and says
    /// whether to tell the user: not when it is what they were told last,
    /// as when a simulation rewrites the waveform over and over.
    pub fn note_project_problem(&mut self, message: &str) -> bool {
        if self.project_problem.as_deref() == Some(message) {
            return false;
        }
        self.project_problem = Some(message.to_string());
        true
    }

    fn watch_project(path: &Path, cx: &mut Context<Self>) -> Option<(FileWatcher, Task<()>)> {
        // See `watch_map`.
        if cfg!(test) {
            return None;
        }
        let (watcher, mut rx) = match FileWatcher::new(path) {
            Ok(w) => w,
            Err(e) => {
                log::warn!("not watching {}: {e:#}", path.display());
                return None;
            }
        };
        let watched = path.to_path_buf();
        let task = cx.spawn(async move |this, cx| {
            use futures::StreamExt as _;
            while rx.next().await.is_some() {
                if this.update(cx, |d, cx| d.reread_project(watched.clone(), cx)).is_err() {
                    break;
                }
            }
        });
        Some((watcher, task))
    }
}

/// What to tell the user about a project file that could not be read.
pub fn project_problem(path: &Path, error: &anyhow::Error) -> String {
    format!("Could not read the project file {}: {error:#}", path.display())
}

/// A map's name for menus and messages: its file stem.
pub fn map_name(path: &Path) -> String {
    path.file_stem()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

impl Document {
    // Undo ---------------------------------------------------------------

    fn snapshot(&self) -> Snapshot {
        // Names follow from the rest when a step comes back. Holding them
        // would keep stopped filters and old maps around.
        let mut rows = self.rows.clone();
        for s in rows.iter_mut().filter_map(Row::as_signal_mut) {
            s.names = ResolvedNames::default();
        }
        Snapshot {
            rows,
            markers: self.markers.clone(),
            baseline: self.baseline,
            next_color: self.next_color,
            maps: self.maps.clone(),
            filters: self.filters.clone(),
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
        self.maps = s.maps;
        self.filters = s.filters;
        self.sync_maps(cx);
        self.sync_filters(cx);
        // Nothing selected may hide in a folded group. Inner groups go
        // first, so a selection lifts to the outermost one.
        for ix in (0..self.rows.len()).rev() {
            if self.is_folded(ix) {
                self.lift_selection(ix);
            }
        }
        let first = self.rows.iter().position(|r| r.selected);
        self.anchor = first.map(|ix| self.rows[ix].id);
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
                let RowKind::Signal(s) = &r.kind else {
                    return r;
                };
                let mut row = match self.wave.hierarchy.resolve_path(&s.path) {
                    Some(var) => self.make_row(var, s.format, r.color, r.alias.clone()),
                    None => self.missing_row(s.path.clone(), s.format, r.color, r.alias.clone()),
                };
                if let Some(new) = row.as_signal_mut() {
                    new.height = s.height;
                    new.analog = s.analog;
                    new.names_choice = s.names_choice.clone();
                }
                row.id = r.id;
                row.depth = r.depth;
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
    use super::{Document, DocumentEvent, FilterState, NamesChoice, SelectMode, Slot};
    use gpui_kit::{AppContext as _, Entity, TestAppContext};
    use std::cell::Cell;
    use std::path::Path;
    use std::rc::Rc;
    use std::sync::Arc;
    use weft_core::analog::{Analog, Interpolation, Scale};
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
    fn baseline_drag_and_clear_undo_one_step_each(cx: &mut TestAppContext) {
        let (doc, _) = open(cx);
        doc.update(cx, |d, cx| {
            d.set_baseline(Some(10));
            let start = d.start_edit();
            d.move_baseline(20);
            d.move_baseline(30);
            d.finish_edit(start);
            d.set_baseline(None);

            assert!(d.undo(cx));
            assert_eq!(d.baseline, Some(30));
            assert!(d.undo(cx));
            assert_eq!(d.baseline, Some(10));
            assert!(d.undo(cx));
            assert_eq!(d.baseline, None);
        });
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
    fn view_changes_before_layout_wait_for_a_width(cx: &mut TestAppContext) {
        let (early, _) = open(cx);
        let (late, _) = open(cx);
        let range = |d: &Document| {
            let span = d.span();
            let quarter = span.len() / 4.0;
            (span.start as f64 + quarter, span.start as f64 + 2.0 * quarter)
        };
        let asked_early = early.update(cx, |d, _| {
            let (a, b) = range(d);
            d.show_range(a, b);
            d.set_wave_width(400.0);
            d.viewport
        });
        let asked_late = late.update(cx, |d, _| {
            d.set_wave_width(400.0);
            let fitted = d.viewport;
            let (a, b) = range(d);
            d.show_range(a, b);
            assert_ne!(d.viewport, fitted);
            d.viewport
        });
        assert_eq!(asked_early, asked_late);
    }

    #[gpui_kit::test]
    fn named_markers_move_instead_of_piling_up(cx: &mut TestAppContext) {
        let (doc, _) = open(cx);
        doc.update(cx, |d, cx| {
            let first = d.place_marker(10, Some("fail".into()));
            assert_eq!(d.place_marker(20, Some("fail".into())), first);
            assert_eq!(d.markers.len(), 1);
            assert_eq!(d.markers[0].time, 20);
            d.place_marker(30, None);
            assert_eq!(d.markers.len(), 2);

            assert!(d.undo(cx));
            assert!(d.undo(cx));
            assert_eq!((d.markers[0].time, &*d.markers[0].name), (10, "fail"));
            assert!(d.undo(cx));
            assert!(d.markers.is_empty());
        });
    }

    #[gpui_kit::test]
    fn removing_rows_is_one_step(cx: &mut TestAppContext) {
        let (doc, vars) = open(cx);
        doc.update(cx, |d, cx| {
            d.add_vars(&vars[..3], None, cx);
            let ids = [d.rows[0].id, d.rows[2].id].into_iter().collect();
            d.remove_rows(&ids);
            assert_eq!(d.rows.len(), 1);
            assert!(d.undo(cx));
            assert_eq!(d.rows.len(), 3);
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
            d.edit_signals(id, |s| s.height = 4);
            assert_eq!(d.layout().total(), 6);
            assert_eq!(d.layout().lines()[2].top, 5);
            assert!(d.undo(cx));
            assert_eq!(d.layout().total(), 3);
            assert!(d.redo(cx));

            let view = d.to_view_file();
            assert_eq!(view.signals[1].height, Some(4));
            assert_eq!(view.signals[0].height, None);
            d.apply_view(&view, cx);
            assert_eq!(d.rows[1].units(), 4);
            assert_eq!(d.layout().total(), 6);
        });
    }

    /// The rows as names indented by depth, groups in brackets.
    fn outline(d: &Document) -> Vec<String> {
        d.rows
            .iter()
            .map(|r| {
                let name = if r.is_group() {
                    format!("[{}]", r.name)
                } else {
                    r.name.to_string()
                };
                format!("{}{name}", "  ".repeat(r.depth as usize))
            })
            .collect()
    }

    fn select(d: &mut Document, rows: &[usize]) {
        d.select_row(rows[0], SelectMode::Replace);
        for &ix in &rows[1..] {
            d.select_row(ix, SelectMode::Toggle);
        }
    }

    #[gpui_kit::test]
    fn group_and_ungroup(cx: &mut TestAppContext) {
        let (doc, vars) = open(cx);
        doc.update(cx, |d, cx| {
            d.add_vars(&vars[..4], None, cx);
            let flat = outline(d);
            let (b, c) = (flat[1].clone(), flat[2].clone());
            select(d, &[1, 2]);
            let id = d.group_selected().unwrap();
            assert_eq!(
                outline(d)[1..4],
                ["[Group 1]".to_string(), format!("  {b}"), format!("  {c}")]
            );
            assert_eq!(d.signal_count(1), 2);
            // Only the new group is selected, ready to rename.
            assert!(d.rows[1].selected && !d.rows[2].selected);
            d.rename_group(id, "bus".into());
            assert_eq!(d.rows[1].name.as_ref(), "bus");

            assert!(d.undo(cx));
            assert!(d.undo(cx));
            assert_eq!(outline(d), flat);
            assert!(d.redo(cx));
            d.ungroup_selected();
            assert_eq!(outline(d), flat);
            assert!(d.rows[1].selected && d.rows[2].selected);
            assert!(d.undo(cx));
            assert_eq!(d.rows.len(), 5);
        });
    }

    #[gpui_kit::test]
    fn removing_a_group_takes_its_rows(cx: &mut TestAppContext) {
        let (doc, vars) = open(cx);
        doc.update(cx, |d, cx| {
            d.add_vars(&vars[..4], None, cx);
            select(d, &[1, 2]);
            d.group_selected();
            d.remove_selected();
            assert_eq!(d.rows.len(), 2);
            assert!(d.rows.iter().all(|r| !r.is_group()));
            // The selection stays where the group was.
            assert!(d.rows[1].selected);
            assert!(d.undo(cx));
            let group = d.rows[1].id;
            d.remove_row(group);
            assert_eq!(d.rows.len(), 2);
        });
    }

    #[gpui_kit::test]
    fn moving_steps_in_and_out_of_groups(cx: &mut TestAppContext) {
        let (doc, vars) = open(cx);
        doc.update(cx, |d, cx| {
            d.add_vars(&vars[..3], None, cx);
            let names = outline(d);
            let (a, b, x) = (&names[0], &names[1], &names[2]);
            select(d, &[0, 1]);
            d.group_selected();
            select(d, &[3]);
            let steps = [
                vec!["[Group 1]".into(), format!("  {a}"), format!("  {b}"), format!("  {x}")],
                vec!["[Group 1]".into(), format!("  {a}"), format!("  {x}"), format!("  {b}")],
                vec!["[Group 1]".into(), format!("  {x}"), format!("  {a}"), format!("  {b}")],
                vec![x.clone(), "[Group 1]".into(), format!("  {a}"), format!("  {b}")],
            ];
            for step in &steps {
                d.move_selected(true);
                assert_eq!(&outline(d), step);
            }
            // At the top it stays.
            d.move_selected(true);
            assert_eq!(outline(d), steps[3]);
            for step in steps[..3].iter().rev() {
                d.move_selected(false);
                assert_eq!(&outline(d), step);
            }
            // A folded group is passed over in one step.
            let group = d.rows[0].id;
            select(d, &[3]);
            d.move_selected(false);
            d.set_collapsed(group, true);
            select(d, &[4]);
            d.move_selected(true);
            assert_eq!(outline(d)[0], x.clone());
        });
    }

    #[gpui_kit::test]
    fn a_group_does_not_drop_into_itself(cx: &mut TestAppContext) {
        let (doc, vars) = open(cx);
        doc.update(cx, |d, cx| {
            d.add_vars(&vars[..3], None, cx);
            select(d, &[0, 1]);
            let group = d.group_selected().unwrap();
            let before = outline(d);
            d.move_rows(&[group], Slot { at: 2, depth: 1 });
            assert_eq!(outline(d), before);
            // Dropping its last row below the group takes it out.
            let last = d.rows[2].id;
            d.move_rows(&[last], Slot { at: 4, depth: 0 });
            assert_eq!(d.rows[3].id, last);
            assert_eq!(d.rows[3].depth, 0);
        });
    }

    #[gpui_kit::test]
    fn folding_hides_rows_but_is_not_undone(cx: &mut TestAppContext) {
        let (doc, vars) = open(cx);
        doc.update(cx, |d, cx| {
            d.add_vars(&vars[..3], None, cx);
            select(d, &[1, 2]);
            let group = d.group_selected().unwrap();
            d.select_row(2, SelectMode::Replace);
            d.set_collapsed(group, true);
            assert_eq!(d.layout().lines().len(), 2);
            // The hidden selection moved to the group.
            assert!(d.rows[1].selected && !d.rows[2].selected);
            // Undo skips the fold and takes back the grouping.
            assert!(d.undo(cx));
            assert!(d.rows.iter().all(|r| !r.is_group()));
            assert!(d.redo(cx));
            assert!(d.is_collapsed(group));
            assert_eq!(d.layout().lines().len(), 2);
            d.set_all_collapsed(false);
            assert_eq!(d.layout().lines().len(), 4);
        });
    }

    #[gpui_kit::test]
    fn groups_survive_views_and_reloads(cx: &mut TestAppContext) {
        let (doc, vars) = open(cx);
        doc.update(cx, |d, cx| {
            d.add_vars(&vars[..4], None, cx);
            select(d, &[1, 2]);
            let group = d.group_selected().unwrap();
            d.set_collapsed(group, true);
            let before = outline(d);

            let view = d.to_view_file();
            assert_eq!(view.signals[1].group.as_deref(), Some("Group 1"));
            assert!(view.signals[1].collapsed);
            assert_eq!(view.signals[2].depth, 1);
            let text = view.to_toml().unwrap();
            let view = weft_core::view_file::ViewFile::from_toml(&text).unwrap();
            d.apply_view(&view, cx);
            assert_eq!(outline(d), before);
            assert!(d.is_folded(1));

            d.replace_wave(load(), cx);
            assert_eq!(outline(d), before);
            assert!(d.is_folded(1));
            assert_eq!(d.layout().lines().len(), 3);
        });
    }

    #[gpui_kit::test]
    fn analog_rows_grow_save_and_reload(cx: &mut TestAppContext) {
        let (doc, vars) = open(cx);
        let linear = Analog {
            interpolation: Interpolation::Linear,
            scale: Scale::Visible,
        };
        doc.update(cx, |d, cx| {
            // clk, count[7:0], bus[3:0], temp (real) and tick (event).
            d.add_vars(&vars[..5], None, cx);
            // Edits of an unselected row reach only that row.
            d.select_row(0, SelectMode::Replace);
            let ids: Vec<_> = d.rows.iter().map(|r| r.id).collect();
            for &id in &ids {
                d.edit_signals(id, |s| s.set_analog(Some(Analog::default())));
            }
            let analog: Vec<_> = d.rows.iter().map(|r| r.as_signal().unwrap().analog.is_some()).collect();
            assert_eq!(analog, [false, true, true, true, false]);
            let units: Vec<_> = d.rows.iter().map(|r| r.units()).collect();
            assert_eq!(units, [1, 3, 3, 3, 1]);

            // Turning it off shrinks the row back, unless it was resized.
            d.edit_signals(ids[2], |s| s.set_analog(None));
            assert_eq!(d.rows[2].units(), 1);
            d.edit_signals(ids[3], |s| s.height = 5);
            d.edit_signals(ids[3], |s| s.set_analog(None));
            assert_eq!(d.rows[3].units(), 5);
            assert!(d.undo(cx));
            assert!(d.undo(cx));
            assert_eq!(d.rows[3].units(), 3);
            d.edit_signals(ids[3], |s| s.set_analog(Some(linear)));

            let view = d.to_view_file();
            assert_eq!(view.signals[1].analog, Some(Analog::default()));
            assert_eq!(view.signals[2].analog, None);
            assert_eq!(view.signals[3].analog, Some(linear));
            let text = view.to_toml().unwrap();
            let view = weft_core::view_file::ViewFile::from_toml(&text).unwrap();
            d.apply_view(&view, cx);
            assert_eq!(d.rows[3].as_signal().unwrap().analog, Some(linear));
            assert_eq!(d.rows[3].units(), 3);

            d.replace_wave(load(), cx);
            assert_eq!(d.rows[1].as_signal().unwrap().analog, Some(Analog::default()));
            assert_eq!(d.rows[3].as_signal().unwrap().analog, Some(linear));
        });

        // Envelopes get built for the analog rows in view.
        cx.run_until_parked();
        doc.update(cx, |d, cx| {
            d.set_row_layout(600.0, 20.0);
            d.build_envelopes(cx);
        });
        cx.run_until_parked();
        doc.update(cx, |d, _| {
            let built: Vec<_> = d
                .rows
                .iter()
                .map(|r| d.envelope(r.as_signal().unwrap()).is_some())
                .collect();
            assert_eq!(built, [false, true, false, true, false]);
            let temp = d.envelope(d.rows[3].as_signal().unwrap()).unwrap();
            assert_eq!(temp.whole(), Some((-2.25, 1.5)));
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
                let s = r.as_signal().unwrap();
                let var = s.var.expect("resolved");
                assert_eq!(wave.hierarchy.var_path(var), s.path);
                assert_eq!(s.signal, Some(wave.hierarchy.var(var).signal));
            }
        });
    }

    #[gpui_kit::test]
    fn a_fetch_from_a_changed_file_is_reported(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("weft-document-{}-changed", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("basic.fst");
        let fst = Path::new(env!("CARGO_MANIFEST_DIR")).join("crates/weft-core/tests/data/basic.fst");
        let bytes = std::fs::read(fst).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        let wave = Arc::new(Waveform::open(&path, &OpenOptions::default(), &Progress::new()).unwrap());
        let vars: Vec<VarId> = wave.hierarchy.var_ids().collect();
        let doc = cx.new(|cx| Document::new(path.clone(), wave, Radix::Hex, cx));
        let reports = Rc::new(Cell::new(0));
        cx.update(|cx| {
            let reports = reports.clone();
            cx.subscribe(&doc, move |_, event, _| {
                if matches!(event, DocumentEvent::SourceChanged) {
                    reports.set(reports.get() + 1);
                }
            })
            .detach();
        });

        doc.update(cx, |d, cx| d.add_vars(&vars[..1], None, cx));
        cx.run_until_parked();
        assert_eq!(reports.get(), 0, "the file is as it was loaded");

        // A simulator starts over while the file is open.
        std::fs::write(&path, &bytes[..bytes.len() / 2]).unwrap();
        doc.update(cx, |d, cx| d.add_vars(&vars[1..2], None, cx));
        cx.run_until_parked();
        assert_eq!(reports.get(), 1);
        doc.update(cx, |d, _| {
            assert!(!d.is_loading_signals(), "the new row settles without data")
        });

        // The reload ends it: the new waveform reads the new file.
        std::fs::write(&path, &bytes).unwrap();
        let fresh = Arc::new(Waveform::open(&path, &OpenOptions::default(), &Progress::new()).unwrap());
        doc.update(cx, |d, cx| d.replace_wave(fresh, cx));
        cx.run_until_parked();
        assert_eq!(reports.get(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The name a row's value map gives `value`, if it has a map.
    fn mapped(d: &Document, ix: usize, value: u128) -> Option<String> {
        let Some(weft_core::ValueNames::Map(map)) = d.rows[ix].as_signal()?.names.0.clone() else {
            return None;
        };
        Some(map.get(value).map_or("?".into(), |l| l.text.to_string()))
    }

    #[gpui_kit::test]
    fn value_maps_attach_survive_reloads_and_undo(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("weft-document-{}-maps", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("count.txt");
        std::fs::write(&path, "# signals: top.count\n1 ONE\n2 ?red?TWO\n").unwrap();
        let path = dunce::canonicalize(path).unwrap();
        let (doc, vars) = open(cx);
        let problems = Rc::new(Cell::new(0));
        cx.update(|cx| {
            let problems = problems.clone();
            cx.subscribe(&doc, move |_, event, _| {
                if matches!(event, DocumentEvent::MapProblems { .. }) {
                    problems.set(problems.get() + 1);
                }
            })
            .detach();
        });
        // clk, count[7:0] and bus[3:0].
        doc.update(cx, |d, cx| d.add_vars(&vars[..3], None, cx));
        let task = doc.update(cx, |d, cx| d.load_map(path.clone(), |_, _, _| true, cx));
        cx.run_until_parked();
        assert_eq!(futures::executor::block_on(task).unwrap(), []);
        doc.update(cx, |d, cx| {
            assert_eq!(d.maps, std::slice::from_ref(&path));
            // Only the row its glob names picks it up.
            assert_eq!(mapped(d, 1, 2).as_deref(), Some("TWO"));
            assert_eq!(mapped(d, 0, 1), None);
            assert_eq!(mapped(d, 2, 1), None);

            // Loading it was one step.
            assert!(d.undo(cx));
            assert!(d.maps.is_empty());
            assert_eq!(mapped(d, 1, 2), None);
            assert!(d.redo(cx));
            assert_eq!(mapped(d, 1, 2).as_deref(), Some("TWO"));

            // A reload of the waveform keeps it, and rows added later get it too.
            d.replace_wave(load(), cx);
            assert_eq!(mapped(d, 1, 1).as_deref(), Some("ONE"));
            d.remove_row(d.rows[1].id);
            assert!(d.undo(cx));
            assert_eq!(mapped(d, 1, 1).as_deref(), Some("ONE"));
        });
        // The redo read the file again, as it came back into the view.
        cx.run_until_parked();

        // An edit of the file shows without an undo step of its own.
        std::fs::write(&path, "# signals: top.count\n1 UNO\nnot a number\n").unwrap();
        doc.update(cx, |d, cx| d.reread_map(path.clone(), cx));
        cx.run_until_parked();
        assert_eq!(problems.get(), 1, "the bad line is reported");
        doc.update(cx, |d, cx| {
            assert_eq!(mapped(d, 1, 1).as_deref(), Some("UNO"));
            assert!(d.undo(cx), "undoes the load");
            assert!(d.maps.is_empty());
            assert!(d.redo(cx));
            assert_eq!(
                mapped(d, 1, 1).as_deref(),
                Some("UNO"),
                "undo never brings old contents back"
            );

            // Choices by hand, saved and applied again. Edits of an
            // unselected row reach only that row.
            d.select_row(0, SelectMode::Replace);
            let (count, bus) = (d.rows[1].id, d.rows[2].id);
            d.set_names_choice(count, NamesChoice::Off);
            d.set_names_choice(bus, NamesChoice::File(path.clone()));
            assert_eq!(mapped(d, 1, 1), None);
            assert_eq!(mapped(d, 2, 1).as_deref(), Some("UNO"));
            let view = d.to_view_file();
            assert_eq!(view.maps, std::slice::from_ref(&path));
            assert!(view.signals[1].map_off);
            assert_eq!(view.signals[2].map.as_ref(), Some(&path));
            let text = view.to_toml().unwrap();
            d.apply_view(&weft_core::view_file::ViewFile::from_toml(&text).unwrap(), cx);
            assert_eq!(mapped(d, 1, 1), None);
            assert_eq!(mapped(d, 2, 1).as_deref(), Some("UNO"));

            // Unloading sends the rows that asked for it back to automatic.
            let bus = d.rows[2].id;
            d.unload_map(&path, cx);
            assert!(d.maps.is_empty());
            let choice = d
                .rows
                .iter()
                .find(|r| r.id == bus)
                .unwrap()
                .as_signal()
                .unwrap()
                .names_choice
                .clone();
            assert_eq!(choice, NamesChoice::Auto);
        });
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[gpui_kit::test]
    fn a_missing_map_is_an_error(cx: &mut TestAppContext) {
        let (doc, _) = open(cx);
        let task = doc.update(cx, |d, cx| d.load_map("/no/such/map.txt".into(), |_, _, _| true, cx));
        cx.run_until_parked();
        let result = futures::executor::block_on(task);
        assert!(result.is_err());
        doc.update(cx, |d, _| assert!(d.maps.is_empty()));
    }

    #[gpui_kit::test]
    fn a_map_coming_back_is_read_again(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("weft-document-{}-map-back", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("count.txt");
        std::fs::write(&path, "# signals: top.count\n1 A\n").unwrap();
        let path = dunce::canonicalize(path).unwrap();
        let (doc, vars) = open(cx);
        doc.update(cx, |d, cx| d.add_vars(&vars[1..2], None, cx));
        let task = doc.update(cx, |d, cx| d.load_map(path.clone(), |_, _, _| true, cx));
        cx.run_until_parked();
        drop(task);
        doc.update(cx, |d, _| assert_eq!(mapped(d, 0, 1).as_deref(), Some("A")));

        // Edited while out of the view, after an undo.
        doc.update(cx, |d, cx| assert!(d.undo(cx)));
        std::fs::write(&path, "# signals: top.count\n1 B\n").unwrap();
        doc.update(cx, |d, cx| assert!(d.redo(cx)));
        cx.run_until_parked();
        doc.update(cx, |d, _| assert_eq!(mapped(d, 0, 1).as_deref(), Some("B")));

        // And after an unload.
        doc.update(cx, |d, cx| d.unload_map(&path, cx));
        std::fs::write(&path, "# signals: top.count\n1 C\n").unwrap();
        doc.update(cx, |d, cx| assert!(d.undo(cx)));
        cx.run_until_parked();
        doc.update(cx, |d, _| assert_eq!(mapped(d, 0, 1).as_deref(), Some("C")));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[gpui_kit::test]
    fn a_load_can_leave_the_map_out(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("weft-document-{}-map-out", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (kept, refused) = (dir.join("kept.txt"), dir.join("refused.txt"));
        std::fs::write(&kept, "1 A\nnot a number\n").unwrap();
        std::fs::write(&refused, "1 B\n").unwrap();
        let (doc, _) = open(cx);
        let task = doc.update(cx, |d, cx| d.load_map(refused.clone(), |_, _, _| false, cx));
        cx.run_until_parked();
        assert!(futures::executor::block_on(task).is_ok());
        doc.update(cx, |d, cx| {
            assert!(d.maps.is_empty());
            assert!(!d.undo(cx), "nothing changed, so there is no step");
        });

        // A map in the view already stays when a later load refuses it.
        let task = doc.update(cx, |d, cx| d.load_map(kept.clone(), |_, _, _| true, cx));
        cx.run_until_parked();
        let warnings = futures::executor::block_on(task).unwrap();
        assert_eq!(warnings.len(), 1, "the skipped line comes back to the caller");
        let task = doc.update(cx, |d, cx| d.load_map(kept.clone(), |_, _, _| false, cx));
        cx.run_until_parked();
        drop(task);
        doc.update(cx, |d, _| assert_eq!(d.maps.len(), 1));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The name of the filter a row's names come from, if a filter runs for it.
    fn filtered(d: &Document, ix: usize) -> Option<String> {
        match d.rows[ix].as_signal()?.names.0.as_ref()? {
            weft_core::ValueNames::Filter(f) => Some(f.name().to_string()),
            weft_core::ValueNames::Map(_) => None,
        }
    }

    fn filter_spec() -> weft_core::FilterSpec {
        let mut spec = weft_core::FilterSpec::new(if cfg!(windows) { "C:/tools/rv.exe" } else { "/tools/rv" });
        spec.args = vec!["--xlen".into(), "32".into()];
        spec
    }

    /// Counts the times the document says filters wait to be allowed.
    fn count_blocked(doc: &Entity<Document>, cx: &mut TestAppContext) -> Rc<Cell<usize>> {
        let blocked = Rc::new(Cell::new(0));
        cx.update(|cx| {
            let blocked = blocked.clone();
            cx.subscribe(doc, move |_, event, _| {
                if matches!(event, DocumentEvent::FiltersBlocked) {
                    blocked.set(blocked.get() + 1);
                }
            })
            .detach();
        });
        blocked
    }

    #[gpui_kit::test]
    fn filters_from_a_view_run_once_allowed(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_global(crate::settings::Store::in_memory()));
        let (doc, vars) = open(cx);
        let blocked = count_blocked(&doc, cx);
        let spec = filter_spec();
        doc.update(cx, |d, cx| {
            d.add_vars(&vars[1..2], None, cx);
            let mut view = d.to_view_file();
            view.signals[0].filter = Some(spec.clone());
            d.apply_view(&view, cx);
            // The row names the filter, which comes into the view with it.
            assert_eq!(d.filters, std::slice::from_ref(&spec));
            assert!(matches!(
                d.filter_state(&spec),
                Some(FilterState::Blocked { asked: false })
            ));
            assert_eq!(filtered(d, 0), None);
            let error = d.names_error(d.rows[0].as_signal().unwrap()).unwrap();
            assert!(error.contains("not allowed"), "{error}");
            // Each blocked filter is asked about once.
            assert_eq!(d.filters_to_ask(), std::slice::from_ref(&spec));
            assert!(d.filters_to_ask().is_empty());
        });
        assert_eq!(blocked.get(), 1);

        cx.update(|cx| crate::settings::Store::allow_filter(cx, &spec));
        doc.update(cx, |d, cx| d.allow_filters(std::slice::from_ref(&spec), cx));
        cx.run_until_parked();
        doc.update(cx, |d, cx| {
            assert!(matches!(d.filter_state(&spec), Some(FilterState::Running(_))));
            assert_eq!(filtered(d, 0).as_deref(), Some("rv"));
            assert_eq!(d.names_error(d.rows[0].as_signal().unwrap()), None);

            // Saved, the view lists the filter and the row names it.
            let view = d.to_view_file();
            assert_eq!(view.filters, std::slice::from_ref(&spec));
            assert_eq!(view.signals[0].filter.as_ref(), Some(&spec));

            // Allowed now, a view with it starts it without asking.
            d.apply_view(&view, cx);
        });
        cx.run_until_parked();
        assert_eq!(blocked.get(), 1);
        doc.update(cx, |d, _| assert_eq!(filtered(d, 0).as_deref(), Some("rv")));
    }

    #[gpui_kit::test]
    fn reloads_start_filters_over_and_denied_ones_stay_quiet(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_global(crate::settings::Store::in_memory()));
        let (doc, vars) = open(cx);
        let spec = filter_spec();
        let mut denied = filter_spec();
        denied.args.push("--other".into());
        cx.update(|cx| {
            crate::settings::Store::allow_filter(cx, &spec);
            crate::settings::Store::deny_filter(cx, &denied);
        });
        let blocked = count_blocked(&doc, cx);
        doc.update(cx, |d, cx| {
            d.add_vars(&vars[1..3], None, cx);
            let mut view = d.to_view_file();
            view.signals[0].filter = Some(spec.clone());
            view.signals[1].filter = Some(denied.clone());
            d.apply_view(&view, cx);
            // The user said no to this one before, so it is not asked about.
            assert!(matches!(
                d.filter_state(&denied),
                Some(FilterState::Blocked { asked: true })
            ));
            assert!(d.filters_to_ask().is_empty());
        });
        assert_eq!(blocked.get(), 0);
        cx.run_until_parked();
        let running = |d: &Document| match d.filter_state(&spec) {
            Some(FilterState::Running(f)) => f.clone(),
            _ => panic!("the allowed filter does not run"),
        };
        let before = doc.update(cx, |d, _| running(d));
        doc.update(cx, |d, cx| d.replace_wave(load(), cx));
        cx.run_until_parked();
        doc.update(cx, |d, _| {
            assert!(!Arc::ptr_eq(&before, &running(d)), "a reload starts it over");
            assert!(matches!(d.filter_state(&denied), Some(FilterState::Blocked { .. })));
            assert_eq!(filtered(d, 0).as_deref(), Some("rv"));
        });
    }

    #[gpui_kit::test]
    fn an_edited_filter_takes_over_its_rows_in_one_step(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_global(crate::settings::Store::in_memory()));
        let (doc, vars) = open(cx);
        let old = filter_spec();
        let mut new = filter_spec();
        new.args = vec!["--xlen".into(), "64".into()];
        new.name = Some("rv64".into());
        cx.update(|cx| {
            crate::settings::Store::allow_filter(cx, &old);
            crate::settings::Store::allow_filter(cx, &new);
        });
        doc.update(cx, |d, cx| {
            d.add_vars(&vars[1..3], None, cx);
            let mut view = d.to_view_file();
            view.signals[0].filter = Some(old.clone());
            view.signals[1].filter = Some(old.clone());
            d.apply_view(&view, cx);
        });
        cx.run_until_parked();
        doc.update(cx, |d, cx| {
            assert_eq!(filtered(d, 1).as_deref(), Some("rv"));
            d.replace_filter(&old, new.clone(), cx);
            assert_eq!(d.filters, std::slice::from_ref(&new));
            assert_eq!(d.filter_state(&old).map(|_| ()), None, "the old one stops");
        });
        cx.run_until_parked();
        doc.update(cx, |d, cx| {
            assert_eq!(filtered(d, 0).as_deref(), Some("rv64"));
            assert_eq!(filtered(d, 1).as_deref(), Some("rv64"));

            // One undo brings the old one back, rows and all.
            assert!(d.undo(cx));
            assert_eq!(d.filters, std::slice::from_ref(&old));
        });
        cx.run_until_parked();
        doc.update(cx, |d, cx| {
            assert_eq!(filtered(d, 0).as_deref(), Some("rv"));

            // Edited into one the view has already, the two become one.
            let mut view = d.to_view_file();
            view.signals[1].filter = Some(new.clone());
            d.apply_view(&view, cx);
            d.replace_filter(&old, new.clone(), cx);
            assert_eq!(d.filters, std::slice::from_ref(&new));
        });
        cx.run_until_parked();
        doc.update(cx, |d, _| {
            assert_eq!(filtered(d, 0).as_deref(), Some("rv64"));
            assert_eq!(filtered(d, 1).as_deref(), Some("rv64"));
        });
    }

    #[gpui_kit::test]
    fn loading_a_filter_is_one_step_and_unloading_frees_its_rows(cx: &mut TestAppContext) {
        let (doc, vars) = open(cx);
        let spec = filter_spec();
        doc.update(cx, |d, cx| {
            d.add_vars(&vars[1..3], None, cx);
            // A choice reaches the whole selection, so only the first row.
            d.select_row(0, SelectMode::Replace);
        });
        let choice = NamesChoice::Filter(spec.clone());
        let task = doc.update(cx, |d, cx| {
            let id = d.rows[0].id;
            d.load_filter(
                spec.clone(),
                move |d, _| {
                    d.set_names_choice(id, choice);
                    true
                },
                cx,
            )
        });
        cx.run_until_parked();
        futures::executor::block_on(task).unwrap();
        doc.update(cx, |d, cx| {
            // Loaded by hand, it runs without a store that allows it.
            assert_eq!(filtered(d, 0).as_deref(), Some("rv"));
            assert_eq!(filtered(d, 1), None, "only the row that asked for it");

            assert!(d.undo(cx));
            assert!(d.filters.is_empty());
            assert_eq!(filtered(d, 0), None);
            assert_eq!(d.filter_state(&spec).map(|_| ()), None, "out of the view, it stops");
        });
        // Back with a redo, it needs allowing like one from a view, as
        // nothing remembers it here.
        let blocked = count_blocked(&doc, cx);
        doc.update(cx, |d, cx| {
            assert!(d.redo(cx));
            assert!(matches!(d.filter_state(&spec), Some(FilterState::Blocked { .. })));
        });
        assert_eq!(blocked.get(), 1);
        doc.update(cx, |d, cx| d.allow_filters(std::slice::from_ref(&spec), cx));
        cx.run_until_parked();
        doc.update(cx, |d, cx| {
            assert_eq!(filtered(d, 0).as_deref(), Some("rv"));
            let id = d.rows[0].id;
            d.unload_filter(&spec, cx);
            assert!(d.filters.is_empty());
            let choice = d
                .rows
                .iter()
                .find(|r| r.id == id)
                .unwrap()
                .as_signal()
                .unwrap()
                .names_choice
                .clone();
            assert_eq!(choice, NamesChoice::Auto);
        });

        // A load whose follow up refuses leaves no filter and no step.
        let task = doc.update(cx, |d, cx| d.load_filter(spec.clone(), |_, _| false, cx));
        cx.run_until_parked();
        futures::executor::block_on(task).unwrap();
        doc.update(cx, |d, cx| {
            assert!(d.filters.is_empty());
            assert!(d.filter_state(&spec).is_none());
            assert!(d.undo(cx), "the unload is the step before");
            assert_eq!(d.filters, std::slice::from_ref(&spec));
        });
    }

    /// The filter of `filter_spec` for the signals `globs`.
    fn filter_for(globs: &[&str]) -> weft_core::FilterSpec {
        let mut spec = filter_spec();
        spec.signals = globs.iter().map(|g| g.to_string()).collect();
        spec
    }

    #[gpui_kit::test]
    fn buses_on_automatic_take_the_running_filter_for_them(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("weft-document-{}-auto", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let map = dir.join("count.txt");
        std::fs::write(&map, "# signals: top.count\n1 ONE\n").unwrap();
        let map = dunce::canonicalize(map).unwrap();
        let (doc, vars) = open(cx);
        let spec = filter_for(&["top.c*", "top.clk"]);
        doc.update(cx, |d, cx| d.add_vars(&vars[..3], None, cx));
        let task = doc.update(cx, |d, cx| d.load_filter(spec.clone(), |_, _| true, cx));
        cx.run_until_parked();
        futures::executor::block_on(task).unwrap();
        doc.update(cx, |d, cx| {
            assert_eq!(filtered(d, 1).as_deref(), Some("rv"), "count is among its signals");
            assert_eq!(filtered(d, 0), None, "a single bit has no value names");
            assert_eq!(filtered(d, 2), None, "bus is not among its signals");

            // A stopped filter names nothing, and the row says nothing
            // either, as it did not ask for this filter.
            let Some(FilterState::Running(f)) = d.filter_state(&spec) else {
                panic!("not running");
            };
            f.stop();
            d.filter_entries.get_mut(&spec).unwrap().state = FilterState::Failed("gone".into());
            d.resolve_names();
            assert_eq!(filtered(d, 1), None);
            assert_eq!(d.names_error(d.rows[1].as_signal().unwrap()), None);
            d.restart_filter(&spec, cx);
        });
        cx.run_until_parked();
        doc.update(cx, |d, _| assert_eq!(filtered(d, 1).as_deref(), Some("rv")));

        // A map of the view comes before a filter of the view.
        let task = doc.update(cx, |d, cx| d.load_map(map.clone(), |_, _, _| true, cx));
        cx.run_until_parked();
        futures::executor::block_on(task).unwrap();
        doc.update(cx, |d, cx| {
            assert_eq!(mapped(d, 1, 1).as_deref(), Some("ONE"));
            assert_eq!(filtered(d, 1), None);

            // A row's own choice comes before both.
            let count = d.rows[1].id;
            d.choose_names(count, NamesChoice::Filter(spec.clone()), cx);
            assert_eq!(filtered(d, 1).as_deref(), Some("rv"));
            assert!(d.undo(cx));
            assert_eq!(mapped(d, 1, 1).as_deref(), Some("ONE"));
        });
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[gpui_kit::test]
    fn rows_a_filter_adds_while_it_loads_start_no_second_one(cx: &mut TestAppContext) {
        let (doc, vars) = open(cx);
        let spec = filter_for(&["top.count"]);
        let task = doc.update(cx, |d, cx| {
            let count = vars[1];
            d.load_filter(
                spec.clone(),
                move |d, cx| {
                    d.add_vars(&[count], None, cx);
                    true
                },
                cx,
            )
        });
        cx.run_until_parked();
        futures::executor::block_on(task).unwrap();
        doc.update(cx, |d, _| {
            assert_eq!(filtered(d, 0).as_deref(), Some("rv"));
            assert_eq!(d.filter_entries[&spec].generation, 0, "started once");
        });
    }

    /// A project with the map at `map`, for `top.bus`, and the filter `spec`.
    fn project(dir: &Path, map: &Path, spec: &weft_core::FilterSpec) -> weft_core::Project {
        weft_core::Project {
            path: dir.join(weft_core::project::FILE_NAME),
            maps: vec![weft_core::ProjectMap {
                path: map.to_path_buf(),
                signals: vec!["top.bus".into()],
            }],
            filters: vec![spec.clone()],
        }
    }

    #[gpui_kit::test]
    fn a_projects_maps_and_filters_apply_without_a_view(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_global(crate::settings::Store::in_memory()));
        let dir = std::env::temp_dir().join(format!("weft-document-{}-project", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let map = dir.join("states.txt");
        std::fs::write(&map, "1 IDLE\n").unwrap();
        let map = dunce::canonicalize(map).unwrap();
        let spec = filter_for(&["top.count"]);
        let (doc, vars) = open(cx);
        let blocked = count_blocked(&doc, cx);
        doc.update(cx, |d, cx| d.set_project(Some(project(&dir, &map, &spec)), cx));
        cx.run_until_parked();
        doc.update(cx, |d, _| {
            assert!(d.filter_state(&spec).is_none(), "no row needs the filter yet");
            assert_eq!(d.project_maps(), std::slice::from_ref(&map));
            assert_eq!(d.project_filters(), std::slice::from_ref(&spec));
        });
        assert_eq!(blocked.get(), 0, "nothing to ask about");

        // A bus among the filter's signals wakes it, and like one from a
        // view it waits to be allowed.
        doc.update(cx, |d, cx| d.add_vars(&vars[..3], None, cx));
        assert_eq!(blocked.get(), 1);
        doc.update(cx, |d, _| {
            assert!(matches!(d.filter_state(&spec), Some(FilterState::Blocked { .. })));
            assert_eq!(d.filters_to_ask(), std::slice::from_ref(&spec));
            // The map's globs in the project file add to its own.
            assert_eq!(mapped(d, 2, 1).as_deref(), Some("IDLE"));
            assert_eq!(mapped(d, 1, 1), None);
        });
        // As the user's Allow does.
        cx.update(|cx| crate::settings::Store::allow_filter(cx, &spec));
        doc.update(cx, |d, cx| d.allow_filters(std::slice::from_ref(&spec), cx));
        cx.run_until_parked();
        doc.update(cx, |d, cx| {
            assert_eq!(filtered(d, 1).as_deref(), Some("rv"));

            // Saved, the view leaves the project's maps and filters to it.
            let view = d.to_view_file();
            assert!(view.maps.is_empty() && view.filters.is_empty());
            assert!(view.signals.iter().all(|s| s.map.is_none() && s.filter.is_none()));

            // Without the row that woke it, it keeps running.
            d.remove_row(d.rows[1].id);
            assert!(matches!(d.filter_state(&spec), Some(FilterState::Running(_))));

            // A row asks for a project filter by its name.
            d.select_row(1, SelectMode::Replace);
            let bus = d.rows[1].id;
            d.choose_names(bus, NamesChoice::ProjectFilter("rv".into()), cx);
            assert_eq!(filtered(d, 1).as_deref(), Some("rv"));
            let view = d.to_view_file();
            assert_eq!(view.signals[1].project_filter.as_deref(), Some("rv"));
            assert_eq!(view.signals[1].filter, None);
            assert!(view.filters.is_empty());
            // And a view that asks for one of its maps does not take it in.
            let mut view = view;
            view.signals[0].map = Some(map.clone());
            d.apply_view(&view, cx);
            assert!(d.maps.is_empty());
            assert_eq!(
                d.rows[0].as_signal().unwrap().names_choice,
                NamesChoice::File(map.clone())
            );
        });

        // An edit of the project file reaches the rows that named the
        // filter. Its program and arguments stay, so it may still run.
        let edited = filter_for(&["top.count", "top.cpu.pc"]);
        doc.update(cx, |d, cx| d.set_project(Some(project(&dir, &map, &edited)), cx));
        cx.run_until_parked();
        doc.update(cx, |d, cx| {
            assert!(d.filter_state(&spec).is_none(), "the old one stops");
            let Some(FilterState::Running(f)) = d.filter_state(&edited) else {
                panic!("the edited filter does not run");
            };
            assert_eq!(f.spec(), &edited);
            assert_eq!(filtered(d, 1).as_deref(), Some("rv"));

            // Renamed in the project file, the filter is gone for the row,
            // and the row says so.
            let mut renamed = edited.clone();
            renamed.name = Some("rv32".into());
            d.set_project(Some(project(&dir, &map, &renamed)), cx);
            let error = d.names_error(d.rows[1].as_signal().unwrap()).unwrap();
            assert_eq!(error, "The project file has no value filter named rv.");

            // Without the project file, too.
            d.set_project(None, cx);
            assert!(d.filter_entries.is_empty());
            assert_eq!(filtered(d, 1), None);
            let error = d.names_error(d.rows[1].as_signal().unwrap()).unwrap();
            assert_eq!(error, "No project file with the value filter rv applies here.");
            // A row that asked for one of its maps keeps it.
            assert_eq!(mapped(d, 0, 1).as_deref(), Some("IDLE"));
        });
        assert_eq!(blocked.get(), 1, "the edited filter was not asked about");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Counts the problems the document reports with its filters.
    fn count_filter_problems(doc: &Entity<Document>, cx: &mut TestAppContext) -> Rc<Cell<usize>> {
        let problems = Rc::new(Cell::new(0));
        cx.update(|cx| {
            let problems = problems.clone();
            cx.subscribe(doc, move |_, event, _| {
                if matches!(event, DocumentEvent::FilterProblem { .. }) {
                    problems.set(problems.get() + 1);
                }
            })
            .detach();
        });
        problems
    }

    fn running(
        doc: &Entity<Document>,
        spec: &weft_core::FilterSpec,
        cx: &mut TestAppContext,
    ) -> Arc<weft_core::Filter> {
        doc.update(cx, |d, _| match d.filter_state(spec) {
            Some(FilterState::Running(f)) => f.clone(),
            other => panic!("not running: {other:?}"),
        })
    }

    #[gpui_kit::test]
    fn a_stopped_filter_hands_its_buses_on_and_says_so_once(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("weft-document-{}-stops", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let map = dir.join("bus.txt");
        std::fs::write(&map, "1 ONE\n").unwrap();
        let map = dunce::canonicalize(map).unwrap();
        let spec = filter_for(&["top.bus"]);
        let (doc, vars) = open(cx);
        let problems = count_filter_problems(&doc, cx);
        doc.update(cx, |d, cx| {
            let project = weft_core::Project {
                path: dir.join(weft_core::project::FILE_NAME),
                maps: vec![weft_core::ProjectMap {
                    path: map.clone(),
                    signals: vec!["top.bus".into()],
                }],
                filters: Vec::new(),
            };
            d.set_project(Some(project), cx);
            d.add_vars(&vars[..3], None, cx);
        });
        let task = doc.update(cx, |d, cx| d.load_filter(spec.clone(), |_, _| true, cx));
        cx.run_until_parked();
        futures::executor::block_on(task).unwrap();
        doc.update(cx, |d, _| {
            assert_eq!(filtered(d, 2).as_deref(), Some("rv"), "the view's filter comes first")
        });

        // It stops on its own, and the bus goes on to the project's map.
        running(&doc, &spec, cx).fail("crashed");
        cx.run_until_parked();
        assert_eq!(problems.get(), 1);
        doc.update(cx, |d, cx| {
            assert_eq!(mapped(d, 2, 1).as_deref(), Some("ONE"));
            // A reload starts it over.
            d.replace_wave(load(), cx);
        });
        cx.run_until_parked();
        doc.update(cx, |d, _| assert_eq!(filtered(d, 2).as_deref(), Some("rv")));
        // The same problem again goes unsaid, after a reload.
        running(&doc, &spec, cx).fail("crashed");
        cx.run_until_parked();
        assert_eq!(problems.get(), 1);
        doc.update(cx, |d, _| assert_eq!(mapped(d, 2, 1).as_deref(), Some("ONE")));
        // Another one, or one after a restart the user asked for, is said.
        doc.update(cx, |d, cx| d.restart_filter(&spec, cx));
        cx.run_until_parked();
        running(&doc, &spec, cx).fail("crashed");
        cx.run_until_parked();
        assert_eq!(problems.get(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[gpui_kit::test]
    fn a_project_filter_waits_its_turn(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_global(crate::settings::Store::in_memory()));
        let dir = std::env::temp_dir().join(format!("weft-document-{}-turn", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let map = dir.join("count.txt");
        std::fs::write(&map, "1 ONE\n").unwrap();
        let map = dunce::canonicalize(map).unwrap();
        // For every bus, after a map for count.
        let spec = filter_for(&["top.**"]);
        let project = weft_core::Project {
            path: dir.join(weft_core::project::FILE_NAME),
            maps: vec![weft_core::ProjectMap {
                path: map.clone(),
                signals: vec!["top.count".into()],
            }],
            filters: vec![spec.clone()],
        };
        // A view with a filter for the pc, which the user turned down.
        let mut pc_filter = filter_for(&["top.cpu.pc"]);
        pc_filter.args.push("--pc".into());
        cx.update(|cx| crate::settings::Store::deny_filter(cx, &pc_filter));
        let (doc, vars) = open(cx);
        let pc = doc.update(cx, |d, _| d.wave.hierarchy.resolve_path("top.cpu.pc").unwrap());
        let view = doc.update(cx, |d, cx| {
            d.add_vars(&[pc], None, cx);
            let mut view = d.to_view_file();
            view.filters = vec![pc_filter.clone()];
            d.remove_row(d.rows[0].id);
            view
        });
        let blocked = count_blocked(&doc, cx);

        // While the map is read, count may be its: no filter starts yet.
        doc.update(cx, |d, cx| {
            d.set_project(Some(project), cx);
            d.add_vars(&vars[1..2], None, cx);
            assert!(d.filter_state(&spec).is_none());
        });
        cx.run_until_parked();
        doc.update(cx, |d, _| {
            assert_eq!(mapped(d, 0, 1).as_deref(), Some("ONE"));
            assert!(d.filter_state(&spec).is_none(), "the map has count");
        });
        assert_eq!(blocked.get(), 0);

        // The view's filter would come first for the pc, but it may not
        // run, so the pc needs the project's.
        doc.update(cx, |d, cx| {
            d.apply_view(&view, cx);
            assert!(matches!(
                d.filter_state(&pc_filter),
                Some(FilterState::Blocked { asked: true })
            ));
            assert!(matches!(
                d.filter_state(&spec),
                Some(FilterState::Blocked { asked: false })
            ));
            assert_eq!(d.filters_to_ask(), std::slice::from_ref(&spec));
        });
        assert_eq!(blocked.get(), 1);

        // A project file that stays broken is told about once.
        doc.update(cx, |d, cx| {
            assert!(d.note_project_problem("broken"));
            assert!(!d.note_project_problem("broken"));
            assert!(d.note_project_problem("broken elsewhere"));
            d.set_project(None, cx);
            assert!(d.note_project_problem("broken elsewhere"), "fixed in between");
        });
        std::fs::remove_dir_all(dir).unwrap();
    }
}
