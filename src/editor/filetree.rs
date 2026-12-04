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

use super::workspace::SidebarItem;

/// `file` lies strictly under `root` — on a component boundary, so the
/// sibling `/a/bc/x.rs` is NOT under the root `/a/b`.
pub fn is_strict_child(file: &Path, root: &Path) -> bool {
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

/// ed-16a2: keyboard keys the sidebar tree handles while focused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NavKey {
    Up,
    Down,
    Left,
    Right,
    Enter,
    Home,
    End,
}

/// What the app must DO for a sidebar key press. `Select` moves the row
/// selection, `Toggle` flips the directory's expansion (the row itself
/// stays at the same index), `Open` opens the selected file for real
/// (not preview). `Keep` = consume, change nothing.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Nav {
    Select(usize),
    Toggle(usize),
    Open(usize),
    Keep,
}

/// Move a row selection by `delta`, clamped to `0..count-1`. With no
/// selection yet both directions land on the first row. `None` only for
/// an empty list.
pub fn move_row(selected: Option<usize>, count: usize, delta: i32) -> Option<usize> {
    if count == 0 {
        return None;
    }
    // Nothing selected yet: the first mover picks the first row.
    let idx = selected.map_or(0, |s| s as i64 + delta as i64);
    Some(idx.clamp(0, count as i64 - 1) as usize)
}

/// Index of the parent directory row of `items[idx]`: the closest earlier
/// row with a smaller depth (the flattened visible tree guarantees the
/// ancestor directly precedes its subtree). `None` for root rows and
/// out-of-range indices.
pub fn parent_row(items: &[SidebarItem], idx: usize) -> Option<usize> {
    let depth = items.get(idx)?.depth;
    if depth == 0 {
        return None;
    }
    (0..idx).rev().find(|&i| items[i].depth < depth)
}

