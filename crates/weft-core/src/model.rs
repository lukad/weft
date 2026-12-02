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

    /// Finds a variable by the path [`Hierarchy::var_path`] produces. Falls
    /// back to a match without the bit range, so a view keeps working when a
    /// bus changes width.
    pub fn resolve_path(&self, path: &str) -> Option<VarId> {
        if let Some(id) = self.path_index.get(path) {
            return Some(*id);
        }
        let base = path.split_once('[').map_or(path, |(b, _)| b);
        self.var_ids().find(|&id| {
            let p = self.var_path(id);
            p.split_once('[').map_or(p.as_str(), |(b, _)| b) == base
        })
    }

    /// Finds a scope by the path [`Hierarchy::scope_path`] produces.
    pub fn resolve_scope(&self, path: &str) -> Option<ScopeId> {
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

#[cfg(test)]
mod tests {
    use super::*;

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
    fn aliases_share_signals() {
        let h = sample();
        assert_eq!(h.var(VarId(0)).signal, h.var(VarId(2)).signal);
        assert_eq!(h.signal_count(), 2);
        assert_eq!(h.vars_below(h.top_scopes()[0]), vec![VarId(0), VarId(1), VarId(2)]);
    }
}
