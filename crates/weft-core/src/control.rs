//! The control protocol: what other programs send to a running Weft, what
//! they get back, and the matching that turns path patterns into signals.
//! The app owns the transport and applies the commands.
//!
//! Every message is one line of JSON. A request carries a `cmd` tag and an
//! optional `id` that its reply repeats:
//!
//! ```text
//! {"id":1,"cmd":"add","paths":["top.cpu.pc","top.alu.*"]}
//! {"id":1,"ok":true,"count":5}
//! ```
//!
//! Commands that read answer in a field of their own:
//!
//! ```text
//! {"id":2,"cmd":"get","paths":["top.cpu.pc"],"time":"1us"}
//! {"id":2,"ok":true,"time":{"ticks":1000000,"text":"1 us"},"values":[{"path":"top.cpu.pc[31:0]","value":"80000004"}]}
//! ```

use std::collections::HashSet;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::derive::DecoderSpec;
use crate::filter::FilterSpec;
use crate::model::{self, Hierarchy, ScopeId, Time, VarId};
use crate::timefmt::TimeFormat;
use crate::value::Radix;
use crate::viewport::Span;

/// Bumped on every change a client or server of the previous version would
/// misread.
pub const PROTOCOL: u32 = 7;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    #[serde(flatten)]
    pub command: Command,
}