/// Sidebar tree navigation decision (Sublime/VS Code semantics):
/// Up/Down/Home/End move the row selection; Right expands a collapsed
/// dir, else moves into an expanded dir's first child; Left collapses an
/// expanded dir, else selects its parent; Enter opens a file, else
/// toggles a dir. Nothing is ever selected while the list is empty or
/// nothing is selected (except the row movers, which pick the first row).
pub fn nav(items: &[SidebarItem], selected: Option<usize>, key: NavKey) -> Nav {
    let count = items.len();
    if count == 0 {
        return Nav::Keep;
    }
    match key {
        NavKey::Up => move_row(selected, count, -1).map_or(Nav::Keep, Nav::Select),
        NavKey::Down => move_row(selected, count, 1).map_or(Nav::Keep, Nav::Select),
        NavKey::Home => Nav::Select(0),
        NavKey::End => Nav::Select(count - 1),
        _ => {
            let Some(sel) = selected else { return Nav::Keep };
            let Some(item) = items.get(sel) else { return Nav::Keep };
            match key {
                NavKey::Right => {
                    if !item.is_dir {
                        Nav::Keep
                    } else if !item.expanded {
                        Nav::Toggle(sel)
                    } else if items
                        .get(sel + 1)
                        .is_some_and(|next| next.depth > item.depth)
                    {
                        Nav::Select(sel + 1)
                    } else {
                        Nav::Keep // expanded but empty (or rows unread)
                    }
                }
                NavKey::Left => {
                    if item.is_dir && item.expanded {
                        Nav::Toggle(sel)
                    } else {
                        parent_row(items, sel).map_or(Nav::Keep, Nav::Select)
                    }
                }
                NavKey::Enter => {
                    if item.is_dir {
                        Nav::Toggle(sel)
                    } else {
                        Nav::Open(sel)
                    }
                }
                _ => Nav::Keep,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    fn row(name: &str, is_dir: bool, depth: usize, expanded: bool) -> SidebarItem {
        SidebarItem {
            name: name.into(),
            path: PathBuf::from(name),
            is_dir,
            depth,
            expanded,
        }
    }

    /// w/  w/src(>)  w/src/a.rs  w/src/b/  w/top.rs  (flat visible rows)
    fn tree() -> Vec<SidebarItem> {
        vec![
            row("w", true, 0, true),
            row("w/src", true, 1, true),
            row("w/src/a.rs", false, 2, false),
            row("w/src/b", true, 2, false),
            row("w/top.rs", false, 1, false),
        ]
    }

    #[test]
    fn nav_row_movers_clamp_and_pick_first()
    {
        let t = tree();
        // No selection yet: Up/Down pick the first row.
        assert_eq!(nav(&t, None, NavKey::Down), Nav::Select(0));
        assert_eq!(nav(&t, None, NavKey::Up), Nav::Select(0));
        assert_eq!(nav(&t, None, NavKey::Enter), Nav::Keep);
        // Clamps at both ends; Home/End jump.
        assert_eq!(nav(&t, Some(0), NavKey::Up), Nav::Select(0));
        assert_eq!(nav(&t, Some(4), NavKey::Down), Nav::Select(4));
        assert_eq!(nav(&t, Some(2), NavKey::End), Nav::Select(4));
        assert_eq!(nav(&t, Some(2), NavKey::Home), Nav::Select(0));
        assert_eq!(nav(&t, Some(9), NavKey::Down), Nav::Select(4)); // stale -> clamp
        assert_eq!(nav(&t, Some(9), NavKey::Enter), Nav::Keep); // stale, no-op
        assert_eq!(nav(&[], Some(0), NavKey::Down), Nav::Keep); // empty tree
        assert_eq!(move_row(Some(1), 0, 1), None);
    }

    #[test]
    fn nav_right_expands_then_descends_left_collapses_then_ascends()
    {
        let t = tree();
        // Right on a collapsed dir expands it.
        assert_eq!(nav(&t, Some(3), NavKey::Right), Nav::Toggle(3));
        // Right on an expanded dir moves into its first child.
        assert_eq!(nav(&t, Some(1), NavKey::Right), Nav::Select(2));
        // Right on an expanded dir with no visible child: stays.
        let mut collapsed_root = tree();
        collapsed_root[0].expanded = false;
        assert_eq!(nav(&collapsed_root, Some(0), NavKey::Right), Nav::Toggle(0));
        let expanded_empty = vec![row("w", true, 0, true)];
        assert_eq!(nav(&expanded_empty, Some(0), NavKey::Right), Nav::Keep);
        // Right on a file does nothing.
        assert_eq!(nav(&t, Some(2), NavKey::Right), Nav::Keep);
        // Left on an expanded dir collapses it.
        assert_eq!(nav(&t, Some(1), NavKey::Left), Nav::Toggle(1));
        // Left on a collapsed dir / a file selects its parent row.
        assert_eq!(nav(&t, Some(3), NavKey::Left), Nav::Select(1));
        assert_eq!(nav(&t, Some(2), NavKey::Left), Nav::Select(1));
        assert_eq!(nav(&t, Some(4), NavKey::Left), Nav::Select(0));
        // Left on an expanded root collapses it (nowhere above to ascend).
        assert_eq!(nav(&t, Some(0), NavKey::Left), Nav::Toggle(0));
        let mut root_collapsed = tree();
        root_collapsed[0].expanded = false;
        assert_eq!(nav(&root_collapsed, Some(0), NavKey::Left), Nav::Keep);
    }

    #[test]
    fn nav_enter_opens_files_toggles_dirs()
    {
        let t = tree();
        assert_eq!(nav(&t, Some(2), NavKey::Enter), Nav::Open(2));
        assert_eq!(nav(&t, Some(4), NavKey::Enter), Nav::Open(4));
        assert_eq!(nav(&t, Some(1), NavKey::Enter), Nav::Toggle(1));
        assert_eq!(nav(&t, Some(0), NavKey::Enter), Nav::Toggle(0));
    }

    #[test]
    fn parent_row_walks_to_nearest_shallower_row()
    {
        let t = tree();
        assert_eq!(parent_row(&t, 2), Some(1)); // a.rs -> src
        assert_eq!(parent_row(&t, 4), Some(0)); // top.rs -> w
        assert_eq!(parent_row(&t, 0), None); // root
        assert_eq!(parent_row(&t, 9), None); // out of range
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
