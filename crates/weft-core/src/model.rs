//! Format independent hierarchy model.
//!
//! Every loader copies its scopes and variables into this arena so the rest of
//! Weft never depends on a specific backend.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

/// Simulation time in timescale ticks.
pub type Time = u64;

macro_rules! id_type {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(pub u32);

        impl $name {
            pub fn index(self) -> usize {
                self.0 as usize
            }
        }
    };
}

id_type!(
    /// Index of a scope in [`Hierarchy`].
    ScopeId
);
id_type!(
    /// Index of a variable in [`Hierarchy`].
    VarId
);
id_type!(
    /// Index of a stored waveform. Aliased variables share one signal.
    SignalId
);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TimeUnit {
    Zs,
    As,
    Fs,
    Ps,
    Ns,
    Us,
    Ms,
    S,
}

impl TimeUnit {
    pub const ALL: [TimeUnit; 8] = [
        TimeUnit::Zs,
        TimeUnit::As,
        TimeUnit::Fs,
        TimeUnit::Ps,
        TimeUnit::Ns,
        TimeUnit::Us,
        TimeUnit::Ms,
        TimeUnit::S,
    ];

    /// Power of ten relative to one second.
    pub fn exponent(self) -> i32 {
        match self {
            TimeUnit::Zs => -21,
            TimeUnit::As => -18,
            TimeUnit::Fs => -15,
            TimeUnit::Ps => -12,
            TimeUnit::Ns => -9,
            TimeUnit::Us => -6,
            TimeUnit::Ms => -3,
            TimeUnit::S => 0,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            TimeUnit::Zs => "zs",
            TimeUnit::As => "as",
            TimeUnit::Fs => "fs",
            TimeUnit::Ps => "ps",
            TimeUnit::Ns => "ns",
            TimeUnit::Us => "us",
            TimeUnit::Ms => "ms",
            TimeUnit::S => "s",
        }
    }
}

/// The duration of one tick, for example `10 ps`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timescale {
    pub factor: u32,
    pub unit: TimeUnit,
}

impl Default for Timescale {
    fn default() -> Self {
        Self {
            factor: 1,
            unit: TimeUnit::Ps,
        }
    }
}

impl fmt::Display for Timescale {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.factor, self.unit.label())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScopeKind {
    Module,
    Task,
    Function,
    Begin,
    Fork,
    Generate,
    Struct,
    Union,
    Class,
    Interface,
    Package,
    Program,
    Array,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VarKind {
    Wire,
    Reg,
    Logic,
    Bit,
    Integer,
    Real,
    Parameter,
    Event,
    String,
    Enum,
    Time,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Unknown,
    Input,
    Output,
    InOut,
    Other,
}

/// How a variable's values are stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    /// A bit vector of the given width. Width 1 is a plain wire.
    Bits(u32),
    Real,
    String,
    Event,
}

impl Encoding {
    pub fn is_single_bit(self) -> bool {
        self == Encoding::Bits(1)
    }
}

/// Maps bit patterns (msb first, as text) to enum literal names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EnumMap {
    pub name: String,
    pub literals: Vec<(String, String)>,
}

impl EnumMap {
    pub fn lookup(&self, bits: &str) -> Option<&str> {
        self.literals
            .iter()
            .find(|(pattern, _)| pattern.trim_start_matches('0') == bits.trim_start_matches('0'))
            .map(|(_, name)| name.as_str())
    }
}

#[derive(Clone, Debug)]
pub struct Scope {
    pub name: Arc<str>,
    pub kind: ScopeKind,
    pub parent: Option<ScopeId>,
    pub scopes: Vec<ScopeId>,
    pub vars: Vec<VarId>,
}

#[derive(Clone, Debug)]
pub struct Var {
    pub name: Arc<str>,
    pub scope: Option<ScopeId>,
    pub kind: VarKind,
    pub direction: Direction,
    pub encoding: Encoding,
    /// Declared bit range as `(msb, lsb)`, for example `(7, 0)`.
    pub range: Option<(i64, i64)>,
    pub signal: SignalId,
    pub enum_map: Option<Arc<EnumMap>>,
}

impl Var {
    /// The name with its bit range, for example `data[7:0]`.
    pub fn display_name(&self) -> String {
        match self.range {
            Some((msb, lsb)) if msb != lsb || self.encoding != Encoding::Bits(1) => {
                format!("{}[{msb}:{lsb}]", self.name)
            }
            Some((msb, _)) => format!("{}[{msb}]", self.name),
            None => self.name.to_string(),
        }
    }