impl Request {
    pub fn new(command: Command) -> Self {
        Self { id: None, command }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Command {
    /// Who is there. Answered right away, even while the window is busy.
    Hello,
    /// Opens an empty window in the same Weft, in front unless `background`
    /// is set. The reply names the new window in `instance`.
    NewWindow {
        #[serde(default, skip_serializing_if = "is_false")]
        background: bool,
    },
    /// Opens a waveform, a `.weft` view or a GTKWave `.gtkw` save file. A
    /// file that is already open is reloaded if it changed, keeping the
    /// view. The window comes to the front unless `background` is set.
    /// With `new_window` the file opens in a new window of the same Weft,
    /// which answers once the file is open.
    Open {
        path: PathBuf,
        #[serde(default, skip_serializing_if = "is_false")]
        background: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        new_window: bool,
    },
    /// Adds signals by exact path, scope path or glob, see [`match_paths`].
    /// Scopes come in as groups, with their submodules when `recursive`.
    /// `all` allows imports larger than the app's usual limit. With `map`,
    /// the value map file is loaded first and the added rows use it, and so
    /// with `filter`.
    Add {
        paths: Vec<String>,
        #[serde(default)]
        recursive: bool,
        #[serde(default)]
        all: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        map: Option<PathBuf>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        filter: Option<FilterSpec>,
    },
    /// Removes the signal rows whose path matches, see [`path_matches`].
    /// A pattern ending in `/` removes a group and its rows. `cpu/` matches
    /// every group named `cpu`, and `core/cpu/` only those inside `core`.
    Remove {
        paths: Vec<String>,
    },
    /// Puts the cursor at a time and scrolls it into view.
    Goto {
        time: TimeArg,
    },
    /// Shows the range from `start` to `end`.
    Zoom {
        start: TimeArg,
        end: TimeArg,
    },
    ZoomFit,
    /// Adds a marker, named if `name` is given.
    Marker {
        time: TimeArg,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// Removes the markers with these names, or all of them with `all`.
    RemoveMarkers {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        names: Vec<String>,
        #[serde(default, skip_serializing_if = "is_false")]
        all: bool,
    },
    /// Sets the baseline to `time`, or clears it when `time` is left out.
    Baseline {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        time: Option<TimeArg>,
    },
    Reload,
    /// Saves the view as a `.weft` file. Without `path` it goes to the
    /// view's own file, the one it was opened from or last saved to. A
    /// `path` becomes the view's file, as with Save View As.
    Save {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<PathBuf>,
    },
    /// Saves a picture of the view at `path`, an SVG or a PNG by its
    /// extension: every row, and the time range on screen.
    Export {
        path: PathBuf,
    },
    /// Closes the window. Weft replies, then closes the connection.
    Close,
    /// Quits Weft. Weft replies, then closes the connection.
    Quit,
    /// Applies a saved `.weft` view or a GTKWave `.gtkw` save file to the open waveform.
    View {
        path: PathBuf,
    },
    /// Loads a value map file into the view, or reads it again. The signal
    /// rows whose path matches `rows` use it from then on. Other rows use it
    /// when its own `signals` globs take them in.
    Map {
        path: PathBuf,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        rows: Vec<String>,
    },
    /// Starts a value filter in the view, or starts it again. The signal
    /// rows whose path matches `rows` use it from then on. Like every program
    /// it runs only where the folder is trusted, and the reply warns while it
    /// waits.
    Filter {
        filter: FilterSpec,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        rows: Vec<String>,
    },
    /// Adds a decoder to the view, or changes the one of the same name. An
    /// empty name gets a free one. A kind that is neither built in nor
    /// [`crate::derive::PROGRAM`] names a decoder of the project file, and
    /// the inputs and params given here go over its own. A program runs once
    /// its folder is trusted, and the reply warns while it waits.
    Decode {
        decoder: DecoderSpec,
    },
    /// Lists the open file's signals, in hierarchy order, answered in
    /// [`Reply::signals`]. The patterns are those of [`match_paths`], and a
    /// scope lists its own signals, with its submodules' when `recursive`.
    /// No pattern lists every signal.
    Signals {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        patterns: Vec<String>,
        #[serde(default, skip_serializing_if = "is_false")]
        recursive: bool,
    },
    /// The cursor time, answered in [`Reply::time`].
    Cursor,
    /// The values of signals at `time`, or at the cursor, answered in
    /// [`Reply::values`] with the time in [`Reply::time`]. The paths match
    /// like those of `signals`, and decoder outputs that rows show match by
    /// their row's path. No path reads every signal row. A value is written
    /// as its row shows it, or in `radix` as a plain number.
    Get {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        paths: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        time: Option<TimeArg>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        radix: Option<Radix>,
    },
    /// The rows of the view, top to bottom, answered in [`Reply::rows`].
    Rows,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// A time as raw ticks, or as text like `1.2us` read in the timescale of
/// the open waveform.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TimeArg {
    Ticks(u64),
    Text(String),
}

impl TimeArg {
    pub fn resolve(&self, tf: &TimeFormat) -> Result<Time, String> {
        match self {
            TimeArg::Ticks(t) => Ok(*t),
            // Ticks are whole. A time with a unit rounds to the nearest tick
            // instead, as finer times than the file has are no mistake.
            TimeArg::Text(s) if s.trim().parse::<f64>().is_ok_and(|n| n.fract() != 0.0) => Err(format!(
                "\"{s}\" is not a whole number of ticks, give a unit like {}ns",
                s.trim()
            )),
            TimeArg::Text(s) => tf
                .parse(s)
                .ok_or_else(|| format!("cannot read \"{s}\" as a time, try 1.5us or a tick count")),
        }
    }
}

/// Moves `t` into `span` when it lies outside. The warning then says which
/// end it went to, so a script learns that its time is not in the file.
pub fn clamp_time(t: Time, span: Span, tf: &TimeFormat) -> (Time, Option<String>) {
    if t > span.end {
        let warning = format!("{} is past the end at {}", tf.format(t), tf.format(span.end));
        (span.end, Some(warning))
    } else if t < span.start {
        let warning = format!("{} is before the start at {}", tf.format(t), tf.format(span.start));
        (span.start, Some(warning))
    } else {
        (t, None)
    }
}

impl From<&str> for TimeArg {
    fn from(s: &str) -> Self {
        TimeArg::Text(s.to_string())
    }
}

impl From<String> for TimeArg {
    fn from(s: String) -> Self {
        TimeArg::Text(s)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Reply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Things that went partly wrong, such as patterns that matched nothing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Rows added or removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<usize>,
    /// The answer to `hello`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<Instance>,
    /// The answer to `signals`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signals: Option<Vec<SignalInfo>>,
    /// The answer to `cursor`, and the time `get` read at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time: Option<TimeValue>,
    /// The answer to `get`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub values: Option<Vec<SignalValue>>,
    /// The answer to `rows`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rows: Option<Vec<RowInfo>>,
}

/// A signal of the file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SignalInfo {
    /// The full path, as [`Hierarchy::var_path`] writes it.
    pub path: String,
    /// The width in bits, `None` for reals, strings and events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
}

/// A time as ticks and as text in the waveform's timescale, like `1.5 us`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TimeValue {
    pub ticks: Time,
    pub text: String,
}

impl TimeValue {
    pub fn new(ticks: Time, tf: &TimeFormat) -> Self {
        Self {
            ticks,
            text: tf.format(ticks),
        }
    }
}

/// A signal's value at a time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SignalValue {
    pub path: String,
    /// The value as text, `None` before the signal's first change and where
    /// a decoder output has none.
    pub value: Option<String>,
}

/// A row of the view.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RowInfo {
    pub kind: RowKind,
    /// Nesting level, 0 at the top. A group holds the deeper rows after it.
    pub depth: u8,
    /// The name the row shows: its alias if it has one, else the signal's
    /// name or the group's.
    pub name: String,
    /// A signal row's full path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// How a signal row shows its values, as the tag next to its name
    /// reads, like `hex`, `~f32` or `rev sq8.8`. `None` for one bit rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    /// A signal row's time shift, as the tag next to its name reads, like
    /// `+10 ns`. `None` for rows without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shift: Option<String>,
    /// A signal row whose signal is not in the file, as after a reload.
    #[serde(default, skip_serializing_if = "is_false")]
    pub missing: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RowKind {
    Signal,
    Group,
}

impl Reply {
    pub fn ok() -> Self {
        Self {
            ok: true,
            ..Self::default()
        }
    }

    pub fn error(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: Some(message.into()),
            ..Self::default()
        }
    }

    pub fn with_id(mut self, id: Option<u64>) -> Self {
        self.id = id;
        self
    }
}

