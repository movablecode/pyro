//! ed-16a1: pure decision helpers for the sidebar file tree model.
//!
//! The tree itself lives in [`super::workspace::Workspace`]: `sidebar_items`
//! is the flattened list of *visible* rows (lazily read from disk on refresh,
//! dirs-first case-insensitive, project exclude rules applied) and
//! `expanded_dirs` is the expansion state. This module holds only the
//! fs-free decisions so they can be unit-tested: which directories a
//! "reveal current file" must expand, whether expanding changed anything,
//! and the row scroll that keeps the selected row visible (used by the
//! sidebar UI wiring, ed-16a2).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// `file` lies strictly under `root` — on a component boundary, so the
/// sibling `/a/bc/x.rs` is NOT under the root `/a/b`.
fn is_strict_child(file: &Path, root: &Path) -> bool {
    file.strip_prefix(root)
        .is_ok_and(|rel| rel.components().next().is_some())
}

/// The directories to expand so `file` appears as a sidebar row under one
/// of `roots`: the containing root first, then each intermediate directory
/// in root-to-leaf order (never `file` itself). Empty when `file` is not
/// strictly under any root — a reveal of such a path must do nothing.
/// Multi-root workspaces reveal under the FIRST containing root.
pub fn reveal_dirs(roots: &[PathBuf], file: &Path) -> Vec<PathBuf> {
    let Some(root) = roots.iter().find(|r| is_strict_child(file, r)) else {
        return Vec::new();
    };
    let rel: Vec<_> = file.strip_prefix(root).unwrap().components().collect();
    let mut dirs = Vec::with_capacity(rel.len());
    let mut cur = root.clone();
    dirs.push(cur.clone());
    for comp in &rel[..rel.len() - 1] {
        cur.push(comp.as_os_str());
        dirs.push(cur.clone());
    }
    dirs
}

/// Insert every directory into `expanded`; true when anything was added.
pub fn expand_into(expanded: &mut HashSet<PathBuf>, dirs: &[PathBuf]) -> bool {
    let mut changed = false;
    for d in dirs {
        // insert() first so short-circuiting never skips an insert.
        if expanded.insert(d.clone()) {
            changed = true;
        }
    }
    changed
}

/// Top-row scroll that keeps `selected` visible in a `viewport`-row window
/// currently starting at `scroll`: unchanged when already visible, otherwise
/// the MINIMUM scroll — up to the selection (row lands on top) or down so
/// the selection lands on the last visible row. `viewport` 0 behaves as 1.
pub fn scroll_rows_for(selected: usize, scroll: usize, viewport: usize) -> usize {
    let viewport = viewport.max(1);
    if selected < scroll {
        selected
    } else if selected >= scroll + viewport {
        selected - viewport + 1
    } else {
        scroll
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn reveal_dirs_full_chain_root_to_leaf() {
        let dirs = reveal_dirs(&[p("/w")], &p("/w/src/editor/deep.rs"));
        assert_eq!(dirs, vec![p("/w"), p("/w/src"), p("/w/src/editor")]);
        // Direct child of the root needs only the root expanded.
        assert_eq!(reveal_dirs(&[p("/w")], &p("/w/top.rs")), vec![p("/w")]);
    }

    #[test]
    fn reveal_dirs_requires_strict_containment() {
        // Outside every root.
        assert!(reveal_dirs(&[p("/w")], &p("/elsewhere/x.rs")).is_empty());
        // The root itself is already a row, not "under" it.
        assert!(reveal_dirs(&[p("/w")], &p("/w")).is_empty());
        // Prefix look-alike sibling: /a/bc is NOT under root /a/b.
        assert!(reveal_dirs(&[p("/a/b")], &p("/a/bc/x.rs")).is_empty());
    }

    #[test]
    fn reveal_dirs_multi_root_picks_first_containing_root() {
        let dirs = reveal_dirs(&[p("/w1"), p("/w2")], &p("/w2/pkg/a.rs"));
        assert_eq!(dirs, vec![p("/w2"), p("/w2/pkg")]);
    }

    #[test]
    fn expand_into_reports_whether_it_changed() {
        let mut set = HashSet::new();
        let dirs = vec![p("/w"), p("/w/src")];
        assert!(expand_into(&mut set, &dirs));
        // Second time nothing is new...
        assert!(!expand_into(&mut set, &dirs));
        // ...but one new dir still counts as a change, without skipping inserts.
        assert!(expand_into(&mut set, &[p("/w"), p("/w/other")]));
        assert!(set.contains(&p("/w/other")));
        assert!(!expand_into(&mut set, &[]));
    }

    #[test]
    fn scroll_rows_for_minimal_keep_visible() {
        // Already inside the window: untouched.
        assert_eq!(scroll_rows_for(5, 4, 10), 4);
        assert_eq!(scroll_rows_for(13, 4, 10), 4); // last visible row
        // Above the window: scroll up exactly to the selection.
        assert_eq!(scroll_rows_for(2, 4, 10), 2);
        // Below the window: selection lands on the last visible row.
        assert_eq!(scroll_rows_for(20, 4, 10), 11);
        // Degenerate viewport 1: selection is the only row.
        assert_eq!(scroll_rows_for(7, 4, 0), 7);
        assert_eq!(scroll_rows_for(7, 7, 1), 7);
    }
}
