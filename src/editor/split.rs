//! ed-17a: split view layout MODEL (pure, no window/rendering).
//!
//! A split view is a binary tree: either a `Leaf` (one pane showing a
//! buffer) or a `Split` (two child nodes side by side, `LeftRight` or
//! `TopBottom`, with the first child's share as an integer percentage —
//! deterministic rounding, no floats). `SplitViews` pairs the layout with
//! per-pane view state (caret/selection anchor/scroll) so several panes
//! can show the SAME buffer with independent carets: the renderer
//! (ed-17b) `apply`s a pane's view before drawing/typing and `capture`s
//! it back when leaving the pane.
#![allow(dead_code)] // model lands first; ed-17b wires the renderer

use std::collections::BTreeMap;

use super::buffer::Buffer;

/// Direction a split divides its container.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Direction {
    LeftRight,
    TopBottom,
}

/// Screen rect of one pane inside the split container (px).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Rect {
    pub pane: u32,
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl Rect {
    pub fn contains(&self, x: u32, y: u32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

/// First child's share of a split, in percent. Dividers stay grabbable.
pub const MIN_PCT: u32 = 10;
pub const MAX_PCT: u32 = 90;

/// Layout tree node.
#[derive(Clone, Debug)]
pub enum Node {
    Leaf { pane: u32 },
    Split {
        direction: Direction,
        /// First child's share in percent, always within MIN_PCT..=MAX_PCT.
        first_pct: u32,
        first: Box<Node>,
        second: Box<Node>,
    },
}

/// Split layout: tree + focused pane. Pane ids are handed out by `split`.
#[derive(Clone, Debug)]
pub struct SplitLayout {
    pub root: Node,
    next_pane: u32,
    pub active: u32,
}

impl SplitLayout {
    /// One pane filling the container.
    pub fn new() -> Self {
        SplitLayout { root: Node::Leaf { pane: 0 }, next_pane: 1, active: 0 }
    }

    /// Pane ids in layout order (left->right / top->bottom, depth-first).
    pub fn panes(&self) -> Vec<u32> {
        fn walk(node: &Node, out: &mut Vec<u32>) {
            match node {
                Node::Leaf { pane } => out.push(*pane),
                Node::Split { first, second, .. } => {
                    walk(first, out);
                    walk(second, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.root, &mut out);
        out
    }

    pub fn contains(&self, pane: u32) -> bool {
        self.panes().contains(&pane)
    }

    /// Split `pane` in `dir`: the original stays the first child (left/top),
    /// a fresh pane id becomes the second. Returns the new id; None for an
    /// unknown pane. Nesting is always allowed (splitting a pane whose
    /// parent split already runs the same way just nests another split).
    pub fn split(&mut self, pane: u32, dir: Direction) -> Option<u32> {
        if !self.contains(pane) {
            return None;
        }
        let new = self.next_pane;
        self.next_pane += 1;
        let node = Node::Split {
            direction: dir,
            first_pct: 50,
            first: Box::new(Node::Leaf { pane }),
            second: Box::new(Node::Leaf { pane: new }),
        };
        replace_leaf(&mut self.root, pane, node);
        Some(new) // focus stays on the original pane
    }

    /// Close a pane, collapsing its parent split (the sibling takes the
    /// space). Returns the pane that should take focus — the neighbour
    /// filling the closed pane's reading-order slot; None means the last
    /// pane closed and the split view itself should go away. Unknown panes
    /// are a no-op that keeps the current focus.
    pub fn close(&mut self, pane: u32) -> Option<u32> {
        if !self.contains(pane) {
            return Some(self.active);
        }
        if matches!(self.root, Node::Leaf { .. }) {
            return None; // last pane
        }
        let list = self.panes();
        let idx = list.iter().position(|p| *p == pane).unwrap_or(0);
        remove_leaf(&mut self.root, pane);
        let after = self.panes();
        self.active = after[idx.min(after.len() - 1)];
        Some(self.active)
    }

    /// First/next pane in reading order (wraps).
    pub fn focus_next(&mut self) {
        self.cycle(1);
    }
    pub fn focus_prev(&mut self) {
        self.cycle(-1);
    }
    fn cycle(&mut self, step: i64) {
        let list = self.panes();
        if list.is_empty() {
            return;
        }
        let pos = list.iter().position(|p| *p == self.active).unwrap_or(0);
        let n = list.len() as i64;
        let next = (((pos as i64 + step) % n) + n) % n;
        self.active = list[next as usize];
    }

    pub fn set_active(&mut self, pane: u32) -> bool {
        if self.contains(pane) {
            self.active = pane;
            true
        } else {
            false
        }
    }

    /// Grow the side containing `pane` by `delta_pct` percentage points at
    /// its nearest ancestor split (clamped to MIN_PCT..=MAX_PCT, sign
    /// flipped automatically when the pane hangs on the second side).
    /// Returns whether the fraction changed.
    pub fn adjust(&mut self, pane: u32, delta_pct: i32) -> bool {
        match find_pct(&mut self.root, pane) {
            Some((pct, second_side)) => {
                let d = if second_side { -delta_pct } else { delta_pct };
                let want = (*pct as i64 + d as i64).clamp(MIN_PCT as i64, MAX_PCT as i64) as u32;
                if want != *pct {
                    *pct = want;
                    return true;
                }
                false
            }
            None => false,
        }
    }

    /// Pane rects filling (0,0,w,h). Rounding: the first child gets
    /// floor(size * pct / 100), kept at >= 1px while the container has
    /// >= 2px; the second gets the remainder, so rects always tile the
    /// > container exactly (nested splits too).
    pub fn rects(&self, w: u32, h: u32) -> Vec<Rect> {
        let mut out = Vec::new();
        fill_rects(&self.root, Rect { pane: u32::MAX, x: 0, y: 0, w, h }, &mut out);
        out
    }

    /// Divider bars for the same container as `rects`: one `thickness`-px
    /// bar per split node, sitting on the child boundary (the bar occupies
    /// the last `thickness` pixels of the FIRST child's side, so it never
    /// eats the second child's first pixel). Parent bars come before their
    /// children's. Coordinates are container-relative `(x, y, w, h)`; empty
    /// for a single pane. Bars too thin for their container are dropped
    /// (tiny windows never underflow).
    pub fn dividers(&self, w: u32, h: u32, thickness: u32) -> Vec<(u32, u32, u32, u32)> {
        fn walk(
            node: &Node,
            x: u32,
            y: u32,
            w: u32,
            h: u32,
            t: u32,
            out: &mut Vec<(u32, u32, u32, u32)>,
        ) {
            if let Node::Split { direction, first_pct, first, second } = node {
                let (fw, fh) = split_size(w, h, *direction, *first_pct);
                match direction {
                    Direction::LeftRight => {
                        let tc = t.min(fw).min(w - fw);
                        if tc > 0 {
                            out.push((x + fw - tc, y, tc, h));
                        }
                        walk(first, x, y, fw, h, t, out);
                        walk(second, x + fw, y, w - fw, h, t, out);
                    }
                    Direction::TopBottom => {
                        let tc = t.min(fh).min(h - fh);
                        if tc > 0 {
                            out.push((x, y + fh - tc, w, tc));
                        }
                        walk(first, x, y, w, fh, t, out);
                        walk(second, x, y + fh, w, h - fh, t, out);
                    }
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.root, 0, 0, w, h, thickness, &mut out);
        out
    }

    /// ed-17b2b: divider grab for the mouse. Walks split nodes in exactly
    /// the order `dividers()` pushes its bars (parent before children), so
    /// the returned index indexes the vec from `dividers(w, h, t)`. A point
    /// within `slack` px of a child boundary (either side) grabs it; when
    /// nested boundaries are both in range (tiny containers) the nearest
    /// one wins. None when nothing is close enough (or outside w x h).
    pub fn divider_at(&self, x: u32, y: u32, w: u32, h: u32, slack: u32) -> Option<usize> {
        // Local coordinates are SIGNED: a point outside a child's half
        // must never grab that child's dividers (saturating subtraction
        // would wrap it back inside).
        // h-02c3b: the walk's cursor + accumulator live in one state struct, so
        // the recursion carries only (node, container rect) instead of the old
        // 8-argument signature.
        struct Walk {
            slack: u32,
            idx: usize,
            best: Option<(u32, usize)>,
        }
        impl Walk {
            fn visit(&mut self, node: &Node, x: i64, y: i64, w: u32, h: u32) {
                if let Node::Split { direction, first_pct, first, second } = node {
                    let mine = self.idx;
                    self.idx += 1;
                    // Child coordinates are child-container local (like pane_at):
                    // an LR split offsets its children on x, a TB split on y.
                    let (fw, fh) = split_size(w, h, *direction, *first_pct);
                    if x >= 0 && y >= 0 && x < w as i64 && y < h as i64 {
                        let dist = match *direction {
                            Direction::LeftRight => (x - fw as i64).unsigned_abs() as u32,
                            Direction::TopBottom => (y - fh as i64).unsigned_abs() as u32,
                        };
                        if dist <= self.slack && self.best.is_none_or(|(bd, _)| dist < bd) {
                            self.best = Some((dist, mine));
                        }
                    }
                    match *direction {
                        Direction::LeftRight => {
                            self.visit(first, x, y, fw, h);
                            self.visit(second, x - fw as i64, y, w - fw, h);
                        }
                        Direction::TopBottom => {
                            self.visit(first, x, y, w, fh);
                            self.visit(second, x, y - fh as i64, w, h - fh);
                        }
                    }
                }
            }
        }
        if x >= w || y >= h {
            return None;
        }
        let mut walk = Walk { slack, idx: 0, best: None };
        walk.visit(&self.root, x as i64, y as i64, w, h);
        walk.best.map(|(_, i)| i)
    }

    /// ed-17b2b: drag-resize. Sets the split at hit `index` (from
    /// `divider_at`, same container size) so its boundary follows the
    /// pointer point (x, y): `first_pct` = point / axis, clamped to
    /// MIN_PCT..=MAX_PCT, so the divider lands under the cursor (within
    /// pixel rounding). Returns whether the fraction changed.
    pub fn divider_drag(&mut self, x: u32, y: u32, w: u32, h: u32, index: usize) -> bool {
        // Descend along the pointer path, but consume divider indices for
        // skipped subtrees too (indices are pre-order over ALL splits).
        fn walk<'a>(
            node: &'a mut Node,
            x: u32,
            y: u32,
            w: u32,
            h: u32,
            idx: &mut usize,
            index: usize,
        ) -> Option<(&'a mut u32, Direction, u32, u32)> {
            if let Node::Split { direction, first_pct, first, second } = node {
                let mine = *idx;
                *idx += 1;
                if mine == index {
                    return Some((first_pct, *direction, w, h));
                }
                let (fw, fh) = split_size(w, h, *direction, *first_pct);
                match *direction {
                    Direction::LeftRight => {
                        if x < fw {
                            walk(first, x, y, fw, h, idx, index)
                        } else {
                            *idx += count_splits(first);
                            walk(second, x - fw, y, w - fw, h, idx, index)
                        }
                    }
                    Direction::TopBottom => {
                        if y < fh {
                            walk(first, x, y, w, fh, idx, index)
                        } else {
                            *idx += count_splits(first);
                            walk(second, x, y - fh, w, h - fh, idx, index)
                        }
                    }
                }
            } else {
                None
            }
        }
        let mut idx = 0;
        match walk(&mut self.root, x, y, w, h, &mut idx, index) {
            Some((pct, dir, axis_w, axis_h)) => {
                let (axis, point) =
                    if dir == Direction::LeftRight { (axis_w, x) } else { (axis_h, y) };
                if axis < 2 {
                    return false;
                }
                let want =
                    (point as i64 * 100 / axis as i64).clamp(MIN_PCT as i64, MAX_PCT as i64) as u32;
                if want != *pct {
                    *pct = want;
                    return true;
                }
                false
            }
            None => false,
        }
    }

    /// Pane under a container point; None outside the container. A point
    /// exactly on a divider belongs to the second side.
    pub fn pane_at(&self, x: u32, y: u32, w: u32, h: u32) -> Option<u32> {
        if x >= w || y >= h {
            return None;
        }
        let mut node = &self.root;
        let (mut lx, mut ly, mut cw, mut ch) = (x, y, w, h);
        loop {
            match node {
                Node::Leaf { pane } => return Some(*pane),
                Node::Split { direction, first_pct, first, second } => {
                    let (fw, fh) = split_size(cw, ch, *direction, *first_pct);
                    let in_first = match direction {
                        Direction::LeftRight => lx < fw,
                        Direction::TopBottom => ly < fh,
                    };
                    if in_first {
                        if matches!(direction, Direction::LeftRight) {
                            cw = fw;
                        } else {
                            ch = fh;
                        }
                        node = first.as_ref();
                    } else {
                        match direction {
                            Direction::LeftRight => {
                                lx -= fw;
                                cw -= fw;
                            }
                            Direction::TopBottom => {
                                ly -= fh;
                                ch -= fh;
                            }
                        }
                        node = second.as_ref();
                    }
                }
            }
        }
    }
}

impl Default for SplitLayout {
    fn default() -> Self {
        Self::new()
    }
}

/// Pixel size of a split's first child inside a (w, h) container.
fn split_size(w: u32, h: u32, dir: Direction, pct: u32) -> (u32, u32) {
    match dir {
        Direction::LeftRight => {
            let mut first = (w * pct / 100).min(w);
            if w >= 2 {
                first = first.clamp(1, w - 1);
            }
            (first, h)
        }
        Direction::TopBottom => {
            let mut first = (h * pct / 100).min(h);
            if h >= 2 {
                first = first.clamp(1, h - 1);
            }
            (w, first)
        }
    }
}

fn fill_rects(node: &Node, r: Rect, out: &mut Vec<Rect>) {
    match node {
        Node::Leaf { pane } => out.push(Rect { pane: *pane, ..r }),
        Node::Split { direction, first_pct, first, second } => {
            let (fw, fh) = split_size(r.w, r.h, *direction, *first_pct);
            match direction {
                Direction::LeftRight => {
                    fill_rects(first, Rect { pane: u32::MAX, x: r.x, y: r.y, w: fw, h: r.h }, out);
                    fill_rects(second, Rect { pane: u32::MAX, x: r.x + fw, y: r.y, w: r.w - fw, h: r.h }, out);
                }
                Direction::TopBottom => {
                    fill_rects(first, Rect { pane: u32::MAX, x: r.x, y: r.y, w: r.w, h: fh }, out);
                    fill_rects(second, Rect { pane: u32::MAX, x: r.x, y: r.y + fh, w: r.w, h: r.h - fh }, out);
                }
            }
        }
    }
}

fn leaf_is(node: &Node, pane: u32) -> bool {
    matches!(node, Node::Leaf { pane: p } if *p == pane)
}

/// Number of split nodes in a subtree (divider-index arithmetic).
fn count_splits(node: &Node) -> usize {
    match node {
        Node::Leaf { .. } => 0,
        Node::Split { first, second, .. } => 1 + count_splits(first) + count_splits(second),
    }
}

fn contains_node(node: &Node, pane: u32) -> bool {
    match node {
        Node::Leaf { pane: p } => *p == pane,
        Node::Split { first, second, .. } => contains_node(first, pane) || contains_node(second, pane),
    }
}

/// Replace the leaf showing `pane` with `new` (pane is known to exist).
fn replace_leaf(node: &mut Node, pane: u32, new: Node) -> bool {
    match node {
        Node::Leaf { pane: p } => {
            if *p == pane {
                *node = new;
                true
            } else {
                false
            }
        }
        Node::Split { first, second, .. } => {
            if leaf_is(first, pane) {
                **first = new;
                true
            } else if leaf_is(second, pane) {
                **second = new;
                true
            } else if replace_leaf(first, pane, new.clone()) {
                true
            } else {
                replace_leaf(second, pane, new)
            }
        }
    }
}

/// Replace the leaf showing `pane` with its sibling (bottom-up so the
/// enclosing split collapses). Returns whether anything changed.
fn remove_leaf(node: &mut Node, pane: u32) -> bool {
    match node {
        Node::Leaf { .. } => false,
        Node::Split { first, second, .. } => {
            if leaf_is(first, pane) {
                *node = *second.clone();
                true
            } else if leaf_is(second, pane) {
                *node = *first.clone();
                true
            } else if remove_leaf(first, pane) {
                true
            } else {
                remove_leaf(second, pane)
            }
        }
    }
}

/// Nearest ancestor split of `pane`: its `first_pct` and whether the pane
/// hangs on the second side (so the caller can flip the drag sign).
fn find_pct(node: &mut Node, pane: u32) -> Option<(&mut u32, bool)> {
    match node {
        Node::Leaf { .. } => None,
        Node::Split { first_pct, first, second, .. } => {
            let in_first = contains_node(first, pane);
            let in_second = contains_node(second, pane);
            if !in_first && !in_second {
                return None;
            }
            // A deeper (nearer) split wins; this one is only the fallback.
            let deeper = if in_first { find_pct(first, pane) } else { find_pct(second, pane) };
            Some(deeper.unwrap_or((first_pct, in_second)))
        }
    }
}

// ---- per-pane view state ------------------------------------------------

/// One pane's view into a buffer: independent caret/selection/scroll.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PaneView {
    pub cursor_line: usize,
    pub cursor_col: usize,
    pub selection_anchor: Option<usize>,
    pub scroll_row: usize,
    pub scroll_col: usize,
    /// Sticky column for up/down movement across short lines (ed-01 note).
    pub preferred_col: Option<usize>,
    /// ed-17b1: pixel scroll as the renderer keeps it on the Buffer; per
    /// pane so split panes scroll independently. `capture`/`apply` carry it
    /// along with the caret.
    pub scroll_y: f32,
    pub scroll_x: f32,
}

impl PaneView {
    pub fn new() -> Self {
        Self::default()
    }

    /// Take the caret/selection/scroll out of the buffer (leaving the pane).
    pub fn capture(&mut self, buf: &Buffer) {
        self.cursor_line = buf.cursor_line;
        self.cursor_col = buf.cursor_col;
        self.selection_anchor = buf.selection_anchor;
        self.scroll_y = buf.scroll_y;
        self.scroll_x = buf.scroll_x;
    }

    /// Put this pane's caret/selection/scroll into the buffer (entering the pane).
    pub fn apply(&self, buf: &mut Buffer) {
        buf.cursor_line = self.cursor_line;
        buf.cursor_col = self.cursor_col;
        buf.selection_anchor = self.selection_anchor;
        buf.scroll_y = self.scroll_y;
        buf.scroll_x = self.scroll_x;
    }

    /// ed-17b2c: this pane's caret as a char index into `buf` (clamped to
    /// the buffer, line end excludes the line break).
    pub fn caret_char_idx(&self, buf: &Buffer) -> usize {
        let lines = buf.rope.len_lines();
        let line = self.cursor_line.min(lines.saturating_sub(1));
        let start = buf.rope.line_to_char(line);
        let l = buf.rope.line(line);
        let mut len = l.len_chars();
        if len > 0 && l.char(len - 1) == '\n' {
            len -= 1;
            if len > 0 && l.char(len - 1) == '\r' {
                len -= 1;
            }
        }
        start + self.cursor_col.min(len)
    }

    /// ed-17b2c: this pane's selection as an ordered char range (None when
    /// there is no anchor or it sits on the caret).
    pub fn selection_char_range(&self, buf: &Buffer) -> Option<(usize, usize)> {
        let anchor = self.selection_anchor?.min(buf.rope.len_chars());
        let caret = self.caret_char_idx(buf);
        match anchor.cmp(&caret) {
            std::cmp::Ordering::Equal => None,
            std::cmp::Ordering::Less => Some((anchor, caret)),
            std::cmp::Ordering::Greater => Some((caret, anchor)),
        }
    }

    /// Clamp caret/scroll to a buffer with `total_lines` shown in a
    /// `view_rows`-row viewport, keeping the caret visible (scrolling the
    /// view only as far as needed).
    pub fn clamp_to_view(&mut self, total_lines: usize, view_rows: usize) {
        let lines = total_lines.max(1);
        let rows = view_rows.max(1);
        self.cursor_line = self.cursor_line.min(lines - 1);
        self.scroll_row = self.scroll_row.min(lines - 1);
        if self.cursor_line < self.scroll_row {
            self.scroll_row = self.cursor_line;
        } else if self.cursor_line >= self.scroll_row + rows {
            self.scroll_row = self.cursor_line - rows + 1;
        }
    }
}

/// Layout + per-pane views + which buffer each pane shows (several panes
/// may share one buffer id — that is the whole point).
#[derive(Clone, Debug)]
pub struct SplitViews {
    pub layout: SplitLayout,
    buffers: BTreeMap<u32, u32>,
    views: BTreeMap<u32, PaneView>,
}

impl SplitViews {
    /// A split view whose single pane shows `buffer`.
    pub fn new(buffer: u32) -> Self {
        SplitViews {
            layout: SplitLayout::new(),
            buffers: BTreeMap::from([(0, buffer)]),
            views: BTreeMap::from([(0, PaneView::new())]),
        }
    }

    /// Split `pane`; the new pane shows the same buffer and starts at the
    /// same view position, then lives independently.
    pub fn split(&mut self, pane: u32, dir: Direction) -> Option<u32> {
        let buffer = *self.buffers.get(&pane)?;
        let view = *self.views.get(&pane)?;
        let new = self.layout.split(pane, dir)?;
        self.buffers.insert(new, buffer);
        self.views.insert(new, view);
        Some(new)
    }

    /// Close a pane; None = the last pane closed (drop the split view).
    pub fn close(&mut self, pane: u32) -> Option<u32> {
        let focused = self.layout.close(pane);
        if focused.is_none() || !self.layout.contains(pane) {
            self.buffers.remove(&pane);
            self.views.remove(&pane);
        }
        focused
    }

    pub fn view(&self, pane: u32) -> Option<&PaneView> {
        self.views.get(&pane)
    }
    pub fn view_mut(&mut self, pane: u32) -> Option<&mut PaneView> {
        self.views.get_mut(&pane)
    }
    pub fn active_view(&self) -> Option<&PaneView> {
        let p = self.layout.active;
        self.views.get(&p)
    }
    pub fn active_view_mut(&mut self) -> Option<&mut PaneView> {
        let p = self.layout.active;
        self.views.get_mut(&p)
    }
    pub fn buffer_of(&self, pane: u32) -> Option<u32> {
        self.buffers.get(&pane).copied()
    }
}

/// ed-17b2c: render plan of ONE pane. Everything is container-relative
/// pixels (the container is the whole editor area: gutter included, the
/// scrollbar excluded). The renderer paints each pane's gutter + text
/// inside `clip`, so panes never bleed into each other or over a divider.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PanePlan {
    pub pane: u32,
    pub active: bool,
    /// Pane cell exactly as `rects()` tiles it.
    pub cell: Rect,
    /// Paint clip: the cell minus the divider bar on its right/bottom edge.
    pub clip: (u32, u32, u32, u32),
    /// Where the pane's text origin sits (left = after its own gutter, top
    /// = clip top + the editor's top padding).
    pub text_left: f32,
    pub text_top: f32,
    /// Visible text width/height (viewport) inside the clip.
    pub text_w: f32,
    pub text_h: f32,
}

/// Plan every pane of `layout` inside a `w` x `h` container. `gutter_w` is
/// the width reserved at each pane's left for line numbers (0 = none),
/// `pad_left` the extra left padding of the text (the unsplit editor's
/// own left margin is part of `gutter_w`), `pad_top` the top padding,
/// `divider` the bar thickness (same value passed to `dividers`).
pub fn plan_panes(
    layout: &SplitLayout,
    w: u32,
    h: u32,
    gutter_w: f32,
    pad_top: f32,
    divider: u32,
) -> Vec<PanePlan> {
    let bars = layout.dividers(w, h, divider);
    layout
        .rects(w, h)
        .into_iter()
        .map(|cell| {
            let (mut cw, mut ch) = (cell.w, cell.h);
            for &(bx, by, bw, bh) in &bars {
                let overlaps = bx < cell.x + cell.w
                    && bx + bw > cell.x
                    && by < cell.y + cell.h
                    && by + bh > cell.y;
                if !overlaps {
                    continue;
                }
                if bw <= bh {
                    // vertical bar on the pane's right edge
                    if bx >= cell.x {
                        cw = cw.min(bx - cell.x);
                    }
                } else if by >= cell.y {
                    ch = ch.min(by - cell.y);
                }
            }
            let text_w = (cw as f32 - gutter_w).max(0.0);
            let text_h = (ch as f32 - pad_top).max(0.0);
            PanePlan {
                pane: cell.pane,
                active: cell.pane == layout.active,
                cell,
                clip: (cell.x, cell.y, cw, ch),
                text_left: cell.x as f32 + gutter_w,
                text_top: cell.y as f32 + pad_top,
                text_w,
                text_h,
            }
        })
        .collect()
}

/// Clamp a pane's pixel scroll to its own viewport (independent of every
/// other pane showing the same buffer).
/// h-02c3b: named input fields — the old 8 positional floats did not read
/// at the call sites (panes pass their OWN scroll/viewport, never a mix).
#[derive(Debug, Clone, Copy)]
pub struct PaneScroll {
    pub scroll_y: f32,
    pub scroll_x: f32,
    pub content_h: f32,
    pub max_line_w: f32,
    pub viewport_h: f32,
    pub viewport_w: f32,
    pub line_h: f32,
    pub word_wrap: bool,
}

pub fn clamp_pane_scroll(p: &PaneScroll) -> (f32, f32) {
    let max_y = (p.content_h - p.viewport_h + p.line_h).max(0.0);
    let y = p.scroll_y.clamp(0.0, max_y);
    let x = if p.word_wrap {
        0.0
    } else {
        p.scroll_x.clamp(0.0, (p.max_line_w - p.viewport_w + 24.0).max(0.0))
    };
    (y, x)
}

/// Does text-run row `[line_top, line_top+line_h)` (content coordinates)
/// intersect a pane viewport scrolled to `scroll_y` and `viewport_h` tall?
pub fn row_visible(line_top: f32, line_h: f32, scroll_y: f32, viewport_h: f32) -> bool {
    line_top + line_h > scroll_y && line_top < scroll_y + viewport_h
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split2(dir: Direction) -> SplitLayout {
        let mut l = SplitLayout::new();
        assert_eq!(l.split(0, dir), Some(1));
        l
    }

    #[test]
    fn split_and_panes_reading_order() {
        let mut l = split2(Direction::LeftRight);
        assert_eq!(l.panes(), vec![0, 1]); // original stays first
        assert_eq!(l.active, 0); // splitting never steals focus
        assert_eq!(l.split(9, Direction::TopBottom), None); // unknown pane
        // Nesting: split the right pane top/bottom -> reading order 0,1,2.
        assert_eq!(l.split(1, Direction::TopBottom), Some(2));
        assert_eq!(l.panes(), vec![0, 1, 2]);
        assert_eq!(
            l.rects(100, 50),
            vec![
                Rect { pane: 0, x: 0, y: 0, w: 50, h: 50 },
                Rect { pane: 1, x: 50, y: 0, w: 50, h: 25 },
                Rect { pane: 2, x: 50, y: 25, w: 50, h: 25 },
            ]
        );
    }

    #[test]
    fn rects_tile_the_container_including_odd_sizes() {
        for w in [0u32, 1, 2, 3, 7, 101, 1337] {
            let l = split2(Direction::LeftRight);
            let r = l.rects(w, 9);
            assert_eq!(r[0].w + r[1].w, w, "width {w}");
            assert_eq!(r[1].x, r[0].w);
            if w >= 2 {
                assert!(r[0].w >= 1 && r[1].w >= 1);
            }
        }
        let l = split2(Direction::TopBottom);
        let r = l.rects(9, 101); // floor(101*50/100) = 50 / remainder 51
        assert_eq!((r[0].h, r[1].h), (50, 51));
    }

    #[test]
    fn adjust_moves_the_nearest_divider_clamped_and_signed() {
        let mut l = split2(Direction::LeftRight);
        assert!(l.adjust(0, 10)); // grow from the first side
        assert_eq!(l.rects(100, 10)[0].w, 60);
        assert!(l.adjust(1, 10)); // second side: positive delta grows RIGHT
        assert_eq!(l.rects(100, 10)[0].w, 50);
        for _ in 0..20 {
            l.adjust(1, 10);
        }
        assert_eq!(l.rects(100, 10)[0].w, 10); // clamped at MIN_PCT
        for _ in 0..20 {
            l.adjust(1, -10);
        }
        assert_eq!(l.rects(100, 10)[0].w, 90); // clamped at MAX_PCT
        assert!(!l.adjust(9, 10)); // unknown pane
        assert!(!l.adjust(1, 0)); // no change reported
        // Nearest ancestor only: adjusting pane 2 must not move the outer LR.
        let mut l = split2(Direction::LeftRight);
        l.split(1, Direction::TopBottom);
        assert!(l.adjust(2, 20));
        let r = l.rects(100, 100);
        assert_eq!(r[0].w, 50); // outer divider untouched
        assert_eq!(r[1].h, 30); // inner divider moved: pane 2 (second side) grew
        assert_eq!(r[2].y, 30);
    }

    #[test]
    fn pane_at_hit_test_matches_rects() {
        let mut l = split2(Direction::LeftRight);
        l.split(1, Direction::TopBottom);
        assert_eq!(l.pane_at(0, 0, 100, 50), Some(0));
        assert_eq!(l.pane_at(49, 49, 100, 50), Some(0));
        assert_eq!(l.pane_at(50, 0, 100, 50), Some(1)); // boundary belongs to second
        assert_eq!(l.pane_at(99, 24, 100, 50), Some(1));
        assert_eq!(l.pane_at(50, 25, 100, 50), Some(2));
        assert_eq!(l.pane_at(100, 0, 100, 50), None); // outside
        assert_eq!(l.pane_at(0, 50, 100, 50), None);
        assert_eq!(l.pane_at(10, 10, 0, 0), None); // empty container
    }

    #[test]
    fn close_collapses_and_focuses_the_reading_order_neighbour() {
        let mut l = split2(Direction::LeftRight);
        l.split(1, Direction::TopBottom); // 0 | (1 / 2)
        assert_eq!(l.close(2), Some(1)); // fills the closed slot
        assert_eq!(l.panes(), vec![0, 1]);
        match l.root {
            Node::Split { direction, .. } => assert_eq!(direction, Direction::LeftRight),
            _ => panic!("inner split should have collapsed away"),
        }
        assert_eq!(l.close(0), Some(1));
        assert!(matches!(l.root, Node::Leaf { pane: 1 }));
        assert_eq!(l.close(1), None); // last pane
        assert_eq!(l.close(123), Some(1)); // unknown pane: no-op keeps focus
        // Closing the FIRST pane when two remain focuses the new first.
        let mut l = split2(Direction::TopBottom);
        assert_eq!(l.close(0), Some(1));
        assert_eq!(l.active, 1);
    }

    #[test]
    fn focus_cycles_wrap() {
        let mut l = split2(Direction::LeftRight);
        l.split(1, Direction::TopBottom); // panes [0, 1, 2]
        l.set_active(2);
        l.focus_next();
        assert_eq!(l.active, 0); // wraps around the end
        l.focus_prev();
        assert_eq!(l.active, 2); // and back
        assert!(!l.set_active(42));
        let mut solo = SplitLayout::new();
        solo.focus_next();
        solo.focus_prev();
        assert_eq!(solo.active, 0);
    }

    #[test]
    fn views_share_one_buffer_with_independent_carets() {
        let mut sv = SplitViews::new(7);
        let mut buf = Buffer::new(7);
        buf.set_text("one\ntwo\nthree\n");
        // Pane 0 works on line 1 with a selection; capture on leave.
        buf.cursor_line = 1;
        buf.cursor_col = 2;
        buf.selection_anchor = Some(0);
        sv.active_view_mut().unwrap().capture(&buf);
        // Split: the new pane shows the SAME buffer, starting at the same
        // spot, then lives independently.
        let p1 = sv.split(0, Direction::LeftRight).unwrap();
        assert_eq!(sv.buffer_of(0), Some(7));
        assert_eq!(sv.buffer_of(p1), Some(7));
        // Enter pane 1 and move on with a bare caret.
        sv.layout.set_active(p1);
        sv.active_view_mut().unwrap().apply(&mut buf);
        assert_eq!((buf.cursor_line, buf.cursor_col, buf.selection_anchor), (1, 2, Some(0)));
        buf.selection_anchor = None;
        buf.cursor_line = 2;
        buf.cursor_col = 5;
        sv.active_view_mut().unwrap().capture(&buf);
        // Back to pane 0: its caret AND selection anchor come back untouched.
        sv.layout.set_active(0);
        sv.active_view_mut().unwrap().apply(&mut buf);
        assert_eq!((buf.cursor_line, buf.cursor_col, buf.selection_anchor), (1, 2, Some(0)));
        assert_eq!(sv.view(p1).unwrap().cursor_line, 2);
        assert_eq!(sv.view(p1).unwrap().selection_anchor, None);
    }

    #[test]
    fn splitviews_split_and_close_track_buffers_and_views() {
        let mut sv = SplitViews::new(3);
        sv.view_mut(0).unwrap().cursor_line = 12;
        let p1 = sv.split(0, Direction::TopBottom).unwrap();
        assert_eq!(sv.view(p1).unwrap().cursor_line, 12); // copies the position
        assert_eq!(sv.split(9, Direction::LeftRight), None);
        assert_eq!(sv.close(p1), Some(0));
        assert_eq!(sv.view(p1), None); // view state dropped with the pane
        assert_eq!(sv.buffer_of(0), Some(3));
        assert_eq!(sv.close(0), None); // last pane closes the split view
        assert_eq!(sv.view(0), None);
        assert!(sv.active_view().is_none());
    }

    #[test]
    fn dividers_sit_on_the_boundaries() {
        // LR 100 wide: rects boundary at x=50, so the 1px bar is the last
        // pixel of the first pane (matches rects(), not a float midpoint).
        let l = split2(Direction::LeftRight);
        assert_eq!(l.dividers(100, 50, 1), vec![(49, 0, 1, 50)]);
        // TB 50 tall, 3px bar: fh = 25 -> occupies rows 22..25.
        let l = split2(Direction::TopBottom);
        assert_eq!(l.dividers(100, 50, 3), vec![(0, 22, 100, 3)]);
        // A single pane has no dividers at all.
        assert_eq!(SplitLayout::new().dividers(100, 50, 1), Vec::new());
        // Nested: outer LR + inner TB inside the second child; parent bar
        // first, child bar spans only the child's container.
        let mut l = split2(Direction::LeftRight);
        l.split(1, Direction::TopBottom);
        assert_eq!(l.dividers(100, 50, 1), vec![(49, 0, 1, 50), (50, 24, 50, 1)]);
        // Tiny containers: thickness clamps to the narrower side, and a
        // 1px container simply has no room for a bar.
        assert_eq!(split2(Direction::LeftRight).dividers(2, 50, 4), vec![(0, 0, 1, 50)]);
        assert_eq!(split2(Direction::LeftRight).dividers(1, 50, 4), Vec::new());
        assert_eq!(split2(Direction::LeftRight).dividers(0, 0, 1), Vec::new());
    }

    #[test]
    fn divider_at_grabs_the_nearest_boundary_within_slack() {
        let l = split2(Direction::LeftRight);
        // Boundary at x=50 in a 100-wide container.
        assert_eq!(l.divider_at(49, 10, 100, 50, 4), Some(0)); // left side
        assert_eq!(l.divider_at(52, 10, 100, 50, 4), Some(0)); // right side
        assert_eq!(l.divider_at(46, 10, 100, 50, 4), Some(0)); // 4px = edge
        assert_eq!(l.divider_at(45, 10, 100, 50, 4), None); // out of range
        assert_eq!(l.divider_at(101, 10, 100, 50, 8), None); // outside
        assert_eq!(SplitLayout::new().divider_at(0, 0, 100, 50, 4), None); // single pane
        // Nested: outer LR (index 0, x=50) + inner TB in the right half
        // (index 1, boundary y=25 within the child). Local child coords:
        // the inner boundary must NOT leak onto the left half.
        let mut l = split2(Direction::LeftRight);
        l.split(1, Direction::TopBottom);
        assert_eq!(l.divider_at(49, 25, 100, 50, 4), Some(0)); // outer only
        assert_eq!(l.divider_at(70, 25, 100, 50, 4), Some(1)); // inner
        assert_eq!(l.divider_at(70, 22, 100, 50, 4), Some(1)); // within slack
        assert_eq!(l.divider_at(70, 20, 100, 50, 4), None); // 5px away
        assert_eq!(l.divider_at(2, 25, 100, 50, 4), None); // not the inner one
        // Both in range: nearest wins (outer at x=50 d=2, inner y=25 d=1).
        assert_eq!(l.divider_at(52, 26, 100, 50, 4), Some(1));
        assert_eq!(l.divider_at(51, 21, 100, 50, 4), Some(0));
        // Deep child offsets are real: split the LEFT half top/bottom.
        let mut l = split2(Direction::LeftRight);
        l.split(0, Direction::TopBottom); // inner boundary y=25, x<50
        assert_eq!(l.divider_at(10, 24, 100, 50, 4), Some(1));
        assert_eq!(l.divider_at(90, 25, 100, 50, 4), None); // right half has none
    }

    #[test]
    fn divider_drag_follows_the_pointer_clamped() {
        let mut l = split2(Direction::LeftRight);
        // 100-wide container: pct = point * 100 / 100, so the boundary lands
        // exactly on the pointer for x in the clamp window.
        assert!(l.divider_drag(70, 10, 100, 10, 0));
        assert_eq!(l.rects(100, 10)[0].w, 70);
        assert!(l.divider_drag(30, 10, 100, 10, 0));
        assert_eq!(l.rects(100, 10)[0].w, 30);
        assert!(!l.divider_drag(30, 10, 100, 10, 0)); // no move, no change
        assert!(l.divider_drag(0, 10, 100, 10, 0)); // clamps at MIN_PCT
        assert_eq!(l.rects(100, 10)[0].w, 10);
        assert!(l.divider_drag(99, 10, 100, 10, 0)); // clamps at MAX_PCT
        assert_eq!(l.rects(100, 10)[0].w, 90);
        // Monotone across the whole grab range.
        for x in 10..=90 {
            l.divider_drag(x, 5, 100, 10, 0);
            assert_eq!(l.rects(100, 10)[0].w, x as u32, "boundary follows x={x}");
        }
        // TopBottom uses the y axis.
        let mut l = split2(Direction::TopBottom);
        assert!(l.divider_drag(60, 160, 100, 200, 0));
        assert_eq!(l.rects(100, 200)[0].h, 160);
        // Nested: drag the INNER divider only (index from divider_at),
        // pointer in child-local coords; the outer boundary never moves.
        let mut l = split2(Direction::LeftRight);
        l.split(1, Direction::TopBottom);
        let idx = l.divider_at(70, 25, 100, 50, 4).unwrap();
        assert!(l.divider_drag(70, 10, 100, 50, idx));
        let r = l.rects(100, 50);
        assert_eq!(r[0].w, 50); // outer untouched
        assert_eq!(r[1].h, 10); // inner: 20% of 50
        // Index past the divider list / single pane: no-op.
        assert!(!l.divider_drag(70, 10, 100, 50, 99));
        assert!(!SplitLayout::new().divider_drag(0, 0, 100, 50, 0));
        // Degenerate containers never divide by zero.
        assert!(!split2(Direction::LeftRight).divider_drag(0, 0, 1, 1, 0));
    }

    #[test]
    fn drag_then_hit_test_stay_consistent() {
        // After a drag, divider_at must still find the divider at its NEW
        // position (and pane_at must agree with the resized rects).
        let mut l = split2(Direction::LeftRight);
        l.divider_drag(80, 10, 100, 10, 0);
        assert_eq!(l.divider_at(79, 5, 100, 10, 3), Some(0));
        assert_eq!(l.divider_at(81, 5, 100, 10, 3), Some(0));
        assert_eq!(l.pane_at(79, 5, 100, 10), Some(0));
        assert_eq!(l.pane_at(81, 5, 100, 10), Some(1));
    }

    #[test]
    fn views_carry_pixel_scroll_per_pane() {
        let mut sv = SplitViews::new(7);
        let mut buf = Buffer::new(7);
        buf.scroll_y = 120.0;
        buf.scroll_x = 30.0;
        sv.active_view_mut().unwrap().capture(&buf);
        let p1 = sv.split(0, Direction::LeftRight).unwrap(); // inherits pane 0's spot
        assert_eq!((sv.view(p1).unwrap().scroll_y, sv.view(p1).unwrap().scroll_x), (120.0, 30.0));
        sv.layout.set_active(p1);
        sv.active_view_mut().unwrap().apply(&mut buf);
        buf.scroll_y = 40.0; // pane 1 scrolls away on its own
        sv.active_view_mut().unwrap().capture(&buf);
        sv.layout.set_active(0);
        sv.active_view_mut().unwrap().apply(&mut buf);
        assert_eq!((buf.scroll_y, buf.scroll_x), (120.0, 30.0));
        assert_eq!((sv.view(p1).unwrap().scroll_y, sv.view(p1).unwrap().scroll_x), (40.0, 30.0));
    }

    #[test]
    fn clamp_to_view_keeps_the_caret_visible() {
        let mut v = PaneView::new();
        v.cursor_line = 99; // past EOF (9 lines)
        v.clamp_to_view(9, 5);
        assert_eq!((v.cursor_line, v.scroll_row), (8, 4));
        v.cursor_line = 0; // caret above the scroll window
        v.scroll_row = 4;
        v.clamp_to_view(9, 5);
        assert_eq!(v.scroll_row, 0);
        // caret inside the window: scroll untouched
        v.cursor_line = 2;
        v.scroll_row = 1;
        v.clamp_to_view(9, 5);
        assert_eq!(v.scroll_row, 1);
        // empty buffer + zero rows never underflow
        let mut e = PaneView { cursor_line: 3, scroll_row: 3, ..PaneView::new() };
        e.clamp_to_view(0, 0);
        assert_eq!((e.cursor_line, e.scroll_row), (0, 0));
    }

    // ---- ed-17b2c: per-pane render planning ----

    #[test]
    fn plan_single_pane_fills_container_minus_gutter() {
        let l = SplitLayout::new();
        let p = plan_panes(&l, 400, 300, 50.0, 8.0, 1);
        assert_eq!(p.len(), 1);
        assert!(p[0].active);
        assert_eq!(p[0].clip, (0, 0, 400, 300)); // no divider, no shrink
        assert_eq!((p[0].text_left, p[0].text_top), (50.0, 8.0));
        assert_eq!((p[0].text_w, p[0].text_h), (350.0, 292.0));
    }

    #[test]
    fn plan_left_right_each_pane_has_own_rect_gutter_and_clip() {
        let l = split2(Direction::LeftRight); // 50% of 400 -> 200/200
        let p = plan_panes(&l, 400, 300, 50.0, 8.0, 1);
        assert_eq!(p.len(), 2);
        // First pane: clip stops at the divider bar (x = 199).
        assert_eq!(p[0].clip, (0, 0, 199, 300));
        assert_eq!(p[0].text_left, 50.0);
        assert_eq!(p[0].text_w, 149.0);
        // Second pane starts at 200 and has ITS OWN gutter at 200..250.
        assert_eq!(p[1].clip, (200, 0, 200, 300));
        assert_eq!(p[1].text_left, 250.0);
        assert_eq!(p[1].text_w, 150.0);
        assert!(p[0].active && !p[1].active);
        // Clips never overlap and never cover the bar column.
        assert!(p[0].clip.0 + p[0].clip.2 <= p[1].clip.0);
    }

    #[test]
    fn plan_top_bottom_clips_bottom_edge_and_pads_each_top() {
        let l = split2(Direction::TopBottom); // 300 -> 150/150
        let p = plan_panes(&l, 400, 300, 0.0, 8.0, 1);
        assert_eq!(p[0].clip, (0, 0, 400, 149));
        assert_eq!(p[1].clip, (0, 150, 400, 150));
        assert_eq!((p[0].text_top, p[1].text_top), (8.0, 158.0));
        assert_eq!((p[0].text_h, p[1].text_h), (141.0, 142.0));
    }

    #[test]
    fn plan_nested_split_tiles_without_overlap() {
        let mut l = SplitLayout::new();
        l.split(0, Direction::LeftRight).unwrap();
        l.split(1, Direction::TopBottom).unwrap();
        let p = plan_panes(&l, 400, 300, 40.0, 8.0, 1);
        assert_eq!(p.len(), 3);
        for (i, a) in p.iter().enumerate() {
            let (ax, ay, aw, ah) = a.clip;
            // inside the container
            assert!(ax + aw <= 400 && ay + ah <= 300);
            for b in &p[i + 1..] {
                let (bx, by, bw, bh) = b.clip;
                let disjoint = ax + aw <= bx || bx + bw <= ax || ay + ah <= by || by + bh <= ay;
                assert!(disjoint, "{a:?} overlaps {b:?}");
            }
            assert!(a.text_w >= 0.0 && a.text_h >= 0.0);
        }
        // Right column's two panes both start at x=200 and own a gutter there.
        assert_eq!(p[1].text_left, 240.0);
        assert_eq!(p[2].text_left, 240.0);
    }

    #[test]
    fn plan_tiny_container_never_underflows() {
        let l = split2(Direction::LeftRight);
        for (w, h) in [(0, 0), (1, 1), (2, 3), (30, 10)] {
            for pl in plan_panes(&l, w, h, 50.0, 8.0, 1) {
                assert!(pl.text_w >= 0.0 && pl.text_h >= 0.0);
                assert!(pl.clip.0 + pl.clip.2 <= w.max(1) + 1);
            }
        }
    }

    #[test]
    fn plan_follows_resize_and_focus() {
        let mut l = split2(Direction::LeftRight);
        l.adjust(0, 20); // pane 0 grows
        let p = plan_panes(&l, 400, 300, 0.0, 0.0, 1);
        assert!(p[0].cell.w > 200 && p[1].cell.w < 200);
        l.focus_next();
        let p = plan_panes(&l, 400, 300, 0.0, 0.0, 1);
        assert!(!p[0].active && p[1].active);
    }

    #[test]
    fn pane_scroll_clamps_independently() {
        // Same content (1000px tall, 600px wide), two different viewports.
        let tall = clamp_pane_scroll(&PaneScroll {
            scroll_y: 5000.0,
            scroll_x: 0.0,
            content_h: 1000.0,
            max_line_w: 600.0,
            viewport_h: 400.0,
            viewport_w: 300.0,
            line_h: 20.0,
            word_wrap: true,
        });
        let short = clamp_pane_scroll(&PaneScroll { viewport_h: 100.0, ..tall_input() });
        assert_eq!(tall.0, 620.0); // content - viewport + one line
        assert_eq!(short.0, 920.0);
        assert_ne!(tall.0, short.0);
        // Negative scroll floors at zero; wrap pins x at 0.
        assert_eq!(
            clamp_pane_scroll(&PaneScroll { scroll_y: -5.0, scroll_x: 99.0, ..tall_input() }),
            (0.0, 0.0)
        );
        // No wrap: x clamps to its own viewport width.
        assert_eq!(
            clamp_pane_scroll(&PaneScroll {
                scroll_y: 0.0,
                scroll_x: 900.0,
                word_wrap: false,
                ..tall_input()
            })
            .1,
            324.0
        );
        // Short content never scrolls.
        assert_eq!(
            clamp_pane_scroll(&PaneScroll {
                scroll_y: 50.0,
                scroll_x: 50.0,
                content_h: 30.0,
                max_line_w: 10.0,
                viewport_h: 400.0,
                viewport_w: 300.0,
                line_h: 20.0,
                word_wrap: false,
            }),
            (0.0, 0.0)
        );
    }

    /// Shared 1000x600 content / 300px-wide viewport / word-wrapped input.
    fn tall_input() -> PaneScroll {
        PaneScroll {
            scroll_y: 5000.0,
            scroll_x: 0.0,
            content_h: 1000.0,
            max_line_w: 600.0,
            viewport_h: 400.0,
            viewport_w: 300.0,
            line_h: 20.0,
            word_wrap: true,
        }
    }

    #[test]
    fn row_visibility_is_per_pane_scroll() {
        // A row at content y=500 is visible in a pane scrolled there,
        // invisible in a pane still at the top: independent scroll.
        assert!(row_visible(500.0, 20.0, 480.0, 100.0));
        assert!(!row_visible(500.0, 20.0, 0.0, 100.0));
        // Boundary: a row ending exactly at the viewport top is out.
        assert!(!row_visible(80.0, 20.0, 100.0, 100.0));
        assert!(row_visible(81.0, 20.0, 100.0, 100.0));
        // Starting exactly at the viewport bottom is out.
        assert!(!row_visible(200.0, 20.0, 100.0, 100.0));
    }

    #[test]
    fn same_buffer_two_panes_keep_independent_caret_and_scroll_in_plan_inputs() {
        // The renderer draws the caret/selection of every pane from ITS
        // PaneView: two panes on one buffer, different carets + scroll.
        let mut sv = SplitViews::new(3);
        let p1 = sv.split(0, Direction::LeftRight).unwrap();
        {
            let v = sv.view_mut(0).unwrap();
            v.cursor_line = 2;
            v.scroll_y = 0.0;
        }
        {
            let v = sv.view_mut(p1).unwrap();
            v.cursor_line = 40;
            v.cursor_col = 5;
            v.selection_anchor = Some(10);
            v.scroll_y = 800.0;
        }
        assert_eq!(sv.buffer_of(0), sv.buffer_of(p1));
        let (a, b) = (*sv.view(0).unwrap(), *sv.view(p1).unwrap());
        assert_ne!(a.cursor_line, b.cursor_line);
        assert_ne!(a.scroll_y, b.scroll_y);
        assert_eq!(a.selection_anchor, None);
        assert_eq!(b.selection_anchor, Some(10));
        // Both panes are planned, only the focused one is `active`.
        let plans = plan_panes(&sv.layout, 400, 300, 40.0, 8.0, 1);
        assert_eq!(plans.iter().filter(|p| p.active).count(), 1);
        assert_eq!(plans.iter().find(|p| p.active).unwrap().pane, 0);
    }

    #[test]
    fn pane_view_caret_and_selection_resolve_against_the_buffer() {
        let mut buf = Buffer::new(1);
        buf.insert_str("hello\r\nworld\nx");
        let mut v = PaneView::new();
        v.cursor_line = 1;
        v.cursor_col = 3;
        assert_eq!(v.caret_char_idx(&buf), 6 + 3 + 1); // "hello\r\n" = 7 chars
        v.cursor_col = 99; // clamps to the line end, before the break
        assert_eq!(v.caret_char_idx(&buf), 7 + 5);
        v.cursor_line = 0;
        v.cursor_col = 99; // CRLF line: before the \r
        assert_eq!(v.caret_char_idx(&buf), 5);
        v.cursor_line = 99; // past EOF: last line
        v.cursor_col = 0;
        assert_eq!(v.caret_char_idx(&buf), buf.rope.len_chars() - 1);
        // selection: ordered both ways, none when anchor == caret
        v.cursor_line = 1;
        v.cursor_col = 2;
        v.selection_anchor = Some(1);
        assert_eq!(v.selection_char_range(&buf), Some((1, 9)));
        v.selection_anchor = Some(12);
        assert_eq!(v.selection_char_range(&buf), Some((9, 12)));
        v.selection_anchor = Some(9);
        assert_eq!(v.selection_char_range(&buf), None);
        v.selection_anchor = None;
        assert_eq!(v.selection_char_range(&buf), None);
    }
}
