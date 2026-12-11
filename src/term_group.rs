// term-02b1: pure wiring layer between the term-02a layout model and real
// terminal panes. This is the whole decision surface term-02b2 plugs into
// main.rs: which keys are GROUP commands vs shell input, what each command
// does to the layout, and how per-pane grids compose into the one tab grid.
//
// Deliberately UI-free: everything takes/returns plain data (key-event
// fields as strings, TermCell rows, (id, w, h) resize lists), so the whole
// wiring is unit-testable with fake panes.

use crate::term_split::{Dir, Layout};
// h-02c2: TermCell only appears in the cfg(test) compose_grid proofs (main.rs does
// not render split groups through it yet), so the import is test-gated too.
#[cfg(test)]
use crate::terminal::TermCell;

/// A normalized key event classified against the split-pane chords.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmd {
    /// Split the focused pane left/right (new pane on the right).
    SplitH,
    /// Split the focused pane top/bottom (new pane below).
    SplitV,
    /// Move focus to the next pane (visual order, wraps).
    FocusNext,
    /// Move focus to the previous pane.
    FocusPrev,
    /// Close the focused pane.
    ClosePane,
    /// Not a group command: route the key to the focused pane's shell.
    Pane,
}

/// h-02c3b: One normalized key event as a single value — the same five
/// fields `tui_key_event_fields` produces that [`route_key`] reads, and
/// what `Workspace::terminal_group_key` now carries instead of the old
/// positional chord wall (that allow was the cross-module half of h-02c3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyChord<'a> {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub key_name: &'a str,
    pub text: Option<&'a str>,
}

impl<'a> KeyChord<'a> {
    pub fn new(
        ctrl: bool,
        shift: bool,
        alt: bool,
        key_name: &'a str,
        text: Option<&'a str>,
    ) -> Self {
        Self { ctrl, shift, alt, key_name, text }
    }
}

/// term-02b chord map for local-terminal tabs:
/// - Ctrl+Shift+D  split focused pane right · Ctrl+Shift+O  split down
/// - Ctrl+Shift+W  close focused pane      · Alt+Left/Right focus prev/next
///   Everything else is shell input (Ctrl+Shift+W etc. are chosen to avoid
///   the editor chords the terminal tab never sees; the terminal tab owns
///   its keys while focused). `key_name`/`text` are the fields
///   `tui_key_event_fields` produces, so the caller normalizes nothing extra.
pub fn route_key(ctrl: bool, shift: bool, alt: bool, key_name: &str, text: Option<&str>) -> Cmd {
    if key_name == "Right" && alt && !ctrl {
        return Cmd::FocusNext;
    }
    if key_name == "Left" && alt && !ctrl {
        return Cmd::FocusPrev;
    }
    if ctrl && key_name == "Char" {
        let ch = text.and_then(|t| t.chars().next()).map(|c| c.to_ascii_lowercase());
        if shift && !alt {
            return match ch {
                Some('d') => Cmd::SplitH,
                Some('o') => Cmd::SplitV,
                Some('w') => Cmd::ClosePane,
                _ => Cmd::Pane,
            };
        }
    }
    Cmd::Pane
}

/// What a command changed; the caller (main.rs) performs the real side
/// effects: open/destroy PTY panes, resize TerminalSessions, close the tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    Nothing,
    /// A new pane `id` appeared; every pane should be resized to `(id, w, h)`.
    /// The caller then launches a shell into `id` (term_profiles.open plumbing).
    Opened { id: u32, resizes: Vec<(u32, u32, u32)> },
    /// Pane `id` is gone. `empty = true` means the last pane closed and the
    /// tab itself should close. Otherwise resize the survivors.
    Closed { id: u32, empty: bool, resizes: Vec<(u32, u32, u32)> },
    /// Group command that only moves focus (repaint; focus ring).
    Refocus,
}

/// A split-pane terminal group sized to the tab's grid.
#[derive(Clone, Debug)]
pub struct Group {
    layout: Layout,
    cols: u32,
    rows: u32,
}

impl Group {
    /// One pane filling `cols x rows` (a normal single terminal tab).
    pub fn new(cols: u32, rows: u32) -> Group {
        Group { layout: Layout::new(), cols, rows }
    }