/// A running Weft, as it describes itself in reply to `hello`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Instance {
    pub pid: u32,
    /// The window's number in its process, from 1. A process has many
    /// windows, each registered on its own as `PID-N`. 0 is Weft itself
    /// while it has no window, see [`Instance::is_windowless`].
    #[serde(default)]
    pub window: u32,
    pub version: String,
    pub protocol: u32,
    /// The open waveform, if any.
    #[serde(default)]
    pub file: Option<PathBuf>,
    /// A file is being loaded.
    #[serde(default)]
    pub loading: bool,
    /// When the window was last active, in milliseconds since the Unix epoch.
    #[serde(default)]
    pub last_active: u64,
}

impl Instance {
    /// How `-w` and `weft list` name the window: `PID-N`, or the process id
    /// alone for a Weft of one window per process.
    pub fn name(&self) -> String {
        match self.window {
            0 => self.pid.to_string(),
            n => format!("{}-{n}", self.pid),
        }
    }

    /// Whether this is a Weft with no window open rather than a window. On
    /// macOS Weft keeps running after its last window closes, and registers
    /// as `PID-0` so that opening a file there needs no second Weft. It takes
    /// `open` and `new_window` only.
    pub fn is_windowless(&self) -> bool {
        self.window == 0 && self.protocol == PROTOCOL
    }
}

/// One message as a line of JSON, newline included.
pub fn encode<T: Serialize>(message: &T) -> String {
    let mut line = serde_json::to_string(message).unwrap_or_else(|e| {
        serde_json::to_string(&Reply::error(format!("could not encode the message: {e}"))).unwrap_or_default()
    });
    line.push('\n');
    line
}

pub fn decode<'a, T: Deserialize<'a>>(line: &'a str) -> Result<T, String> {
    serde_json::from_str(line.trim_end()).map_err(|e| format!("bad message: {e}"))
}

// Matching -----------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Match {
    Var(VarId),
    Scope(ScopeId),
}

#[derive(Debug, Default, PartialEq)]
pub struct Matched {
    /// In the order of the patterns, each glob's matches in hierarchy order,
    /// without repeats.
    pub items: Vec<Match>,
    /// Patterns that matched nothing.
    pub unmatched: Vec<String>,
}

/// Turns path patterns into signals and scopes. A pattern is one of:
///
/// - an exact signal path, with or without its bit range (`top.cpu.pc`),
/// - an exact scope path (`top.cpu`),
/// - a glob over signal paths, where `*` and `?` match within one segment
///   and a `**` segment matches any number of segments (`top.*.valid`,
///   `top.**.clk`). The last segment matches a signal's name with or
///   without its bit range. Globs never match scopes.
pub fn match_paths(h: &Hierarchy, patterns: &[String]) -> Matched {
    let mut out = Matched::default();
    let mut seen_vars = HashSet::new();
    let mut seen_scopes = HashSet::new();
    for pattern in patterns {
        let pattern = pattern.trim();
        let found: Vec<Match> = if is_glob(pattern) {
            glob_vars(h, pattern).into_iter().map(Match::Var).collect()
        } else if let Some(scope) = h.resolve_scope(pattern) {
            vec![Match::Scope(scope)]
        } else if let Some(var) = h.resolve_path(pattern) {
            vec![Match::Var(var)]
        } else {
            Vec::new()
        };
        if found.is_empty() {
            out.unmatched.push(pattern.to_string());
        }
        for m in found {
            let new = match m {
                Match::Var(v) => seen_vars.insert(v),
                Match::Scope(s) => seen_scopes.insert(s),
            };
            if new {
                out.items.push(m);
            }
        }
    }
    out
}

/// What [`signals_of`] found.
#[derive(Debug, Default, PartialEq)]
pub struct Listed {
    /// In the order of the patterns, without repeats.
    pub vars: Vec<VarId>,
    /// Patterns that matched nothing.
    pub unmatched: Vec<String>,
    /// Scopes that were named but have no signals to give.
    pub empty_scopes: Vec<String>,
}

impl Listed {
    /// What to tell the caller about patterns that found nothing.
    pub fn warnings(&self) -> Vec<String> {
        let unmatched = self.unmatched.iter().map(|p| format!("nothing matches \"{p}\""));
        let empty = self
            .empty_scopes
            .iter()
            .map(|s| format!("{s} has no signals of its own, ask recursively for those of its nested scopes"));
        unmatched.chain(empty).collect()
    }
}

/// The signals that patterns name, as `signals` and `get` read them: a
/// scope stands for its own signals, and for those of its submodules too
/// when `recursive`. No pattern means every signal.
pub fn signals_of(h: &Hierarchy, patterns: &[String], recursive: bool) -> Listed {
    if patterns.is_empty() {
        return Listed {
            vars: h.var_ids().collect(),
            ..Listed::default()
        };
    }
    let matched = match_paths(h, patterns);
    let mut out = Listed {
        unmatched: matched.unmatched,
        ..Listed::default()
    };
    let mut seen = HashSet::new();
    for m in matched.items {
        let vars = match m {
            Match::Var(v) => vec![v],
            Match::Scope(s) if recursive => h.vars_below(s),
            Match::Scope(s) => h.scope(s).vars.clone(),
        };
        if let (Match::Scope(s), true) = (m, vars.is_empty()) {
            out.empty_scopes.push(h.scope_path(s));
        }
        out.vars.extend(vars.into_iter().filter(|v| seen.insert(*v)));
    }
    out
}

