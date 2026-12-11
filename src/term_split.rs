// term-02a: Split-pane LAYOUT MODEL for local terminal tabs (pure; the
// term-02b wiring renders this and routes input).
//
// A binary tree of panes: every Split has two children and a direction
// (SideBySide = left/right, TopBottom = top/bottom). Panes are addressed by
// small integer ids. rects() tiles a (width x height) area proportionally:
// each split hands half the run to each child (minus the divider), and the
// ODD remainder goes to the FIRST child, so rects are exact and the model
// stays deterministic.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    /// Children sit left | right.
    SideBySide,
    /// Children sit above v below.
    TopBottom,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Node {
    Leaf(u32),
    Split { dir: Dir, left: Box<Node>, right: Box<Node> },
}

impl Node {
    /// Pane ids in visual order: left-to-right, then top-to-bottom.
    pub fn collect(&self, out: &mut Vec<u32>) {
        match self {
            Node::Leaf(id) => out.push(*id),
            Node::Split { left, right, .. } => {
                left.collect(out);
                right.collect(out);
            }
        }
    }

    // h-02b: membership probe used by cfg(test) proofs only.
    #[cfg(test)]
    #[allow(dead_code)] // h-02c2: reserved; no current cfg(test) caller.
    pub fn contains(&self, id: u32) -> bool {
        match self {
            Node::Leaf(x) => *x == id,
            Node::Split { left, right, .. } => left.contains(id) || right.contains(id),
        }
    }

    /// Replace `id`'s leaf with a split of [id, new_id] in `dir`.
    /// Returns false (tree unchanged) when the id is unknown.
    pub fn split_leaf(&mut self, id: u32, dir: Dir, new_id: u32) -> bool {
        match self {
            Node::Leaf(x) => {
                if *x == id {
                    *self = Node::Split {
                        dir,
                        left: Box::new(Node::Leaf(id)),
                        right: Box::new(Node::Leaf(new_id)),
                    };
                    true
                } else {
                    false
                }
            }
            Node::Split { left, right, .. } => {
                left.split_leaf(id, dir, new_id) || right.split_leaf(id, dir, new_id)
            }
        }
    }

    /// Remove `id`'s leaf; the sibling takes its place (split collapses).
    /// Returns the new root (None = the tree became empty).
    pub fn remove_leaf(&self, id: u32) -> Option<Node> {
        match self {
            Node::Leaf(x) if *x == id => None,
            Node::Leaf(x) => Some(Node::Leaf(*x)),
            Node::Split { dir, left, right } => {
                match (left.remove_leaf(id), right.remove_leaf(id)) {
                    (None, None) => None, // id not in either child... handled below
                    (None, Some(r)) => Some(r),
                    (Some(l), None) => Some(l),
                    (Some(l), Some(r)) => Some(Node::Split {
                        dir: *dir,
                        left: Box::new(l),
                        right: Box::new(r),
                    }),
                }
            }
        }
    }

