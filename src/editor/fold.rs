//! st-07a: pure indentation-based code-fold model.
//!
//! A block STARTS at a non-blank line whose next non-blank line is indented
//! deeper; its body runs to the last line before the next non-blank line at
//! the start's indent or shallower. Blank lines never end a block. The model
//! holds only folded block starts; visibility/painting is st-07b's job.
//! Deliberately knows nothing about ropes or the UI so it stays unit-testable.

use std::collections::BTreeSet;

/// A tab counts as this many columns (matches `expand_selection_to_indentation`).
pub const TAB_WIDTH: usize = 4;

/// Indent of a line's first character; `None` for blank/whitespace-only lines.
pub fn indent_of(line: &str) -> Option<usize> {
    let mut indent = 0usize;
    for ch in line.chars() {
        match ch {
            ' ' => indent += 1,
            '\t' => indent += TAB_WIDTH,
            '\n' | '\r' => return None, // nothing but whitespace so far
            _ => return Some(indent),
        }
    }
    None // whitespace-only line (and the rope's trailing "" line)
}

/// `(start, end)` of the indent block opened at `start`, or `None` if that
/// line holds no deeper block below it (nothing to fold).
pub fn block_end(lines: &[&str], start: usize) -> Option<usize> {
    let ind = indent_of(lines.get(start)?)?;
    let mut end = start;
    for (l, line) in lines.iter().enumerate().skip(start + 1) {
        match indent_of(line) {
            Some(i) if i > ind => end = l,
            Some(_) => break, // next line at/under the start's indent
            None => {}        // blank: stays inside until a shallower line
        }
    }
    (end > start).then_some(end)
}

/// The block to act on for a caret on `line`: the line itself when it opens
/// a block, else the NEAREST (innermost) enclosing block. `None` at top level.
pub fn block_at(lines: &[&str], line: usize) -> Option<(usize, usize)> {
    if let Some(e) = block_end(lines, line) {
        return Some((line, e));
    }
    (0..line.min(lines.len())).rev().find_map(|s| {
        block_end(lines, s).filter(|&e| line <= e).map(|e| (s, e))
    })
}

/// 1-based nesting level of the block starting at `start` (a top-level block
/// is 1). Counts how many other blocks enclose `start`.
pub fn level_of_block(lines: &[&str], start: usize) -> usize {
    (0..start)
        .filter(|&s| block_end(lines, s).is_some_and(|e| start <= e))
        .count()
        + 1
}

