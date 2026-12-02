//! Fuzzy search over full variable paths.

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str, Utf32String};

use crate::model::{Hierarchy, VarId};

/// Prebuilt haystacks for one hierarchy. Building costs one string per
/// variable, so do it once per load and off the UI thread.
pub struct SearchIndex {
    entries: Vec<(VarId, Utf32String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchHit {
    pub var: VarId,
    pub score: u32,
    /// Matched char positions in [`Hierarchy::var_path`], sorted.
    pub indices: Vec<u32>,
}

impl SearchIndex {
    pub fn new(h: &Hierarchy) -> Self {
        // nucleo's path mode gives a bonus after '/'. Hierarchy paths use '.',
        // so the haystack swaps them. Both have one char, so indices line up.
        let entries = h
            .var_ids()
            .map(|id| (id, Utf32String::from(h.var_path(id).replace('.', "/"))))
            .collect();
        Self { entries }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The best `limit` matches, best first. Ties keep hierarchy order.
    pub fn search(&self, query: &str, limit: usize) -> Vec<SearchHit> {
        let query = query.trim().replace('.', "/");
        if query.is_empty() {
            return Vec::new();
        }
        let mut matcher = Matcher::new(Config::DEFAULT.match_paths());
        let pattern = Pattern::parse(&query, CaseMatching::Smart, Normalization::Smart);

        let mut scored: Vec<(u32, usize)> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(i, (_, hay))| {
                pattern
                    .score(hay.slice(..), &mut matcher)
                    .map(|score| (score, i))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        scored.truncate(limit);

        let mut indices = Vec::new();
        scored
            .into_iter()
            .map(|(score, i)| {
                let (var, hay) = &self.entries[i];
                indices.clear();
                let hay: Utf32Str = hay.slice(..);
                pattern.indices(hay, &mut matcher, &mut indices);
                indices.sort_unstable();
                indices.dedup();
                SearchHit {
                    var: *var,
                    score,
                    indices: indices.clone(),
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::model::{Direction, Encoding, HierarchyBuilder, ScopeKind, SignalId, Var, VarKind};

    fn var(name: &str, signal: u32) -> Var {
        Var {
            name: Arc::from(name),
            scope: None,
            kind: VarKind::Wire,
            direction: Direction::Unknown,
            encoding: Encoding::Bits(1),
            range: None,
            signal: SignalId(signal),
            enum_map: None,
        }
    }

    #[test]
    fn finds_and_ranks() {
        let mut b = HierarchyBuilder::new();
        b.push_scope("top", ScopeKind::Module);
        b.add_var(var("clk", 0));
        b.push_scope("alu", ScopeKind::Module);
        b.add_var(var("carry_out", 1));
        b.add_var(var("clk", 0));
        b.pop_scope();
        b.pop_scope();
        let h = b.finish();
        let idx = SearchIndex::new(&h);

        let hits = idx.search("alu.clk", 10);
        assert_eq!(hits[0].var, VarId(2));
        assert_eq!(hits[0].indices.len(), 7, "the dot matches too");

        let hits = idx.search("carry", 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(h.var_path(hits[0].var), "top.alu.carry_out");

        assert!(idx.search("   ", 10).is_empty());
        assert!(idx.search("nothing", 10).is_empty());
    }
}