    pub fn width(&self) -> Option<u32> {
        match self.encoding {
            Encoding::Bits(w) => Some(w),
            _ => None,
        }
    }
}

/// Builds a [`Hierarchy`] depth first.
#[derive(Default)]
pub struct HierarchyBuilder {
    h: Hierarchy,
    stack: Vec<ScopeId>,
}

impl HierarchyBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_scope(&mut self, name: &str, kind: ScopeKind) -> ScopeId {
        let id = ScopeId(self.h.scopes.len() as u32);
        let parent = self.stack.last().copied();
        self.h.scopes.push(Scope {
            name: Arc::from(name),
            kind,
            parent,
            scopes: Vec::new(),
            vars: Vec::new(),
        });
        match parent {
            Some(p) => self.h.scopes[p.index()].scopes.push(id),
            None => self.h.top_scopes.push(id),
        }
        self.stack.push(id);
        id
    }

    /// Closes the current scope. One without signals, in it or below it, is
    /// dropped, and its id goes to the next scope pushed. GHW files list every
    /// VHDL package this way, most of them empty.
    pub fn pop_scope(&mut self) {
        let Some(id) = self.stack.pop() else {
            return;
        };
        let scope = &self.h.scopes[id.index()];
        if !scope.vars.is_empty() || !scope.scopes.is_empty() {
            return;
        }
        // Empty children were dropped already, so an empty scope is always
        // the last one pushed and the last child of its parent.
        debug_assert_eq!(id.index(), self.h.scopes.len() - 1);
        let siblings = match scope.parent {
            Some(p) => &mut self.h.scopes[p.index()].scopes,
            None => &mut self.h.top_scopes,
        };
        siblings.pop();
        self.h.scopes.pop();
    }

    pub fn add_var(&mut self, mut var: Var) -> VarId {
        let id = VarId(self.h.vars.len() as u32);
        var.scope = self.stack.last().copied();
        match var.scope {
            Some(s) => self.h.scopes[s.index()].vars.push(id),
            None => self.h.top_vars.push(id),
        }
        self.h.signal_count = self.h.signal_count.max(var.signal.0 + 1);
        self.h.vars.push(var);
        id
    }

    pub fn finish(mut self) -> Hierarchy {
        let mut index = HashMap::with_capacity(self.h.vars.len());
        for i in 0..self.h.vars.len() {
            let id = VarId(i as u32);
            index.entry(self.h.var_path(id)).or_insert(id);
        }
        self.h.path_index = index;
        self.h
    }
}

/// A signal name without the bit range at its end: `data` for `data[7:0]` and
/// `x` for `x[3]`. A name that is nothing but brackets, like the array
/// element `[5]`, keeps them.
pub fn strip_range(name: &str) -> &str {
    match name.rfind('[') {
        Some(i) if i > 0 && name.ends_with(']') => &name[..i],
        _ => name,
    }
}

/// The paths Weft may know an array element or array by, when `path` names
/// it the way a dump declares it, as `top.mem[2][5]`. Weft makes each index
/// a member of the array, as in `top.mem.[2].[5]`, but the last brackets may
/// be a bit range, so the indices become members one at a time from the
/// left: `top.mem.[2][5]`, then `top.mem.[2].[5]`. Also returns the path of
/// the outermost array, `top.mem`. `None` when no index follows a name in
/// the last segment.
pub fn array_spellings(path: &str) -> Option<(&str, Vec<String>)> {
    let leaf = path.rfind('.').map_or(0, |i| i + 1);
    let splits: Vec<usize> = path[leaf..]
        .match_indices('[')
        .map(|(i, _)| leaf + i)
        .filter(|&i| i > leaf)
        .collect();
    let first = *splits.first()?;
    let spellings = (1..=splits.len())
        .map(|k| {
            let mut spelled = String::with_capacity(path.len() + k);
            let mut from = 0;
            for &at in &splits[..k] {
                spelled.push_str(&path[from..at]);
                spelled.push('.');
                from = at;
            }
            spelled.push_str(&path[from..]);
            spelled
        })
        .collect();
    Some((&path[..first], spellings))
}