/// Every foldable block start at nesting level `level` (1-based).
pub fn blocks_at_level(lines: &[&str], level: usize) -> Vec<usize> {
    (0..lines.len())
        .filter(|&s| block_end(lines, s).is_some())
        .filter(|&s| level_of_block(lines, s) == level)
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // st-07a: returned by toggle(); st-07b render pass consumes it
pub enum FoldAction {
    Folded,
    Unfolded,
}

/// The set of currently folded block starts. Line indices are the model's
/// only state; [`FoldModel::prune`] reconciles them with the text after edits.
#[derive(Debug, Clone, Default)]
pub struct FoldModel {
    starts: BTreeSet<usize>,
}

impl FoldModel {
    pub fn fold(&mut self, start: usize) -> bool {
        self.starts.insert(start)
    }
    pub fn unfold(&mut self, start: usize) -> bool {
        self.starts.remove(&start)
    }
    #[cfg_attr(not(test), allow(dead_code))] // st-07b gutter click
    pub fn toggle(&mut self, start: usize) -> FoldAction {
        if self.starts.remove(&start) {
            FoldAction::Unfolded
        } else {
            self.starts.insert(start);
            FoldAction::Folded
        }
    }
    #[cfg_attr(not(test), allow(dead_code))] // st-07b gutter glyph
    pub fn is_folded(&self, start: usize) -> bool {
        self.starts.contains(&start)
    }
    #[cfg_attr(not(test), allow(dead_code))] // st-07b status-bar fold count
    pub fn fold_count(&self) -> usize {
        self.starts.len()
    }
    pub fn unfold_all(&mut self) -> usize {
        let n = self.starts.len();
        self.starts.clear();
        n
    }
    /// Drop starts that no longer open a block (`block_end(lines, s)` false,
    /// e.g. after an edit removed the body). Keeps parent/child folds intact.
    #[allow(dead_code)] // wired via Buffer::prune_folds; edit hook lands with st-07b
    pub fn prune(&mut self, lines: &[&str]) {
        self.starts
            .retain(|&s| block_end(lines, s).is_some_and(|e| e >= s));
    }
    /// `line` is inside a folded body when some folded start precedes it and
    /// its body reaches it (folded starts never hide their own header line).
    #[cfg_attr(not(test), allow(dead_code))] // st-07b paint skip
    pub fn is_hidden(&self, line: usize, body: impl Fn(usize) -> Option<usize>) -> bool {
        self.starts
            .range(..line)
            .rev()
            .any(|&s| body(s).is_some_and(|e| line <= e))
    }

    /// Body lines hidden by the current folds (bodies of every folded start;
    /// a fold nested in a folded fold hides nothing extra).
    #[cfg_attr(not(test), allow(dead_code))] // st-07b render pass
    pub fn hidden_lines(&self, mut body: impl FnMut(usize) -> Option<usize>) -> BTreeSet<usize> {
        let mut hidden = BTreeSet::new();
        for &s in &self.starts {
            if let Some(e) = body(s) {
                hidden.extend(s + 1..=e);
            }
        }
        hidden
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRC: &[&str] = &[
        "fn a() {",       // 0 level-1 block -> 4 (the `}` at indent 0 ends it)
        "    if x {",     // 1 level-2 block -> 2
        "        b();",   // 2
        "    }",          // 3
        "    tail();",    // 4 still inside 0
        "}",              // 5
        "",               // 6 blank
        "fn c() {",       // 7 level-1 block -> 8
        "\td();",         // 8
        "}",              // 9
        "flat();",        // 10 not foldable
    ];

    #[test]
    fn indent_of_counts_tabs_and_blanks() {
        assert_eq!(indent_of("abc"), Some(0));
        assert_eq!(indent_of("  a\tb"), Some(2));
        assert_eq!(indent_of("\t a"), Some(TAB_WIDTH + 1));
        assert_eq!(indent_of(""), None);
        assert_eq!(indent_of("   \n"), None);
        assert_eq!(indent_of("x\n"), Some(0));
    }

    #[test]
    fn block_end_bounds_and_foldability() {
        assert_eq!(block_end(SRC, 0), Some(4)); // through tail(), NOT the indent-0 `}`
        assert_eq!(block_end(SRC, 1), Some(2));
        assert_eq!(block_end(SRC, 7), Some(8)); // tab-indented body
        assert_eq!(block_end(SRC, 2), None);    // nothing deeper below
        assert_eq!(block_end(SRC, 10), None);
        assert_eq!(block_end(SRC, 100), None);  // out of range
    }

    #[test]
    fn block_at_prefers_own_block_then_innermost_ancestor() {
        assert_eq!(block_at(SRC, 0), Some((0, 4)));
        assert_eq!(block_at(SRC, 2), Some((1, 2))); // inside the if
        assert_eq!(block_at(SRC, 4), Some((0, 4))); // inside fn, past the if
        assert_eq!(block_at(SRC, 8), Some((7, 8)));
        assert_eq!(block_at(SRC, 10), None);        // top level
    }

    #[test]
    fn levels_and_fold_all_level() {
        assert_eq!(level_of_block(SRC, 0), 1);
        assert_eq!(level_of_block(SRC, 1), 2);
        assert_eq!(blocks_at_level(SRC, 1), vec![0, 7]);
        assert_eq!(blocks_at_level(SRC, 2), vec![1]);
        assert_eq!(blocks_at_level(SRC, 3), Vec::<usize>::new());
    }

    #[test]
    fn model_fold_unfold_toggle_and_unfold_all() {
        let mut m = FoldModel::default();
        assert!(m.fold(0));
        assert!(!m.fold(0)); // idempotent
        assert_eq!(m.toggle(0), FoldAction::Unfolded);
        assert_eq!(m.toggle(0), FoldAction::Folded);
        assert!(m.fold(7));
        assert_eq!(m.fold_count(), 2);
        assert_eq!(m.unfold_all(), 2);
        assert_eq!(m.fold_count(), 0);
        assert_eq!(m.unfold_all(), 0); // nothing left
    }

    #[test]
    fn hidden_lines_and_is_hidden() {
        let mut m = FoldModel::default();
        m.fold(0);
        let body = |s: usize| block_end(SRC, s);
        let hidden = m.hidden_lines(body);
        assert!(!hidden.contains(&0)); // the header stays visible
        assert!((1..=4).all(|l| hidden.contains(&l)));
        assert!(!hidden.contains(&5)); // the closer stays visible
        assert!(!hidden.contains(&7));
        assert!(m.is_hidden(2, body));
        assert!(!m.is_hidden(0, body));
        assert!(!m.is_hidden(7, body));
        // folding a NESTED block then unfolding the parent keeps the child
        m.fold(1);
        assert!(m.unfold(0));
        assert!(!m.is_hidden(0, body));
        assert!(m.is_hidden(2, body));
        assert!(!m.is_hidden(4, body));
    }

    #[test]
    fn prune_drops_dead_starts_only() {
        let mut m = FoldModel::default();
        m.fold(0);
        m.fold(10); // flat();, not a block
        m.prune(SRC);
        assert!(m.is_folded(0));
        assert!(!m.is_folded(10));
    }
}
