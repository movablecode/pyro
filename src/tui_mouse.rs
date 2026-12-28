//! tui-mouse: pure routing logic for mouse input delivered to TUI sessions
//! that explicitly subscribe (`pyro.tui.open { on_mouse = fn }` for Popup
//! TUIs, `pyro.term.on_mouse(id, fn)` for Workarea TUI tabs).
//!
//! Everything here is winit-free and Lua-free so it can be unit tested like
//! `plan_quit_step`: the app feeds raw facts (button edge / cursor move /
//! wheel, the cursor position in logical px, the grid geometry, modifiers and
//! whether the target has a subscriber) and gets back at most one
//! [`MouseEvent`] to hand to the plugin. An unsubscribed target returns
//! `None` immediately, so it pays nothing beyond the `subscribed` flag check.

/// Event kind (`ev.type` in Lua).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseKind {
    Press,
    Release,
    Drag,
    Wheel,
    Move,
    Leave,
}

impl MouseKind {
    pub fn as_str(self) -> &'static str {
        match self {
            MouseKind::Press => "press",
            MouseKind::Release => "release",
            MouseKind::Drag => "drag",
            MouseKind::Wheel => "wheel",
            MouseKind::Move => "move",
            MouseKind::Leave => "leave",
        }
    }
}

/// Mouse button (`ev.button` in Lua). Back/forward/other buttons are not
/// part of v1 and never produce an event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseBtn {
    Left,
    Right,
    Middle,
}

impl MouseBtn {
    pub fn as_str(self) -> &'static str {
        match self {
            MouseBtn::Left => "left",
            MouseBtn::Right => "right",
            MouseBtn::Middle => "middle",
        }
    }
}

/// Keyboard modifiers at the moment of the event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
}

/// One routed event, exactly what the Lua callback receives.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MouseEvent {
    pub kind: MouseKind,
    /// 1-based cell column inside the grid (clamped to `1..=cols`).
    pub col: usize,
    /// 1-based cell row inside the grid (clamped to `1..=rows`).
    pub row: usize,
    /// `None` for wheel/hover events.
    pub button: Option<MouseBtn>,
    /// Logical px offset relative to the grid origin for `Move` events.
    /// `None` for press/release/drag/wheel/leave events.
    pub px: Option<(f64, f64)>,
    /// Wheel deltas in lines (0.0 for non-wheel events). Same sign as winit:
    /// positive `dy` = wheel rolled up / away from the user.
    pub dx: f64,
    pub dy: f64,
    pub mods: Mods,
}

/// Geometry of a TUI cell grid on screen, in LOGICAL px.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grid {
    pub ox: f32,
    pub oy: f32,
    pub cell_w: f32,
    pub cell_h: f32,
    pub cols: usize,
    pub rows: usize,
}

impl Grid {
    /// Is the logical-px point inside the grid rectangle? Non-finite
    /// coordinates are outside.
    pub fn contains(&self, x: f32, y: f32) -> bool {
        if !(x.is_finite() && y.is_finite()) || self.cols == 0 || self.rows == 0 {
            return false;
        }
        x >= self.ox
            && y >= self.oy
            && x < self.ox + self.cols as f32 * self.cell_w
            && y < self.oy + self.rows as f32 * self.cell_h
    }

    /// 1-based `(col, row)` under the point, clamped into the grid.
    pub fn cell(&self, x: f32, y: f32) -> (usize, usize) {
        let axis = |v: f32, o: f32, size: f32, n: usize| -> usize {
            if !v.is_finite() || size <= 0.0 || n == 0 {
                return 1;
            }
            let idx = ((v - o) / size).floor();
            if idx < 0.0 {
                1
            } else {
                ((idx as usize) + 1).min(n)
            }
        };
        (
            axis(x, self.ox, self.cell_w, self.cols),
            axis(y, self.oy, self.cell_h, self.rows),
        )
    }
}