/// Scopes and variables of a loaded waveform.
#[derive(Clone, Debug, Default)]
pub struct Hierarchy {
    scopes: Vec<Scope>,
    vars: Vec<Var>,
    top_scopes: Vec<ScopeId>,
    top_vars: Vec<VarId>,
    signal_count: u32,
    path_index: HashMap<String, VarId>,
}

impl Hierarchy {
    pub fn scope(&self, id: ScopeId) -> &Scope {
        &self.scopes[id.index()]
    }

    pub fn var(&self, id: VarId) -> &Var {
        &self.vars[id.index()]
    }

    pub fn top_scopes(&self) -> &[ScopeId] {
        &self.top_scopes
    }

    pub fn top_vars(&self) -> &[VarId] {
        &self.top_vars
    }

    pub fn scope_count(&self) -> usize {
        self.scopes.len()
    }

    pub fn var_count(&self) -> usize {
        self.vars.len()
    }

    pub fn signal_count(&self) -> usize {
        self.signal_count as usize
    }

    pub fn var_ids(&self) -> impl Iterator<Item = VarId> + '_ {
        (0..self.vars.len() as u32).map(VarId)
    }

    /// Dotted path of a scope, for example `top.cpu.alu`.
    pub fn scope_path(&self, id: ScopeId) -> String {
        let mut parts = Vec::new();
        let mut cur = Some(id);
        while let Some(s) = cur {
            let scope = self.scope(s);
            parts.push(scope.name.as_ref());
            cur = scope.parent;
        }
        parts.reverse();
        parts.join(".")
    }

    /// Dotted path of a variable including its bit range, for example
    /// `top.cpu.pc[31:0]`. This is the stable key used by view files.
    pub fn var_path(&self, id: VarId) -> String {
        let var = self.var(id);
        match var.scope {
            Some(s) => format!("{}.{}", self.scope_path(s), var.display_name()),
            None => var.display_name(),
        }
    }

    /// [`Hierarchy::resolve_path`] for paths written as Weft writes them.
    fn resolve_written_path(&self, path: &str) -> Option<VarId> {
        if let Some(id) = self.path_index.get(path) {
            return Some(*id);
        }
        // What `path` names in the variable's scope, if it is in that scope.
        let leaf = |id: VarId| match self.var(id).scope {
            Some(s) => path.strip_prefix(self.scope_path(s).as_str())?.strip_prefix('.'),
            None => Some(path),
        };
        let find = |name_of: fn(&str) -> &str| {
            self.var_ids().find(|&id| {
                path.contains(&*self.var(id).name) && leaf(id).is_some_and(|l| name_of(l) == &*self.var(id).name)
            })
        };
        find(|leaf| leaf).or_else(|| find(strip_range))
    }

    /// Finds a variable by the path [`Hierarchy::var_path`] produces. Falls
    /// back to the variable's name without a bit range, and then to the
    /// name with another range, so a view keeps working when a bus changes
    /// width. A name may itself end in brackets, like the array element
    /// `[5]` in `top.regs.[5][31:0]`, so the literal name is tried first.
    /// An array element is also found by the path the dump declares it
    /// with, `top.regs[5]`, as GTKWave save files name it.
    pub fn resolve_path(&self, path: &str) -> Option<VarId> {
        self.resolve_written_path(path).or_else(|| {
            let (array, spellings) = array_spellings(path)?;
            self.resolve_scope_as_written(array)?;
            spellings.iter().find_map(|p| self.resolve_written_path(p))
        })
    }

    /// Finds a scope by the path [`Hierarchy::scope_path`] produces, or by
    /// the path the dump declares an array with, `top.mem[2]` for
    /// `top.mem.[2]`.
    pub fn resolve_scope(&self, path: &str) -> Option<ScopeId> {
        self.resolve_scope_as_written(path).or_else(|| {
            let (_, spellings) = array_spellings(path)?;
            self.resolve_scope_as_written(spellings.last()?)
        })
    }

    fn resolve_scope_as_written(&self, path: &str) -> Option<ScopeId> {
        let mut segments = path.split('.');
        let named = |ids: &[ScopeId], name: &str| ids.iter().copied().find(|&s| &*self.scope(s).name == name);
        let mut cur = named(&self.top_scopes, segments.next()?)?;
        for segment in segments {
            cur = named(&self.scope(cur).scopes, segment)?;
        }
        Some(cur)
    }

    /// All variables below a scope, depth first.
    pub fn vars_below(&self, id: ScopeId) -> Vec<VarId> {
        let mut out = Vec::new();
        let mut stack = vec![id];
        while let Some(s) = stack.pop() {
            let scope = self.scope(s);
            out.extend_from_slice(&scope.vars);
            stack.extend(scope.scopes.iter().rev());
        }
        out
    }
}