/// Whether a full signal path, as [`Hierarchy::var_path`] writes it,
/// matches a pattern: exactly, without the bit range on either side, or as
/// a glob like in [`match_paths`].
pub fn path_matches(pattern: &str, path: &str) -> bool {
    let pattern = pattern.trim();
    if !is_glob(pattern) {
        // An array element in a path, `top.regs.[5]`, may be written as the
        // dump declares it, `top.regs[5]`.
        let spelled = || {
            path.contains(".[")
                && model::array_spellings(pattern)
                    .is_some_and(|(_, spellings)| spellings.iter().any(|p| same_signal(p, path)))
        };
        return same_signal(pattern, path) || spelled();
    }
    let pat: Vec<&str> = pattern.split('.').collect();
    let segs: Vec<&str> = path.split('.').collect();
    let Some((leaf, scopes)) = segs.split_last() else {
        return false;
    };
    let mut states = closure(&pat, vec![0]);
    for seg in scopes {
        states = closure(&pat, step(&pat, &states, &[seg]));
        if states.is_empty() {
            return false;
        }
    }
    let leaf_names = [*leaf, model::strip_range(leaf)];
    closure(&pat, step(&pat, &states, &leaf_names)).contains(&pat.len())
}

/// Whether two paths that are not globs name the same signal.
fn same_signal(pattern: &str, path: &str) -> bool {
    let (bare_pattern, bare_path) = (strip_path_range(pattern), strip_path_range(path));
    // A bare name matches the signal with any range, and a range of a bus
    // any other range of it, as a bus may change width. One bit of a vector,
    // like `x[3]`, is a signal of its own.
    let widths = |p: &str, bare: &str| p.len() > bare.len() && p[bare.len()..].contains(':');
    pattern == path
        || bare_pattern == path
        || pattern == bare_path
        || (bare_pattern == bare_path && widths(pattern, bare_pattern) && widths(path, bare_path))
}

fn is_glob(pattern: &str) -> bool {
    pattern.contains(['*', '?'])
}

/// `path` without the bit range at its end, as in `data[7:0]`. A bracket
/// in a scope, as in `gen[0].data`, is part of the scope's name, and so is
/// an array element's index, as in `regs.[5]`.
fn strip_path_range(path: &str) -> &str {
    let leaf = path.rfind('.').map_or(0, |i| i + 1);
    &path[..leaf + model::strip_range(&path[leaf..]).len()]
}

/// Signals whose path matches a glob, depth first in hierarchy order. Walks
/// the scope tree and skips every scope the pattern cannot reach.
fn glob_vars(h: &Hierarchy, pattern: &str) -> Vec<VarId> {
    let pat: Vec<&str> = pattern.split('.').collect();
    let mut out = Vec::new();
    let start = closure(&pat, vec![0]);
    visit_vars(h, &pat, &start, h.top_vars(), &mut out);
    let mut stack: Vec<(ScopeId, Vec<usize>)> = h.top_scopes().iter().rev().map(|&s| (s, start.clone())).collect();
    while let Some((id, parent_states)) = stack.pop() {
        let scope = h.scope(id);
        let states = closure(&pat, step(&pat, &parent_states, &[&scope.name]));
        if states.is_empty() {
            continue;
        }
        visit_vars(h, &pat, &states, &scope.vars, &mut out);
        stack.extend(scope.scopes.iter().rev().map(|&s| (s, states.clone())));
    }
    out
}

fn visit_vars(h: &Hierarchy, pat: &[&str], states: &[usize], vars: &[VarId], out: &mut Vec<VarId>) {
    for &id in vars {
        let var = h.var(id);
        let display = var.display_name();
        let names = [display.as_str(), &var.name];
        if closure(pat, step(pat, states, &names)).contains(&pat.len()) {
            out.push(id);
        }
    }
}

/// The pattern positions reached by consuming one segment that goes by any
/// of `names`. Position `i` means `pat[i..]` is still to match.
fn step(pat: &[&str], states: &[usize], names: &[&str]) -> Vec<usize> {
    let mut next = Vec::new();
    for &i in states {
        match pat.get(i) {
            Some(&"**") => next.push(i),
            Some(p) if names.iter().any(|n| wildcard(p, n)) => next.push(i + 1),
            _ => {}
        }
    }
    next.sort_unstable();
    next.dedup();
    next
}

/// Adds the positions reachable by letting `**` match nothing.
fn closure(pat: &[&str], mut states: Vec<usize>) -> Vec<usize> {
    let mut i = 0;
    while i < states.len() {
        let s = states[i];
        if pat.get(s) == Some(&"**") && !states.contains(&(s + 1)) {
            states.push(s + 1);
        }
        i += 1;
    }
    states.sort_unstable();
    states
}