/// Origin of a Popup TUI that owns an OS window: the grid is centered in the
/// window (never negative), same as the window paint pass.
pub fn window_grid_origin(win_w: f32, win_h: f32, cols: usize, rows: usize, cell_w: f32, cell_h: f32) -> (f32, f32) {
    (
        ((win_w - cols as f32 * cell_w) * 0.5).max(0.0),
        ((win_h - rows as f32 * cell_h) * 0.5).max(0.0),
    )
}

/// Origin of a Popup TUI drawn as an overlay in the main window: centered
/// with an 8 px minimum margin, same as the overlay paint pass.
pub fn overlay_grid_origin(win_w: f32, win_h: f32, cols: usize, rows: usize, cell_w: f32, cell_h: f32) -> (f32, f32) {
    (
        ((win_w - cols as f32 * cell_w) * 0.5).max(8.0),
        ((win_h - rows as f32 * cell_h) * 0.5).max(8.0),
    )
}

/// Convert a winit wheel delta to line deltas. `LineDelta` is already in
/// lines; `PixelDelta` is divided by the cell height.
pub fn wheel_lines(dx: f32, dy: f32, pixel: bool, cell_h: f32) -> (f64, f64) {
    let (mut x, mut y) = (dx as f64, dy as f64);
    if pixel {
        let h = if cell_h > 0.0 { cell_h as f64 } else { 1.0 };
        x /= h;
        y /= h;
    }
    (
        if x.is_finite() { x } else { 0.0 },
        if y.is_finite() { y } else { 0.0 },
    )
}

/// What happened, before routing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RawMouse {
    Button { button: MouseBtn, pressed: bool },
    Moved,
    Wheel { dx: f32, dy: f32, pixel: bool },
    Left,
}

/// Adapter: winit window event -> [`RawMouse`] (None for anything that is
/// not a left/right/middle button edge, a cursor move, a cursor leave, or a
/// wheel scroll).
pub fn raw_from_window_event(event: &winit::event::WindowEvent) -> Option<RawMouse> {
    use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
    match event {
        WindowEvent::MouseInput { state, button, .. } => {
            let button = match button {
                MouseButton::Left => MouseBtn::Left,
                MouseButton::Right => MouseBtn::Right,
                MouseButton::Middle => MouseBtn::Middle,
                _ => return None,
            };
            Some(RawMouse::Button { button, pressed: *state == ElementState::Pressed })
        }
        WindowEvent::CursorMoved { .. } => Some(RawMouse::Moved),
        WindowEvent::CursorLeft { .. } => Some(RawMouse::Left),
        WindowEvent::MouseWheel { delta, .. } => Some(match delta {
            MouseScrollDelta::LineDelta(x, y) => RawMouse::Wheel { dx: *x, dy: *y, pixel: false },
            MouseScrollDelta::PixelDelta(p) => RawMouse::Wheel { dx: p.x as f32, dy: p.y as f32, pixel: true },
        }),
        _ => None,
    }
}

/// Press..release and hover state of one subscriber target.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MouseTracker {
    held: Option<MouseBtn>,
    last_hover: Option<(usize, usize)>,
}

impl MouseTracker {
    /// Is a button currently held (a press was delivered, release pending)?
    /// The app uses this to skip all work for plain cursor motion.
    pub fn is_held(&self) -> bool {
        self.held.is_some()
    }

    pub fn reset(&mut self) {
        self.held = None;
        self.last_hover = None;
    }

    /// Cancel any active hold/hover when an overlay takes input priority or the
    /// target loses visibility. Drops any held button cleanly and, if a cell
    /// was being hovered (with no button held), returns a synthetic `Leave`
    /// event so the subscriber can clear its hover highlight.
    pub fn cancel(&mut self, mods: Mods) -> Option<MouseEvent> {
        if self.held.take().is_some() {
            self.last_hover = None;
            return None;
        }
        let (col, row) = self.last_hover.take()?;
        Some(MouseEvent {
            kind: MouseKind::Leave,
            col,
            row,
            button: None,
            px: None,
            dx: 0.0,
            dy: 0.0,
            mods,
        })
    }