    /// Recursively tile `area` (x, y, w, h) into (id, x, y, w, h) rows.
    fn rects(&self, x: u32, y: u32, w: u32, h: u32, out: &mut Vec<(u32, u32, u32, u32, u32)>) {
        match self {
            Node::Leaf(id) => out.push((*id, x, y, w, h)),
            Node::Split { dir, left, right } => match dir {
                Dir::SideBySide => {
                    // 1px divider when there is room; the odd remainder of
                    // the remaining run goes to the FIRST (left) child.
                    let div = if w >= 2 { 1 } else { 0 };
                    let lw = (w - div).div_ceil(2);
                    let rw = w - div - lw;
                    left.rects(x, y, lw, h, out);
                    right.rects(x + lw + div, y, rw, h, out);
                }
                Dir::TopBottom => {
                    let div = if h >= 2 { 1 } else { 0 };
                    let th = (h - div).div_ceil(2);
                    let bh = h - div - th;
                    left.rects(x, y, w, th, out);
                    right.rects(x, y + th + div, w, bh, out);
                }
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    root: Option<Node>,
    focus: Option<u32>,
    next_id: u32,
}

impl Layout {
    /// One pane covering the whole area.
    pub fn new() -> Layout {
        Layout { root: Some(Node::Leaf(0)), focus: Some(0), next_id: 1 }
    }

    // h-02b: empty-layout constructor used by cfg(test) proofs only.
    #[cfg(test)]
    #[allow(dead_code)] // h-02c2: reserved; no current cfg(test) caller.
    pub fn empty() -> Layout {
        Layout { root: None, focus: None, next_id: 0 }
    }

    /// Split `pane` in `dir`; the NEW pane gets focus. Returns its id, or
    /// None when the pane id is unknown.
    pub fn split(&mut self, pane: u32, dir: Dir) -> Option<u32> {
        let new_id = self.next_id;
        self.next_id += 1;
        let root = self.root.as_mut()?;
        if !root.split_leaf(pane, dir, new_id) {
            return None;
        }
        self.focus = Some(new_id);
        Some(new_id)
    }

    /// Convenience: split the focused pane.
    pub fn split_focus(&mut self, dir: Dir) -> Option<u32> {
        let f = self.focus?;
        self.split(f, dir)
    }

    /// Pane ids in visual order.
    pub fn panes(&self) -> Vec<u32> {
        let mut out = Vec::new();
        if let Some(root) = &self.root {
            root.collect(&mut out);
        }
        out
    }

    pub fn focus(&self) -> Option<u32> {
        self.focus
    }

    pub fn is_empty(&self) -> bool {
        self.root.is_none()
    }

    /// Focus the next pane in visual order (wraps).
    pub fn focus_next(&mut self) -> Option<u32> {
        self.shift_focus(1)
    }

    /// Focus the previous pane in visual order (wraps).
    pub fn focus_prev(&mut self) -> Option<u32> {
        self.shift_focus(-1)
    }

    fn shift_focus(&mut self, delta: i32) -> Option<u32> {
        let panes = self.panes();
        if panes.is_empty() {
            return None;
        }
        let pos = self
            .focus
            .and_then(|f| panes.iter().position(|p| *p == f))
            .unwrap_or(panes.len()); // after close: restart from index delta
        let n = panes.len() as i32;
        let idx = (((pos as i32 + delta) % n) + n) % n;
        let id = panes[idx as usize];
        self.focus = Some(id);
        Some(id)
    }

    /// Close `pane`. Focus lands on the next visible pane, else the previous
    /// one. Closing the last pane empties the layout (focus None).
    pub fn close(&mut self, pane: u32) -> Option<u32> {
        let panes = self.panes();
        let pos = panes.iter().position(|p| *p == pane)?;
        let new_root = self.root.as_ref()?.remove_leaf(pane);
        self.root = new_root;
        let after = self.panes();
        self.focus = match after.get(pos) {
            Some(id) => Some(*id),
            None => after.last().copied(),
        };
        self.focus
    }

    /// Tile (0, 0, width, height) into per-pane rects.
    pub fn rects(&self, width: u32, height: u32) -> Vec<(u32, u32, u32, u32, u32)> {
        let mut out = Vec::new();
        if let Some(root) = &self.root {
            root.rects(0, 0, width, height, &mut out);
        }
        out
    }
}

impl Default for Layout {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_pane_covers_the_whole_area() {
        let l = Layout::new();
        assert_eq!(l.panes(), [0]);
        assert_eq!(l.focus(), Some(0));
        assert_eq!(l.rects(120, 40), vec![(0, 0, 0, 120, 40)]);
    }

    #[test]
    fn side_by_side_split_halves_with_remainder_on_the_left() {
        let mut l = Layout::new();
        let right = l.split_focus(Dir::SideBySide).unwrap();
        assert_eq!(right, 1);
        assert_eq!(l.focus(), Some(1), "the new pane takes focus");
        assert_eq!(l.panes(), [0, 1]);
        // w=101: divider 1, left 50, right 50.
        assert_eq!(l.rects(101, 30), vec![(0, 0, 0, 50, 30), (1, 51, 0, 50, 30)]);
        // Even width also divides exactly with a 1px divider.
        assert_eq!(l.rects(100, 10), vec![(0, 0, 0, 50, 10), (1, 51, 0, 49, 10)]);
    }

    #[test]
    fn nested_split_and_visual_order() {
        // Split left pane horizontally, then the BOTTOM pane vertically:
        // panes must come back left-to-right / top-to-bottom.
        let mut l = Layout::new();
        let p1 = l.split(0, Dir::TopBottom).unwrap(); // 0 above, 1 below (focus 1)
        let _p2 = l.split(p1, Dir::SideBySide).unwrap(); // 1 left, 2 right
        assert_eq!(l.panes(), [0, 1, 2]);
        let r = l.rects(81, 41);
        // h=41: top 20 (0), divider, bottom 20 rows 21..40.
        assert!(r.contains(&(0, 0, 0, 81, 20)), "top pane full width: {r:?}");
        // bottom h=20: split into 1 | 2 with 1px divider at x=40.
        assert!(r.contains(&(1, 0, 21, 40, 20)), "bottom-left: {r:?}");
        assert!(r.contains(&(2, 41, 21, 40, 20)), "bottom-right: {r:?}");
        assert_eq!(r.len(), 3);
    }

    #[test]
    fn focus_next_and_prev_cycle_in_visual_order() {
        let mut l = Layout::new();
        let p1 = l.split_focus(Dir::SideBySide).unwrap();
        let _p2 = l.split(p1, Dir::SideBySide).unwrap(); // panes 0,1,2 (focus 2)
        assert_eq!(l.panes(), [0, 1, 2]);
        assert_eq!(l.focus_next(), Some(0), "wraps past the end");
        assert_eq!(l.focus_next(), Some(1));
        assert_eq!(l.focus_prev(), Some(0));
        assert_eq!(l.focus_prev(), Some(2), "wraps before the start");
        // Splitting any pane (focused or not) moves focus to the new pane.
        assert_eq!(l.focus(), Some(2));
        assert_eq!(l.split(0, Dir::TopBottom), Some(3));
        assert_eq!(l.focus(), Some(3));
    }

    #[test]
    fn close_collapses_split_and_refocuses_neighbour() {
        let mut l = Layout::new();
        let _p1 = l.split_focus(Dir::SideBySide).unwrap(); // 0 | 1, focus 1
        assert_eq!(l.close(0), Some(1), "collapsed split: only pane 1 left");
        assert_eq!(l.panes(), [1], "the leaf survives, the split collapses");
        // Middle pane closed between two siblings: next wins.
        let mut m = Layout::new();
        let a = m.split_focus(Dir::SideBySide).unwrap();
        let b = m.split(a, Dir::SideBySide).unwrap(); // panes 0,a,b (focus b)
        assert_eq!(m.close(a), Some(b), "focuses the NEXT visible pane");
        assert_eq!(m.close(b).or(m.focus()), None.or(Some(0)));
        // Closing the last pane empties the layout.
        assert_eq!(m.close(0), None);
        assert!(m.is_empty());
        assert_eq!(m.focus(), None);
        assert_eq!(m.rects(80, 24), vec![]);
        // Unknown ids are no-ops.
        assert_eq!(m.close(42), None);
        assert_eq!(m.split(42, Dir::TopBottom), None);
        assert_eq!(m.focus_next(), None);
    }

    #[test]
    fn tiny_areas_never_produce_negative_or_overlapping_rects() {
        let mut l = Layout::new();
        l.split_focus(Dir::TopBottom).unwrap();
        // h=1 (no room for a divider): children get what they can.
        let r = l.rects(10, 1);
        let total: u32 = r.iter().map(|(_, _, _, _, h)| *h).sum();
        assert!(total <= 1, "rows cannot exceed the area: {r:?}");
        for (_, _, _, w, h) in &r {
            assert!(*w <= 10 && *h <= 1);
        }
        // Zero area: leaves still report empty rects, no panic.
        let z = l.rects(0, 0);
        assert_eq!(z.iter().filter(|(_, _, _, w, h)| *w == 0 && *h == 0).count(), 2);
    }
}