/// `*` matches any run of characters and `?` one character.
fn wildcard(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    // The last `*` seen and the text position it was tried at.
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::model::{Direction, Encoding, HierarchyBuilder, ScopeKind, SignalId, TimeUnit, Timescale, Var, VarKind};

    fn var(name: &str, signal: u32, range: Option<(i64, i64)>) -> Var {
        let width = range.map_or(1, |(msb, lsb)| (msb - lsb + 1) as u32);
        Var {
            name: Arc::from(name),
            scope: None,
            kind: VarKind::Wire,
            direction: Direction::Unknown,
            encoding: Encoding::Bits(width),
            range,
            signal: SignalId(signal),
            enum_map: None,
        }
    }

    /// top { clk, cpu { pc[31:0], valid, alu { valid, out[7:0] } }, mem { valid } }
    fn sample() -> Hierarchy {
        let mut b = HierarchyBuilder::new();
        b.push_scope("top", ScopeKind::Module);
        b.add_var(var("clk", 0, None));
        b.push_scope("cpu", ScopeKind::Module);
        b.add_var(var("pc", 1, Some((31, 0))));
        b.add_var(var("valid", 2, None));
        b.push_scope("alu", ScopeKind::Module);
        b.add_var(var("valid", 3, None));
        b.add_var(var("out", 4, Some((7, 0))));
        b.pop_scope();
        b.pop_scope();
        b.push_scope("mem", ScopeKind::Module);
        b.add_var(var("valid", 5, None));
        b.pop_scope();
        b.pop_scope();
        b.finish()
    }

    fn var_paths(h: &Hierarchy, m: &Matched) -> Vec<String> {
        m.items
            .iter()
            .map(|m| match *m {
                Match::Var(v) => h.var_path(v),
                Match::Scope(s) => format!("scope {}", h.scope_path(s)),
            })
            .collect()
    }

    fn matched(h: &Hierarchy, patterns: &[&str]) -> Matched {
        let patterns: Vec<String> = patterns.iter().map(|p| p.to_string()).collect();
        match_paths(h, &patterns)
    }

    #[test]
    fn requests_round_trip_as_json_lines() {
        let request = Request {
            id: Some(7),
            command: Command::Add {
                paths: vec!["top.cpu.*".into()],
                recursive: true,
                all: false,
                map: None,
                filter: None,
            },
        };
        let line = encode(&request);
        assert!(line.ends_with('\n') && !line.trim_end().contains('\n'));
        assert_eq!(decode::<Request>(&line).unwrap(), request);

        let hello: Request = decode(r#"{"cmd":"hello"}"#).unwrap();
        assert_eq!(hello, Request::new(Command::Hello));
        let goto: Request = decode(r#"{"cmd":"goto","time":1200}"#).unwrap();
        assert_eq!(
            goto.command,
            Command::Goto {
                time: TimeArg::Ticks(1200)
            }
        );
        let add: Request = decode(r#"{"cmd":"add","paths":["a"]}"#).unwrap();
        assert!(matches!(
            add.command,
            Command::Add {
                recursive: false,
                all: false,
                ..
            }
        ));
        assert!(decode::<Request>(r#"{"cmd":"explode"}"#).is_err());
        let map: Request = decode(r#"{"cmd":"map","path":"/p/fsm.txt"}"#).unwrap();
        assert_eq!(
            map.command,
            Command::Map {
                path: "/p/fsm.txt".into(),
                rows: vec![]
            }
        );
        // Optional fields stay out of the line when unset.
        assert_eq!(encode(&map), "{\"cmd\":\"map\",\"path\":\"/p/fsm.txt\"}\n");
        let add_map = Request::new(Command::Add {
            paths: vec!["top.state".into()],
            recursive: false,
            all: false,
            map: Some("/p/fsm.txt".into()),
            filter: None,
        });
        assert_eq!(decode::<Request>(&encode(&add_map)).unwrap(), add_map);
        let filter: Request = decode(r#"{"cmd":"filter","filter":{"program":"/p/rv.py","args":["-x"]}}"#).unwrap();
        let mut spec = FilterSpec::new("/p/rv.py");
        spec.args = vec!["-x".into()];
        assert_eq!(
            filter.command,
            Command::Filter {
                filter: spec.clone(),
                rows: vec![]
            }
        );
        let add_filter = Request::new(Command::Add {
            paths: vec!["top.cpu.instr".into()],
            recursive: false,
            all: false,
            map: None,
            filter: Some(spec),
        });
        assert_eq!(decode::<Request>(&encode(&add_filter)).unwrap(), add_filter);
        let decode_uart: Request = decode(
            r#"{"cmd":"decode","decoder":{"name":"","kind":"uart","inputs":{"line":"top.tx"},"params":{"baud":9600}}}"#,
        )
        .unwrap();
        let Command::Decode { decoder } = &decode_uart.command else {
            panic!("{decode_uart:?}")
        };
        assert_eq!(decoder.inputs["line"], "top.tx");
        assert_eq!(decoder.params["baud"], crate::derive::ParamValue::Int(9600));
        assert_eq!(decode::<Request>(&encode(&decode_uart)).unwrap(), decode_uart);
    }

    #[test]
    fn view_and_window_commands_round_trip() {
        let all: Request = decode(r#"{"cmd":"remove_markers","all":true}"#).unwrap();
        assert_eq!(
            all.command,
            Command::RemoveMarkers {
                names: vec![],
                all: true
            }
        );
        let named = Request::new(Command::RemoveMarkers {
            names: vec!["start".into()],
            all: false,
        });
        assert_eq!(encode(&named), "{\"cmd\":\"remove_markers\",\"names\":[\"start\"]}\n");
        let clear: Request = decode(r#"{"cmd":"baseline"}"#).unwrap();
        assert_eq!(clear.command, Command::Baseline { time: None });
        let at: Request = decode(r#"{"cmd":"baseline","time":"1us"}"#).unwrap();
        assert_eq!(
            at.command,
            Command::Baseline {
                time: Some(TimeArg::Text("1us".into()))
            }
        );
        let save: Request = decode(r#"{"cmd":"save"}"#).unwrap();
        assert_eq!(save.command, Command::Save { path: None });
        let save_to = Request::new(Command::Save {
            path: Some("/w/v.weft".into()),
        });
        assert_eq!(encode(&save_to), "{\"cmd\":\"save\",\"path\":\"/w/v.weft\"}\n");
        let export: Request = decode(r#"{"cmd":"export","path":"/w/fail.png"}"#).unwrap();
        assert_eq!(
            export.command,
            Command::Export {
                path: "/w/fail.png".into()
            }
        );
        assert_eq!(decode::<Request>(r#"{"cmd":"close"}"#).unwrap().command, Command::Close);
        assert_eq!(decode::<Request>(r#"{"cmd":"quit"}"#).unwrap().command, Command::Quit);
    }

    #[test]
    fn read_commands_round_trip() {
        let open: Request = decode(r#"{"cmd":"open","path":"/w/sim.fst"}"#).unwrap();
        assert_eq!(
            open.command,
            Command::Open {
                path: "/w/sim.fst".into(),
                background: false,
                new_window: false
            }
        );
        // An open that takes the focus reads as it did before.
        assert_eq!(encode(&open), "{\"cmd\":\"open\",\"path\":\"/w/sim.fst\"}\n");
        let quiet = Request::new(Command::Open {
            path: "/w/sim.fst".into(),
            background: true,
            new_window: false,
        });
        assert_eq!(
            encode(&quiet),
            "{\"cmd\":\"open\",\"path\":\"/w/sim.fst\",\"background\":true}\n"
        );
        let new: Request = decode(r#"{"cmd":"open","path":"/w/sim.fst","new_window":true}"#).unwrap();
        assert!(matches!(new.command, Command::Open { new_window: true, .. }));
        let empty = Request::new(Command::NewWindow { background: false });
        assert_eq!(encode(&empty), "{\"cmd\":\"new_window\"}\n");

        let signals: Request = decode(r#"{"cmd":"signals"}"#).unwrap();
        assert_eq!(
            signals.command,
            Command::Signals {
                patterns: vec![],
                recursive: false
            }
        );
        assert_eq!(
            decode::<Request>(r#"{"cmd":"cursor"}"#).unwrap().command,
            Command::Cursor
        );
        assert_eq!(decode::<Request>(r#"{"cmd":"rows"}"#).unwrap().command, Command::Rows);
        let get: Request = decode(r#"{"cmd":"get","paths":["top.pc"],"time":"1us","radix":"unsigned"}"#).unwrap();
        assert_eq!(
            get.command,
            Command::Get {
                paths: vec!["top.pc".into()],
                time: Some(TimeArg::from("1us")),
                radix: Some(Radix::Unsigned)
            }
        );
        assert_eq!(decode::<Request>(&encode(&get)).unwrap(), get);
        let at_cursor = Request::new(Command::Get {
            paths: vec![],
            time: None,
            radix: None,
        });
        assert_eq!(encode(&at_cursor), "{\"cmd\":\"get\"}\n");
    }

    #[test]
    fn read_replies_carry_their_answers() {
        let tf = TimeFormat::new(Some(Timescale {
            factor: 1,
            unit: TimeUnit::Ps,
        }));
        let reply = Reply {
            time: Some(TimeValue::new(1_500_000, &tf)),
            values: Some(vec![
                SignalValue {
                    path: "top.pc[31:0]".into(),
                    value: Some("80000004".into()),
                },
                SignalValue {
                    path: "top.late".into(),
                    value: None,
                },
            ]),
            ..Reply::ok()
        };
        let line = encode(&reply);
        assert_eq!(
            line,
            "{\"ok\":true,\"time\":{\"ticks\":1500000,\"text\":\"1.5 us\"},\"values\":[{\"path\":\"top.pc[31:0]\",\
             \"value\":\"80000004\"},{\"path\":\"top.late\",\"value\":null}]}\n"
        );
        assert_eq!(decode::<Reply>(&line).unwrap(), reply);
        let rows = Reply {
            rows: Some(vec![
                RowInfo {
                    kind: RowKind::Group,
                    depth: 0,
                    name: "alu".into(),
                    path: None,
                    format: None,
                    shift: None,
                    missing: false,
                },
                RowInfo {
                    kind: RowKind::Signal,
                    depth: 1,
                    name: "out[7:0]".into(),
                    path: Some("top.alu.out[7:0]".into()),
                    format: Some("hex".into()),
                    shift: Some("+10 ns".into()),
                    missing: false,
                },
            ]),
            ..Reply::ok()
        };
        let line = encode(&rows);
        assert!(
            line.contains("{\"kind\":\"group\",\"depth\":0,\"name\":\"alu\"}"),
            "{line}"
        );
        assert_eq!(decode::<Reply>(&line).unwrap(), rows);
        // A reply from a window that knows none of this still reads.
        let old: Reply = decode(r#"{"id":1,"ok":true,"count":2}"#).unwrap();
        assert_eq!(old.signals, None);
    }

    #[test]
    fn signals_of_lists_scopes_and_globs() {
        let h = sample();
        let paths = |patterns: &[&str], recursive: bool| {
            let patterns: Vec<String> = patterns.iter().map(|p| p.to_string()).collect();
            let listed = signals_of(&h, &patterns, recursive);
            let warnings = listed.warnings();
            (
                listed.vars.into_iter().map(|v| h.var_path(v)).collect::<Vec<_>>(),
                warnings,
            )
        };
        assert_eq!(paths(&[], false).0.len(), 6);
        assert_eq!(
            paths(&["top.cpu"], false),
            (vec!["top.cpu.pc[31:0]".into(), "top.cpu.valid".into()], vec![])
        );
        assert_eq!(paths(&["top.cpu"], true).0.len(), 4);
        assert_eq!(
            paths(&["top.**.valid", "top.cpu.valid", "nope"], false),
            (
                vec![
                    "top.cpu.valid".into(),
                    "top.cpu.alu.valid".into(),
                    "top.mem.valid".into()
                ],
                vec!["nothing matches \"nope\"".into()]
            )
        );
    }

    #[test]
    fn signals_of_warns_about_scopes_without_signals() {
        let mut b = HierarchyBuilder::new();
        b.push_scope("tb", ScopeKind::Module);
        b.push_scope("dut", ScopeKind::Module);
        b.add_var(var("clk", 0, None));
        b.pop_scope();
        b.pop_scope();
        let h = b.finish();
        let listed = signals_of(&h, &["tb".into()], false);
        assert!(listed.vars.is_empty());
        assert!(listed.unmatched.is_empty());
        let warnings = listed.warnings();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].starts_with("tb has no signals of its own"));
        let listed = signals_of(&h, &["tb".into()], true);
        assert_eq!((listed.vars.len(), listed.warnings().len()), (1, 0));
    }

    #[test]
    fn replies_leave_out_empty_fields() {
        assert_eq!(encode(&Reply::ok().with_id(Some(3))), "{\"id\":3,\"ok\":true}\n");
        let reply: Reply = decode(r#"{"ok":false,"error":"no file open"}"#).unwrap();
        assert_eq!(reply, Reply::error("no file open"));
    }

    #[test]
    fn times_resolve_in_the_timescale() {
        let tf = TimeFormat::new(Some(Timescale {
            factor: 1,
            unit: TimeUnit::Ps,
        }));
        assert_eq!(TimeArg::from("1.5ns").resolve(&tf), Ok(1500));
        assert_eq!(TimeArg::from("42").resolve(&tf), Ok(42));
        assert_eq!(TimeArg::Ticks(9).resolve(&tf), Ok(9));
        assert!(TimeArg::from("soon").resolve(&tf).is_err());
        assert_eq!(TimeArg::from("42.0").resolve(&tf), Ok(42));
        assert!(
            TimeArg::from("1.5")
                .resolve(&tf)
                .unwrap_err()
                .contains("whole number of ticks")
        );
        // Finer than a tick rounds to the nearest one.
        assert_eq!(TimeArg::from("1.2346ns").resolve(&tf), Ok(1235));
        assert_eq!(TimeArg::from("1.2344ns").resolve(&tf), Ok(1234));
    }

    #[test]
    fn times_outside_the_file_clamp_with_a_warning() {
        let tf = TimeFormat::new(Some(Timescale {
            factor: 1,
            unit: TimeUnit::Ns,
        }));
        let span = Span { start: 100, end: 6000 };
        assert_eq!(clamp_time(100, span, &tf), (100, None));
        assert_eq!(clamp_time(6000, span, &tf), (6000, None));
        assert_eq!(
            clamp_time(10_000_000, span, &tf),
            (6000, Some("10 ms is past the end at 6 us".into()))
        );
        assert_eq!(
            clamp_time(5, span, &tf),
            (100, Some("5 ns is before the start at 100 ns".into()))
        );
    }

    #[test]
    fn exact_paths_and_scopes() {
        let h = sample();
        let m = matched(&h, &["top.cpu.pc", "top.cpu.alu", "top.clk", "top.nope"]);
        assert_eq!(var_paths(&h, &m), ["top.cpu.pc[31:0]", "scope top.cpu.alu", "top.clk"]);
        assert_eq!(m.unmatched, ["top.nope"]);
    }

    #[test]
    fn single_star_stays_in_one_scope() {
        let h = sample();
        let m = matched(&h, &["top.cpu.*"]);
        assert_eq!(var_paths(&h, &m), ["top.cpu.pc[31:0]", "top.cpu.valid"]);
        let m = matched(&h, &["top.*.valid"]);
        assert_eq!(var_paths(&h, &m), ["top.cpu.valid", "top.mem.valid"]);
    }

    #[test]
    fn double_star_crosses_scopes() {
        let h = sample();
        let m = matched(&h, &["top.**.valid"]);
        assert_eq!(
            var_paths(&h, &m),
            ["top.cpu.valid", "top.cpu.alu.valid", "top.mem.valid"]
        );
        let m = matched(&h, &["**.o?t"]);
        assert_eq!(var_paths(&h, &m), ["top.cpu.alu.out[7:0]"]);
        assert_eq!(matched(&h, &["top.**"]).items.len(), 6);
    }

    #[test]
    fn globs_match_names_with_or_without_ranges() {
        let h = sample();
        assert_eq!(var_paths(&h, &matched(&h, &["top.*.pc"])), ["top.cpu.pc[31:0]"]);
        assert_eq!(var_paths(&h, &matched(&h, &["top.*.pc[31:0]"])), ["top.cpu.pc[31:0]"]);
    }

    /// Array elements declared one by one, as `regs[5] [31:0]`, are the
    /// members `[0]` to `[11]` of a scope `regs`.
    #[test]
    fn array_elements_match_by_index() {
        let mut b = HierarchyBuilder::new();
        b.push_scope("top", ScopeKind::Module);
        b.push_scope("regs", ScopeKind::Module);
        for i in 0..12 {
            b.add_var(var(&format!("[{i}]"), i, Some((31, 0))));
        }
        b.pop_scope();
        b.pop_scope();
        let h = b.finish();
        let m = matched(
            &h,
            &["top.regs.[5]", "top.regs[10]", "top.regs.[1][15:0]", "top.regs[12]"],
        );
        assert_eq!(
            var_paths(&h, &m),
            ["top.regs.[5][31:0]", "top.regs.[10][31:0]", "top.regs.[1][31:0]"]
        );
        assert_eq!(m.unmatched, ["top.regs[12]"]);
        assert_eq!(
            var_paths(&h, &matched(&h, &["top.regs.*1]"])),
            ["top.regs.[1][31:0]", "top.regs.[11][31:0]"]
        );
    }

    #[test]
    fn repeats_are_dropped_and_order_follows_the_patterns() {
        let h = sample();
        let m = matched(&h, &["top.mem.valid", "top.**.valid", "top.cpu", "top.cpu"]);
        assert_eq!(
            var_paths(&h, &m),
            ["top.mem.valid", "top.cpu.valid", "top.cpu.alu.valid", "scope top.cpu"]
        );
        assert!(matched(&h, &["*.nothing"]).items.is_empty());
    }

    #[test]
    fn row_paths_match_patterns() {
        assert!(path_matches("top.cpu.pc", "top.cpu.pc[31:0]"));
        assert!(path_matches("top.cpu.pc[15:0]", "top.cpu.pc[31:0]"));
        assert!(path_matches("top.*.pc", "top.cpu.pc[31:0]"));
        assert!(path_matches("top.**.valid", "top.cpu.alu.valid"));
        assert!(path_matches("**", "top.clk"));
        assert!(!path_matches("top.*.valid", "top.cpu.alu.valid"));
        assert!(!path_matches("top.cpu", "top.cpu.pc[31:0]"));
        // Brackets in scopes are part of their names.
        assert!(path_matches("top.gen[0].state", "top.gen[0].state"));
        assert!(!path_matches("top.gen[0].state", "top.gen[1].state"));
        assert!(!path_matches("top.gen[0].state", "top.gen[0].other"));
        assert!(!path_matches("top.gen", "top.gen[2].x.y"));
        assert!(path_matches("top.gen[1].pc", "top.gen[1].pc[31:0]"));
        assert!(path_matches("top.gen[*].pc", "top.gen[1].pc[31:0]"));
        // One bit of a vector is a signal of its own.
        assert!(!path_matches("top.x[3]", "top.x[2]"));
        assert!(path_matches("top.x", "top.x[3]"));
        // An array element's index is its name, not a bit range.
        assert!(path_matches("top.regs.[5]", "top.regs.[5][31:0]"));
        assert!(path_matches("top.regs.[5][15:0]", "top.regs.[5][31:0]"));
        assert!(!path_matches("top.regs.[5]", "top.regs.[0][31:0]"));
        assert!(!path_matches("top.regs.[1]", "top.regs.[10][31:0]"));
        // And may be written as the dump declares it.
        assert!(path_matches("top.regs[5]", "top.regs.[5][31:0]"));
        assert!(path_matches("top.regs[5][15:0]", "top.regs.[5][31:0]"));
        assert!(path_matches("top.mem[2][5]", "top.mem.[2].[5][7:0]"));
        assert!(!path_matches("top.regs[5]", "top.regs.[0][31:0]"));
        assert!(!path_matches("top.mem[2][5]", "top.mem.[5].[2][7:0]"));
    }

    #[test]
    fn wildcards() {
        assert!(wildcard("*", ""));
        assert!(wildcard("a*c", "abbbc"));
        assert!(wildcard("a?c", "abc"));
        assert!(!wildcard("a?c", "ac"));
        assert!(wildcard("*valid*", "in_valid_q"));
        assert!(!wildcard("valid", "valid_q"));
    }
}