    /// Route one raw input to at most one event (no hover forwarding).
    pub fn route(
        &mut self,
        raw: RawMouse,
        pos: (f32, f32),
        grid: &Grid,
        mods: Mods,
        subscribed: bool,
    ) -> Option<MouseEvent> {
        self.route_with_hover(raw, pos, grid, mods, subscribed, false)
    }

    /// Route one raw input to at most one event.
    ///
    /// - Not `subscribed` -> `None` (and any stale hold/hover is dropped).
    /// - `Press`: only inside the grid; starts the press..release window.
    ///   A second button pressed while one is held is ignored (v1 tracks one
    ///   button at a time).
    /// - `Release`: delivered for the held button regardless of where the
    ///   cursor is (cell clamped into the grid) so a drag never loses its end.
    /// - `Moved`: `Drag` while a button is held AND the cursor is inside the
    ///   grid; when no button is held and `hover` is true, emits `Move` (with
    ///   same-cell coalescing) inside the grid, or `Leave` when moving out of
    ///   the grid after hovering.
    /// - `Left`: when no button is held and `hover` is true and the cursor was
    ///   hovering a cell, emits `Leave` and clears hover state.
    /// - `Wheel`: only inside the grid; `cell_h` converts pixel deltas.
    pub fn route_with_hover(
        &mut self,
        raw: RawMouse,
        pos: (f32, f32),
        grid: &Grid,
        mods: Mods,
        subscribed: bool,
        hover: bool,
    ) -> Option<MouseEvent> {
        if !subscribed {
            self.held = None;
            self.last_hover = None;
            return None;
        }
        let (x, y) = pos;
        match raw {
            RawMouse::Button { button, pressed: true } => {
                if self.held.is_some() || !grid.contains(x, y) {
                    return None;
                }
                self.held = Some(button);
                self.last_hover = None;
                let (col, row) = grid.cell(x, y);
                Some(MouseEvent { kind: MouseKind::Press, col, row, button: Some(button), px: None, dx: 0.0, dy: 0.0, mods })
            }
            RawMouse::Button { button, pressed: false } => {
                if self.held != Some(button) {
                    return None;
                }
                self.held = None;
                let (col, row) = grid.cell(x, y);
                Some(MouseEvent { kind: MouseKind::Release, col, row, button: Some(button), px: None, dx: 0.0, dy: 0.0, mods })
            }
            RawMouse::Moved => {
                if let Some(button) = self.held {
                    if !grid.contains(x, y) {
                        return None;
                    }
                    let (col, row) = grid.cell(x, y);
                    return Some(MouseEvent { kind: MouseKind::Drag, col, row, button: Some(button), px: None, dx: 0.0, dy: 0.0, mods });
                }
                if !hover {
                    self.last_hover = None;
                    return None;
                }
                if !grid.contains(x, y) {
                    let (col, row) = self.last_hover.take()?;
                    return Some(MouseEvent { kind: MouseKind::Leave, col, row, button: None, px: None, dx: 0.0, dy: 0.0, mods });
                }
                let (col, row) = grid.cell(x, y);
                if self.last_hover == Some((col, row)) {
                    return None;
                }
                self.last_hover = Some((col, row));
                Some(MouseEvent {
                    kind: MouseKind::Move,
                    col,
                    row,
                    button: None,
                    px: Some(((x - grid.ox) as f64, (y - grid.oy) as f64)),
                    dx: 0.0,
                    dy: 0.0,
                    mods,
                })
            }
            RawMouse::Left => {
                let (col, row) = self.last_hover.take()?;
                if self.held.is_some() || !hover {
                    return None;
                }
                Some(MouseEvent { kind: MouseKind::Leave, col, row, button: None, px: None, dx: 0.0, dy: 0.0, mods })
            }
            RawMouse::Wheel { dx, dy, pixel } => {
                if !grid.contains(x, y) {
                    return None;
                }
                let (ldx, ldy) = wheel_lines(dx, dy, pixel, grid.cell_h);
                let (col, row) = grid.cell(x, y);
                Some(MouseEvent { kind: MouseKind::Wheel, col, row, button: None, px: None, dx: ldx, dy: ldy, mods })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid() -> Grid {
        Grid { ox: 10.0, oy: 20.0, cell_w: 8.0, cell_h: 16.0, cols: 10, rows: 5 }
    }
    const NO_MODS: Mods = Mods { shift: false, ctrl: false, alt: false };

    fn press(b: MouseBtn) -> RawMouse {
        RawMouse::Button { button: b, pressed: true }
    }
    fn release(b: MouseBtn) -> RawMouse {
        RawMouse::Button { button: b, pressed: false }
    }

    #[test]
    fn cell_mapping_is_one_based_and_clamped() {
        let g = grid();
        assert_eq!(g.cell(10.0, 20.0), (1, 1));
        assert_eq!(g.cell(17.9, 35.9), (1, 1));
        assert_eq!(g.cell(18.0, 36.0), (2, 2));
        assert_eq!(g.cell(89.9, 99.9), (10, 5));
        // outside: clamped, never 0 or cols+1
        assert_eq!(g.cell(-500.0, -500.0), (1, 1));
        assert_eq!(g.cell(5000.0, 5000.0), (10, 5));
        assert_eq!(g.cell(f32::NAN, f32::INFINITY), (1, 1));
    }

    #[test]
    fn contains_is_half_open() {
        let g = grid();
        assert!(g.contains(10.0, 20.0));
        assert!(g.contains(89.99, 99.99));
        assert!(!g.contains(90.0, 50.0));
        assert!(!g.contains(50.0, 100.0));
        assert!(!g.contains(9.99, 50.0));
        assert!(!g.contains(f32::NAN, 50.0));
    }

    #[test]
    fn origins_center_and_clamp() {
        // window: centered, never negative
        assert_eq!(window_grid_origin(200.0, 100.0, 10, 5, 8.0, 16.0), (60.0, 10.0));
        assert_eq!(window_grid_origin(50.0, 50.0, 10, 5, 8.0, 16.0), (0.0, 0.0));
        // overlay: 8px minimum margin
        assert_eq!(overlay_grid_origin(200.0, 100.0, 10, 5, 8.0, 16.0), (60.0, 10.0));
        assert_eq!(overlay_grid_origin(50.0, 50.0, 10, 5, 8.0, 16.0), (8.0, 8.0));
    }

    #[test]
    fn no_subscriber_means_no_dispatch_and_drops_hold() {
        let mut t = MouseTracker::default();
        let g = grid();
        // subscribed press starts a hold ...
        assert!(t.route(press(MouseBtn::Left), (20.0, 30.0), &g, NO_MODS, true).is_some());
        assert!(t.is_held());
        // ... unsubscribing drops it and nothing is delivered
        assert_eq!(t.route(RawMouse::Moved, (20.0, 30.0), &g, NO_MODS, false), None);
        assert!(!t.is_held());
        assert_eq!(t.route(press(MouseBtn::Left), (20.0, 30.0), &g, NO_MODS, false), None);
        assert_eq!(t.route(release(MouseBtn::Left), (20.0, 30.0), &g, NO_MODS, false), None);
        assert_eq!(
            t.route(RawMouse::Wheel { dx: 0.0, dy: 1.0, pixel: false }, (20.0, 30.0), &g, NO_MODS, false),
            None
        );
    }

    #[test]
    fn press_drag_release_cycle() {
        let mut t = MouseTracker::default();
        let g = grid();
        let p = t.route(press(MouseBtn::Left), (12.0, 22.0), &g, NO_MODS, true).unwrap();
        assert_eq!((p.kind, p.col, p.row, p.button), (MouseKind::Press, 1, 1, Some(MouseBtn::Left)));
        let d = t.route(RawMouse::Moved, (30.0, 40.0), &g, NO_MODS, true).unwrap();
        assert_eq!((d.kind, d.col, d.row, d.button), (MouseKind::Drag, 3, 2, Some(MouseBtn::Left)));
        let r = t.route(release(MouseBtn::Left), (30.0, 40.0), &g, NO_MODS, true).unwrap();
        assert_eq!((r.kind, r.col, r.row, r.button), (MouseKind::Release, 3, 2, Some(MouseBtn::Left)));
        assert!(!t.is_held());
        // after release, motion is silent (no hover events in v1)
        assert_eq!(t.route(RawMouse::Moved, (30.0, 40.0), &g, NO_MODS, true), None);
    }

    #[test]
    fn motion_without_button_is_never_dispatched() {
        let mut t = MouseTracker::default();
        let g = grid();
        for i in 0..20 {
            assert_eq!(t.route(RawMouse::Moved, (10.0 + i as f32, 30.0), &g, NO_MODS, true), None);
        }
    }

    #[test]
    fn press_outside_grid_is_not_delivered_and_starts_no_hold() {
        let mut t = MouseTracker::default();
        let g = grid();
        assert_eq!(t.route(press(MouseBtn::Left), (5.0, 30.0), &g, NO_MODS, true), None);
        assert!(!t.is_held());
        // so a following release / drag are silent too
        assert_eq!(t.route(RawMouse::Moved, (20.0, 30.0), &g, NO_MODS, true), None);
        assert_eq!(t.route(release(MouseBtn::Left), (20.0, 30.0), &g, NO_MODS, true), None);
    }

    #[test]
    fn drag_outside_is_skipped_but_release_outside_is_clamped_and_delivered() {
        let mut t = MouseTracker::default();
        let g = grid();
        t.route(press(MouseBtn::Right), (20.0, 30.0), &g, NO_MODS, true).unwrap();
        assert_eq!(t.route(RawMouse::Moved, (500.0, 30.0), &g, NO_MODS, true), None);
        let r = t.route(release(MouseBtn::Right), (500.0, -40.0), &g, NO_MODS, true).unwrap();
        assert_eq!((r.kind, r.col, r.row, r.button), (MouseKind::Release, 10, 1, Some(MouseBtn::Right)));
        assert!(!t.is_held());
    }

    #[test]
    fn only_one_button_is_tracked_at_a_time() {
        let mut t = MouseTracker::default();
        let g = grid();
        t.route(press(MouseBtn::Left), (20.0, 30.0), &g, NO_MODS, true).unwrap();
        assert_eq!(t.route(press(MouseBtn::Right), (20.0, 30.0), &g, NO_MODS, true), None);
        // releasing the non-held button is ignored, the held one still ends it
        assert_eq!(t.route(release(MouseBtn::Right), (20.0, 30.0), &g, NO_MODS, true), None);
        assert!(t.is_held());
        let d = t.route(RawMouse::Moved, (20.0, 30.0), &g, NO_MODS, true).unwrap();
        assert_eq!(d.button, Some(MouseBtn::Left));
        assert!(t.route(release(MouseBtn::Left), (20.0, 30.0), &g, NO_MODS, true).is_some());
    }

    #[test]
    fn all_three_buttons_map_to_their_names() {
        for (b, name) in [(MouseBtn::Left, "left"), (MouseBtn::Right, "right"), (MouseBtn::Middle, "middle")] {
            let mut t = MouseTracker::default();
            let e = t.route(press(b), (20.0, 30.0), &grid(), NO_MODS, true).unwrap();
            assert_eq!(e.button.unwrap().as_str(), name);
            assert_eq!(e.kind.as_str(), "press");
        }
        assert_eq!(MouseKind::Release.as_str(), "release");
        assert_eq!(MouseKind::Drag.as_str(), "drag");
        assert_eq!(MouseKind::Wheel.as_str(), "wheel");
    }

    #[test]
    fn modifiers_are_carried_through() {
        let mut t = MouseTracker::default();
        let m = Mods { shift: true, ctrl: false, alt: true };
        let e = t.route(press(MouseBtn::Left), (20.0, 30.0), &grid(), m, true).unwrap();
        assert_eq!(e.mods, m);
        let w = t
            .route(RawMouse::Wheel { dx: 0.0, dy: 1.0, pixel: false }, (20.0, 30.0), &grid(), m, true)
            .unwrap();
        assert_eq!(w.mods, m);
    }

    #[test]
    fn wheel_line_and_pixel_deltas() {
        let mut t = MouseTracker::default();
        let g = grid(); // cell_h 16
        let line = t
            .route(RawMouse::Wheel { dx: 1.0, dy: -3.0, pixel: false }, (20.0, 30.0), &g, NO_MODS, true)
            .unwrap();
        assert_eq!((line.kind, line.button, line.dx, line.dy), (MouseKind::Wheel, None, 1.0, -3.0));
        let px = t
            .route(RawMouse::Wheel { dx: 0.0, dy: 32.0, pixel: true }, (20.0, 30.0), &g, NO_MODS, true)
            .unwrap();
        assert_eq!((px.dx, px.dy), (0.0, 2.0));
        let (x, y) = wheel_lines(8.0, -24.0, true, 16.0);
        assert_eq!((x, y), (0.5, -1.5));
        // degenerate cell height / non-finite never produce NaN
        assert_eq!(wheel_lines(f32::NAN, 5.0, true, 0.0), (0.0, 5.0));
    }

    #[test]
    fn wheel_outside_grid_is_not_delivered_and_does_not_touch_hold() {
        let mut t = MouseTracker::default();
        let g = grid();
        assert_eq!(
            t.route(RawMouse::Wheel { dx: 0.0, dy: 1.0, pixel: false }, (500.0, 30.0), &g, NO_MODS, true),
            None
        );
        t.route(press(MouseBtn::Left), (20.0, 30.0), &g, NO_MODS, true).unwrap();
        assert_eq!(
            t.route(RawMouse::Wheel { dx: 0.0, dy: 1.0, pixel: false }, (500.0, 30.0), &g, NO_MODS, true),
            None
        );
        assert!(t.is_held());
    }

    #[test]
    fn wheel_while_idle_reports_cell_and_clamps() {
        let mut t = MouseTracker::default();
        let e = t
            .route(RawMouse::Wheel { dx: 0.0, dy: 1.0, pixel: false }, (89.0, 99.0), &grid(), NO_MODS, true)
            .unwrap();
        assert_eq!((e.col, e.row), (10, 5));
    }

    #[test]
    fn empty_grid_never_matches() {
        let g = Grid { ox: 0.0, oy: 0.0, cell_w: 8.0, cell_h: 16.0, cols: 0, rows: 0 };
        let mut t = MouseTracker::default();
        assert_eq!(t.route(press(MouseBtn::Left), (1.0, 1.0), &g, NO_MODS, true), None);
    }

    #[test]
    fn hover_opt_in_emits_move_coalesces_same_cell_and_emits_leave() {
        let mut t = MouseTracker::default();
        let g = grid(); // ox=10, oy=20, cw=8, ch=16
        // default route() never emits hover
        assert_eq!(t.route(RawMouse::Moved, (12.0, 22.0), &g, NO_MODS, true), None);
        // hover=false explicitly never emits hover
        assert_eq!(t.route_with_hover(RawMouse::Moved, (12.0, 22.0), &g, NO_MODS, true, false), None);

        // hover=true emits Move with cell + grid-relative px coords
        let e1 = t.route_with_hover(RawMouse::Moved, (12.0, 24.0), &g, NO_MODS, true, true).unwrap();
        assert_eq!((e1.kind, e1.col, e1.row, e1.button), (MouseKind::Move, 1, 1, None));
        assert_eq!(e1.px, Some((2.0, 4.0)));
        assert_eq!(e1.kind.as_str(), "move");

        // sub-cell jitter in same cell (1,1) is coalesced
        assert_eq!(t.route_with_hover(RawMouse::Moved, (17.5, 35.5), &g, NO_MODS, true, true), None);

        // moving to a new cell (2,2) emits Move
        let e2 = t.route_with_hover(RawMouse::Moved, (18.0, 36.0), &g, NO_MODS, true, true).unwrap();
        assert_eq!((e2.kind, e2.col, e2.row, e2.px), (MouseKind::Move, 2, 2, Some((8.0, 16.0))));

        // moving outside the grid emits Leave with the last hovered cell
        let lv = t.route_with_hover(RawMouse::Moved, (5.0, 36.0), &g, NO_MODS, true, true).unwrap();
        assert_eq!((lv.kind, lv.col, lv.row, lv.px, lv.button), (MouseKind::Leave, 2, 2, None, None));
        assert_eq!(lv.kind.as_str(), "leave");

        // staying outside does not spam Leave
        assert_eq!(t.route_with_hover(RawMouse::Moved, (2.0, 36.0), &g, NO_MODS, true, true), None);

        // re-entering same cell (2,2) emits Move again
        let e3 = t.route_with_hover(RawMouse::Moved, (18.5, 36.5), &g, NO_MODS, true, true).unwrap();
        assert_eq!((e3.kind, e3.col, e3.row), (MouseKind::Move, 2, 2));

        // CursorLeft emits Leave and clears hover state
        let lv2 = t.route_with_hover(RawMouse::Left, (18.5, 36.5), &g, NO_MODS, true, true).unwrap();
        assert_eq!((lv2.kind, lv2.col, lv2.row), (MouseKind::Leave, 2, 2));
        assert_eq!(t.route_with_hover(RawMouse::Left, (18.5, 36.5), &g, NO_MODS, true, true), None);
    }

    #[test]
    fn hover_drag_takes_precedence_and_press_resets_hover() {
        let mut t = MouseTracker::default();
        let g = grid();
        assert!(t.route_with_hover(RawMouse::Moved, (12.0, 22.0), &g, NO_MODS, true, true).is_some());
        let p = t.route_with_hover(press(MouseBtn::Left), (12.0, 22.0), &g, NO_MODS, true, true).unwrap();
        assert_eq!(p.kind, MouseKind::Press);
        let d = t.route_with_hover(RawMouse::Moved, (13.0, 23.0), &g, NO_MODS, true, true).unwrap();
        assert_eq!((d.kind, d.button, d.px), (MouseKind::Drag, Some(MouseBtn::Left), None));
        // CursorLeft while dragging must NOT drop hold or emit Leave
        assert_eq!(t.route_with_hover(RawMouse::Left, (13.0, 23.0), &g, NO_MODS, true, true), None);
        assert!(t.is_held());
        let r = t.route_with_hover(release(MouseBtn::Left), (13.0, 23.0), &g, NO_MODS, true, true).unwrap();
        assert_eq!(r.kind, MouseKind::Release);
        // After release, moving again emits Move
        let m = t.route_with_hover(RawMouse::Moved, (13.0, 23.0), &g, NO_MODS, true, true).unwrap();
        assert_eq!(m.kind, MouseKind::Move);
    }

    #[test]
    fn cancel_drops_hold_or_emits_leave_once() {
        let mut t = MouseTracker::default();
        let g = grid();
        // Hovering -> cancel emits Leave once, then None
        assert_eq!(
            t.route_with_hover(RawMouse::Moved, (12.0, 22.0), &g, NO_MODS, true, true)
                .map(|e| e.kind),
            Some(MouseKind::Move)
        );
        let lv = t.cancel(NO_MODS).expect("cancel should emit Leave when hovering");
        assert_eq!((lv.kind, lv.col, lv.row), (MouseKind::Leave, 1, 1));
        assert_eq!(t.cancel(NO_MODS), None);

        // Held button -> cancel drops hold cleanly and emits no Leave
        assert!(t.route_with_hover(press(MouseBtn::Left), (12.0, 22.0), &g, NO_MODS, true, true).is_some());
        assert!(t.is_held());
        assert_eq!(t.cancel(NO_MODS), None);
        assert!(!t.is_held());
        assert_eq!(t.route_with_hover(release(MouseBtn::Left), (12.0, 22.0), &g, NO_MODS, true, true), None);
    }
}