/// For dotted paths that end in the same name, the scopes in front of that
/// name that tell each one apart: the fewest trailing scopes no other path
/// ends with, like `cpu.` for `top.cpu.state` beside `top.uart0.state`.
/// `None` for a path with no scope, one that the others match in full, or
/// one whose only twins are copies of the same path.
pub fn distinct_prefixes(paths: &[&str]) -> Vec<Option<String>> {
    let parts: Vec<Vec<&str>> = paths.iter().map(|p| p.split('.').collect()).collect();
    parts
        .iter()
        .map(|p| {
            let others: Vec<&Vec<&str>> = parts.iter().filter(|q| *q != p).collect();
            if others.is_empty() {
                return None;
            }
            (2..=p.len()).find_map(|k| {
                let tail = &p[p.len() - k..];
                others
                    .iter()
                    .all(|q| !q.ends_with(tail))
                    .then(|| format!("{}.", tail[..k - 1].join(".")))
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixes_tell_same_named_paths_apart() {
        let p = |paths: &[&str]| distinct_prefixes(paths);
        assert_eq!(
            p(&["top.cpu.state", "top.uart0.state"]),
            [Some("cpu.".into()), Some("uart0.".into())]
        );
        // Only as many scopes as it takes, for each path on its own.
        assert_eq!(
            p(&["a.x.s", "b.x.s", "c.y.s"]),
            [Some("a.x.".into()), Some("b.x.".into()), Some("y.".into())]
        );
        // A path that is the tail of another needs every scope it has.
        assert_eq!(p(&["x.s", "a.x.s"]), [None, Some("a.x.".into())]);
        assert_eq!(p(&["s", "a.s"]), [None, Some("a.".into())]);
        // The same signal twice says nothing new.
        assert_eq!(p(&["a.s", "a.s"]), [None, None]);
        assert_eq!(
            p(&["a.s", "a.s", "b.s"]),
            [Some("a.".into()), Some("a.".into()), Some("b.".into())]
        );
    }

    fn var(name: &str, signal: u32, width: u32, range: Option<(i64, i64)>) -> Var {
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

    fn sample() -> Hierarchy {
        let mut b = HierarchyBuilder::new();
        b.push_scope("top", ScopeKind::Module);
        b.add_var(var("clk", 0, 1, None));
        b.push_scope("cpu", ScopeKind::Module);
        b.add_var(var("pc", 1, 32, Some((31, 0))));
        b.add_var(var("clk", 0, 1, None));
        b.pop_scope();
        b.pop_scope();
        b.finish()
    }

    #[test]
    fn scopes_without_signals_are_dropped() {
        let mut b = HierarchyBuilder::new();
        b.push_scope("std_logic_1164", ScopeKind::Package);
        b.pop_scope();
        b.push_scope("tb", ScopeKind::Module);
        b.push_scope("empty", ScopeKind::Begin);
        b.push_scope("nested", ScopeKind::Begin);
        b.pop_scope();
        b.pop_scope();
        b.push_scope("dut", ScopeKind::Module);
        b.add_var(var("clk", 0, 1, None));
        b.pop_scope();
        b.pop_scope();
        b.push_scope("textio", ScopeKind::Package);
        b.pop_scope();
        let h = b.finish();

        assert_eq!(h.scope_count(), 2);
        let names = |ids: &[ScopeId]| ids.iter().map(|&s| h.scope(s).name.to_string()).collect::<Vec<_>>();
        assert_eq!(names(h.top_scopes()), ["tb"]);
        assert_eq!(names(&h.scope(h.top_scopes()[0]).scopes), ["dut"]);
        let clk = h.resolve_path("tb.dut.clk").unwrap();
        assert_eq!(h.scope_path(h.var(clk).scope.unwrap()), "tb.dut");
    }

    #[test]
    fn paths_round_trip() {
        let h = sample();
        assert_eq!(h.var_path(VarId(1)), "top.cpu.pc[31:0]");
        assert_eq!(h.resolve_path("top.cpu.pc[31:0]"), Some(VarId(1)));
        assert_eq!(h.resolve_path("top.clk"), Some(VarId(0)));
        assert_eq!(h.resolve_path("top.missing"), None);
    }

    #[test]
    fn scopes_resolve_by_path() {
        let h = sample();
        let cpu = h.resolve_scope("top.cpu").unwrap();
        assert_eq!(h.scope_path(cpu), "top.cpu");
        assert_eq!(h.resolve_scope("top"), Some(h.top_scopes()[0]));
        assert_eq!(h.resolve_scope("top.cpu.pc"), None);
        assert_eq!(h.resolve_scope("cpu"), None);
    }

    #[test]
    fn resolve_ignores_changed_width() {
        let h = sample();
        assert_eq!(h.resolve_path("top.cpu.pc[15:0]"), Some(VarId(1)));
    }

    #[test]
    fn width_fallback_stays_in_the_named_scope() {
        let mut b = HierarchyBuilder::new();
        b.push_scope("top", ScopeKind::Module);
        for (i, name) in ["gen[0]", "gen[1]"].into_iter().enumerate() {
            b.push_scope(name, ScopeKind::Generate);
            b.add_var(var("data", i as u32, 8, Some((7, 0))));
            b.pop_scope();
        }
        b.pop_scope();
        let h = b.finish();
        assert_eq!(h.resolve_path("top.gen[1].data"), Some(VarId(1)));
        assert_eq!(h.resolve_path("top.gen[1].data[3:0]"), Some(VarId(1)));
        assert_eq!(h.resolve_path("top.gen[2].data"), None);
    }

    #[test]
    fn arrays_are_spelled_with_their_indices_as_members() {
        let spelled = |p| array_spellings(p).map(|(a, s)| (a.to_string(), s));
        assert_eq!(
            spelled("top.regs[5]"),
            Some(("top.regs".into(), vec!["top.regs.[5]".into()]))
        );
        assert_eq!(
            spelled("top.mem[2][5][7:0]"),
            Some((
                "top.mem".into(),
                vec![
                    "top.mem.[2][5][7:0]".into(),
                    "top.mem.[2].[5][7:0]".into(),
                    "top.mem.[2].[5].[7:0]".into()
                ]
            ))
        );
        assert_eq!(
            spelled("top.mem.[2][5]"),
            Some(("top.mem.[2]".into(), vec!["top.mem.[2].[5]".into()]))
        );
        assert_eq!(spelled("top.gen[0].pc"), None);
        assert_eq!(spelled("top.regs.[5]"), None);
    }

    #[test]
    fn array_elements_resolve_as_the_dump_declares_them() {
        let mut b = HierarchyBuilder::new();
        b.push_scope("top", ScopeKind::Module);
        b.add_var(var("pc", 0, 32, Some((31, 0))));
        b.push_scope("mem", ScopeKind::Array);
        for (i, outer) in ["[2]", "[3]"].into_iter().enumerate() {
            b.push_scope(outer, ScopeKind::Array);
            b.add_var(var("[5]", i as u32 + 1, 8, Some((7, 0))));
            b.pop_scope();
        }
        b.pop_scope();
        b.pop_scope();
        let h = b.finish();
        let path = |p| h.resolve_path(p).map(|v| h.var_path(v));
        assert_eq!(path("top.mem[3][5]").as_deref(), Some("top.mem.[3].[5][7:0]"));
        assert_eq!(path("top.mem[3][5][7:0]").as_deref(), Some("top.mem.[3].[5][7:0]"));
        assert_eq!(path("top.mem.[2][5]").as_deref(), Some("top.mem.[2].[5][7:0]"));
        assert_eq!(path("top.mem[4][5]"), None);
        assert_eq!(path("top.mem[2]"), None, "a scope");
        assert_eq!(path("top.pc[3]").as_deref(), Some("top.pc[31:0]"), "a bit of a vector");
        let mem2 = h.resolve_scope("top.mem[2]").map(|s| h.scope_path(s));
        assert_eq!(mem2.as_deref(), Some("top.mem.[2]"));
        assert_eq!(h.resolve_scope("top.mem[2][5]"), None, "a signal");
    }

    #[test]
    fn aliases_share_signals() {
        let h = sample();
        assert_eq!(h.var(VarId(0)).signal, h.var(VarId(2)).signal);
        assert_eq!(h.signal_count(), 2);
        assert_eq!(h.vars_below(h.top_scopes()[0]), vec![VarId(0), VarId(1), VarId(2)]);
    }
}