    // h-02b: pane-id list used by cfg(test) proofs; live render/input iterate
    // the layout via rects()/route_key instead.
    #[cfg(test)]
    pub fn panes(&self) -> Vec<u32> {
        self.layout.panes()
    }

    pub fn focus(&self) -> Option<u32> {
        self.layout.focus()
    }

    /// Per-pane tab rects `(id, x, y, w, h)` in visual order at the group's
    /// current size (term-02b2: the render path stamps each pane at its x/y).
    pub fn rects(&self) -> Vec<(u32, u32, u32, u32, u32)> {
        self.layout.rects(self.cols, self.rows)
    }

    /// Current per-pane sizes `(id, w, h)` in visual order, dividers included.
    pub fn sizes(&self) -> Vec<(u32, u32, u32)> {
        self.layout
            .rects(self.cols, self.rows)
            .into_iter()
            .map(|(id, _x, _y, w, h)| (id, w, h))
            .collect()
    }

    /// The tab was resized: re-tile and report the new sizes for every pane
    /// (caller resizes each TerminalSession; empty on an empty group).
    pub fn resize(&mut self, cols: u32, rows: u32) -> Vec<(u32, u32, u32)> {
        self.cols = cols;
        self.rows = rows;
        self.sizes()
    }

    /// Route a classified key event. Returns the command so the caller can
    /// also see `Cmd::Pane` (forward bytes/keys to `focus()`'s shell).
    pub fn key(&mut self, ctrl: bool, shift: bool, alt: bool, key_name: &str, text: Option<&str>) -> (Cmd, Effect) {
        let cmd = route_key(ctrl, shift, alt, key_name, text);
        (cmd, self.apply(cmd))
    }

    pub fn apply(&mut self, cmd: Cmd) -> Effect {
        match cmd {
            Cmd::SplitH => self.apply_split(Dir::SideBySide),
            Cmd::SplitV => self.apply_split(Dir::TopBottom),
            Cmd::FocusNext | Cmd::FocusPrev => {
                let moved = if cmd == Cmd::FocusNext {
                    self.layout.focus_next()
                } else {
                    self.layout.focus_prev()
                };
                if moved.is_some() {
                    Effect::Refocus
                } else {
                    Effect::Nothing
                }
            }
            Cmd::ClosePane => match self.layout.focus() {
                Some(f) => match self.layout.close(f) {
                    _ if self.layout.is_empty() => Effect::Closed {
                        id: f,
                        empty: true,
                        resizes: vec![],
                    },
                    Some(_) => Effect::Closed {
                        id: f,
                        empty: false,
                        resizes: self.sizes(),
                    },
                    None => Effect::Nothing, // focus vanished (empty group)
                },
                None => Effect::Nothing,
            },
            Cmd::Pane => Effect::Nothing,
        }
    }

    fn apply_split(&mut self, dir: Dir) -> Effect {
        match self.layout.split_focus(dir) {
            Some(id) => Effect::Opened { id, resizes: self.sizes() },
            None => Effect::Nothing, // empty group: nothing to split
        }
    }
}

