//! One open waveform: its data plus everything the user set up around it.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use futures::channel::mpsc::{UnboundedReceiver, unbounded};
use gpui_kit::{AppContext as _, Context, EventEmitter, SharedString, Task};
use weft_core::analog::{Analog, Envelope};
use weft_core::control::{TimeArg, clamp_time, path_matches};
use weft_core::derive::{self, DecoderSpec, DerivedOutput, DerivedSignal};
use weft_core::filter::{Filter, FilterEvent, FilterSpec, StartOptions};
use weft_core::find::{Cancelled, Seek, ValueQuery, find};
use weft_core::mapping::{ValueMap, Warning};
use weft_core::model::{Encoding, EnumMap, Time, VarId};
use weft_core::project::Project;
use weft_core::query::{next_edge, prev_edge};
use weft_core::search::SearchIndex;
use weft_core::source::shifted;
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
    /// The variable, or `None` for a derived signal or one that vanished
    /// after a reload.
    pub var: Option<VarId>,
    /// Where the values come from, or `None` when the signal is missing.
    pub source: Option<Source>,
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
    /// How many ticks later the row shows its values, earlier when
    /// negative, see [`weft_core::source::shifted`].
    pub shift: i64,
}

/// Where a row's values come from.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    /// A signal of the file.
    File(SignalId),
    /// An output of one of the view's decoders. Boxed, as every row holds
    /// a source and few of them are derived.
    Derived(Arc<Output>),
    /// Bit `i`, counted from the left, of a vector of the file, see
    /// [`weft_core::bit`].
    Bit(SignalId, u32),
    /// A vector combined from single bits of the file.
    Combined(CombinedBits),
}

/// The bits of a combined vector, from the left: bit `i`, counted from the
/// left, of a signal `width` bits wide, as `(signal, width, i)`, or `None`
/// for a bit the file lacks.
pub type CombinedBits = Arc<[Option<(SignalId, u32, u32)>]>;

/// An output of a decoder, by the names in its path.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Output {
    pub decoder: String,
    pub output: String,
}

/// How a decoder of the view is doing.
#[derive(Clone, Debug)]
pub enum DecodeState {
    Running,
    /// Its outputs, in their order.
    Done(Vec<DerivedOutput>),
    /// It could not run. The message is a sentence for the user.
    Failed(String),
    /// Its program did not run, as the folder that names it is not
    /// trusted. The user was asked about it once `asked` is set.
    Blocked {
        asked: bool,
    },
}

impl DecodeState {
    pub fn output(&self, name: &str) -> Option<&DerivedOutput> {
        match self {
            DecodeState::Done(outputs) => outputs.iter().find(|o| o.name == name),
            _ => None,
        }
    }
}

/// A run of a decoder, for one load of the file.
struct Decode {
    state: DecodeState,
    /// Tells the run to give up.
    cancel: Arc<AtomicBool>,
    /// Tells this run from one that replaced it.
    generation: u64,
    _task: Option<Task<()>>,
}

impl Drop for Decode {
    fn drop(&mut self) {
        // The walk over the inputs runs on a background thread, which a
        // dropped task does not stop by itself.
        self.cancel.store(true, Ordering::Relaxed);
    }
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
    /// This value filter, boxed as few rows have one.
    Filter(Box<FilterSpec>),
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
    /// It did not run, as the folder that names it is not trusted. The
    /// user was asked about it once `asked` is set.
    Blocked { asked: bool },
    /// The program could not be started.
    Failed(String),
}

/// Stops a cursor search when dropped.
pub struct SeekStop(Arc<AtomicBool>);

impl Drop for SeekStop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// How long a cursor search runs before the status bar says so.
const SLOW_SEEK: Duration = Duration::from_millis(250);

/// A cursor search running off the UI thread.
struct Seeking {
    /// The search's flag, set to stop it.
    stop: Arc<AtomicBool>,
    /// Gives up the search when it goes, as when another takes its place.
    _stop: SeekStop,
    /// Whether it has run long enough to say so.
    slow: bool,
}

/// How a cursor search ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sought {
    /// The cursor moved to this time.
    Moved(Time),
    /// Nothing matched, or the search could not run. The message is a
    /// sentence for the user.
    Missing(String),
    /// A newer search or a reload took its place.
    Superseded,
}

/// A message of the control protocol as a sentence.
fn sentence(message: &str) -> String {
    let mut chars = message.chars();
    match chars.next() {
        Some(first) => format!("{}{}.", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

/// The edges of a one bit signal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Rising,
    Falling,
}

/// A value to look for in one row, as typed in the row's format.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValueSearch {
    pub row: RowId,
    pub text: String,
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
        Some((self.source.clone()?, self.format, self.shift))
    }

    /// The decoder this row shows an output of.
    pub fn decoder(&self) -> Option<&str> {
        match &self.source {
            Some(Source::Derived(o)) => Some(&o.decoder),
            _ => None,
        }
    }
}

/// A pass over a vector for its bit rows. Dropping it stops the pass.
struct BitTask {
    cancel: Arc<AtomicBool>,
    _task: Task<()>,
}

