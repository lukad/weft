//! A bounded undo and redo stack. It holds whole states, not commands: the
//! state before each edit goes on the undo stack, and stepping back trades
//! the current state for it.

use std::collections::VecDeque;

/// How much memory a state costs, in whatever unit the budget uses.
pub trait Weight {
    fn weight(&self) -> usize;
}

pub struct History<T> {
    undo: VecDeque<T>,
    redo: Vec<T>,
    max_steps: usize,
    /// Total weight kept across both stacks. The oldest steps go first.
    budget: usize,
}

impl<T: Weight> History<T> {
    pub fn new(max_steps: usize, budget: usize) -> Self {
        Self {
            undo: VecDeque::new(),
            redo: Vec::new(),
            max_steps,
            budget,
        }
    }

    /// Records the state from before an edit. A new edit ends the redo trail.
    pub fn push(&mut self, before: T) {
        self.redo.clear();
        self.undo.push_back(before);
        self.trim();
    }

    /// Trades `current` for the state before the last edit.
    pub fn undo(&mut self, current: T) -> Option<T> {
        let before = self.undo.pop_back()?;
        self.redo.push(current);
        Some(before)
    }

    /// Trades `current` for the state the last undo left.
    pub fn redo(&mut self, current: T) -> Option<T> {
        let after = self.redo.pop()?;
        self.undo.push_back(current);
        self.trim();
        Some(after)
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }

    /// Drops the oldest undo steps past the step limit or the budget. The
    /// newest step stays even when it alone is over budget.
    fn trim(&mut self) {
        let mut total: usize = self.undo.iter().chain(&self.redo).map(Weight::weight).sum();
        while self.undo.len() > self.max_steps || (total > self.budget && self.undo.len() > 1) {
            if let Some(old) = self.undo.pop_front() {
                total -= old.weight();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{History, Weight};

    impl Weight for (u32, usize) {
        fn weight(&self) -> usize {
            self.1
        }
    }

    #[test]
    fn undo_and_redo_trade_states() {
        let mut h = History::new(10, 100);
        // States 1 and 2 came before two edits, 3 is current.
        h.push((1, 1));
        h.push((2, 1));
        assert_eq!(h.undo((3, 1)), Some((2, 1)));
        assert_eq!(h.undo((2, 1)), Some((1, 1)));
        assert_eq!(h.undo((1, 1)), None);
        assert_eq!(h.redo((1, 1)), Some((2, 1)));
        assert_eq!(h.redo((2, 1)), Some((3, 1)));
        assert!(!h.can_redo());
    }

    #[test]
    fn a_new_edit_ends_the_redo_trail() {
        let mut h = History::new(10, 100);
        h.push((1, 1));
        h.undo((2, 1));
        assert!(h.can_redo());
        h.push((1, 1));
        assert!(!h.can_redo());
    }

    #[test]
    fn oldest_steps_go_first() {
        let mut h = History::new(3, 100);
        for i in 0..5 {
            h.push((i, 1));
        }
        assert_eq!(h.undo((5, 1)), Some((4, 1)));
        assert_eq!(h.undo((4, 1)), Some((3, 1)));
        assert_eq!(h.undo((3, 1)), Some((2, 1)));
        assert_eq!(h.undo((2, 1)), None);

        // By weight: three states of 40 do not fit in 100, so the first goes.
        let mut h = History::new(10, 100);
        for i in 0..3 {
            h.push((i, 40));
        }
        assert_eq!(h.undo((3, 40)), Some((2, 40)));
        assert_eq!(h.undo((2, 40)), Some((1, 40)));
        assert_eq!(h.undo((1, 40)), None);

        // A single step over budget is still kept.
        let mut h = History::new(10, 100);
        h.push((0, 500));
        assert!(h.can_undo());
    }
}