/// Compose per-pane grids into one `width x height` grid: cells outside any
/// pane rect (the 1px dividers and any uncovered remainder) come out as the
/// divider cell, panes stamp their rows at their rect origin. `row_of(id,
/// local_row)` returns the pane's row (short rows pad, long rows truncate,
/// `None` paints a blank default cell inside the pane).
// h-02b: grid compositor proved in cfg(test); term-02b2 paints panes directly at their rects.
#[cfg(test)]
pub fn compose_grid(
    rects: &[(u32, u32, u32, u32, u32)],
    width: usize,
    height: usize,
    divider_bg: Option<[f32; 4]>,
    mut row_of: impl FnMut(u32, usize) -> Option<Vec<TermCell>>,
) -> Vec<Vec<TermCell>> {
    let divider = TermCell {
        ch: ' ',
        bg: divider_bg,
        ..TermCell::default()
    };
    // Cache each requested row once (top-down order keeps it simple).
    let mut out = Vec::with_capacity(height);
    for y in 0..height {
        let mut line = vec![divider; width];
        for &(id, x, ry, w, h) in rects {
            if y < ry as usize || y >= (ry as usize) + (h as usize) {
                continue;
            }
            let local = y - ry as usize;
            let cells = row_of(id, local);
            let x0 = x as usize;
            let x1 = (x0 + w as usize).min(width);
            for (i, col) in (x0..x1).enumerate() {
                line[col] = match &cells {
                    Some(row) => row.get(i).copied().unwrap_or_default(),
                    None => TermCell::default(),
                };
            }
        }
        out.push(line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cell(ch: char) -> TermCell {
        TermCell {
            ch,
            ..TermCell::default()
        }
    }

    #[test]
    fn chord_map_routes_split_focus_close_and_passes_through_the_rest() {
        // Chords arrive with both cases of the character.
        for d in ['d', 'D'] {
            assert_eq!(
                route_key(true, true, false, "Char", Some(d.encode_utf8(&mut [0u8; 4]))),
                Cmd::SplitH,
                "Ctrl+Shift+{d} splits right"
            );
        }
        assert_eq!(route_key(true, true, false, "Char", Some("o")), Cmd::SplitV);
        assert_eq!(route_key(true, true, false, "Char", Some("W")), Cmd::ClosePane);
        assert_eq!(route_key(false, false, true, "Right", None), Cmd::FocusNext);
        assert_eq!(route_key(false, false, true, "Left", None), Cmd::FocusPrev);
        // Shell input never collides: plain typing, bare Alt arrows WITH
        // ctrl, Ctrl+D (EOF!), and Ctrl+Shift+P (no chord) all pass.
        assert_eq!(route_key(false, false, false, "Char", Some("d")), Cmd::Pane);
        assert_eq!(route_key(true, false, false, "Char", Some("d")), Cmd::Pane);
        assert_eq!(route_key(true, true, true, "Char", Some("d")), Cmd::Pane);
        assert_eq!(route_key(true, true, false, "Char", Some("p")), Cmd::Pane);
        assert_eq!(route_key(true, false, true, "Right", None), Cmd::Pane);
        assert_eq!(route_key(false, false, true, "Char", Some("\u{1b}")), Cmd::Pane);
    }

    #[test]
    fn split_reports_sizes_with_dividers_and_focuses_the_new_pane() {
        let mut g = Group::new(101, 30);
        let (cmd, fx) = g.key(true, true, false, "Char", Some("d"));
        assert_eq!(cmd, Cmd::SplitH);
        match fx {
            Effect::Opened { id, ref resizes } => {
                assert_eq!(id, 1);
                // w=101: 50 | 1px divider | 50, full height.
                assert_eq!(resizes, &[(0, 50, 30), (1, 50, 30)]);
            }
            other => panic!("expected Opened, got {other:?}"),
        }
        assert_eq!(g.focus(), Some(1), "the new shell owns the keyboard");
        // Splitting the (new) focused pane down tiles all three.
        match g.apply(Cmd::SplitV) {
            Effect::Opened { id, resizes } => {
                assert_eq!(id, 2);
                // h=30: top 15, 1px divider, bottom 14 (remainder to FIRST child).
                assert_eq!(resizes, &[(0, 50, 30), (1, 50, 15), (2, 50, 14)]);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(g.panes(), [0, 1, 2]);
    }

    #[test]
    fn focus_chords_walk_visual_order_and_close_refocuses() {
        let mut g = Group::new(100, 30);
        g.apply(Cmd::SplitH); // 0 | 1, focus 1
        assert_eq!(g.apply(Cmd::FocusNext), Effect::Refocus);
        assert_eq!(g.focus(), Some(0), "wraps 1 -> 0");
        assert_eq!(g.apply(Cmd::FocusPrev), Effect::Refocus);
        assert_eq!(g.focus(), Some(1));
        // Close the focused pane: survivor fills the tab.
        match g.apply(Cmd::ClosePane) {
            Effect::Closed { id, empty, resizes } => {
                assert_eq!((id, empty), (1, false));
                assert_eq!(resizes, &[(0, 100, 30)], "collapsed split reclaims the divider");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(g.focus(), Some(0));
        // Closing the last pane asks for the tab to close.
        match g.apply(Cmd::ClosePane) {
            Effect::Closed { id, empty, resizes } => {
                assert_eq!((id, empty), (0, true));
                assert!(resizes.is_empty());
            }
            other => panic!("{other:?}"),
        }
        // Empty group: every command is inert, focus chokes are safe.
        assert_eq!(g.apply(Cmd::SplitH), Effect::Nothing);
        assert_eq!(g.apply(Cmd::FocusNext), Effect::Nothing);
        assert_eq!(g.apply(Cmd::ClosePane), Effect::Nothing);
        assert_eq!(g.focus(), None);
        assert_eq!(g.resize(80, 24), vec![]);
    }

    #[test]
    fn tab_resize_relays_new_sizes_to_every_pane() {
        let mut g = Group::new(80, 24);
        g.apply(Cmd::SplitV); // top 11, divider, bottom 12
        assert_eq!(g.resize(120, 41), vec![(0, 120, 20), (1, 120, 20)]);
        // Shrinking below a divider row: children still get sane sizes.
        let sizes = g.resize(40, 1);
        let total_h: u32 = sizes.iter().map(|(_, _, h)| h).sum();
        assert!(total_h <= 1 && sizes.len() == 2, "{sizes:?}");
    }

    #[test]
    fn compose_tiles_panes_and_paints_divider_cells() {
        // 101x30 side-by-side: [0]=50 cols, divider col 50, [1]=50 cols.
        let mut g = Group::new(101, 30);
        g.apply(Cmd::SplitH);
        let rects = g.layout.rects(101, 30);
        let div = [0.3f32, 0.3, 0.3, 1.0];
        let grid = compose_grid(&rects, 101, 30, Some(div), |id, row| {
            // Left pane spells 'L', right pane spells 'R'; pane 1 row 2 is
            // short (3 cells) to prove padding.
            let ch = if id == 0 { 'L' } else { 'R' };
            let w = if id == 1 && row == 2 { 3 } else { 50 };
            Some(vec![cell(ch); w])
        });
        assert_eq!(grid.len(), 30);
        assert_eq!(grid[0][0].ch, 'L');
        assert_eq!(grid[0][49].ch, 'L');
        assert_eq!(grid[0][50].bg, Some(div), "divider column");
        assert_eq!(grid[0][51].ch, 'R');
        assert_eq!(grid[0][100].ch, 'R');
        // Short row (3 cells): 0..2 painted, 3..49 blank defaults, NOT dividers.
        assert_eq!(grid[2][53].ch, 'R');
        assert_eq!(grid[2][54].ch, ' ');
        assert_eq!(grid[2][54].bg, None, "padded cells are pane background, not divider");
        assert_eq!(grid[2][100].ch, ' ', "padding extends to the pane edge");
    }

    #[test]
    fn compose_handles_missing_rows_and_clips_to_the_tab() {
        let mut g = Group::new(80, 24);
        g.apply(Cmd::SplitH);
        let rects = g.layout.rects(80, 24);
        // Pane 0 never answers (None rows); pane 1 answers too wide (clips).
        let full = compose_grid(&rects, 80, 24, Some([0.2, 0.2, 0.2, 1.0]), |id, _row| {
            (id == 1).then(|| vec![cell('X'); 500])
        });
        assert_eq!(full.len(), 24);
        assert!(full.iter().all(|l| l.len() == 80));
        assert!(full.iter().all(|l| l[0].ch == ' ' && l[0].bg.is_none()));
        // w=80: pane 0 = 40 cols (unanswered -> blank), divider col 40,
        // pane 1 = x 41..79; its 500-cell rows clip to the 39-col rect.
        assert_eq!(full[5][41].ch, 'X', "pane 1 starts right of its divider");
        assert_eq!(full[5][79].ch, 'X', "rows clip at the pane edge");
        assert_eq!(full[5][40].bg, Some([0.2, 0.2, 0.2, 1.0]));
        // Clipping the whole grid narrower than pane 1: no panic, no spill.
        let narrow = compose_grid(&rects, 40, 24, Some([0.2, 0.2, 0.2, 1.0]), |id, _row| {
            (id == 1).then(|| vec![cell('X'); 8])
        });
        assert!(narrow.iter().all(|l| l.len() == 40), "clipped to the tab width");
        assert!(narrow.iter().all(|l| !l.iter().any(|c| c.ch == 'X')), "off-grid pane stays out");
    }
}