impl Drop for BitTask {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Envelopes depend on the signal, on how its values read and on the
/// row's time shift.
type EnvelopeKey = (Source, Format, i64);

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
    /// The variable of the file the row shows, `None` for groups, missing
    /// signals and rows of bits or decoders.
    pub fn var(&self) -> Option<VarId> {
        let s = self.as_signal()?;
        s.var.filter(|_| matches!(s.source, Some(Source::File(_))))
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

/// One thing to add: a group, a variable, or bit `i`, counted from the left,
/// of a vector. Each comes with its depth relative to where the adding
/// happens.
#[derive(Clone, Debug, PartialEq)]
pub enum OutlineItem {
    Group(SharedString),
    Var(VarId),
    Bit(VarId, u32),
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
    decoders: Vec<DecoderSpec>,
    /// The decoders that were the project's as the project file had them.
    /// They come back as the file has them now, so they keep following it.
    project_decoders: Vec<String>,
    /// Program decoders whose outputs get rows once they ran. Undone with
    /// the rest, so undoing an edit does not bring back rows removed before.
    outputs_pending: Vec<String>,
    /// Which load of the file the rows were resolved against.
    wave_gen: u64,
}

impl Weight for Snapshot {
    fn weight(&self) -> usize {
        self.rows.len() + self.markers.len() + self.maps.len() + self.filters.len() + self.decoders.len() + 1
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
    /// A view or the project file named programs, value filters or
    /// decoders, that may not run, as their folder is not trusted. See
    /// `Document::take_unasked`.
    ProgramsBlocked,
    /// The project file could not be read. The message says why.
    ProjectProblem { message: String },
    /// A decoder could not run. The message says which and why.
    DecoderProblem { message: String },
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
    /// For a view Weft remembered for the waveform: the folder whose trust
    /// its programs need, see [`ViewFile::programs_from`].
    programs_from: Option<PathBuf>,
    /// The GTKWave save file the view was imported from, where Save View
    /// suggests saving it.
    pub imported_from: Option<PathBuf>,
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
    /// Decoders in the view, in the order they were added. Rows show their
    /// outputs. One no row shows any more goes at the next frame.
    pub decoders: Vec<DecoderSpec>,
    /// The runs of the decoders rows show, for this load of the file.
    decodes: HashMap<DecoderSpec, Decode>,
    /// Set when the rows changed, so the decoders they need are worked out
    /// again on the next frame.
    decoders_stale: bool,
    next_decode: u64,
    /// The problem last reported for each decoder, so a reload does not
    /// report it again.
    decoder_problems: HashMap<String, String>,
    /// Program decoders whose outputs get rows once they ran: a program
    /// says what its outputs are only then.
    outputs_pending: HashSet<String>,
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
    /// The signals of bit rows by vector and bit, and the vectors being
    /// read for them.
    bits: HashMap<(SignalId, u32), Arc<DerivedSignal>>,
    bit_tasks: HashMap<SignalId, BitTask>,
    /// The signals of combined vectors, and the ones being built.
    combined: HashMap<CombinedBits, Arc<DerivedSignal>>,
    combined_tasks: HashMap<CombinedBits, BitTask>,
    _search_task: Option<Task<()>>,
    /// The cursor search running, if any.
    seeking: Option<Seeking>,
    /// The last value searched for, which Find Next and Find Previous
    /// look for again. Searching is navigation, so it is not part of undo.
    pub value_search: Option<ValueSearch>,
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
            programs_from: None,
            imported_from: None,
            maps: Vec::new(),
            map_store: HashMap::new(),
            map_watchers: HashMap::new(),
            filters: Vec::new(),
            filter_entries: HashMap::new(),
            project: None,
            project_watcher: None,
            project_problem: None,
            decoders: Vec::new(),
            decodes: HashMap::new(),
            decoders_stale: false,
            next_decode: 0,
            decoder_problems: HashMap::new(),
            outputs_pending: HashSet::new(),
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
            bits: HashMap::new(),
            bit_tasks: HashMap::new(),
            combined: HashMap::new(),
            combined_tasks: HashMap::new(),
            _search_task: None,
            seeking: None,
            value_search: None,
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

    /// [`Self::time_format`] in the unit of the ruler as the view is zoomed.
    pub fn view_time_format(&self) -> TimeFormat {
        self.time_format().at_zoom(self.viewport.ticks_per_px)
    }

    /// The signal's name with all of its scopes, as a tooltip shows it:
    /// `top.cpu.pc[31:0]`, `top.count[5]` for a bit and `top.count[7:4]` for
    /// a slice. `None` for a group.
    pub fn full_name(&self, row: &Row) -> Option<SharedString> {
        let s = row.as_signal()?;
        if let Some((name, _)) = weft_core::bit::split_combined(&s.path) {
            return Some(name.to_string().into());
        }
        if let (Some(_), Some(var)) = (weft_core::bit::split_path(&s.path), s.var) {
            // The vector's scopes, then the bit's own name.
            let h = &self.wave.hierarchy;
            return Some(match h.var(var).scope {
                Some(scope) => format!("{}.{}", h.scope_path(scope), row.name).into(),
                None => row.name.clone(),
            });
        }
        Some(s.path.clone().into())
    }

    /// For each row, the scopes to show in front of its name when another
    /// row in the same group, or at the top level, has the same name. Rows
    /// with an alias keep the name they were given.
    pub fn name_prefixes(&self) -> Vec<Option<SharedString>> {
        let mut prefixes = vec![None; self.rows.len()];
        // The group each depth is in, while walking down the outline.
        let mut groups: Vec<usize> = Vec::new();
        // Rows by their group and name, each with its index and its path.
        type Siblings<'a> = HashMap<(Option<usize>, &'a str), Vec<(usize, String)>>;
        let mut siblings: Siblings = HashMap::new();
        for (ix, row) in self.rows.iter().enumerate() {
            let depth = row.depth as usize;
            groups.truncate(depth);
            let parent = depth.checked_sub(1).and_then(|d| groups.get(d).copied());
            if row.is_group() {
                groups.push(ix);
                continue;
            }
            let Some(s) = row.as_signal().filter(|_| row.alias.is_none()) else {
                continue;
            };
            // A bit row is named after its vector, in the vector's scope.
            let (path, name) = match weft_core::bit::split_path(&s.path) {
                Some((_, vector)) => (vector, vector.rsplit('.').next().unwrap_or(vector)),
                None => (s.path.as_str(), row.name.as_ref()),
            };
            let Some(scope) = path.strip_suffix(name).and_then(|p| p.strip_suffix('.')) else {
                continue;
            };
            siblings
                .entry((parent, row.name.as_ref()))
                .or_default()
                .push((ix, format!("{scope}.{}", row.name)));
        }
        for rows in siblings.values().filter(|rows| rows.len() > 1) {
            let paths: Vec<&str> = rows.iter().map(|(_, p)| p.as_str()).collect();
            for ((ix, _), prefix) in rows.iter().zip(weft_core::model::distinct_prefixes(&paths)) {
                prefixes[*ix] = prefix.map(SharedString::from);
            }
        }
        prefixes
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

    /// The values the row shows, moved by its time shift.
    pub fn signal(&self, row: &Row) -> Option<Arc<dyn SignalData>> {
        self.row_data(row.as_signal()?)
    }

    fn row_data(&self, s: &SignalRow) -> Option<Arc<dyn SignalData>> {
        Some(shifted(self.source_data(s.source.as_ref()?)?, s.shift))
    }

    fn source_data(&self, source: &Source) -> Option<Arc<dyn SignalData>> {
        match source {
            Source::File(id) => self.wave.signal(*id),
            Source::Derived(o) => {
                let output = self.decode(&o.decoder)?.state.output(&o.output)?;
                Some(output.signal.clone() as Arc<dyn SignalData>)
            }
            Source::Bit(id, i) => Some(self.bits.get(&(*id, *i))?.clone() as Arc<dyn SignalData>),
            Source::Combined(bits) => Some(self.combined.get(bits)?.clone() as Arc<dyn SignalData>),
        }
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
        self.prune_bits();
        self.decoders_stale = true;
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
        let plain = items.iter().all(|(_, i)| !matches!(i, OutlineItem::Group(_)));
        let mut seen: HashSet<VarId> = if plain {
            self.rows.iter().filter_map(Row::var).collect()
        } else {
            HashSet::new()
        };
        // Bits come only on their own, never in a group, so the ones shown
        // already are always left out.
        let sources = self.rows.iter().filter_map(|r| r.as_signal()?.source.as_ref());
        let mut seen_bits: HashSet<(SignalId, u32)> = sources
            .filter_map(|s| match *s {
                Source::Bit(id, i) => Some((id, i)),
                _ => None,
            })
            .collect();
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
                OutlineItem::Bit(var, i) => {
                    let signal = self.wave.hierarchy.var(*var).signal;
                    if !seen_bits.insert((signal, *i)) {
                        continue;
                    }
                    let color = self.take_color();
                    self.make_bit_row(*var, *i, Format::new(self.default_radix), color, None)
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
                source: Some(Source::File(v.signal)),
                path: h.var_path(var),
                encoding: v.encoding,
                enum_map: v.enum_map.clone(),
                names_choice: NamesChoice::Auto,
                names: ResolvedNames::default(),
                format,
                height: 1,
                analog: None,
                shift: 0,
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

    /// Loads every shown signal that is not in memory yet, off the UI thread,
    /// and runs the decoders whose outputs rows show.
    fn load_signals(&mut self, cx: &mut Context<Self>) {
        self.sync_decoders(cx);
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
        let sources = self.rows.iter().filter_map(|r| r.as_signal()?.source.as_ref());
        sources.flat_map(|source| {
            let (one, bits) = match source {
                // A bit row reads its vector, a combined vector its bits.
                Source::File(id) | Source::Bit(id, _) => (Some(*id), &[][..]),
                Source::Combined(bits) => (None, &bits[..]),
                Source::Derived(_) => (None, &[][..]),
            };
            one.into_iter().chain(bits.iter().flatten().map(|&(id, _, _)| id))
        })
    }

    pub fn is_loading_signals(&self) -> bool {
        self.signal_ids().any(|s| !self.wave.is_loaded(s))
            || self
                .rows
                .iter()
                .any(|r| match r.as_signal().and_then(|s| s.source.as_ref()) {
                    Some(Source::Bit(id, i)) => !self.bits.contains_key(&(*id, *i)),
                    Some(Source::Combined(bits)) => !self.combined.contains_key(bits),
                    _ => false,
                })
    }

    /// The envelope of an analog row, once it is built.
    pub fn envelope(&self, s: &SignalRow) -> Option<Arc<Envelope>> {
        self.envelopes.get(&s.envelope_key()?).cloned()
    }

    /// Builds the envelopes that analog rows in view lack, and the signals
    /// of bit rows, off the UI thread. Rows out of view wait for their
    /// envelopes until they scroll in. Call it on every frame. It is cheap
    /// when there is nothing to build.
    pub fn build_envelopes(&mut self, cx: &mut Context<Self>) {
        if self.decoders_stale {
            self.sync_decoders(cx);
        }
        self.build_bits(cx);
        if self.row_height <= 0.0 {
            return;
        }
        let y0 = self.scroll_y / self.row_height;
        let y1 = (self.scroll_y + self.view_height) / self.row_height;
        self.request_envelopes(self.layout.visible(y0, y1), cx);
    }

    /// Starts building what every row needs to be drawn, not only the rows
    /// in view, and says whether all of it is there. A picture of the view
    /// calls it until it is.
    pub fn prepare_picture(&mut self, cx: &mut Context<Self>) -> bool {
        if self.decoders_stale {
            self.sync_decoders(cx);
        }
        self.build_bits(cx);
        self.request_envelopes(0..self.layout.lines().len(), cx);
        !self.is_loading_signals() && !self.is_decoding() && self.envelope_tasks.is_empty()
    }

    /// Builds the envelopes the analog rows of these layout lines lack.
    fn request_envelopes(&mut self, lines: std::ops::Range<usize>, cx: &mut Context<Self>) {
        let wanted: Vec<EnvelopeKey> = self.layout.lines()[lines]
            .iter()
            .filter_map(|l| self.rows[l.row].as_signal()?.envelope_key())
            .filter(|key| !self.envelopes.contains_key(key) && !self.envelope_tasks.contains_key(key))
            .collect();
        for key in wanted {
            // A signal still loading gets its envelope on a later frame.
            let Some(data) = self.source_data(&key.0) else {
                continue;
            };
            let data = shifted(data, key.2);
            let task_key = key.clone();
            let task = cx.spawn(async move |this, cx| {
                let format = task_key.1;
                let envelope = cx
                    .background_spawn(async move { Envelope::build(data.as_ref(), &format) })
                    .await;
                this.update(cx, |d, cx| {
                    let key = task_key;
                    d.envelope_tasks.remove(&key);
                    d.envelopes.insert(key, Arc::new(envelope));
                    cx.notify();
                })
                .ok();
            });
            self.envelope_tasks.insert(key, task);
        }
    }

    /// Works out the signals bit rows lack, off the UI thread, in one pass
    /// over each vector for all of its bits. A vector still loading gets
    /// them on a later call. It is cheap when there is nothing to build.
    fn build_bits(&mut self, cx: &mut Context<Self>) {
        let mut wanted: HashMap<SignalId, (u32, Vec<u32>)> = HashMap::new();
        for s in self.rows.iter().filter_map(Row::as_signal) {
            let Some(Source::Bit(id, i)) = s.source else {
                continue;
            };
            if self.bits.contains_key(&(id, i)) || self.bit_tasks.contains_key(&id) {
                continue;
            }
            let Some(width) = s.var.and_then(|v| self.wave.hierarchy.var(v).width()) else {
                continue;
            };
            let (_, bits) = wanted.entry(id).or_insert((width, Vec::new()));
            if !bits.contains(&i) {
                bits.push(i);
            }
        }
        for (id, (width, bits)) in wanted {
            let Some(data) = self.wave.signal(id) else {
                continue;
            };
            let cancel = Arc::new(AtomicBool::new(false));
            let stop = cancel.clone();
            let task = cx.spawn(async move |this, cx| {
                let wanted = bits.clone();
                let signals = cx
                    .background_spawn(async move { weft_core::bit::extract(data.as_ref(), width, &wanted, &stop) })
                    .await;
                this.update(cx, |d, cx| {
                    d.bit_tasks.remove(&id);
                    for (i, signal) in bits.into_iter().zip(signals.into_iter().flatten()) {
                        d.bits.insert((id, i), Arc::new(signal));
                    }
                    cx.notify();
                })
                .ok();
            });
            self.bit_tasks.insert(id, BitTask { cancel, _task: task });
        }
        self.build_combined(cx);
    }

    /// Works out the signals combined vectors lack, off the UI thread, once
    /// all of their bits are loaded.
    fn build_combined(&mut self, cx: &mut Context<Self>) {
        let mut wanted: Vec<CombinedBits> = Vec::new();
        for s in self.rows.iter().filter_map(Row::as_signal) {
            if let Some(Source::Combined(bits)) = &s.source
                && !self.combined.contains_key(bits)
                && !self.combined_tasks.contains_key(bits)
                && !wanted.contains(bits)
            {
                wanted.push(bits.clone());
            }
        }
        for bits in wanted {
            let data: Option<Vec<_>> = bits
                .iter()
                .map(|b| match *b {
                    Some((id, width, i)) => self.wave.signal(id).map(|d| Some((d, width, i))),
                    None => Some(None),
                })
                .collect();
            let Some(data) = data else {
                continue;
            };
            let cancel = Arc::new(AtomicBool::new(false));
            let stop = cancel.clone();
            let key = bits.clone();
            let task = cx.spawn(async move |this, cx| {
                let signal = cx
                    .background_spawn(async move {
                        let sources: Vec<weft_core::bit::BitSource> = data
                            .iter()
                            .map(|b| b.as_ref().map(|(d, width, i)| (d.as_ref(), *width, *i)))
                            .collect();
                        weft_core::bit::combine(&sources, &stop)
                    })
                    .await;
                this.update(cx, |d, cx| {
                    d.combined_tasks.remove(&key);
                    if let Some(signal) = signal {
                        d.combined.insert(key, Arc::new(signal));
                    }
                    cx.notify();
                })
                .ok();
            });
            self.combined_tasks.insert(bits, BitTask { cancel, _task: task });
        }
    }

    /// Drops the bit signals and combined vectors no row shows any more.
    fn prune_bits(&mut self) {
        if !self.combined.is_empty() || !self.combined_tasks.is_empty() {
            let used: HashSet<CombinedBits> = self
                .rows
                .iter()
                .filter_map(|r| match &r.as_signal()?.source {
                    Some(Source::Combined(bits)) => Some(bits.clone()),
                    _ => None,
                })
                .collect();
            self.combined.retain(|k, _| used.contains(k));
            self.combined_tasks.retain(|k, _| used.contains(k));
        }
        if self.bits.is_empty() && self.bit_tasks.is_empty() {
            return;
        }
        let used: HashSet<(SignalId, u32)> = self
            .rows
            .iter()
            .filter_map(|r| match r.as_signal()?.source {
                Some(Source::Bit(id, i)) => Some((id, i)),
                _ => None,
            })
            .collect();
        self.bits.retain(|k, _| used.contains(k));
        self.bit_tasks.retain(|id, _| used.iter().any(|(v, _)| v == id));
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
    /// The selection moves to the shown row above them with `above`, as
    /// Backspace does, or else to the one below, as Delete does. Without a
    /// row on that side it takes the one on the other.
    pub fn remove_selected(&mut self, above: bool) {
        self.undoable(|d| {
            let units = outline::units(&d.rows, |i| d.rows[i].selected);
            let Some(first) = units.first().map(|u| u.start) else {
                return;
            };
            d.remove_units(&units);
            // Keep a selection next to the removed rows, so the key can repeat.
            let lines = d.layout.lines();
            let before = lines.iter().map(|l| l.row).rfind(|&r| r < first);
            let after = lines.iter().map(|l| l.row).find(|&r| r >= first);
            let next = if above { before.or(after) } else { after.or(before) };
            if let Some(ix) = next {
                d.select_row(ix, SelectMode::Replace);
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

    /// The signal rows a time shift reaches: those an edit of `row` reaches,
    /// or the selected ones without a row.
    pub fn shift_targets(&self, row: Option<RowId>) -> Vec<RowId> {
        let hit = match row {
            Some(row) => self.targets(row, false),
            None => self.rows.iter().map(|r| r.selected).collect(),
        };
        self.rows
            .iter()
            .zip(hit)
            .filter(|(r, hit)| *hit && r.as_signal().is_some())
            .map(|(r, _)| r.id)
            .collect()
    }

    /// Sets the time shift of the signal rows `rows`, as one undo step.
    pub fn set_shift(&mut self, rows: &[RowId], shift: i64) {
        self.undoable(|d| {
            for r in d.rows.iter_mut().filter(|r| rows.contains(&r.id)) {
                if let Some(s) = r.as_signal_mut() {
                    s.shift = shift;
                }
            }
        });
    }

    /// A time shift as the name column shows it: `+10 ns` or `-2.5 us`.
    pub fn shift_text(&self, shift: i64) -> String {
        let sign = if shift < 0 { '-' } else { '+' };
        format!("{sign}{}", self.time_format().format(shift.unsigned_abs()))
    }

    /// Reads a time shift typed as `10ns`, `+10ns` or `-10ns`, or a tick
    /// count. `0` takes the shift away.
    pub fn shift_from_text(&self, text: &str) -> Result<i64, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("Type a time, like 10ns or -10ns.".into());
        }
        let (negative, rest) = match text.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, text.strip_prefix('+').unwrap_or(text)),
        };
        let tf = self.time_format();
        let ticks = TimeArg::Text(rest.trim().to_string())
            .resolve(&tf)
            .map_err(|e| sentence(&e))?;
        let ticks = i64::try_from(ticks).map_err(|_| format!("{} is too long a shift.", tf.format(ticks)))?;
        Ok(if negative { -ticks } else { ticks })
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

    // Bit rows -------------------------------------------------------------

    /// Whether `ix` is a vector of the file that bit rows can show.
    pub fn can_expand(&self, ix: usize) -> bool {
        self.rows[ix]
            .as_signal()
            .is_some_and(|s| matches!(s.source, Some(Source::File(_))) && s.width().is_some_and(|w| w > 1))
    }

    /// How many rows of bits of the vector at `ix` follow it, at its level.
    pub fn bit_rows_after(&self, ix: usize) -> usize {
        let Some(Some(Source::File(id))) = self.rows[ix].as_signal().map(|s| &s.source) else {
            return 0;
        };
        let depth = self.rows[ix].depth;
        self.rows[ix + 1..]
            .iter()
            .take_while(|r| {
                r.depth == depth
                    && matches!(r.as_signal().and_then(|s| s.source.as_ref()), Some(Source::Bit(v, _)) if v == id)
            })
            .count()
    }

    /// Shows each bit of the vectors `edit_rows` reaches in a row of its
    /// own after the vector, from the left bit on, as GTKWave's Expand
    /// does. A vector whose bits follow it already keeps them.
    pub fn expand_bits(&mut self, row: RowId) {
        self.undoable(|d| {
            let hit = d.targets(row, false);
            d.expand_where(&hit);
        });
    }

    /// Adds a row for the bits `text` names of the bus in row `row`, like
    /// `7:4` or `5`, by the bus's own indexes, right after the bus. It is a
    /// vector combined from those bits, as GTKWave's are, so saved views
    /// keep it. Returns the new row, or why there is none.
    pub fn add_slice(&mut self, row: RowId, text: &str, cx: &mut Context<Self>) -> Result<RowId, String> {
        let ix = self.index_of(row).ok_or("the row is gone")?;
        let bus = &self.rows[ix];
        let (Some(s), true) = (bus.as_signal(), self.can_expand(ix)) else {
            return Err(format!("{} is no bus of the file", bus.label()));
        };
        let var_id = s.var.ok_or("the bus is not in the file")?;
        let var = self.wave.hierarchy.var(var_id);
        let (from, to) = weft_core::bit::parse_slice(text).ok_or("give bits like 7:4, or one bit like 5")?;
        let bits = weft_core::bit::slice(var, from, to).ok_or_else(|| {
            let outside = if weft_core::bit::slice(var, from, from).is_none() {
                from
            } else {
                to
            };
            format!("{} has no bit {outside}", var.display_name())
        })?;
        let path = match bits[..] {
            [bit] => weft_core::bit::path(&s.path, bit),
            _ => {
                let scope = s.path.strip_suffix(&var.display_name()).unwrap_or("");
                let name = format!("{scope}{}[{from}:{to}]", var.name);
                let paths: Vec<String> = bits.iter().map(|&b| weft_core::bit::path(&s.path, b)).collect();
                let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
                weft_core::bit::combined_path(&name, &paths)
            }
        };
        let format = Format::new(s.format.radix);
        let (color, depth, shift) = (bus.color, bus.depth, s.shift);
        let id = self.undoable(|d| {
            let mut slice = d.row_for_path(&path, format, color, None, None);
            slice.depth = depth;
            if let Some(s) = slice.as_signal_mut() {
                s.shift = shift;
            }
            // After the bus and the bit rows that follow it.
            let at = ix + 1 + d.bit_rows_after(ix);
            let id = slice.id;
            for r in d.rows.iter_mut() {
                r.selected = false;
            }
            slice.selected = true;
            d.rows.insert(at, slice);
            d.anchor = Some(id);
            d.lead = None;
            id
        });
        self.load_signals(cx);
        cx.notify();
        Ok(id)
    }

    pub fn expand_selected_bits(&mut self) {
        self.undoable(|d| {
            let hit: Vec<bool> = d.rows.iter().map(|r| r.selected).collect();
            d.expand_where(&hit);
        });
    }

    fn expand_where(&mut self, hit: &[bool]) {
        let ids: Vec<RowId> = (0..self.rows.len())
            .filter(|&ix| hit[ix] && self.can_expand(ix) && self.bit_rows_after(ix) == 0)
            .map(|ix| self.rows[ix].id)
            .collect();
        for id in ids {
            let Some(ix) = self.index_of(id) else {
                continue;
            };
            let vector = self.rows[ix].clone();
            let Some(s) = vector.as_signal() else {
                continue;
            };
            let (Some(var), Some(width)) = (s.var, s.width()) else {
                continue;
            };
            let bits: Vec<Row> = (0..width)
                .map(|i| {
                    let mut row = self.make_bit_row(var, i, s.format, vector.color, None);
                    row.depth = vector.depth;
                    if let Some(bit) = row.as_signal_mut() {
                        bit.shift = s.shift;
                    }
                    row
                })
                .collect();
            self.rows.splice(ix + 1..ix + 1, bits);
        }
    }

    /// Takes away the bit rows of the vectors `edit_rows` reaches, and the
    /// bit rows next to those it reaches.
    pub fn collapse_bits(&mut self, row: RowId) {
        self.undoable(|d| {
            let hit = d.targets(row, false);
            d.collapse_where(&hit);
        });
    }

    pub fn collapse_selected_bits(&mut self) {
        self.undoable(|d| {
            let hit: Vec<bool> = d.rows.iter().map(|r| r.selected).collect();
            d.collapse_where(&hit);
        });
    }

    fn collapse_where(&mut self, hit: &[bool]) {
        let bit_of = |r: &Row| match r.as_signal()?.source {
            Some(Source::Bit(id, _)) => Some((id, r.depth)),
            _ => None,
        };
        let mut gone = vec![false; self.rows.len()];
        for ix in (0..self.rows.len()).filter(|&ix| hit[ix]) {
            let n = self.bit_rows_after(ix);
            gone[ix + 1..ix + 1 + n].fill(true);
            if let Some(bit) = bit_of(&self.rows[ix]) {
                let same = |j: &usize| bit_of(&self.rows[*j]) == Some(bit);
                let start = (0..ix).rev().take_while(same).last().unwrap_or(ix);
                let end = (ix..self.rows.len()).take_while(same).last().unwrap_or(ix);
                gone[start..=end].fill(true);
                // The vector stays selected in place of its bits.
                if let Some(v) = start.checked_sub(1).filter(|&v| self.bit_rows_after(v) > 0) {
                    self.rows[v].selected = true;
                }
            }
        }
        if !gone.contains(&true) {
            return;
        }
        let mut i = 0;
        self.rows.retain(|_| {
            i += 1;
            !gone[i - 1]
        });
        self.anchor = None;
        self.lead = None;
        self.scroll_y = self.scroll_y.min(self.max_scroll());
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

    /// Moves the cursor to the next or previous rising or falling edge of
    /// the selected one bit rows. With none of them selected, of every one
    /// bit row. The search runs off the UI thread.
    pub fn jump_level(&mut self, edge: Edge, forward: bool, cx: &mut Context<Self>) -> Task<Sought> {
        // A new search takes the place of the last, even one that cannot start.
        self.seeking = None;
        fn one_bit<'a>(rows: impl IntoIterator<Item = &'a Row>) -> Vec<&'a SignalRow> {
            rows.into_iter()
                .filter_map(Row::as_signal)
                .filter(|s| s.width() == Some(1))
                .collect()
        }
        let mut rows = one_bit(self.selected_signals());
        let all = rows.is_empty();
        if all {
            rows = one_bit(&self.rows);
        }
        if rows.is_empty() {
            let message = "Rising and falling edges are for one bit signals, and none is shown.";
            return Task::ready(Sought::Missing(message.into()));
        }
        let targets: Vec<_> = rows
            .iter()
            .filter_map(|s| {
                let invert = s.format.invert;
                let seek = match edge {
                    Edge::Rising => Seek::Rising { invert },
                    Edge::Falling => Seek::Falling { invert },
                };
                Some((self.row_data(s)?, seek))
            })
            .collect();
        if targets.is_empty() {
            return Task::ready(Sought::Missing("The signals are still loading.".into()));
        }
        let what = match edge {
            Edge::Rising => "rising",
            Edge::Falling => "falling",
        };
        let when = if forward { "later" } else { "earlier" };
        let of = match rows.len() {
            _ if all => "on any one bit signal",
            1 => "on this signal",
            _ => "on these signals",
        };
        self.seek(targets, forward, format!("No {when} {what} edge {of}."), cx)
    }

    /// The row value search looks in: the signal row last clicked, if it
    /// is selected, or else the first selected signal row.
    pub fn value_search_row(&self) -> Option<&Row> {
        if !self.rows.iter().any(|r| r.selected) {
            return None;
        }
        let anchor = self.anchor.and_then(|a| self.rows.iter().find(|r| r.id == a));
        anchor
            .filter(|r| r.selected && !r.is_group())
            .or_else(|| self.selected_signals().into_iter().next())
    }

    /// Whether a cursor search has run long enough that the status bar
    /// should say so.
    pub fn is_seeking_slowly(&self) -> bool {
        self.seeking.as_ref().is_some_and(|s| s.slow)
    }

    /// Stops the running cursor search. False when there was none.
    pub fn cancel_seek(&mut self) -> bool {
        self.seeking.take().is_some()
    }

    /// Stops the running cursor search when dropped, for a dialog to hold
    /// while it waits for the result.
    pub fn seek_stop(&self) -> Option<SeekStop> {
        self.seeking.as_ref().map(|s| SeekStop(s.stop.clone()))
    }

    /// The text `row` shows at the cursor, names included.
    pub fn text_at_cursor(&self, row: &Row) -> Option<String> {
        let s = row.as_signal()?;
        let signal = self.signal(row)?;
        let value = signal.value_at(self.cursor?)?;
        (!value.is_gap()).then(|| weft_core::format::format_value(&value, &s.format, &self.format_context(s)))
    }

    /// Reads a time typed for Go to Time: a marker's name, a time as
    /// `weft goto` reads it, or `+` or `-` and a time, from the cursor or
    /// else from the start. The error is a sentence for the user.
    pub fn time_from_text(&self, text: &str) -> Result<Time, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("Type a time, like 1.5us.".into());
        }
        if let Some(m) = self.markers.iter().find(|m| m.name.eq_ignore_ascii_case(text)) {
            return Ok(m.time);
        }
        let tf = self.time_format();
        let read = |s: &str| {
            TimeArg::Text(s.trim().to_string())
                .resolve(&tf)
                .map_err(|e| sentence(&e))
        };
        let from = self.cursor.unwrap_or(self.span().start);
        let t = if let Some(rest) = text.strip_prefix('+') {
            from.saturating_add(read(rest)?)
        } else if let Some(rest) = text.strip_prefix('-') {
            let back = read(rest)?;
            from.checked_sub(back)
                .ok_or_else(|| format!("{} back from {} is before time 0.", tf.format(back), tf.format(from)))?
        } else {
            read(text)?
        };
        match clamp_time(t, self.span(), &tf) {
            (_, Some(outside)) => Err(sentence(&outside)),
            (t, None) => Ok(t),
        }
    }

    /// Moves the cursor to the next or previous time the search's row
    /// starts to show its value. The search runs off the UI thread and is
    /// kept for [`Document::find_value_again`].
    pub fn find_value(&mut self, search: ValueSearch, forward: bool, cx: &mut Context<Self>) -> Task<Sought> {
        self.seeking = None;
        let Some(row) = self.rows.iter().find(|r| r.id == search.row) else {
            return Task::ready(Sought::Missing("The row searched in is gone.".into()));
        };
        let Some(s) = row.as_signal() else {
            return Task::ready(Sought::Missing("Groups have no values. Select a signal.".into()));
        };
        let query = match ValueQuery::new(
            &search.text,
            s.format,
            s.enum_map.clone(),
            s.names.0.clone(),
            Some(self.time_format()),
        ) {
            Ok(q) => q,
            Err(e) => return Task::ready(Sought::Missing(e)),
        };
        let label = row.label();
        let Some(data) = self.signal(row) else {
            return Task::ready(Sought::Missing(format!("{label} has no values yet.")));
        };
        let when = if forward { "later" } else { "earlier" };
        let missing = format!("No {when} time where {label} is {}.", query.text());
        self.value_search = Some(search);
        self.seek(vec![(data, Seek::Value(Box::new(query)))], forward, missing, cx)
    }

    /// Repeats the last value search, forward or back. `None` when there
    /// was none, or its row is gone.
    pub fn find_value_again(&mut self, forward: bool, cx: &mut Context<Self>) -> Option<Task<Sought>> {
        let search = self.value_search.clone()?;
        if !self.rows.iter().any(|r| r.id == search.row) {
            return None;
        }
        Some(self.find_value(search, forward, cx))
    }

    /// Searches each signal from the cursor and moves the cursor to the
    /// nearest match. A search started later takes the place of this one.
    fn seek(
        &mut self,
        targets: Vec<(Arc<dyn SignalData>, Seek)>,
        forward: bool,
        missing: String,
        cx: &mut Context<Self>,
    ) -> Task<Sought> {
        let span = self.span();
        let cursor = self.cursor;
        let cancel = Arc::new(AtomicBool::new(false));
        // Replacing the last one tells it to stop.
        self.seeking = Some(Seeking {
            stop: cancel.clone(),
            _stop: SeekStop(cancel.clone()),
            slow: false,
        });
        let wave = self.wave.clone();
        let flag = cancel.clone();
        let mine = cancel.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLOW_SEEK).await;
            this.update(cx, |d, cx| {
                if let Some(s) = &mut d.seeking
                    && Arc::ptr_eq(&s.stop, &mine)
                {
                    s.slow = true;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move {
                    let mut best: Option<Time> = None;
                    for (signal, seek) in &targets {
                        let s = signal.as_ref();
                        let hit = match cursor {
                            Some(t) => find(s, seek, t, forward, &flag)?,
                            // Without a cursor, from the start or the end,
                            // which may be a match of its own.
                            None if forward => match find(s, seek, span.start.saturating_add(1), false, &flag)? {
                                Some(t) if t == span.start => Some(t),
                                _ => find(s, seek, span.start, true, &flag)?,
                            },
                            None => find(s, seek, span.end.saturating_add(1), false, &flag)?,
                        };
                        best = match (best, hit) {
                            (Some(b), Some(h)) => Some(if forward { b.min(h) } else { b.max(h) }),
                            (b, h) => b.or(h),
                        };
                    }
                    Ok::<_, Cancelled>(best)
                })
                .await;
            this.update(cx, |d, cx| {
                let stopped = cancel.load(Ordering::Relaxed);
                if d.seeking.as_ref().is_some_and(|s| Arc::ptr_eq(&s.stop, &cancel)) {
                    d.seeking = None;
                    cx.notify();
                }
                // Stopped, or a newer search took its place, or the file was
                // loaded again, or the cursor moved on in the meantime.
                if stopped || !Arc::ptr_eq(&d.wave, &wave) || d.cursor != cursor {
                    return Sought::Superseded;
                }
                match found {
                    Ok(Some(t)) => {
                        d.move_cursor_to(t);
                        cx.notify();
                        Sought::Moved(t)
                    }
                    Ok(None) => Sought::Missing(missing),
                    Err(Cancelled) => Sought::Superseded,
                }
            })
            .unwrap_or(Sought::Superseded)
        })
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
        self.remove_markers(&[id]);
    }

    /// Removes the markers in one step, so one undo brings them back.
    pub fn remove_markers(&mut self, ids: &[u32]) {
        self.undoable(|d| d.markers.retain(|m| !ids.contains(&m.id)));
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
        let shown = self.shown_decoders();
        for d in self.decoders.iter().filter(|d| shown.contains(d.name.as_str())) {
            if self.follows_project(d) {
                v.project_decoders.push(d.name.clone());
            } else {
                v.decoders.push(d.clone());
            }
        }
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
                        entry.shift = s.shift;
                        entry.set_format(&s.format);
                        match &s.names_choice {
                            NamesChoice::Auto => {}
                            NamesChoice::Off => entry.map_off = true,
                            NamesChoice::File(p) => entry.map = Some(p.clone()),
                            NamesChoice::Filter(f) => entry.filter = Some((**f).clone()),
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

    /// The view to remember for the waveform. It notes the folder its
    /// programs came from when that is not the waveform's, so they need
    /// the same trust when it comes back.
    pub fn view_to_remember(&self) -> ViewFile {
        let mut view = self.to_view_file();
        if self.view_path.is_some() || self.programs_from.is_some() {
            let folder = self.view_folder();
            view.programs_from = Some(std::path::absolute(&folder).unwrap_or(folder));
        }
        view.waveform = Some(self.path.clone());
        view
    }

    /// Applies a view Weft remembered for the waveform, see
    /// [`Self::view_to_remember`].
    pub fn apply_remembered_view(&mut self, view: &ViewFile, cx: &mut Context<Self>) {
        self.programs_from = view.programs_from.clone();
        self.imported_from = None;
        self.apply_view(view, cx);
    }

    /// Applies the view saved at `path`. The path is set first, as the
    /// programs the view names may run only when its folder is trusted.
    pub fn open_view(&mut self, view: &ViewFile, path: PathBuf, cx: &mut Context<Self>) {
        self.imported_from = None;
        self.view_path = Some(path);
        self.apply_view(view, cx);
    }

    /// Applies a view imported from the GTKWave save file at `path`, see
    /// [`weft_core::gtkw`]. Its times are in GTKWave's units until here. The
    /// programs it names need the trust of the save file's folder. It is not
    /// the view's file, so saving the view asks for a new one. Returns a
    /// warning when signals of the view are not in the waveform.
    pub fn import_view(&mut self, mut view: ViewFile, path: &Path, cx: &mut Context<Self>) -> Option<String> {
        weft_core::gtkw::fit_timescale(&mut view, self.wave.timescale());
        let folder = match path.parent() {
            Some(dir) if !dir.as_os_str().is_empty() => dir.to_path_buf(),
            _ => PathBuf::from("."),
        };
        self.view_path = None;
        self.programs_from = Some(std::path::absolute(&folder).unwrap_or(folder));
        self.imported_from = Some(path.to_path_buf());
        self.apply_view(&view, cx);
        let (mut all, mut missing) = (HashSet::new(), Vec::new());
        for s in self.rows.iter().filter_map(Row::as_signal) {
            // A combined vector lacks the bits the file does not have.
            let (paths, lacking): (Vec<&str>, Vec<bool>) = match weft_core::bit::split_combined(&s.path) {
                Some((_, bits)) => match &s.source {
                    Some(Source::Combined(found)) => bits.into_iter().zip(found.iter().map(Option::is_none)).unzip(),
                    _ => bits.into_iter().map(|b| (b, s.source.is_none())).unzip(),
                },
                None => (vec![s.path.as_str()], vec![s.source.is_none()]),
            };
            for (path, lacking) in paths.into_iter().zip(lacking) {
                if all.insert(path) && lacking {
                    missing.push(path.to_string());
                }
            }
        }
        weft_core::gtkw::missing_warning(&self.file_name(), &missing, all.len())
    }

    pub fn apply_view(&mut self, view: &ViewFile, cx: &mut Context<Self>) {
        self.rows.clear();
        self.collapsed.clear();
        // Rows of derived signals look their decoders up.
        self.decoders = view.decoders.clone();
        let named = view
            .project_decoders
            .iter()
            .filter_map(|n| self.project.as_ref()?.decoder(n));
        let named: Vec<DecoderSpec> = named.filter(|p| self.decoder(&p.name).is_none()).cloned().collect();
        self.decoders.extend(named);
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
                let mut row = self.row_for_path(&entry.path, format, color, alias.clone(), None);
                if let Some(s) = row.as_signal_mut() {
                    s.height = entry.height.unwrap_or(1).clamp(1, MAX_UNITS);
                    s.analog = entry.analog;
                    s.shift = entry.shift;
                    s.names_choice = match (&entry.map, &entry.filter, &entry.project_filter) {
                        _ if entry.map_off => NamesChoice::Off,
                        (_, Some(f), _) => NamesChoice::Filter(Box::new(f.clone())),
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
        let last = |p: &str| p.rsplit('.').next().unwrap_or(p).to_string();
        let name = match (weft_core::bit::split_path(&path), weft_core::bit::split_combined(&path)) {
            (Some((i, vector)), _) => weft_core::bit::path(&last(vector), i),
            (_, Some((name, _))) => last(name),
            _ => last(&path),
        };
        Row {
            id: self.next_id(),
            name: name.into(),
            alias,
            color,
            depth: 0,
            selected: false,
            kind: RowKind::Signal(SignalRow {
                var: None,
                source: None,
                path,
                encoding: Encoding::Bits(1),
                enum_map: None,
                names_choice: NamesChoice::Auto,
                names: ResolvedNames::default(),
                format,
                height: 1,
                analog: None,
                shift: 0,
            }),
        }
    }

    /// A row for the signal at `path`: one of the file, an output of one of
    /// the view's decoders, or a missing one. `encoding` is what the row
    /// showed before, kept for a derived row whose decoder cannot run now.
    fn row_for_path(
        &mut self,
        path: &str,
        format: Format,
        color: u8,
        alias: Option<SharedString>,
        encoding: Option<Encoding>,
    ) -> Row {
        if let Some((decoder, output)) = derive::split_path(path)
            && let Some(spec) = self.decoder(decoder)
        {
            // The output's kind, `Some(None)` for one the decoder lacks and
            // `None` while that is not known. A program says once it ran.
            let known: Option<Option<Encoding>> = if spec.is_program() {
                match self.decode_state(decoder) {
                    Some(state @ DecodeState::Done(_)) => Some(state.output(output).map(|o| o.encoding)),
                    _ => None,
                }
            } else {
                derive::bind(spec, &self.wave.hierarchy)
                    .ok()
                    .map(|b| b.output(output).map(|o| o.encoding))
            };
            let mut row = self.missing_row(path.to_string(), format, color, alias);
            // An output the decoder lacks is missing, as a signal the file lost is.
            if known == Some(None) {
                return row;
            }
            let known = known.flatten();
            if let Some(s) = row.as_signal_mut() {
                s.source = Some(Source::Derived(Arc::new(Output {
                    decoder: decoder.to_string(),
                    output: output.to_string(),
                })));
                s.encoding = known.or(encoding).unwrap_or(Encoding::Bits(1));
            }
            return row;
        }
        if let Some((i, vector)) = weft_core::bit::split_path(path) {
            let var = self.wave.hierarchy.resolve_path(vector);
            return match var.map(|v| self.wave.hierarchy.var(v).encoding) {
                Some(Encoding::Bits(w)) if i < w && w > 1 => self.make_bit_row(var.unwrap(), i, format, color, alias),
                _ => self.missing_row(path.to_string(), format, color, alias),
            };
        }
        if let Some((name, bits)) = weft_core::bit::split_combined(path) {
            let found: CombinedBits = bits.iter().map(|b| self.find_bit(b)).collect();
            // All bits of a vector of the file, in its order, are that vector.
            let whole = weft_core::bit::whole_vector(&bits).and_then(|p| self.wave.hierarchy.resolve_path(&p));
            if let Some(var) = whole {
                let v = self.wave.hierarchy.var(var);
                let w = found.len() as u32;
                if v.width() == Some(w) && (0..w).all(|k| found[k as usize] == Some((v.signal, w, k))) {
                    return self.make_row(var, format, color, alias);
                }
            }
            if found.iter().any(Option::is_some) {
                let mut row = self.missing_row(path.to_string(), format, color, alias);
                row.name = name.rsplit('.').next().unwrap_or(name).to_string().into();
                if let Some(s) = row.as_signal_mut() {
                    s.encoding = Encoding::Bits(found.len() as u32);
                    s.source = Some(Source::Combined(found));
                }
                return row;
            }
            // A dump without the bits may have the vector they came from,
            // as GTKWave finds it.
            return match weft_core::bit::whole_vector(&bits).and_then(|p| self.wave.hierarchy.resolve_path(&p)) {
                Some(var) => self.make_row(var, format, color, alias),
                None => self.missing_row(path.to_string(), format, color, alias),
            };
        }
        let Some(var) = self.wave.hierarchy.resolve_path(path) else {
            return self.missing_row(path.to_string(), format, color, alias);
        };
        // One bit of a bus the file holds as a vector, as a bit row.
        let h = &self.wave.hierarchy;
        if h.var_path(var) != path
            && let Some(i) = weft_core::bit::bit_of(h.var(var), path)
        {
            return self.make_bit_row(var, i, format, color, alias);
        }
        self.make_row(var, format, color, alias)
    }

    /// A bit of a combined vector by its path, a one bit signal or a bit of
    /// a vector, as `(signal, width, i)`.
    fn find_bit(&self, path: &str) -> Option<(SignalId, u32, u32)> {
        let h = &self.wave.hierarchy;
        let (i, vector) = weft_core::bit::split_path(path).unzip();
        let v = h.var(h.resolve_path(vector.unwrap_or(path))?);
        match (v.encoding, i) {
            (Encoding::Bits(1), None) => Some((v.signal, 1, 0)),
            (Encoding::Bits(w), None) => Some((v.signal, w, weft_core::bit::bit_of(v, path)?)),
            (Encoding::Bits(w), Some(i)) if i < w => Some((v.signal, w, i)),
            _ => None,
        }
    }

    /// A row for bit `i`, counted from the left, of the vector `var`.
    fn make_bit_row(&mut self, var: VarId, i: u32, format: Format, color: u8, alias: Option<SharedString>) -> Row {
        let mut row = self.make_row(var, format, color, alias);
        let v = self.wave.hierarchy.var(var);
        row.name = weft_core::bit::name(v, i).into();
        if let Some(s) = row.as_signal_mut() {
            s.source = Some(Source::Bit(v.signal, i));
            s.path = weft_core::bit::path(&s.path, i);
            s.encoding = Encoding::Bits(1);
            s.enum_map = None;
        }
        row
    }

    /// Swaps in a fresh load of the file, keeping rows, markers and zoom.
    pub fn replace_wave(&mut self, wave: Arc<Waveform>, cx: &mut Context<Self>) {
        self.wave = wave;
        self.wave_gen += 1;
        self.envelopes.clear();
        self.envelope_tasks.clear();
        self.bits.clear();
        self.bit_tasks.clear();
        self.combined.clear();
        self.combined_tasks.clear();
        // Decoders run again on the new data, as `load_signals` starts them.
        self.decodes.clear();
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
        // A search of the old data has nothing to say about the new.
        self.seeking = None;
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
    /// to load, stopped or waits for its folder to be trusted.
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
                "Restricted mode: {} runs once you trust the folder. See File > Folder Trust.",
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
    /// when it is in already. In a folder the user does not trust it joins
    /// the view without running, and the user is asked. `then` runs in the
    /// same undo step once the filter is in, for example to point rows at
    /// it. When it returns false, a filter that was not in the view before
    /// stays out. A failed start also goes out as
    /// `DocumentEvent::FilterProblem`.
    pub fn load_filter(
        &mut self,
        spec: FilterSpec,
        then: impl FnOnce(&mut Self, &mut Context<Self>) -> bool + 'static,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        if !self.trusts(&self.filter_folder(&spec), cx) {
            self.undoable(|d| {
                let added = !d.filters.contains(&spec);
                if added {
                    d.filters.push(spec.clone());
                }
                if !then(d, cx) && added {
                    d.filters.retain(|f| *f != spec);
                }
            });
            self.sync_filters(cx);
            cx.notify();
            return Task::ready(Ok(()));
        }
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
                    && matches!(&s.names_choice, NamesChoice::Filter(f) if **f == *spec)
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
                    && matches!(&s.names_choice, NamesChoice::Filter(f) if **f == *old)
                {
                    s.names_choice = NamesChoice::Filter(Box::new(new.clone()));
                }
            }
        });
        self.sync_filters(cx);
        cx.notify();
    }

    pub fn filter_state(&self, spec: &FilterSpec) -> Option<&FilterState> {
        self.filter_entries.get(spec).map(|e| &e.state)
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
                        NamesChoice::Filter(f) => **f == *spec,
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
                out.push((**spec).clone());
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
    /// changed. One in an untrusted folder stays blocked. A problem it
    /// runs into is reported even when it is the one reported before.
    pub fn restart_filter(&mut self, spec: &FilterSpec, cx: &mut Context<Self>) {
        if let Some(entry) = self.filter_entries.get_mut(spec) {
            entry.reported = None;
        }
        self.start_over(spec, cx);
    }

    /// Starts a filter again, unless its folder is not trusted.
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
            cx.emit(DocumentEvent::ProgramsBlocked);
        }
        self.resolve_names();
    }

    /// Gives filters new to `filter_entries` an entry, and starts those
    /// that may run. Returns whether one waits to be allowed.
    fn take_in_filters(&mut self, specs: &[FilterSpec], cx: &mut Context<Self>) -> bool {
        let mut blocked = false;
        for spec in specs {
            let allowed = self.trusts(&self.filter_folder(spec), cx);
            let state = if allowed {
                FilterState::Starting
            } else {
                blocked = true;
                FilterState::Blocked { asked: false }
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
        // Decoders the view has as the project had them follow its edits.
        // One the project no longer has stays as it was.
        let following: Vec<usize> = (0..self.decoders.len())
            .filter(|&i| self.follows_project(&self.decoders[i]))
            .collect();
        self.project = project;
        for i in following {
            if let Some(spec) = self.project.as_ref().and_then(|p| p.decoder(&self.decoders[i].name)) {
                self.decoders[i] = spec.clone();
            }
        }
        self.sync_maps(cx);
        self.sync_filters(cx);
        self.sync_decoders(cx);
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

/// A decoder of the project file, as the decoder list shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectDecoder {
    pub spec: DecoderSpec,
    /// Why it cannot decode this file, such as an input it lacks.
    pub misfit: Option<SharedString>,
    /// The view has a decoder of its name.
    pub in_view: bool,
}

/// A program a view or the project file named that did not run, as its
/// folder is not trusted.
#[derive(Clone, Debug, PartialEq)]
pub struct Untrusted {
    /// "Value filter" or "Decoder".
    pub what: &'static str,
    pub name: String,
    pub program: FilterSpec,
    /// The folder of the file that names it, which its paths are written
    /// relative to.
    pub folder: PathBuf,
    /// The folder to trust for it: the project's when that holds `folder`.
    pub root: PathBuf,
}

impl Document {
    // Trust --------------------------------------------------------------

    /// The folder of the view's file, whose trust lets the programs it
    /// names run. A view Weft keeps itself goes with the waveform's folder.
    pub fn view_folder(&self) -> PathBuf {
        if let (None, Some(folder)) = (&self.view_path, &self.programs_from) {
            return folder.clone();
        }
        let file = self.view_path.as_deref().unwrap_or(&self.path);
        match file.parent() {
            Some(dir) if !dir.as_os_str().is_empty() => dir.to_path_buf(),
            _ => PathBuf::from("."),
        }
    }

    fn project_folder(&self) -> Option<PathBuf> {
        Some(self.project.as_ref()?.path.parent()?.to_path_buf())
    }

    /// The folder of the file that names filter `spec`.
    fn filter_folder(&self, spec: &FilterSpec) -> PathBuf {
        match self.project_folder() {
            Some(folder) if self.is_project_filter(spec) => folder,
            _ => self.view_folder(),
        }
    }

    /// The folder of the file that names decoder `spec`: the project's for
    /// one added from it as it is there, else the view's.
    fn decoder_folder(&self, spec: &DecoderSpec) -> PathBuf {
        match self.project_folder() {
            Some(folder) if self.follows_project(spec) => folder,
            _ => self.view_folder(),
        }
    }

    /// Whether `spec` is the project's decoder of its name as the project
    /// file has it, so the view follows the file's edits of it.
    pub fn follows_project(&self, spec: &DecoderSpec) -> bool {
        self.project.as_ref().and_then(|p| p.decoder(&spec.name)) == Some(spec)
    }

    /// The folder the user trusts for programs from `folder`: the project's
    /// when it holds `folder`, as a project is what one works in.
    pub fn trust_root(&self, folder: &Path) -> PathBuf {
        use crate::settings::real_folder;
        match self.project_folder() {
            Some(project) if real_folder(folder).starts_with(real_folder(&project)) => project,
            _ => folder.to_path_buf(),
        }
    }

    /// The folders the document's programs come from, project first, which
    /// the user may trust or stop trusting.
    pub fn trust_roots(&self) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = self.project_folder().into_iter().collect();
        let view = self.trust_root(&self.view_folder());
        if !out.contains(&view) {
            out.push(view);
        }
        out
    }

    /// Whether programs that files in `folder` name may run.
    fn trusts(&self, folder: &Path, cx: &Context<Self>) -> bool {
        cx.try_global::<Store>().is_some_and(|s| s.state.trusts(folder))
    }

    /// The programs that did not run for want of trust: value filters,
    /// then decoders by name.
    pub fn untrusted(&self) -> Vec<Untrusted> {
        let mut out = Vec::new();
        for spec in self.wanted_filters() {
            if let Some(FilterState::Blocked { .. }) = self.filter_state(&spec) {
                let folder = self.filter_folder(&spec);
                out.push(Untrusted {
                    what: "Value filter",
                    name: spec.name(),
                    root: self.trust_root(&folder),
                    program: spec,
                    folder,
                });
            }
        }
        let mut decoders: Vec<&DecoderSpec> = self
            .decodes
            .iter()
            .filter(|(_, d)| matches!(d.state, DecodeState::Blocked { .. }))
            .map(|(spec, _)| spec)
            .collect();
        decoders.sort_by(|a, b| a.name.cmp(&b.name));
        for spec in decoders {
            let Some(program) = &spec.program else {
                continue;
            };
            let folder = self.decoder_folder(spec);
            out.push(Untrusted {
                what: "Decoder",
                name: spec.name.clone(),
                program: program.clone(),
                root: self.trust_root(&folder),
                folder,
            });
        }
        out
    }

    /// Whether a program did not run for want of trust.
    pub fn is_restricted(&self) -> bool {
        self.filter_entries
            .values()
            .any(|e| matches!(e.state, FilterState::Blocked { .. }))
            || self
                .decodes
                .values()
                .any(|d| matches!(d.state, DecodeState::Blocked { .. }))
    }

    /// Whether a blocked program is new since the user was last asked, and
    /// counts every blocked one as asked from now on, so the question comes
    /// once for what a view or a file brings.
    pub fn take_unasked(&mut self) -> bool {
        let mut new = false;
        let filters = self.filter_entries.values_mut().map(|e| &mut e.state);
        for state in filters {
            if let FilterState::Blocked { asked } = state {
                new |= !*asked;
                *asked = true;
            }
        }
        for decode in self.decodes.values_mut() {
            if let DecodeState::Blocked { asked } = &mut decode.state {
                new |= !*asked;
                *asked = true;
            }
        }
        new
    }

    /// Runs the blocked programs that may run now, as the user trusted
    /// their folder.
    pub fn run_trusted(&mut self, cx: &mut Context<Self>) {
        let filters: Vec<FilterSpec> = self
            .filter_entries
            .iter()
            .filter(|(_, e)| matches!(e.state, FilterState::Blocked { .. }))
            .map(|(spec, _)| spec.clone())
            .filter(|spec| self.trusts(&self.filter_folder(spec), cx))
            .collect();
        for spec in &filters {
            self.start_filter(spec, cx);
        }
        let decoders: Vec<DecoderSpec> = self
            .decodes
            .iter()
            .filter(|(_, d)| matches!(d.state, DecodeState::Blocked { .. }))
            .map(|(spec, _)| spec.clone())
            .filter(|spec| spec.program.is_none() || self.trusts(&self.decoder_folder(spec), cx))
            .collect();
        for spec in decoders {
            self.start_decode(spec, cx);
        }
        cx.notify();
    }

    /// Stops the programs that may not run any more, as the user stopped
    /// trusting their folder. They show as not run, as at the next open.
    pub fn restrict(&mut self, cx: &mut Context<Self>) {
        let filters: Vec<FilterSpec> = self
            .filter_entries
            .iter()
            .filter(|(_, e)| !matches!(e.state, FilterState::Blocked { .. }))
            .map(|(spec, _)| spec.clone())
            .filter(|spec| !self.trusts(&self.filter_folder(spec), cx))
            .collect();
        for spec in &filters {
            if let Some(entry) = self.filter_entries.get_mut(spec) {
                if let FilterState::Running(f) = &entry.state {
                    f.stop();
                }
                entry.state = FilterState::Blocked { asked: true };
                entry._events = None;
                // A start under way finds itself overtaken.
                entry.generation += 1;
            }
        }
        let decoders: Vec<DecoderSpec> = self
            .decodes
            .iter()
            .filter(|(_, d)| !matches!(d.state, DecodeState::Blocked { .. }))
            .map(|(spec, _)| spec.clone())
            .filter(|spec| spec.program.is_some() && !self.trusts(&self.decoder_folder(spec), cx))
            .collect();
        for spec in decoders {
            if let Some(old) = self.decodes.insert(spec, Decode::blocked(true)) {
                old.cancel.store(true, Ordering::Relaxed);
            }
        }
        if !filters.is_empty() {
            self.sync_filters(cx);
        }
        cx.notify();
    }
}

impl Document {
    // Decoders -----------------------------------------------------------

    pub fn decoder(&self, name: &str) -> Option<&DecoderSpec> {
        self.decoders.iter().find(|d| d.name == name)
    }

    /// The decoders of the project file, in its order, each with why it
    /// does not fit this file and whether the view has one of its name.
    pub fn project_decoders(&self) -> Vec<ProjectDecoder> {
        self.project
            .iter()
            .flat_map(|p| &p.decoders)
            .map(|spec| ProjectDecoder {
                misfit: derive::bind(spec, &self.wave.hierarchy)
                    .err()
                    .map(|e| SharedString::from(format!("{e:#}"))),
                in_view: self.decoder(&spec.name).is_some(),
                spec: spec.clone(),
            })
            .collect()
    }

    fn decode(&self, name: &str) -> Option<&Decode> {
        self.decodes.get(self.decoder(name)?)
    }

    /// How the decoder of this name is doing, once a row shows it.
    pub fn decode_state(&self, name: &str) -> Option<&DecodeState> {
        self.decode(name).map(|d| &d.state)
    }

    /// Whether a decoder that rows show is still running.
    pub fn is_decoding(&self) -> bool {
        self.decodes.values().any(|d| matches!(d.state, DecodeState::Running))
    }

    /// The names of the decoders rows show, and of programs that get rows
    /// once they ran.
    fn shown_decoders(&self) -> HashSet<&str> {
        let mut shown: HashSet<&str> = self
            .rows
            .iter()
            .filter_map(|r| r.as_signal()?.decoder())
            .chain(self.outputs_pending.iter().map(String::as_str))
            .collect();
        // A program's group without rows waits for its outputs too, as in a
        // view saved before the program first ran, or after an undo.
        let groups: HashSet<&str> = self
            .rows
            .iter()
            .filter(|r| r.is_group())
            .map(|r| r.name.as_ref())
            .collect();
        let waiting: Vec<&str> = self
            .decoders
            .iter()
            .filter(|d| d.is_program() && groups.contains(d.name.as_str()) && !shown.contains(d.name.as_str()))
            .map(|d| d.name.as_str())
            .collect();
        shown.extend(waiting);
        shown
    }

    /// Whether the program decoder `name` has no row that shows one of its
    /// outputs, so they come once it ran.
    fn awaits_outputs(&self, name: &str) -> bool {
        self.decoder(name).is_some_and(DecoderSpec::is_program)
            && !self
                .rows
                .iter()
                .any(|r| r.as_signal().and_then(|s| s.decoder()) == Some(name))
    }

    /// Drops the decoders no row shows any more, so their names are free
    /// again. An undo brings them back with their rows.
    pub fn prune_decoders(&mut self) {
        let shown: HashSet<String> = self.shown_decoders().into_iter().map(str::to_string).collect();
        self.decoders.retain(|d| shown.contains(&d.name));
    }

    /// The decoder a command asks for. A kind that is neither built in nor a
    /// program names a decoder of the project file, whose inputs and params
    /// the asked ones go over. An empty name gets a free one.
    pub fn decoder_from(&self, asked: DecoderSpec) -> std::result::Result<DecoderSpec, String> {
        let mut spec = if asked.is_program() || derive::kind(&asked.kind).is_some() {
            asked
        } else {
            let kinds: Vec<&str> = derive::kinds().iter().map(|k| k.key()).collect();
            let Some(preset) = self.project.as_ref().and_then(|p| p.decoder(&asked.kind)) else {
                let project = match &self.project {
                    Some(p) => format!("a decoder of {}", p.path.display()),
                    None => format!(
                        "a decoder of a {}, which this file has none of",
                        weft_core::project::FILE_NAME
                    ),
                };
                return Err(format!(
                    "{} is neither a kind of decoder ({}, program) nor {project}",
                    asked.kind,
                    kinds.join(", ")
                ));
            };
            let mut spec = preset.clone();
            if !asked.name.is_empty() {
                spec.name = asked.name;
            }
            spec.inputs.extend(asked.inputs);
            spec.params.extend(asked.params);
            spec
        };
        if spec.name.is_empty() {
            spec.name = self.free_decoder_name(&spec.kind);
        }
        Ok(spec)
    }

    /// The program decoder whose group `row` is, while the program has not
    /// brought its rows yet.
    pub fn pending_decoder<'a>(&'a self, row: &'a Row) -> Option<&'a str> {
        let name = row.name.as_ref();
        (row.is_group() && (self.outputs_pending.contains(name) || self.awaits_outputs(name))).then_some(name)
    }

    /// `kind` and the lowest number no decoder of the view has yet, as in
    /// `handshake2`.
    pub fn free_decoder_name(&self, kind: &str) -> String {
        (1..)
            .map(|n| format!("{kind}{n}"))
            .find(|n| self.decoder(n).is_none())
            .expect("a free name")
    }

    /// Adds a decoder with a row for each of its outputs, in a group named
    /// after it, which ends up selected. The group goes at `at`, or else
    /// right after the last row of its inputs, or at the end. A program's
    /// rows come once it ran. One undo step. Fails without a change when the
    /// decoder does not fit the file or its name is taken.
    pub fn add_decoder(&mut self, spec: DecoderSpec, at: Option<Slot>, cx: &mut Context<Self>) -> Result<()> {
        let bound = derive::bind(&spec, &self.wave.hierarchy)?;
        self.prune_decoders();
        if self.decoder(&spec.name).is_some() {
            anyhow::bail!("the view has a decoder named {} already", spec.name);
        }
        let slot = at.unwrap_or_else(|| self.slot_after_inputs(&bound));
        self.undoable(|d| {
            let name = spec.name.clone();
            if spec.is_program() {
                d.outputs_pending.insert(name.clone());
            }
            d.decoders.push(spec);
            let color = d.take_color();
            let mut header = d.group_row(name.clone().into(), color);
            header.selected = true;
            header.depth = slot.depth;
            let mut rows = vec![header];
            for o in &bound.outputs {
                let path = derive::path(&name, o.name);
                let mut row = d.row_for_path(&path, Format::new(d.default_radix), color, None, None);
                row.depth = (slot.depth + 1).min(outline::MAX_DEPTH);
                rows.push(row);
            }
            for r in d.rows.iter_mut() {
                r.selected = false;
            }
            d.anchor = Some(rows[0].id);
            d.lead = None;
            let at = slot.at.min(d.rows.len());
            d.rows.splice(at..at, rows);
            d.relayout();
            d.reveal_row(at);
        });
        self.load_signals(cx);
        cx.notify();
        Ok(())
    }

    /// The decoder's own group: the one around its first row, or for a
    /// program without rows yet, the one of its name.
    fn decoder_group(&self, name: &str) -> Option<usize> {
        let first = self
            .rows
            .iter()
            .position(|r| r.as_signal().and_then(|s| s.decoder()) == Some(name));
        match first {
            Some(i) => self.rows[..i]
                .iter()
                .rposition(|r| r.is_group() && r.name.as_ref() == name && r.depth < self.rows[i].depth),
            None => self.rows.iter().position(|r| r.is_group() && r.name.as_ref() == name),
        }
    }

    /// The decoder whose own group the row at `ix` is, see `decoder_group`.
    pub fn group_decoder(&self, ix: usize) -> Option<&str> {
        let row = self.rows.get(ix).filter(|r| r.is_group())?;
        let spec = self.decoder(&row.name)?;
        (self.decoder_group(&spec.name) == Some(ix)).then_some(spec.name.as_str())
    }

    /// Selects the group of the decoder named `name` and scrolls to it,
    /// unfolding it and the groups around it. Its first row when it has no
    /// group.
    pub fn reveal_decoder(&mut self, name: &str) {
        let ix = self.decoder_group(name).or_else(|| {
            self.rows
                .iter()
                .position(|r| r.as_signal().and_then(|s| s.decoder()) == Some(name))
        });
        let Some(ix) = ix else {
            return;
        };
        let own = self.rows[ix].id;
        self.collapsed.remove(&own);
        let mut depth = self.rows[ix].depth;
        for g in (0..ix).rev() {
            if self.rows[g].depth < depth {
                depth = self.rows[g].depth;
                let id = self.rows[g].id;
                self.collapsed.remove(&id);
            }
        }
        self.relayout();
        self.select_row(ix, SelectMode::Replace);
        self.reveal_row(ix);
    }

    /// Right after the last row that shows one of a decoder's inputs and
    /// the decoded rows that follow it, at its depth, so the decoded rows
    /// sit under the bus they decode. The end of the rows when none is
    /// shown.
    fn slot_after_inputs(&self, bound: &derive::Bound) -> Slot {
        let last = self.rows.iter().rposition(|r| {
            r.as_signal()
                .is_some_and(|s| bound.inputs.iter().any(|(_, _, _, path)| *path == s.path))
        });
        let Some(mut i) = last else {
            return Slot {
                at: self.rows.len(),
                depth: 0,
            };
        };
        // Not inside a folded group, where it would not show: after the
        // outermost one instead.
        let mut depth = self.rows[i].depth;
        for g in (0..i).rev() {
            if self.rows[g].depth < depth {
                depth = self.rows[g].depth;
                if self.is_folded(g) {
                    i = g;
                }
            }
        }
        // Past the decoders already under the same signals, so each keeps
        // its rows together and the newest comes last.
        let depth = self.rows[i].depth;
        let mut at = outline::subtree_end(&self.rows, i);
        while let Some(r) = self.rows.get(at).filter(|r| r.depth >= depth) {
            let decoded = match r.as_signal() {
                Some(s) => s.decoder().is_some(),
                None => r.is_group() && self.decoder(&r.name).is_some(),
            };
            if !decoded {
                break;
            }
            at = outline::subtree_end(&self.rows, at);
        }
        Slot { at, depth }
    }

    /// Puts `spec` in the place of the decoder named `old`. Its rows follow
    /// a new name and take the new outputs' kinds, and outputs no row showed
    /// get rows after the decoder's last one, a program's once it ran. One
    /// undo step. Fails without a
    /// change when the decoder does not fit the file or the new name is taken.
    pub fn replace_decoder(&mut self, old: &str, spec: DecoderSpec, cx: &mut Context<Self>) -> Result<()> {
        let bound = derive::bind(&spec, &self.wave.hierarchy)?;
        if spec.name != old && self.decoder(&spec.name).is_some() {
            anyhow::bail!("the view has a decoder named {} already", spec.name);
        }
        let Some(ix) = self.decoders.iter().position(|d| d.name == old) else {
            anyhow::bail!("the view has no decoder named {old}");
        };
        self.undoable(|d| {
            let name = spec.name.clone();
            let group = d.decoder_group(old);
            d.outputs_pending.remove(old);
            if spec.is_program() {
                d.outputs_pending.insert(name.clone());
            }
            d.decoders[ix] = spec;
            let mut shown = HashSet::new();
            let mut last = None;
            for i in 0..d.rows.len() {
                let Some(output) = d.rows[i]
                    .as_signal()
                    .and_then(|s| derive::split_path(&s.path))
                    .filter(|(decoder, _)| *decoder == old)
                    .map(|(_, output)| output.to_string())
                else {
                    continue;
                };
                let r = d.rows[i].clone();
                d.rows[i] = d.rebuild_row(&r, &derive::path(&name, &output));
                shown.insert(output);
                last = Some(i);
            }
            if name != old
                && let Some(g) = group
            {
                d.rows[g].name = name.clone().into();
            }
            let Some(last) = last else {
                return;
            };
            let (depth, color) = (d.rows[last].depth, d.rows[last].color);
            let mut added = Vec::new();
            for o in bound.outputs.iter().filter(|o| !shown.contains(o.name)) {
                let path = derive::path(&name, o.name);
                let mut row = d.row_for_path(&path, Format::new(d.default_radix), color, None, None);
                row.depth = depth;
                added.push(row);
            }
            d.rows.splice(last + 1..last + 1, added);
        });
        self.load_signals(cx);
        cx.notify();
        Ok(())
    }

    /// Runs the decoders that rows show and have no run for this load of the
    /// file, and stops the runs of the others.
    fn sync_decoders(&mut self, cx: &mut Context<Self>) {
        self.decoders_stale = false;
        // Only programs wait for their outputs, also after an undo put a
        // built-in decoder back in the place of one.
        let programs: HashSet<&str> = self
            .decoders
            .iter()
            .filter(|d| d.is_program())
            .map(|d| d.name.as_str())
            .collect();
        let pending = std::mem::take(&mut self.outputs_pending);
        self.outputs_pending = pending.into_iter().filter(|n| programs.contains(n.as_str())).collect();
        self.prune_decoders();
        let shown: HashSet<String> = self.shown_decoders().into_iter().map(str::to_string).collect();
        let wanted: Vec<DecoderSpec> = self
            .decoders
            .iter()
            .filter(|d| shown.contains(&d.name))
            .cloned()
            .collect();
        self.decodes.retain(|spec, _| wanted.contains(spec));
        let mut started = false;
        let mut blocked = false;
        for spec in wanted {
            if self.decodes.contains_key(&spec) {
                continue;
            }
            started = true;
            // A program runs where it may, as a value filter does.
            if spec.program.is_some() && !self.trusts(&self.decoder_folder(&spec), cx) {
                blocked = true;
                self.decodes.insert(spec, Decode::blocked(false));
                continue;
            }
            self.start_decode(spec, cx);
        }
        if blocked {
            cx.emit(DocumentEvent::ProgramsBlocked);
        }
        if started {
            cx.notify();
        }
    }

    /// Drops the envelopes of a decoder's outputs and stops building them, as
    /// they come from a run that is over. A build still under way would put
    /// the old run's trace back after the new run is in.
    fn drop_envelopes(&mut self, decoder: &str) {
        let stale = |(source, _, _): &EnvelopeKey| matches!(source, Source::Derived(o) if o.decoder == decoder);
        self.envelopes.retain(|k, _| !stale(k));
        self.envelope_tasks.retain(|k, _| !stale(k));
    }

    fn start_decode(&mut self, spec: DecoderSpec, cx: &mut Context<Self>) {
        self.drop_envelopes(&spec.name);
        self.next_decode += 1;
        let generation = self.next_decode;
        let cancel = Arc::new(AtomicBool::new(false));
        let (wave, run_spec, run_cancel) = (self.wave.clone(), spec.clone(), cancel.clone());
        let path = self.path.clone();
        let key = spec.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = if run_spec.is_program() {
                // A thread of its own, as a program may take as long as it
                // likes and would hold one of the few background threads
                // that loads and signal fetches need.
                let (tx, rx) = futures::channel::oneshot::channel();
                let thread = std::thread::Builder::new()
                    .name(format!("decoder {}", run_spec.name))
                    .spawn(move || tx.send(derive::run(&run_spec, &wave, Some(&path), &run_cancel)));
                match thread {
                    Ok(_) => rx
                        .await
                        .unwrap_or_else(|_| Err(anyhow!("the decoder's thread stopped"))),
                    Err(e) => Err(anyhow!("no thread for the program: {e}")),
                }
            } else {
                cx.background_spawn(async move { derive::run(&run_spec, &wave, Some(&path), &run_cancel) })
                    .await
            };
            this.update(cx, |d, cx| d.finish_decode(&key, generation, result, cx))
                .ok();
        });
        self.decodes.insert(
            spec,
            Decode {
                state: DecodeState::Running,
                cancel,
                generation,
                _task: Some(task),
            },
        );
    }

    fn finish_decode(
        &mut self,
        spec: &DecoderSpec,
        generation: u64,
        result: Result<Vec<DerivedOutput>>,
        cx: &mut Context<Self>,
    ) {
        // A run that was replaced or stopped has nothing to say.
        let Some(decode) = self.decodes.get_mut(spec).filter(|d| d.generation == generation) else {
            return;
        };
        if decode.cancel.load(Ordering::Relaxed) {
            return;
        }
        match result {
            Ok(outputs) => {
                decode.state = DecodeState::Done(outputs);
                self.decoder_problems.remove(&spec.name);
                if spec.is_program() {
                    self.program_ran(&spec.name, cx);
                }
            }
            Err(e) => {
                // The state keeps the bare reason, the toast says which decoder.
                decode.state = DecodeState::Failed(format!("{e:#}"));
                let message = format!("Decoder {}: {e:#}.", spec.name);
                // A reload that runs a broken decoder again says nothing new.
                if self.decoder_problems.get(&spec.name) != Some(&message) {
                    self.decoder_problems.insert(spec.name.clone(), message.clone());
                    cx.emit(DocumentEvent::DecoderProblem { message });
                }
            }
        }
        // Envelopes of these outputs were built from an earlier run.
        self.drop_envelopes(&spec.name);
        cx.notify();
    }

    /// A program decoder ran, so its outputs are known now. Its rows take
    /// their kinds, and if it was just added or changed, outputs no row
    /// shows get rows: after the decoder's last row, else in its group,
    /// else at the end.
    fn program_ran(&mut self, name: &str, cx: &mut Context<Self>) {
        for i in 0..self.rows.len() {
            if self.rows[i].as_signal().and_then(|s| s.decoder()) == Some(name) {
                let r = self.rows[i].clone();
                let path = r.as_signal().map(|s| s.path.clone()).unwrap_or_default();
                self.rows[i] = self.rebuild_row(&r, &path);
            }
        }
        // Rows come for a program just added or changed, or one with no
        // rows at all yet.
        let asked = self.outputs_pending.remove(name);
        if !asked && !self.awaits_outputs(name) {
            return;
        }
        let Some(DecodeState::Done(outputs)) = self.decode_state(name) else {
            return;
        };
        let names: Vec<String> = outputs.iter().map(|o| o.name.clone()).collect();
        let shows = |r: &Row, output: &str| {
            r.as_signal()
                .and_then(|s| derive::split_path(&s.path))
                .is_some_and(|(d, o)| d == name && o == output)
        };
        let missing: Vec<String> = names
            .into_iter()
            .filter(|o| !self.rows.iter().any(|r| shows(r, o)))
            .collect();
        if missing.is_empty() {
            return;
        }
        let last = self
            .rows
            .iter()
            .rposition(|r| r.as_signal().and_then(|s| s.decoder()) == Some(name));
        let group = self.rows.iter().position(|r| r.is_group() && r.name.as_ref() == name);
        let (at, depth, color) = match (last, group) {
            (Some(i), _) => (i + 1, self.rows[i].depth, self.rows[i].color),
            (None, Some(i)) => (i + 1, self.rows[i].depth + 1, self.rows[i].color),
            (None, None) => (self.rows.len(), 0, self.take_color()),
        };
        let radix = self.default_radix;
        let added: Vec<Row> = missing
            .iter()
            .map(|o| {
                let mut row = self.row_for_path(&derive::path(name, o), Format::new(radix), color, None, None);
                row.depth = depth;
                row
            })
            .collect();
        self.rows.splice(at..at, added);
        self.relayout();
        self.load_signals(cx);
    }
}

impl Decode {
    /// A decoder whose program may not run yet.
    fn blocked(asked: bool) -> Self {
        Self {
            state: DecodeState::Blocked { asked },
            cancel: Arc::new(AtomicBool::new(false)),
            generation: 0,
            _task: None,
        }
    }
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
            decoders: self.decoders.clone(),
            project_decoders: self
                .decoders
                .iter()
                .filter(|d| self.follows_project(d))
                .map(|d| d.name.clone())
                .collect(),
            outputs_pending: {
                let mut names: Vec<String> = self.outputs_pending.iter().cloned().collect();
                names.sort();
                names
            },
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
        self.decoders = s.decoders;
        self.outputs_pending = s.outputs_pending.into_iter().collect();
        for d in &mut self.decoders {
            let current = self.project.as_ref().and_then(|p| p.decoder(&d.name));
            if let Some(spec) = current.filter(|_| s.project_decoders.contains(&d.name)) {
                *d = spec.clone();
            }
        }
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
            .map(|r| match r.as_signal() {
                Some(s) => {
                    let path = s.path.clone();
                    self.rebuild_row(&r, &path)
                }
                None => r,
            })
            .collect()
    }

    /// Signal row `r` made again for the signal at `path`, keeping what the
    /// user set on it.
    fn rebuild_row(&mut self, r: &Row, path: &str) -> Row {
        let s = r.as_signal().expect("a signal row");
        let mut row = self.row_for_path(path, s.format, r.color, r.alias.clone(), Some(s.encoding));
        if let Some(new) = row.as_signal_mut() {
            new.height = s.height;
            new.analog = s.analog;
            new.shift = s.shift;
            new.names_choice = s.names_choice.clone();
        }
        row.id = r.id;
        row.depth = r.depth;
        row.selected = r.selected;
        row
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
    use super::{
        DecodeState, Document, DocumentEvent, Edge, FilterState, NamesChoice, RowId, SelectMode, Slot, Sought, Source,
        ValueSearch,
    };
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
    fn a_bus_slices_into_a_row_of_its_bits(cx: &mut TestAppContext) {
        let (doc, _) = open(cx);
        doc.update(cx, |d, cx| {
            let h = &d.wave.hierarchy;
            let (count, clk) = (
                h.resolve_path("top.count[7:0]").unwrap(),
                h.resolve_path("top.clk").unwrap(),
            );
            d.add_vars(&[count, clk], None, cx);
            let (bus, one) = (d.rows[0].id, d.rows[1].id);

            assert_eq!(d.add_slice(bus, "9:4", cx), Err("count[7:0] has no bit 9".into()));
            assert_eq!(d.add_slice(bus, "4:-1", cx), Err("count[7:0] has no bit -1".into()));
            assert!(d.add_slice(bus, "7-4", cx).is_err());
            assert!(d.add_slice(one, "0", cx).is_err(), "a single bit is no bus");
            assert_eq!(d.rows.len(), 2);

            let slice = d.add_slice(bus, "7:4", cx).unwrap();
            assert_eq!(d.rows[1].id, slice);
            assert_eq!(d.rows[1].name.as_ref(), "count[7:4]");
            assert!(d.rows[1].selected && !d.rows[0].selected);
            let path = &d.rows[1].as_signal().unwrap().path;
            assert_eq!(
                path,
                "#{top.count[7:4]} (0)top.count[7:0] (1)top.count[7:0] (2)top.count[7:0] (3)top.count[7:0]"
            );
            // One bit is a bit row, after the slice, which follows the bus.
            d.add_slice(bus, "[5]", cx).unwrap();
            assert_eq!(d.rows[1].as_signal().unwrap().path, "(2)top.count[7:0]");
            assert_eq!(d.rows[2].id, slice);
            // The tooltip names each with its scopes.
            let full: Vec<Option<gpui_kit::SharedString>> = d.rows.iter().map(|r| d.full_name(r)).collect();
            let full: Vec<Option<&str>> = full.iter().map(|n| n.as_deref()).collect();
            assert_eq!(
                full,
                [
                    Some("top.count[7:0]"),
                    Some("top.count[5]"),
                    Some("top.count[7:4]"),
                    Some("top.clk")
                ]
            );
            assert!(d.undo(cx));
            assert_eq!(d.rows.len(), 3);

            // A saved view keeps the slice.
            let view = d.to_view_file();
            d.apply_view(&view, cx);
            assert_eq!(d.rows[1].name.as_ref(), "count[7:4]");
            assert!(matches!(
                d.rows[1].as_signal().unwrap().source,
                Some(Source::Combined(_))
            ));
            d.build_envelopes(cx);
        });
        for _ in 0..2 {
            cx.run_until_parked();
            doc.update(cx, |d, cx| d.build_envelopes(cx));
        }
        cx.run_until_parked();
        doc.update(cx, |d, _| {
            let s = d.signal(&d.rows[1]).expect("built");
            let text = |k: usize| match s.value(k) {
                weft_core::Value::Bits(b) => (0..b.width()).rev().map(|i| b.bit(i).to_char()).collect::<String>(),
                _ => unreachable!(),
            };
            // The upper half of 00, a5 and ff.
            let changes: Vec<(u64, String)> = (0..s.change_count()).map(|k| (s.time_at(k), text(k))).collect();
            let expect = [(0, "0000"), (10, "1010"), (20, "1111")];
            assert_eq!(changes, expect.map(|(t, v)| (t, v.to_string())));
        });
    }

    #[gpui_kit::test]
    fn a_vector_expands_into_bit_rows_that_last(cx: &mut TestAppContext) {
        let (doc, _) = open(cx);
        doc.update(cx, |d, cx| {
            let count = d.wave.hierarchy.resolve_path("top.count[7:0]").unwrap();
            d.add_vars(&[count], None, cx);
            d.rows[0].selected = true;
            d.expand_selected_bits();
            let names: Vec<&str> = d.rows.iter().map(|r| r.name.as_ref()).collect();
            assert_eq!(names[..3], ["count[7:0]", "count[7]", "count[6]"]);
            assert_eq!(names.len(), 9);
            assert_eq!(d.rows[8].name.as_ref(), "count[0]");
            assert_eq!(d.rows[1].as_signal().unwrap().path, "(0)top.count[7:0]");
            assert_eq!(d.bit_rows_after(0), 8);
            // Again, a vector keeps the bits it has.
            d.expand_selected_bits();
            assert_eq!(d.rows.len(), 9);
            // The vector is still loading, so the bits wait for a later frame.
            d.build_envelopes(cx);
            assert!(d.is_loading_signals());
        });
        cx.run_until_parked();
        doc.update(cx, |d, cx| d.build_envelopes(cx));
        cx.run_until_parked();
        doc.update(cx, |d, cx| {
            let levels = |d: &Document, ix: usize| -> Vec<(u64, char)> {
                let s = d.signal(&d.rows[ix]).expect("built");
                (0..s.change_count())
                    .map(|k| (s.time_at(k), s.value(k).as_logic().unwrap().to_char()))
                    .collect()
            };
            // 0, then 1 and a5 at 10, where the last counts, then ff at 20.
            assert_eq!(levels(d, 1), [(0, '0'), (10, '1')], "count[7]");
            assert_eq!(levels(d, 2), [(0, '0'), (20, '1')], "count[6]");
            assert!(!d.is_loading_signals());

            // A view keeps them, and one for another vector shows it missing.
            let mut view = d.to_view_file();
            view.signals[8].path = "(9)top.count[7:0]".into();
            d.apply_view(&view, cx);
            assert_eq!(d.rows[1].name.as_ref(), "count[7]");
            assert_eq!(d.rows[8].as_signal().unwrap().source, None);
            assert_eq!(d.rows[8].name.as_ref(), "(9)count[7:0]");

            // Collapsing on a bit row takes them all away and selects the vector.
            d.rows[3].selected = true;
            d.collapse_selected_bits();
            assert_eq!(d.rows.len(), 2, "the missing one stays");
            assert!(d.rows[0].selected);
            assert!(d.undo(cx));
            assert_eq!(d.rows.len(), 9);
        });
    }

    /// Rows that name array elements, as Weft writes them and as GTKWave does.
    #[gpui_kit::test]
    fn array_elements_are_rows_of_their_own(cx: &mut TestAppContext) {
        let text = "\
Soc.core.regs.[5]
Soc.core.regs[6][31:0]
Soc.core.regs[7]
Soc.core.regs.[8][3]
Soc.core.regs[9][0]
Soc.core.regs[32]
";
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("crates/weft-core/tests/data/regs.vcd");
        let wave = Arc::new(Waveform::open(&path, &OpenOptions::default(), &Progress::new()).unwrap());
        let doc = cx.new(|cx| Document::new("regs.vcd".into(), wave, Radix::Hex, cx));
        doc.update(cx, |d, cx| {
            let view = weft_core::gtkw::parse(text).view;
            let missing = d.import_view(view, Path::new("regs.gtkw"), cx);
            assert_eq!(missing.as_deref(), Some("Not in regs.vcd: Soc.core.regs[32]."));
            let paths: Vec<&str> = d.rows.iter().map(|r| r.as_signal().unwrap().path.as_str()).collect();
            assert_eq!(
                paths,
                [
                    "Soc.core.regs.[5][31:0]",
                    "Soc.core.regs.[6][31:0]",
                    "Soc.core.regs.[7][31:0]",
                    "(28)Soc.core.regs.[8][31:0]",
                    "(31)Soc.core.regs.[9][31:0]",
                    "Soc.core.regs[32]",
                ]
            );
        });
    }

    #[gpui_kit::test]
    fn bits_combine_into_a_vector(cx: &mut TestAppContext) {
        let text = "\
@22
#{mix} top.clk (0)top.count[7:0] top.gone top.bus[0]
#{top.bus[3:0]} top.bus[3] top.bus[2] top.bus[1] top.bus[0]
#{top.lost} top.nope top.never
top.bus[1]
";
        let (doc, _) = open(cx);
        doc.update(cx, |d, cx| {
            let view = weft_core::gtkw::parse(text).view;
            let missing = d.import_view(view, Path::new("top.gtkw"), cx);
            assert_eq!(
                missing.as_deref(),
                Some("Not in basic.vcd: top.gone, top.nope and top.never."),
                "the bits the file lacks"
            );
            let names: Vec<&str> = d.rows.iter().map(|r| r.name.as_ref()).collect();
            assert_eq!(names, ["mix", "bus[3:0]", "lost", "bus[1]"]);
            assert!(matches!(
                d.rows[0].as_signal().unwrap().source,
                Some(Source::Combined(_))
            ));
            // The file has the vector of the bits, which GTKWave would show.
            assert_eq!(d.rows[1].as_signal().unwrap().path, "top.bus[3:0]");
            assert_eq!(d.rows[2].as_signal().unwrap().source, None);
            // One bit of a vector by its index, as a gate level dump names it.
            assert_eq!(d.rows[3].as_signal().unwrap().path, "(2)top.bus[3:0]");
            d.build_envelopes(cx);
        });
        for _ in 0..2 {
            cx.run_until_parked();
            doc.update(cx, |d, cx| d.build_envelopes(cx));
        }
        cx.run_until_parked();
        doc.update(cx, |d, cx| {
            let s = d.signal(&d.rows[0]).expect("built");
            let text = |k: usize| match s.value(k) {
                weft_core::Value::Bits(b) => (0..b.width()).rev().map(|i| b.bit(i).to_char()).collect::<String>(),
                _ => unreachable!(),
            };
            let changes: Vec<(u64, String)> = (0..s.change_count()).map(|k| (s.time_at(k), text(k))).collect();
            let expect = [(0, "00xx"), (5, "10xx"), (10, "01xz"), (15, "11x1"), (20, "01x1")];
            assert_eq!(changes, expect.map(|(t, v)| (t, v.to_string())));
            assert!(!d.is_loading_signals());
            // A reload finds the bits again by the row's path.
            let wave = load();
            d.replace_wave(wave, cx);
            assert!(matches!(
                d.rows[0].as_signal().unwrap().source,
                Some(Source::Combined(_))
            ));
            assert!(d.signal(&d.rows[0]).is_none(), "built again for the new file");
        });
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
            d.remove_selected(false);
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
    fn backspace_selects_the_row_above_and_delete_the_row_below(cx: &mut TestAppContext) {
        let (doc, vars) = open(cx);
        doc.update(cx, |d, cx| {
            d.add_vars(&vars[..4], None, cx);
            let rows = |d: &Document| d.rows.iter().map(|r| r.id).collect::<Vec<_>>();
            let selected = |d: &Document| d.rows.iter().filter(|r| r.selected).map(|r| r.id).collect::<Vec<_>>();
            let ids = rows(d);

            d.select_row(1, SelectMode::Replace);
            d.remove_selected(true);
            assert_eq!(rows(d), [ids[0], ids[2], ids[3]]);
            assert_eq!(selected(d), [ids[0]]);

            d.select_row(1, SelectMode::Replace);
            d.remove_selected(false);
            assert_eq!(rows(d), [ids[0], ids[3]]);
            assert_eq!(selected(d), [ids[3]]);

            // At either end the selection takes the only side there is.
            d.select_row(1, SelectMode::Replace);
            d.remove_selected(false);
            assert_eq!(selected(d), [ids[0]]);
            assert!(d.undo(cx));
            d.select_row(0, SelectMode::Replace);
            d.remove_selected(true);
            assert_eq!(selected(d), [ids[3]]);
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
    fn same_named_rows_show_their_scopes(cx: &mut TestAppContext) {
        let (doc, _) = open(cx);
        doc.update(cx, |d, cx| {
            let h = &d.wave.hierarchy;
            let vars = ["top.clk", "top.cpu.clk", "top.count[7:0]"].map(|p| h.resolve_path(p).unwrap());
            d.add_vars(&vars, None, cx);
            let shown = |d: &Document| -> Vec<Option<String>> {
                d.name_prefixes()
                    .into_iter()
                    .map(|p| p.map(|p| p.to_string()))
                    .collect()
            };
            assert_eq!(shown(d), [Some("top.".into()), Some("cpu.".into()), None]);

            // In a group of its own, the cpu clock has no twin beside it.
            select(d, &[1]);
            d.group_selected();
            assert_eq!(outline(d), ["clk", "[Group 1]", "  clk", "count[7:0]"]);
            assert_eq!(shown(d), vec![None; 4]);
            assert!(d.undo(cx));

            // A row the user named keeps that name, and its twin needs no scope.
            d.rows[0].alias = Some("sys clock".into());
            assert_eq!(shown(d), [None, None, None]);
        });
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
            d.remove_selected(false);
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
                assert_eq!(s.source, Some(Source::File(wave.hierarchy.var(var).signal)));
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

    /// Runs a cursor search to its end.
    fn sought(
        cx: &mut TestAppContext,
        doc: &Entity<Document>,
        f: impl FnOnce(&mut Document, &mut gpui_kit::Context<Document>) -> gpui_kit::Task<Sought>,
    ) -> Sought {
        let task = doc.update(cx, f);
        cx.run_until_parked();
        futures::executor::block_on(task)
    }

    fn edge(cx: &mut TestAppContext, doc: &Entity<Document>, edge: Edge, forward: bool) -> Sought {
        sought(cx, doc, |d, cx| d.jump_level(edge, forward, cx))
    }

    fn value(cx: &mut TestAppContext, doc: &Entity<Document>, row: RowId, text: &str, forward: bool) -> Sought {
        let search = ValueSearch { row, text: text.into() };
        sought(cx, doc, |d, cx| d.find_value(search, forward, cx))
    }

    fn again(cx: &mut TestAppContext, doc: &Entity<Document>, forward: bool) -> Sought {
        sought(cx, doc, |d, cx| d.find_value_again(forward, cx).unwrap())
    }

    #[gpui_kit::test]
    fn rising_and_falling_edges_of_one_bit_rows(cx: &mut TestAppContext) {
        let (doc, vars) = open(cx);
        // clk, which rises at 5 and 15 and falls at 10 and 20, and count[7:0].
        doc.update(cx, |d, cx| d.add_vars(&vars[..2], None, cx));
        cx.run_until_parked();
        // The added rows are selected, and of them the one bit ones count.
        // Without a cursor, the search starts at the start.
        assert_eq!(edge(cx, &doc, Edge::Rising, true), Sought::Moved(5));
        assert_eq!(edge(cx, &doc, Edge::Rising, true), Sought::Moved(15));
        assert_eq!(
            edge(cx, &doc, Edge::Rising, true),
            Sought::Missing("No later rising edge on this signal.".into())
        );
        assert_eq!(doc.read_with(cx, |d, _| d.cursor), Some(15), "it stays");
        assert_eq!(edge(cx, &doc, Edge::Falling, false), Sought::Moved(10));
        assert_eq!(edge(cx, &doc, Edge::Falling, true), Sought::Moved(20));
        // A selected bus has no edges, so every one bit row counts.
        doc.update(cx, |d, _| d.select_row(1, SelectMode::Replace));
        assert_eq!(edge(cx, &doc, Edge::Rising, false), Sought::Moved(15));
        assert_eq!(edge(cx, &doc, Edge::Rising, false), Sought::Moved(5));
        assert_eq!(
            edge(cx, &doc, Edge::Rising, false),
            Sought::Missing("No earlier rising edge on any one bit signal.".into())
        );
        // An inverted clock rises where the signal falls.
        let clk = doc.read_with(cx, |d, _| d.rows[0].id);
        doc.update(cx, |d, _| {
            d.edit_signals(clk, |s| s.format.invert = true);
            d.select_row(0, SelectMode::Replace);
            d.move_cursor_to(20);
        });
        assert_eq!(edge(cx, &doc, Edge::Rising, false), Sought::Moved(10));
    }

    #[gpui_kit::test]
    fn value_search_follows_the_rows_format(cx: &mut TestAppContext) {
        let (doc, vars) = open(cx);
        // count[7:0]: 0 from 0, a5 from 10 after a 1 in the same step, ff from 20.
        doc.update(cx, |d, cx| d.add_vars(&vars[1..2], None, cx));
        cx.run_until_parked();
        let row = doc.update(cx, |d, _| {
            d.select_row(0, SelectMode::Replace);
            d.value_search_row().unwrap().id
        });
        assert_eq!(value(cx, &doc, row, "A5", true), Sought::Moved(10));
        // The 1 never shows: the a5 at the same time replaces it.
        assert_eq!(
            value(cx, &doc, row, "1", true),
            Sought::Missing("No later time where count[7:0] is 1.".into())
        );
        assert_eq!(value(cx, &doc, row, "ff", true), Sought::Moved(20));
        assert_eq!(value(cx, &doc, row, "0", false), Sought::Moved(0));
        // Find Next looks for the last value again, in the row's new format.
        doc.update(cx, |d, _| d.edit_signals(row, |s| s.format.radix = Radix::Unsigned));
        assert_eq!(value(cx, &doc, row, "255", true), Sought::Moved(20));
        assert_eq!(value(cx, &doc, row, "165", false), Sought::Moved(10));
        assert_eq!(
            again(cx, &doc, false),
            Sought::Missing("No earlier time where count[7:0] is 165.".into())
        );
        assert_eq!(
            value(cx, &doc, row, " ", true),
            Sought::Missing("Type a value to look for.".into())
        );
        // With its row gone there is nothing to repeat.
        doc.update(cx, |d, cx| {
            d.remove_selected(false);
            assert!(d.find_value_again(true, cx).is_none());
        });
    }

    #[gpui_kit::test]
    fn value_search_takes_the_row_last_clicked(cx: &mut TestAppContext) {
        let (doc, vars) = open(cx);
        doc.update(cx, |d, cx| d.add_vars(&vars[..3], None, cx));
        cx.run_until_parked();
        doc.update(cx, |d, _| {
            // The added rows are all selected, the first is the anchor.
            assert_eq!(d.value_search_row().unwrap().id, d.rows[0].id);
            d.select_row(2, SelectMode::Replace);
            d.select_row(1, SelectMode::Toggle);
            assert_eq!(d.value_search_row().unwrap().id, d.rows[1].id);
            // Clicked away again, so the first selected one.
            d.select_row(1, SelectMode::Toggle);
            assert_eq!(d.value_search_row().unwrap().id, d.rows[2].id);
        });
    }

    #[gpui_kit::test]
    fn a_search_the_cursor_outran_moves_nothing(cx: &mut TestAppContext) {
        let (doc, vars) = open(cx);
        doc.update(cx, |d, cx| d.add_vars(&vars[..1], None, cx));
        cx.run_until_parked();
        // The user moves the cursor before the search ends.
        let task = doc.update(cx, |d, cx| {
            let task = d.jump_level(Edge::Rising, true, cx);
            d.move_cursor_to(12);
            task
        });
        cx.run_until_parked();
        assert_eq!(futures::executor::block_on(task), Sought::Superseded);
        assert_eq!(doc.read_with(cx, |d, _| d.cursor), Some(12));
        // Stopped, as Escape and closing Find Value do.
        let task = doc.update(cx, |d, cx| {
            let task = d.jump_level(Edge::Rising, true, cx);
            assert!(d.cancel_seek());
            assert!(!d.cancel_seek(), "it stopped already");
            task
        });
        cx.run_until_parked();
        assert_eq!(futures::executor::block_on(task), Sought::Superseded);
        assert_eq!(doc.read_with(cx, |d, _| d.cursor), Some(12));
        // A stop handle stops it when dropped.
        let task = doc.update(cx, |d, cx| {
            let task = d.jump_level(Edge::Rising, true, cx);
            drop(d.seek_stop().unwrap());
            task
        });
        cx.run_until_parked();
        assert_eq!(futures::executor::block_on(task), Sought::Superseded);
        doc.read_with(cx, |d, _| {
            assert!(d.seeking.is_none(), "a stopped search clears itself")
        });
        assert_eq!(edge(cx, &doc, Edge::Rising, true), Sought::Moved(15));
    }

    #[gpui_kit::test]
    fn go_to_time_reads_times_offsets_and_markers(cx: &mut TestAppContext) {
        let (doc, vars) = open(cx);
        doc.update(cx, |d, cx| d.add_vars(&vars[1..2], None, cx));
        cx.run_until_parked();
        doc.update(cx, |d, _| {
            let ns = |t: &str| d.time_from_text(t);
            // basic.vcd ticks in ns and ends at 20 ns.
            assert_eq!(ns("12"), Ok(12));
            assert_eq!(ns("12ns"), Ok(12));
            assert_eq!(ns(" 0.012 \u{b5}s "), Ok(12));
            // Offsets count from the start without a cursor.
            assert_eq!(ns("+3ns"), Ok(3));
            d.move_cursor_to(10);
            let ns = |t: &str| d.time_from_text(t);
            assert_eq!(ns("+3ns"), Ok(13));
            assert_eq!(ns("-3"), Ok(7));
            assert_eq!(ns("-11ns"), Err("11 ns back from 10 ns is before time 0.".into()));
            assert_eq!(ns("+11ns"), Err("21 ns is past the end at 20 ns.".into()));
            assert_eq!(ns(""), Err("Type a time, like 1.5us.".into()));
            assert!(ns("soon").unwrap_err().starts_with("Cannot read \"soon\""));
            // The value at the cursor, as the row shows it.
            assert_eq!(d.text_at_cursor(&d.rows[0]).as_deref(), Some("a5"));
        });
        doc.update(cx, |d, _| {
            let id = d.place_marker(17, Some("irq".into()));
            assert_eq!(d.markers.iter().find(|m| m.id == id).unwrap().time, 17);
            assert_eq!(d.time_from_text("IRQ"), Ok(17));
        });
    }

    #[gpui_kit::test]
    fn a_time_shift_moves_what_a_row_shows(cx: &mut TestAppContext) {
        let (doc, vars) = open(cx);
        doc.update(cx, |d, cx| d.add_vars(&vars[1..2], None, cx));
        cx.run_until_parked();
        doc.update(cx, |d, cx| {
            let shift = |t: &str| d.shift_from_text(t);
            assert_eq!(shift("3ns"), Ok(3));
            assert_eq!(shift("+3 ns"), Ok(3));
            assert_eq!(shift("-0.005us"), Ok(-5));
            assert_eq!(shift("0"), Ok(0));
            assert_eq!(shift(" "), Err("Type a time, like 10ns or -10ns.".into()));
            assert!(shift("soon").unwrap_err().starts_with("Cannot read \"soon\""));
            assert_eq!((d.shift_text(3), d.shift_text(-5)), ("+3 ns".into(), "-5 ns".into()));

            // count[7:0] turns a5 at 10 ns.
            let at = |d: &mut Document, t| {
                d.move_cursor_to(t);
                d.text_at_cursor(&d.rows[0])
            };
            assert_eq!(at(d, 10).as_deref(), Some("a5"));
            let rows = d.shift_targets(Some(d.rows[0].id));
            d.set_shift(&rows, 3);
            assert_eq!(at(d, 12).as_deref(), Some("00"), "later");
            assert_eq!(at(d, 13).as_deref(), Some("a5"));
            d.set_shift(&rows, -5);
            assert_eq!(at(d, 5).as_deref(), Some("a5"), "earlier");
            assert_eq!(at(d, 4).as_deref(), Some("00"));
            assert_eq!(
                d.signal(&d.rows[0]).unwrap().time_at(0),
                0,
                "moved before 0, it starts at 0"
            );

            // Saved with the view, and one undo step each.
            assert_eq!(d.to_view_file().signals[0].shift, -5);
            assert!(d.undo(cx));
            assert_eq!(d.rows[0].as_signal().unwrap().shift, 3);
            assert!(d.undo(cx));
            assert_eq!(d.rows[0].as_signal().unwrap().shift, 0);
        });
        let mut view = doc.read_with(cx, |d, _| d.to_view_file());
        view.signals[0].shift = 7;
        doc.update(cx, |d, cx| d.apply_view(&view, cx));
        cx.run_until_parked();
        doc.read_with(cx, |d, _| {
            assert_eq!(d.rows[0].as_signal().unwrap().shift, 7, "read from the view");
            assert_eq!(d.signal(&d.rows[0]).unwrap().time_at(1), 17);
        });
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

    /// Trusts `folder` as the trust dialog does, and runs what may run now.
    fn trust(doc: &Entity<Document>, folder: &Path, cx: &mut TestAppContext) {
        cx.update(|cx| crate::settings::Store::trust_folder(cx, folder));
        doc.update(cx, |d, cx| d.run_trusted(cx));
    }

    /// Keeps the settings in memory and trusts the folder the test files
    /// open from, so their programs run.
    fn trust_here(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(crate::settings::Store::in_memory());
            crate::settings::Store::trust_folder(cx, Path::new("."));
        });
    }

    /// Counts the times the document says programs did not run.
    fn count_blocked(doc: &Entity<Document>, cx: &mut TestAppContext) -> Rc<Cell<usize>> {
        let blocked = Rc::new(Cell::new(0));
        cx.update(|cx| {
            let blocked = blocked.clone();
            cx.subscribe(doc, move |_, event, _| {
                if matches!(event, DocumentEvent::ProgramsBlocked) {
                    blocked.set(blocked.get() + 1);
                }
            })
            .detach();
        });
        blocked
    }

    #[gpui_kit::test]
    fn a_view_from_another_folder_needs_that_folders_trust(cx: &mut TestAppContext) {
        // The waveform's folder is trusted, the view's is not.
        trust_here(cx);
        let dir = std::env::temp_dir().join(format!("weft-document-{}-view-trust", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (doc, vars) = open(cx);
        let spec = filter_spec();
        doc.update(cx, |d, cx| {
            d.add_vars(&vars[1..2], None, cx);
            let mut view = d.to_view_file();
            view.signals[0].filter = Some(spec.clone());
            d.open_view(&view, dir.join("x.weft"), cx);
            assert!(matches!(
                d.filter_state(&spec),
                Some(FilterState::Blocked { asked: false })
            ));
        });
        std::fs::remove_dir_all(&dir).ok();
    }

    #[gpui_kit::test]
    fn a_remembered_view_keeps_needing_its_view_files_trust(cx: &mut TestAppContext) {
        trust_here(cx);
        let dir = std::env::temp_dir().join(format!("weft-document-{}-remembered", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (doc, vars) = open(cx);
        let spec = filter_spec();
        let remembered = doc.update(cx, |d, cx| {
            d.add_vars(&vars[1..2], None, cx);
            let mut view = d.to_view_file();
            view.signals[0].filter = Some(spec.clone());
            d.open_view(&view, dir.join("x.weft"), cx);
            d.view_to_remember()
        });
        // The waveform opens again on its own, with the view Weft kept.
        let remembered = weft_core::view_file::ViewFile::from_toml(&remembered.to_toml().unwrap()).unwrap();
        let (doc, _) = open(cx);
        doc.update(cx, |d, cx| {
            d.apply_remembered_view(&remembered, cx);
            assert!(matches!(d.filter_state(&spec), Some(FilterState::Blocked { .. })));
            // Remembered again, it still names the view file's folder.
            let again = d.view_to_remember();
            assert_eq!(again.programs_from, remembered.programs_from);
        });

        // A view file the user opens cannot claim another folder.
        let (doc, _) = open(cx);
        doc.update(cx, |d, cx| {
            let mut view = remembered.clone();
            view.programs_from = Some(std::path::absolute(".").unwrap());
            d.open_view(&view, dir.join("y.weft"), cx);
            assert!(matches!(d.filter_state(&spec), Some(FilterState::Blocked { .. })));
        });
        std::fs::remove_dir_all(&dir).ok();
    }

    #[gpui_kit::test]
    fn a_gtkwave_view_needs_its_folders_trust_and_is_not_its_file(cx: &mut TestAppContext) {
        // The waveform's folder is trusted, the save file's is not.
        trust_here(cx);
        let dir = std::env::temp_dir().join(format!("weft-document-{}-gtkw", std::process::id()));
        let program = filter_spec().program.to_string_lossy().into_owned();
        let text = format!("@4022\n^>1 {program} --xlen\n+{{PC}} top.cpu.pc[31:0]\n*-1.0 10 20\n");
        let import = weft_core::gtkw::parse(&text);
        let spec = import.view.filters[0].clone();
        let (doc, _) = open(cx);
        let remembered = doc.update(cx, |d, cx| {
            let missing = d.import_view(import.view, &dir.join("top.gtkw"), cx);
            assert_eq!(missing, None, "the file has top.cpu.pc");
            assert_eq!(d.rows[0].alias.as_deref(), Some("PC"));
            assert_eq!((d.cursor, d.markers[0].time), (Some(10), 20));
            assert!(matches!(d.filter_state(&spec), Some(FilterState::Blocked { .. })));
            assert_eq!(d.view_folder(), dir);
            assert_eq!(d.untrusted()[0].root, dir);
            // Saving asks for a new file, as the save file is GTKWave's,
            // and suggests one beside it.
            assert_eq!(d.view_path, None);
            assert_eq!(d.imported_from, Some(dir.join("top.gtkw")));
            d.view_to_remember()
        });
        // Weft remembers where the programs came from.
        assert_eq!(remembered.programs_from.as_deref(), Some(dir.as_path()));
    }

    #[gpui_kit::test]
    fn filters_from_a_view_run_once_its_folder_is_trusted(cx: &mut TestAppContext) {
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
            assert!(error.contains("Restricted mode"), "{error}");
            assert!(d.is_restricted());
            let untrusted = d.untrusted();
            assert_eq!(untrusted.len(), 1);
            assert_eq!((untrusted[0].what, &untrusted[0].program), ("Value filter", &spec));
            assert_eq!(untrusted[0].root, d.view_folder());
            // The user is asked once about what the view brought.
            assert!(d.take_unasked());
            assert!(!d.take_unasked());
        });
        assert_eq!(blocked.get(), 1);

        let folder = doc.read_with(cx, |d, _| d.view_folder());
        trust(&doc, &folder, cx);
        cx.run_until_parked();
        doc.update(cx, |d, cx| {
            assert!(matches!(d.filter_state(&spec), Some(FilterState::Running(_))));
            assert_eq!(filtered(d, 0).as_deref(), Some("rv"));
            assert_eq!(d.names_error(d.rows[0].as_signal().unwrap()), None);

            // Saved, the view lists the filter and the row names it.
            let view = d.to_view_file();
            assert_eq!(view.filters, std::slice::from_ref(&spec));
            assert_eq!(view.signals[0].filter.as_ref(), Some(&spec));

            // Trusted now, a view with it starts it without asking.
            d.apply_view(&view, cx);
        });
        cx.run_until_parked();
        assert_eq!(blocked.get(), 1);
        doc.update(cx, |d, _| assert_eq!(filtered(d, 0).as_deref(), Some("rv")));
    }

    #[gpui_kit::test]
    fn a_filter_the_user_loads_waits_for_trust_like_one_from_a_view(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_global(crate::settings::Store::in_memory()));
        let (doc, vars) = open(cx);
        let blocked = count_blocked(&doc, cx);
        let spec = filter_spec();
        let task = doc.update(cx, |d, cx| {
            d.add_vars(&vars[1..2], None, cx);
            let (row, given) = (d.rows[0].id, spec.clone());
            d.load_filter(
                spec.clone(),
                move |d, _| {
                    d.set_names_choice(row, NamesChoice::Filter(Box::new(given)));
                    true
                },
                cx,
            )
        });
        futures::executor::block_on(task).unwrap();
        assert_eq!(blocked.get(), 1);
        doc.update(cx, |d, _| {
            assert_eq!(d.filters, std::slice::from_ref(&spec));
            assert!(matches!(
                d.filter_state(&spec),
                Some(FilterState::Blocked { asked: false })
            ));
            assert_eq!(d.untrusted()[0].program, spec);
        });
        let folder = doc.read_with(cx, |d, _| d.view_folder());
        trust(&doc, &folder, cx);
        cx.run_until_parked();
        doc.update(cx, |d, _| assert_eq!(filtered(d, 0).as_deref(), Some("rv")));
    }

    #[gpui_kit::test]
    fn reloads_start_filters_over_and_keep_waiting_ones_quiet(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_global(crate::settings::Store::in_memory()));
        let (doc, vars) = open(cx);
        let spec = filter_spec();
        let blocked = count_blocked(&doc, cx);
        doc.update(cx, |d, cx| {
            d.add_vars(&vars[1..2], None, cx);
            let mut view = d.to_view_file();
            view.signals[0].filter = Some(spec.clone());
            d.apply_view(&view, cx);
            assert!(d.take_unasked());
        });
        assert_eq!(blocked.get(), 1);
        // A reload leaves it waiting and does not ask again.
        doc.update(cx, |d, cx| d.replace_wave(load(), cx));
        cx.run_until_parked();
        doc.update(cx, |d, _| {
            assert!(matches!(d.filter_state(&spec), Some(FilterState::Blocked { .. })));
            assert!(!d.take_unasked());
        });
        let folder = doc.read_with(cx, |d, _| d.view_folder());
        trust(&doc, &folder, cx);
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
            assert_eq!(filtered(d, 0).as_deref(), Some("rv"));
        });
    }

    #[gpui_kit::test]
    fn an_edited_filter_takes_over_its_rows_in_one_step(cx: &mut TestAppContext) {
        trust_here(cx);
        let (doc, vars) = open(cx);
        let old = filter_spec();
        let mut new = filter_spec();
        new.args = vec!["--xlen".into(), "64".into()];
        new.name = Some("rv64".into());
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
        trust_here(cx);
        let (doc, vars) = open(cx);
        let spec = filter_spec();
        doc.update(cx, |d, cx| {
            d.add_vars(&vars[1..3], None, cx);
            // A choice reaches the whole selection, so only the first row.
            d.select_row(0, SelectMode::Replace);
        });
        let choice = NamesChoice::Filter(Box::new(spec.clone()));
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
            // The folder is trusted, so it runs at once.
            assert_eq!(filtered(d, 0).as_deref(), Some("rv"));
            assert_eq!(filtered(d, 1), None, "only the row that asked for it");

            assert!(d.undo(cx));
            assert!(d.filters.is_empty());
            assert_eq!(filtered(d, 0), None);
            assert_eq!(d.filter_state(&spec).map(|_| ()), None, "out of the view, it stops");
        });
        // Back with a redo, it starts again.
        doc.update(cx, |d, cx| assert!(d.redo(cx)));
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
        trust_here(cx);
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
            d.choose_names(count, NamesChoice::Filter(Box::new(spec.clone())), cx);
            assert_eq!(filtered(d, 1).as_deref(), Some("rv"));
            assert!(d.undo(cx));
            assert_eq!(mapped(d, 1, 1).as_deref(), Some("ONE"));
        });
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[gpui_kit::test]
    fn rows_a_filter_adds_while_it_loads_start_no_second_one(cx: &mut TestAppContext) {
        trust_here(cx);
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
            decoders: Vec::new(),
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
            // It comes from the project's folder, which is the one to trust.
            let untrusted = d.untrusted();
            assert_eq!(untrusted.len(), 1);
            assert_eq!(untrusted[0].folder, dir);
            assert_eq!(untrusted[0].root, dir);
            // The map's globs in the project file add to its own.
            assert_eq!(mapped(d, 2, 1).as_deref(), Some("IDLE"));
            assert_eq!(mapped(d, 1, 1), None);
        });
        trust(&doc, &dir, cx);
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
        trust_here(cx);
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
                decoders: Vec::new(),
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
            decoders: Vec::new(),
        };
        // A view with a filter for the pc, from a folder the user does not
        // trust.
        let mut pc_filter = filter_for(&["top.cpu.pc"]);
        pc_filter.args.push("--pc".into());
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
            assert!(matches!(d.filter_state(&pc_filter), Some(FilterState::Blocked { .. })));
            assert!(matches!(
                d.filter_state(&spec),
                Some(FilterState::Blocked { asked: false })
            ));
            let asked: Vec<_> = d.untrusted().into_iter().map(|u| u.program).collect();
            assert_eq!(asked, [pc_filter.clone(), spec.clone()]);
        });
        assert!(blocked.get() >= 1);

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

    fn load_stream() -> Arc<Waveform> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("crates/weft-core/tests/data/handshake.vcd");
        Arc::new(Waveform::open(&path, &OpenOptions::default(), &Progress::new()).unwrap())
    }

    fn open_stream(cx: &mut TestAppContext) -> Entity<Document> {
        let wave = load_stream();
        cx.new(|cx| Document::new("handshake.vcd".into(), wave, Radix::Hex, cx))
    }

    fn stream_decoder(name: &str, ready: bool) -> weft_core::DecoderSpec {
        let mut inputs = std::collections::BTreeMap::new();
        inputs.insert("clk".to_string(), "top.clk".to_string());
        inputs.insert("valid".to_string(), "top.stream.valid".to_string());
        inputs.insert("data".to_string(), "top.stream.data[7:0]".to_string());
        if ready {
            inputs.insert("ready".to_string(), "top.stream.ready".to_string());
        }
        weft_core::DecoderSpec {
            name: name.into(),
            kind: "handshake".into(),
            program: None,
            inputs,
            params: Default::default(),
        }
    }

    /// The changes of row `ix` as `time value` pairs, `-` for a gap.
    fn derived_changes(d: &Document, ix: usize) -> Vec<String> {
        let Some(signal) = d.signal(&d.rows[ix]) else {
            return vec!["no data".into()];
        };
        let s = d.rows[ix].as_signal().unwrap();
        (0..signal.change_count())
            .map(|k| {
                let v = signal.value(k);
                let text = if v.is_gap() {
                    "-".to_string()
                } else {
                    weft_core::format::format_value(&v, &s.format, &d.format_context(s))
                };
                format!("{} {text}", signal.time_at(k))
            })
            .collect()
    }

    #[gpui_kit::test]
    fn a_decoder_adds_its_outputs_and_decodes_them(cx: &mut TestAppContext) {
        let doc = open_stream(cx);
        doc.update(cx, |d, cx| {
            d.add_decoder(stream_decoder("hs", true), None, cx).unwrap();
            assert_eq!(outline(d), ["[hs]", "  transfer", "  stall"]);
            let s = d.rows[1].as_signal().unwrap();
            assert_eq!(s.path, "@hs.transfer");
            assert_eq!(s.encoding, weft_core::Encoding::Bits(8));
            assert!(matches!(d.decode_state("hs"), Some(DecodeState::Running)));
            assert!(d.is_decoding());
            assert!(d.rows[0].selected, "the new group is selected");
            // The name is taken now.
            assert!(d.add_decoder(stream_decoder("hs", false), None, cx).is_err());
            assert_eq!(d.free_decoder_name("handshake"), "handshake1");
        });
        cx.run_until_parked();
        doc.update(cx, |d, _| {
            assert!(!d.is_decoding());
            // Sampled before each rising edge: ready comes at 22, so 25 and 35
            // transfer, and ready drops before 45. Each shows over the cycle
            // that ends at its edge.
            assert_eq!(derived_changes(d, 1), ["15 a1", "25 b2", "35 -"]);
            assert_eq!(derived_changes(d, 2), ["0 0", "5 1", "15 0", "35 1", "45 0", "95 -"]);
        });
    }

    #[gpui_kit::test]
    fn decoders_save_reload_and_undo(cx: &mut TestAppContext) {
        let doc = open_stream(cx);
        doc.update(cx, |d, cx| d.add_decoder(stream_decoder("hs", true), None, cx).unwrap());
        cx.run_until_parked();

        // Through a view file and back into a fresh document.
        let text = doc.update(cx, |d, _| d.to_view_file().to_toml().unwrap());
        assert!(text.contains("[[decoders]]"), "{text}");
        let view = weft_core::view_file::ViewFile::from_toml(&text).unwrap();
        let other = open_stream(cx);
        other.update(cx, |d, cx| d.apply_view(&view, cx));
        cx.run_until_parked();
        other.update(cx, |d, _| {
            assert_eq!(outline(d), ["[hs]", "  transfer", "  stall"]);
            assert_eq!(derived_changes(d, 1), ["15 a1", "25 b2", "35 -"]);
        });

        // A reload decodes the new data.
        doc.update(cx, |d, cx| {
            d.replace_wave(load_stream(), cx);
            assert!(d.is_decoding());
        });
        cx.run_until_parked();
        doc.update(cx, |d, cx| {
            assert_eq!(derived_changes(d, 1), ["15 a1", "25 b2", "35 -"]);
            // Adding was one step. Undone, the decoder leaves the saved view.
            assert!(d.undo(cx));
            assert!(d.rows.is_empty());
            assert!(d.to_view_file().decoders.is_empty());
            assert!(d.redo(cx));
            assert_eq!(outline(d), ["[hs]", "  transfer", "  stall"]);
        });
        cx.run_until_parked();
        doc.update(cx, |d, cx| {
            assert_eq!(derived_changes(d, 2), ["0 0", "5 1", "15 0", "35 1", "45 0", "95 -"]);
            // Removing the rows leaves nothing to save or run.
            d.remove_row(d.rows[0].id);
            assert!(d.to_view_file().decoders.is_empty());
            d.build_envelopes(cx);
            assert!(d.decode_state("hs").is_none(), "the run went with the rows");
        });
    }

    /// Adds a group named `group` of the stream's signals at `paths`, then
    /// the signals at `after` on their own.
    fn stream_rows(
        d: &mut Document,
        group: &str,
        paths: &[&str],
        after: &[&str],
        cx: &mut gpui_kit::Context<Document>,
    ) {
        let var = |p: &&str| super::OutlineItem::Var(d.wave.hierarchy.resolve_path(p).unwrap());
        let mut items = vec![(0, super::OutlineItem::Group(group.to_string().into()))];
        items.extend(paths.iter().map(|p| (1, var(p))));
        items.extend(after.iter().map(|p| (0, var(p))));
        d.add_outline(&items, None, cx);
    }

    #[gpui_kit::test]
    fn a_decoder_goes_under_its_inputs_and_shows_when_revealed(cx: &mut TestAppContext) {
        let doc = open_stream(cx);
        doc.update(cx, |d, cx| {
            let bus = ["top.clk", "top.stream.valid", "top.stream.data[7:0]"];
            stream_rows(d, "bus", &bus, &["top.stream.ready"], cx);
            let before = outline(d);
            d.add_decoder(stream_decoder("hs", false), None, cx).unwrap();
            let mut after = before.clone();
            after.splice(4..4, ["  [hs]".to_string(), "    transfer".to_string()]);
            assert_eq!(outline(d), after, "inside the bus group, after its last input");
            // A second one goes after the first's rows, not between them.
            d.add_decoder(stream_decoder("hs2", false), None, cx).unwrap();
            after.splice(6..6, ["  [hs2]".to_string(), "    transfer".to_string()]);
            assert_eq!(outline(d), after);
            assert!(d.undo(cx));

            // In a folded group it would not show, so it goes after it.
            assert!(d.undo(cx));
            let bus_id = d.rows[0].id;
            d.set_collapsed(bus_id, true);
            d.add_decoder(stream_decoder("hs", false), None, cx).unwrap();
            let mut after = before.clone();
            after.splice(4..4, ["[hs]".to_string(), "  transfer".to_string()]);
            assert_eq!(outline(d), after);

            // Moved into the folded group, revealing it unfolds the group.
            assert!(d.undo(cx));
            d.set_collapsed(bus_id, false);
            d.add_decoder(stream_decoder("hs", false), None, cx).unwrap();
            let hs_id = d.rows[4].id;
            d.set_collapsed(hs_id, true);
            d.set_collapsed(bus_id, true);
            d.reveal_decoder("hs");
            assert!(!d.is_folded(0) && !d.is_folded(4));
            assert_eq!(d.group_decoder(4), Some("hs"));
            assert_eq!(d.group_decoder(0), None, "the bus group is no decoder's");
            let selected: Vec<_> = d
                .rows
                .iter()
                .filter(|r| r.selected)
                .map(|r| r.name.to_string())
                .collect();
            assert_eq!(selected, ["hs"]);
        });
    }

    #[gpui_kit::test]
    fn project_decoders_are_kept_by_name_and_follow_the_project_file(cx: &mut TestAppContext) {
        let project = |decoders: Vec<weft_core::DecoderSpec>| weft_core::Project {
            path: std::env::temp_dir().join(weft_core::project::FILE_NAME),
            maps: Vec::new(),
            filters: Vec::new(),
            decoders,
        };
        let mut elsewhere = stream_decoder("elsewhere", false);
        elsewhere.inputs.insert("clk".into(), "top.nope".into());
        let doc = open_stream(cx);
        doc.update(cx, |d, cx| {
            d.set_project(Some(project(vec![stream_decoder("hs", true), elsewhere.clone()])), cx);
            let list = d.project_decoders();
            assert_eq!((list[0].misfit.is_none(), list[0].in_view), (true, false));
            assert!(
                list[1].misfit.as_ref().unwrap().contains("top.nope"),
                "{:?}",
                list[1].misfit
            );
            assert!(d.add_decoder(elsewhere, None, cx).is_err());
            d.add_decoder(list[0].spec.clone(), None, cx).unwrap();
            assert!(d.project_decoders()[0].in_view);
        });
        let text = doc.update(cx, |d, _| d.to_view_file().to_toml().unwrap());
        let view = weft_core::view_file::ViewFile::from_toml(&text).unwrap();
        assert_eq!(view.project_decoders, ["hs"], "{text}");
        assert!(view.decoders.is_empty(), "{text}");

        // A view opened next to the project file takes the decoder from it,
        // and follows the file's edits of it.
        let other = open_stream(cx);
        other.update(cx, |d, cx| {
            d.set_project(Some(project(vec![stream_decoder("hs", true)])), cx);
            d.apply_view(&view, cx);
            assert_eq!(d.decoder("hs"), Some(&stream_decoder("hs", true)));
            d.set_project(Some(project(vec![stream_decoder("hs", false)])), cx);
            assert_eq!(d.decoder("hs"), Some(&stream_decoder("hs", false)));

            // One the view changed is its own, saved whole.
            let mut slow = stream_decoder("hs", false);
            slow.params
                .insert("edge".into(), weft_core::derive::ParamValue::Str("falling".into()));
            d.replace_decoder("hs", slow.clone(), cx).unwrap();
            d.set_project(Some(project(vec![stream_decoder("hs", true)])), cx);
            assert_eq!(d.decoder("hs"), Some(&slow));
            let saved = d.to_view_file();
            assert_eq!(saved.decoders, [slow]);
            assert!(saved.project_decoders.is_empty());
        });

        // Undo brings a project decoder back as the file has it now, so it
        // keeps following the file.
        let third = open_stream(cx);
        third.update(cx, |d, cx| {
            d.set_project(Some(project(vec![stream_decoder("hs", true)])), cx);
            d.add_decoder(stream_decoder("hs", true), None, cx).unwrap();
            d.undoable(|d| d.baseline = Some(5));
            d.set_project(Some(project(vec![stream_decoder("hs", false)])), cx);
            assert!(d.undo(cx));
            assert_eq!(d.baseline, None);
            assert_eq!(d.decoder("hs"), Some(&stream_decoder("hs", false)));
            assert!(d.follows_project(d.decoder("hs").unwrap()));
            assert_eq!(d.to_view_file().project_decoders, ["hs"]);
        });
    }

    #[gpui_kit::test]
    fn an_edited_decoder_keeps_its_rows(cx: &mut TestAppContext) {
        let doc = open_stream(cx);
        doc.update(cx, |d, cx| {
            d.add_decoder(stream_decoder("hs", false), None, cx).unwrap();
            assert_eq!(outline(d), ["[hs]", "  transfer"]);
            let id = d.rows[1].id;
            d.edit_signals(id, |s| s.height = 2);
            // Renamed and with a ready, it gains a stall row after its last one.
            d.replace_decoder("hs", stream_decoder("aw", true), cx).unwrap();
            assert_eq!(outline(d), ["[aw]", "  transfer", "  stall"]);
            let s = d.rows[1].as_signal().unwrap();
            assert_eq!((d.rows[1].id, s.path.as_str(), s.height), (id, "@aw.transfer", 2));
            assert_eq!(d.rows[2].as_signal().unwrap().path, "@aw.stall");
            // Without its data, the transfer turns into events.
            let mut events = stream_decoder("aw", true);
            events.inputs.remove("data");
            d.replace_decoder("aw", events, cx).unwrap();
            assert_eq!(d.rows[1].as_signal().unwrap().encoding, weft_core::Encoding::Event);
            assert!(d.replace_decoder("nope", stream_decoder("x", true), cx).is_err());
            // Both edits undo one at a time.
            assert!(d.undo(cx));
            assert_eq!(d.rows[1].as_signal().unwrap().encoding, weft_core::Encoding::Bits(8));
            assert!(d.undo(cx));
            assert_eq!(outline(d), ["[hs]", "  transfer"]);
        });
        cx.run_until_parked();
        doc.update(cx, |d, _| {
            assert_eq!(derived_changes(d, 1), ["5 00", "15 a1", "25 b2", "35 c3", "45 -"]);
        });
    }

    #[gpui_kit::test]
    fn a_decoder_that_cannot_run_says_so_once(cx: &mut TestAppContext) {
        let doc = open_stream(cx);
        let problems = Rc::new(Cell::new(0));
        cx.update(|cx| {
            let problems = problems.clone();
            cx.subscribe(&doc, move |_, event, _| {
                if matches!(event, DocumentEvent::DecoderProblem { .. }) {
                    problems.set(problems.get() + 1);
                }
            })
            .detach();
        });
        // A view made for a file that had another signal.
        let mut spec = stream_decoder("hs", true);
        spec.inputs.insert("valid".into(), "top.stream.gone".into());
        let mut view = weft_core::view_file::ViewFile::new();
        view.decoders.push(spec);
        view.signals.push(weft_core::view_file::SignalEntry {
            path: "@hs.transfer".into(),
            ..Default::default()
        });
        view.signals.push(weft_core::view_file::SignalEntry {
            path: "@nobody.transfer".into(),
            ..Default::default()
        });
        doc.update(cx, |d, cx| d.apply_view(&view, cx));
        cx.run_until_parked();
        doc.update(cx, |d, cx| {
            match d.decode_state("hs") {
                Some(DecodeState::Failed(e)) => assert!(e.contains("top.stream.gone is not in the file"), "{e}"),
                _ => panic!("the decoder runs"),
            }
            assert!(d.rows[0].as_signal().unwrap().source.is_some(), "not missing, failed");
            assert!(d.rows[1].as_signal().unwrap().source.is_none(), "no such decoder");
            d.replace_wave(load_stream(), cx);
        });
        cx.run_until_parked();
        assert_eq!(problems.get(), 1, "a reload does not say it again");
    }

    /// Runs what is ready, and waits for decoder programs, which run on
    /// threads of their own and finish outside the test's executor.
    #[cfg(unix)]
    fn settle(doc: &Entity<Document>, cx: &mut TestAppContext) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            cx.run_until_parked();
            let running = doc.read_with(cx, |d, _| {
                d.decodes.values().any(|x| matches!(x.state, DecodeState::Running))
            });
            if !running {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "a decoder program did not finish");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// A decoder program that never ends until it is stopped.
    #[cfg(unix)]
    fn stuck_program(name: &str) -> weft_core::DecoderSpec {
        let mut spec = edge_program();
        spec.name = name.into();
        let mut program = weft_core::FilterSpec::new("/bin/sh");
        program.args = vec!["-c".into(), "cat >/dev/null; exec sleep 60".into()];
        spec.program = Some(program);
        spec
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn stuck_decoder_programs_leave_background_work_alone(cx: &mut TestAppContext) {
        // Decoder programs answer from threads of their own.
        cx.executor().allow_parking();
        trust_here(cx);
        let doc = open_stream(cx);
        doc.update(cx, |d, cx| {
            for i in 0..4 {
                d.add_decoder(stuck_program(&format!("stuck{i}")), None, cx).unwrap();
            }
        });
        // Background work, run here by the test executor, does not wait
        // for them.
        let start = std::time::Instant::now();
        cx.run_until_parked();
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
        doc.read_with(cx, |d, _| {
            assert!(d.decodes.values().all(|x| matches!(x.state, DecodeState::Running)));
        });
        // Dropped, the document stops them.
        drop(doc);
        cx.run_until_parked();
    }

    /// A decoder program that marks each rising clock edge and counts them.
    #[cfg(unix)]
    fn edge_program() -> weft_core::DecoderSpec {
        let mut program = weft_core::FilterSpec::new("/usr/bin/awk");
        program.args = vec![
            "BEGIN { print \"output rises event\"; print \"output count bits 8\" } \
             $2 == \"clk\" && $3 == \"1\" { n++; print $1 \" rises\"; printf \"%d count 0x%x\\n\", $1, n }"
                .into(),
        ];
        let mut inputs = std::collections::BTreeMap::new();
        inputs.insert("clk".to_string(), "top.clk".to_string());
        weft_core::DecoderSpec {
            name: "edges".into(),
            kind: weft_core::derive::PROGRAM.into(),
            program: Some(program),
            inputs,
            params: Default::default(),
        }
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn a_decoder_program_runs_once_allowed_and_brings_its_rows(cx: &mut TestAppContext) {
        // Decoder programs answer from threads of their own.
        cx.executor().allow_parking();
        cx.update(|cx| cx.set_global(crate::settings::Store::in_memory()));
        let doc = open_stream(cx);
        let blocked = Rc::new(Cell::new(0));
        cx.update(|cx| {
            let blocked = blocked.clone();
            cx.subscribe(&doc, move |_, event, _| {
                if matches!(event, DocumentEvent::ProgramsBlocked) {
                    blocked.set(blocked.get() + 1);
                }
            })
            .detach();
        });
        let spec = edge_program();
        let program = spec.program.clone().unwrap();
        doc.update(cx, |d, cx| {
            d.add_decoder(spec.clone(), None, cx).unwrap();
            // Its outputs are known once it ran.
            assert_eq!(outline(d), ["[edges]"]);
            assert!(matches!(
                d.decode_state("edges"),
                Some(DecodeState::Blocked { asked: false })
            ));
            let untrusted = d.untrusted();
            assert_eq!(untrusted.len(), 1);
            assert_eq!((untrusted[0].what, untrusted[0].name.as_str()), ("Decoder", "edges"));
            assert_eq!(untrusted[0].program, program);
            assert!(d.take_unasked());
            assert!(!d.take_unasked(), "asked once");
        });
        assert_eq!(blocked.get(), 1);
        let folder = doc.read_with(cx, |d, _| d.view_folder());
        trust(&doc, &folder, cx);
        settle(&doc, cx);
        let text = doc.update(cx, |d, _| {
            assert_eq!(outline(d), ["[edges]", "  rises", "  count"]);
            assert_eq!(d.rows[2].as_signal().unwrap().encoding, weft_core::Encoding::Bits(8));
            assert_eq!(derived_changes(d, 2)[..2], ["5 01", "15 02"]);
            assert_eq!(d.signal(&d.rows[1]).unwrap().change_count(), 10);
            d.to_view_file().to_toml().unwrap()
        });
        assert!(text.contains("[decoders.program]"), "{text}");

        // A program from a view in a trusted folder runs without asking,
        // into the rows the view has.
        let view = weft_core::view_file::ViewFile::from_toml(&text).unwrap();
        let other = open_stream(cx);
        other.update(cx, |d, cx| d.apply_view(&view, cx));
        settle(&other, cx);
        other.update(cx, |d, _| {
            assert_eq!(outline(d), ["[edges]", "  rises", "  count"]);
            assert_eq!(derived_changes(d, 2)[..2], ["5 01", "15 02"]);
        });
        assert_eq!(blocked.get(), 1);
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn a_program_group_without_rows_runs_after_reopening_and_undo(cx: &mut TestAppContext) {
        // Decoder programs answer from threads of their own.
        cx.executor().allow_parking();
        trust_here(cx);
        let spec = edge_program();
        // A view saved before the program first ran: its group, no rows.
        let mut view = weft_core::view_file::ViewFile::new();
        view.decoders.push(spec.clone());
        view.signals.push(weft_core::view_file::SignalEntry {
            group: Some("edges".into()),
            ..Default::default()
        });
        let doc = open_stream(cx);
        doc.update(cx, |d, cx| d.apply_view(&view, cx));
        settle(&doc, cx);
        doc.update(cx, |d, _| assert_eq!(outline(d), ["[edges]", "  rises", "  count"]));

        // Added, then undone before it ran and done again.
        let doc = open_stream(cx);
        doc.update(cx, |d, cx| {
            d.add_decoder(spec.clone(), None, cx).unwrap();
            assert!(d.undo(cx));
            d.build_envelopes(cx);
            assert!(d.redo(cx));
            d.build_envelopes(cx);
            assert_eq!(d.pending_decoder(&d.rows[0]), Some("edges"));
        });
        settle(&doc, cx);
        doc.update(cx, |d, _| assert_eq!(outline(d), ["[edges]", "  rises", "  count"]));
    }

    #[gpui_kit::test]
    fn an_edited_decoder_builds_no_envelope_from_its_old_run(cx: &mut TestAppContext) {
        let doc = open_stream(cx);
        doc.update(cx, |d, cx| {
            d.add_decoder(stream_decoder("hs", false), None, cx).unwrap()
        });
        cx.run_until_parked();
        doc.update(cx, |d, cx| {
            let id = d.rows[1].id;
            d.edit_signals(id, |s| s.set_analog(Some(Analog::default())));
            d.set_row_layout(600.0, 20.0);
            d.build_envelopes(cx);
            let derived = |d: &Document| {
                d.envelope_tasks
                    .keys()
                    .filter(|(source, _, _)| matches!(source, Source::Derived(_)))
                    .count()
            };
            assert_eq!(derived(d), 1, "a build for the old run");
            // Edited under the same name, the old run's build goes.
            let mut edited = stream_decoder("hs", false);
            edited
                .params
                .insert("edge".into(), weft_core::derive::ParamValue::Str("falling".into()));
            d.replace_decoder("hs", edited, cx).unwrap();
            assert_eq!(derived(d), 0);
        });
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn undoing_a_program_edit_brings_back_no_removed_rows(cx: &mut TestAppContext) {
        // Decoder programs answer from threads of their own.
        cx.executor().allow_parking();
        trust_here(cx);
        let spec = edge_program();
        let doc = open_stream(cx);
        doc.update(cx, |d, cx| d.add_decoder(spec.clone(), None, cx).unwrap());
        settle(&doc, cx);
        doc.update(cx, |d, cx| {
            assert_eq!(outline(d), ["[edges]", "  rises", "  count"]);
            let count = d.rows[2].id;
            d.remove_row(count);
            // Edited, and the edit undone before the program ran again.
            let mut edited = spec.clone();
            edited.program.as_mut().unwrap().args.push("-v".into());
            edited.program.as_mut().unwrap().args.push("x=1".into());
            d.replace_decoder("edges", edited, cx).unwrap();
            assert!(d.undo(cx));
        });
        settle(&doc, cx);
        doc.update(cx, |d, _| assert_eq!(outline(d), ["[edges]", "  rises"]));
    }

    #[gpui_kit::test]
    fn a_removed_decoder_frees_its_name(cx: &mut TestAppContext) {
        let doc = open_stream(cx);
        doc.update(cx, |d, cx| {
            d.add_decoder(stream_decoder("hs", true), None, cx).unwrap();
            d.remove_row(d.rows[0].id);
            assert!(d.rows.is_empty());
            // At once, as a command may come before the next frame.
            assert!(d.add_decoder(stream_decoder("hs", false), None, cx).is_ok());
            assert_eq!(outline(d), ["[hs]", "  transfer"]);
            // An undo brings the first one back with its rows.
            assert!(d.undo(cx));
            assert!(d.decoder("hs").is_none(), "not until its rows come back");
            assert!(d.undo(cx));
            assert_eq!(outline(d), ["[hs]", "  transfer", "  stall"]);
            assert!(d.decoder("hs").is_some_and(|s| s.inputs.contains_key("ready")));
        });
    }

    #[gpui_kit::test]
    fn renaming_a_decoder_leaves_other_groups_of_its_name(cx: &mut TestAppContext) {
        let doc = open_stream(cx);
        doc.update(cx, |d, cx| {
            d.add_decoder(stream_decoder("hs", false), None, cx).unwrap();
            // A group of the user's with the same name.
            let other = d.group_row("hs".into(), 0);
            d.rows.push(other);
            d.replace_decoder("hs", stream_decoder("bus", false), cx).unwrap();
            assert_eq!(outline(d), ["[bus]", "  transfer", "[hs]"]);
        });
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn a_program_that_fails_first_keeps_its_group(cx: &mut TestAppContext) {
        // Decoder programs answer from threads of their own.
        cx.executor().allow_parking();
        trust_here(cx);
        let mut spec = edge_program();
        let mut program = weft_core::FilterSpec::new("/bin/sh");
        program.args = vec!["-c".into(), "cat >/dev/null; echo 'no firmware' >&2; exit 3".into()];
        spec.program = Some(program);
        let doc = open_stream(cx);
        doc.update(cx, |d, cx| d.add_decoder(spec, None, cx).unwrap());
        settle(&doc, cx);
        doc.update(cx, |d, _| {
            assert_eq!(outline(d), ["[edges]"]);
            // The group stands in for the rows the program never brought.
            assert_eq!(d.pending_decoder(&d.rows[0]), Some("edges"));
            match d.decode_state("edges") {
                Some(DecodeState::Failed(e)) => assert_eq!(e, "sh exited with 3: no firmware"),
                _ => panic!("the program did not fail"),
            }
        });
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn a_decoder_program_the_user_adds_waits_for_trust(cx: &mut TestAppContext) {
        // Decoder programs answer from threads of their own.
        cx.executor().allow_parking();
        cx.update(|cx| cx.set_global(crate::settings::Store::in_memory()));
        let doc = open_stream(cx);
        let blocked = count_blocked(&doc, cx);
        doc.update(cx, |d, cx| d.add_decoder(edge_program(), None, cx).unwrap());
        settle(&doc, cx);
        assert_eq!(blocked.get(), 1);
        doc.update(cx, |d, _| {
            assert!(matches!(
                d.decode_state("edges"),
                Some(DecodeState::Blocked { asked: false })
            ));
        });
        let folder = doc.read_with(cx, |d, _| d.view_folder());
        trust(&doc, &folder, cx);
        settle(&doc, cx);
        doc.update(cx, |d, _| {
            assert!(matches!(d.decode_state("edges"), Some(DecodeState::Done(_))))
        });
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn trust_runs_programs_and_taking_it_back_stops_them(cx: &mut TestAppContext) {
        // Decoder programs answer from threads of their own.
        cx.executor().allow_parking();
        cx.update(|cx| cx.set_global(crate::settings::Store::in_memory()));
        let spec = edge_program();
        let doc = open_stream(cx);
        let mut view = weft_core::view_file::ViewFile::new();
        view.decoders.push(spec);
        view.signals.push(weft_core::view_file::SignalEntry {
            path: "@edges.rises".into(),
            ..Default::default()
        });
        doc.update(cx, |d, cx| d.apply_view(&view, cx));
        settle(&doc, cx);
        doc.update(cx, |d, _| {
            assert!(matches!(
                d.decode_state("edges"),
                Some(DecodeState::Blocked { asked: false })
            ));
            assert!(
                d.rows[0].as_signal().unwrap().source.is_some(),
                "the row waits, it is not missing"
            );
        });
        let folder = doc.read_with(cx, |d, _| d.view_folder());
        trust(&doc, &folder, cx);
        settle(&doc, cx);
        doc.update(cx, |d, _| {
            assert!(matches!(d.decode_state("edges"), Some(DecodeState::Done(_))));
            assert!(!d.is_restricted());
        });
        cx.update(|cx| crate::settings::Store::stop_trusting(cx, &folder));
        doc.update(cx, |d, cx| d.restrict(cx));
        doc.update(cx, |d, _| {
            // Stopped, it is not asked about again until the view opens anew.
            assert!(matches!(
                d.decode_state("edges"),
                Some(DecodeState::Blocked { asked: true })
            ));
            assert!(d.is_restricted());
        });
    }
}
