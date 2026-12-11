use mlua::RegistryKey;

use crate::pixel_layer::PxImageRef;

/// Modern dark-themed 16-color TUI palette (RGB).
pub fn dos_color(idx: u8) -> [u8; 3] {
    match idx & 0x0F {
        0 => [11, 15, 22],      // Deep Dark (surface/text)
        1 => [15, 20, 29],      // Slate Dark (main TUI background)
        2 => [63, 185, 80],     // Green
        3 => [30, 58, 95],      // Muted Navy (selection / header bar)
        4 => [218, 54, 51],     // Red
        5 => [188, 140, 255],   // Magenta
        6 => [210, 153, 34],    // Amber
        7 => [201, 209, 217],   // Soft LightGray (primary text)
        8 => [110, 118, 129],   // Muted Gray
        9 => [56, 139, 253],    // Accent Blue (dividers)
        10 => [86, 211, 100],   // LightGreen
        11 => [125, 211, 252],  // Soft Cyan (borders / labels)
        12 => [248, 81, 73],    // LightRed
        13 => [210, 168, 255],  // LightMagenta
        14 => [229, 192, 123],  // Soft Gold (dirs / headings)
        _ => [240, 246, 252],   // Crisp White
    }
}

/// m2-07: the two TUI kinds the plugin API speaks about. A **Popup TUI** is a
/// fixed `cols` x `rows` grid shown in its own OS window (or as an overlay
/// when `window = false`); a **Workarea TUI** fills a tab's content area and
/// follows it through `on_resize(cols, rows)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TuiKind {
    Popup,
    Workarea,
}

impl TuiKind {
    #[cfg_attr(not(test), allow(dead_code))] // spelling proof for the API/docs
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Popup => "popup",
            Self::Workarea => "workarea",
        }
    }
}

/// m2-07: parse the `kind` option of `pyro.tui.open` / `pyro.term.create`.
/// Backward compatibility is the contract here: no `kind`, an empty string, or
/// a non-string value all mean Popup TUI, exactly like every call written
/// before m2-07. Only the two documented spellings (case- and
/// whitespace-insensitive) are accepted; anything else is an error rather than
/// a silent Popup, so a typo like `kind = "work_area"` surfaces immediately.
pub fn parse_tui_kind(raw: Option<&str>) -> Result<TuiKind, String> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(TuiKind::Popup),
        Some(s) => match s.to_ascii_lowercase().as_str() {
            "popup" => Ok(TuiKind::Popup),
            "workarea" => Ok(TuiKind::Workarea),
            other => Err(format!(
                "unknown TUI kind {other:?} (expected \"popup\" or \"workarea\")"
            )),
        },
    }
}

#[derive(Clone, Copy)]
pub struct TuiCell {
    pub ch: char,
    pub fg: TuiColor,
    pub bg: TuiColor,
}

/// g-03a: logical pixels per TUI cell. The paint pass uses these same
/// numbers (`paint_tui` in main.rs), so `pyro.tui.size_px()` reports exactly
/// what the renderer lays out.
pub const PX_CELL_W: f32 = 8.4;
pub const PX_CELL_H: f32 = 20.0;

/// g-03a: one command of a TUI's pixel layer — the draw list rendered AFTER
/// the character cells. Coordinates are LOGICAL pixels relative to the TUI
/// origin (DPI scaling happens in the render pass, g-03b). The list is
/// recorded per frame and cleared by `clear`, exactly like the cell grid.
///
/// g-04 adds rounded rects, filled circles, polylines/polygons and PNG
/// images; colors may carry alpha (`TuiColor::Rgba`). Shapes render
/// anti-aliased through tiny-skia (`crate::pixel_layer`).
#[derive(Clone, Debug, PartialEq)]
pub enum PxCommand {
    /// 1 physical-px rectangle outline.
    Rect { x: f32, y: f32, w: f32, h: f32, color: TuiColor },
    FillRect { x: f32, y: f32, w: f32, h: f32, color: TuiColor },
    Line { x1: f32, y1: f32, x2: f32, y2: f32, color: TuiColor },
    /// Circle outline centered at (cx, cy), 1 physical px wide.
    Circle { cx: f32, cy: f32, r: f32, color: TuiColor },
    Text { x: f32, y: f32, text: String, size: f32, color: TuiColor },
    /// g-04: rounded-rect outline; `width` in logical px (0 = 1 physical px).
    RoundRect { x: f32, y: f32, w: f32, h: f32, radius: f32, width: f32, color: TuiColor },
    FillRoundRect { x: f32, y: f32, w: f32, h: f32, radius: f32, color: TuiColor },
    FillCircle { cx: f32, cy: f32, r: f32, color: TuiColor },
    /// g-04: stroked polyline (or closed polygon outline); `width` logical px
    /// (0 = 1 physical px).
    Poly { pts: Vec<(f32, f32)>, closed: bool, width: f32, color: TuiColor },
    /// g-04: filled polygon (implicitly closed, non-zero winding).
    FillPoly { pts: Vec<(f32, f32)>, color: TuiColor },
    /// g-04: decoded PNG scaled into the logical rect `(x, y, w, h)`;
    /// `alpha` 0.0-1.0.
    Image { img: PxImageRef, x: f32, y: f32, w: f32, h: f32, alpha: f32 },
}

/// Largest |coordinate| (logical px) a command may carry: tiny-skia's
/// rasterizer works in fixed point, so absurd values are refused up front.
pub const PX_COORD_LIMIT: f32 = 1.0e6;
/// Most vertices one polyline/polygon command may carry.
pub const PX_MAX_POLY_POINTS: usize = 100_000;
/// Most commands one TUI's list may hold (a frame's worth of chart ink).
pub const PX_MAX_COMMANDS: usize = 200_000;

/// Append a command, enforcing finiteness/range and the list cap.
pub fn px_push(list: &mut Vec<PxCommand>, cmd: PxCommand) -> Result<(), &'static str> {
    if !cmd.is_finite() {
        return Err("TUI px coordinates must be finite numbers within +-1000000 (NaN/inf refused)");
    }
    if list.len() >= PX_MAX_COMMANDS {
        return Err("TUI pixel command list is full (200000 commands); call clear()");
    }
    list.push(cmd);
    Ok(())
}

impl PxCommand {
    /// Every coordinate (and text size) is a finite number within
    /// `PX_COORD_LIMIT`: NaN/inf/absurd commands are refused at record time
    /// so a plugin bug can never poison the list.
    pub fn is_finite(&self) -> bool {
        let ok = |v: f32| v.is_finite() && v.abs() <= PX_COORD_LIMIT;
        match self {
            Self::Rect { x, y, w, h, .. } | Self::FillRect { x, y, w, h, .. } => {
                ok(*x) && ok(*y) && ok(*w) && ok(*h)
            }
            Self::Line { x1, y1, x2, y2, .. } => ok(*x1) && ok(*y1) && ok(*x2) && ok(*y2),
            Self::Circle { cx, cy, r, .. } | Self::FillCircle { cx, cy, r, .. } => {
                ok(*cx) && ok(*cy) && ok(*r)
            }
            Self::Text { x, y, size, .. } => ok(*x) && ok(*y) && ok(*size),
            Self::RoundRect { x, y, w, h, radius, width, .. } => {
                ok(*x) && ok(*y) && ok(*w) && ok(*h) && ok(*radius) && ok(*width)
            }
            Self::FillRoundRect { x, y, w, h, radius, .. } => {
                ok(*x) && ok(*y) && ok(*w) && ok(*h) && ok(*radius)
            }
            Self::Poly { pts, width, .. } => {
                ok(*width) && pts.len() <= PX_MAX_POLY_POINTS && pts.iter().all(|p| ok(p.0) && ok(p.1))
            }
            Self::FillPoly { pts, .. } => {
                pts.len() <= PX_MAX_POLY_POINTS && pts.iter().all(|p| ok(p.0) && ok(p.1))
            }
            Self::Image { x, y, w, h, alpha, .. } => {
                ok(*x) && ok(*y) && ok(*w) && ok(*h) && alpha.is_finite()
            }
        }
    }

    /// Clip against the TUI's pixel bounds `(0,0)-(w,h)`.
    /// `None` = provably invisible (dropped from the list); rects shrink to
    /// the intersection, lines to their Cohen-Sutherland segment inside the
    /// bounds, everything else (circles, text, rounded rects, polylines,
    /// images) keeps its geometry and is only bounding-box tested — the
    /// pixel-exact edge clip is the renderer's pixmap/scissor.
    pub fn clipped(&self, w: f32, h: f32) -> Option<PxCommand> {
        if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 || !self.is_finite() {
            return None;
        }
        match *self {
            Self::Rect { x, y, w: rw, h: rh, color } => {
                clip_rect(x, y, rw, rh, w, h).map(|(x, y, w, h)| Self::Rect { x, y, w, h, color })
            }
            Self::FillRect { x, y, w: rw, h: rh, color } => {
                clip_rect(x, y, rw, rh, w, h).map(|(x, y, w, h)| Self::FillRect { x, y, w, h, color })
            }
            Self::Line { x1, y1, x2, y2, color } => {
                clip_line(x1, y1, x2, y2, w, h).map(|(x1, y1, x2, y2)| Self::Line { x1, y1, x2, y2, color })
            }
            Self::Circle { cx, cy, r, .. } | Self::FillCircle { cx, cy, r, .. } => {
                // Bounding-box intersection: a circle whose box misses the
                // bounds paints nothing; anything else stays whole.
                if r > 0.0 && cx + r > 0.0 && cx - r < w && cy + r > 0.0 && cy - r < h {
                    Some(self.clone())
                } else {
                    None
                }
            }
            Self::Text { ref x, ref y, ref size, .. } => {
                // Text grows right/down from its origin, so only a fully
                // out-the-right/bottom origin can drop it; negative origins
                // are partially visible and stay.
                if size > &0.0 && x < &w && y < &h {
                    Some(self.clone())
                } else {
                    None
                }
            }
            Self::RoundRect { x, y, w: rw, h: rh, width, .. } => {
                let m = width.max(0.0) * 0.5 + 1.0;
                bbox_hits(x.min(x + rw) - m, y.min(y + rh) - m, x.max(x + rw) + m, y.max(y + rh) + m, w, h)
                    .then(|| self.clone())
            }
            Self::FillRoundRect { x, y, w: rw, h: rh, .. } => {
                bbox_hits(x.min(x + rw), y.min(y + rh), x.max(x + rw), y.max(y + rh), w, h)
                    .then(|| self.clone())
            }
            Self::Poly { ref pts, width, .. } => {
                if pts.len() < 2 {
                    return None;
                }
                let m = width.max(0.0) * 0.5 + 1.0;
                let (x0, y0, x1, y1) = pts_bbox(pts);
                bbox_hits(x0 - m, y0 - m, x1 + m, y1 + m, w, h).then(|| self.clone())
            }
            Self::FillPoly { ref pts, .. } => {
                if pts.len() < 3 {
                    return None;
                }
                let (x0, y0, x1, y1) = pts_bbox(pts);
                bbox_hits(x0, y0, x1, y1, w, h).then(|| self.clone())
            }
            Self::Image { x, y, w: rw, h: rh, alpha, .. } => {
                if alpha <= 0.0 || !(rw > 0.0 && rh > 0.0) {
                    return None;
                }
                bbox_hits(x, y, x + rw, y + rh, w, h).then(|| self.clone())
            }
        }
    }
}

fn bbox_hits(x0: f32, y0: f32, x1: f32, y1: f32, w: f32, h: f32) -> bool {
    x1 > 0.0 && x0 < w && y1 > 0.0 && y0 < h
}

fn pts_bbox(pts: &[(f32, f32)]) -> (f32, f32, f32, f32) {
    let mut b = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for &(x, y) in pts {
        b.0 = b.0.min(x);
        b.1 = b.1.min(y);
        b.2 = b.2.max(x);
        b.3 = b.3.max(y);
    }
    b
}

/// Intersection of a rect (negative extents normalized) with `(0,0)-(w,h)`;
/// `None` when the result is empty.
fn clip_rect(x: f32, y: f32, w: f32, h: f32, bw: f32, bh: f32) -> Option<(f32, f32, f32, f32)> {
    let (x0, x1) = if w < 0.0 { (x + w, x) } else { (x, x + w) };
    let (y0, y1) = if h < 0.0 { (y + h, y) } else { (y, y + h) };
    let (x0, x1) = (x0.clamp(0.0, bw), x1.clamp(0.0, bw));
    let (y0, y1) = (y0.clamp(0.0, bh), y1.clamp(0.0, bh));
    if x1 > x0 && y1 > y0 {
        Some((x0, y0, x1 - x0, y1 - y0))
    } else {
        None
    }
}

/// Cohen-Sutherland segment clip against `(0,0)-(w,h)`; `None` when the
/// whole segment is outside. A degenerate point survives only inside.
fn clip_line(x1: f32, y1: f32, x2: f32, y2: f32, w: f32, h: f32) -> Option<(f32, f32, f32, f32)> {
    fn code(x: f32, y: f32, w: f32, h: f32) -> u8 {
        let mut c = 0u8;
        // The boundary itself counts as inside (clipped endpoints land on
        // it exactly); left/top exclusive like pixel grids, inclusive of
        // the far edge so the CS loop terminates.
        if x < 0.0 {
            c |= 1;
        } else if x > w {
            c |= 2;
        }
        if y < 0.0 {
            c |= 4;
        } else if y > h {
            c |= 8;
        }
        c
    }
    let (mut x1, mut y1, mut x2, mut y2) = (x1, y1, x2, y2);
    // Interpolation runs along the original segment direction; when an
    // outcode names a horizontal boundary dy is provably nonzero (an
    // endpoint outside it with dy == 0 would share a bit with the other
    // endpoint's code and already have been rejected), likewise dx.
    let dx = x2 - x1;
    let dy = y2 - y1;
    let (mut c1, mut c2) = (code(x1, y1, w, h), code(x2, y2, w, h));
    for _ in 0..16 {
        if c1 | c2 == 0 {
            return Some((x1, y1, x2, y2));
        }
        if c1 & c2 != 0 {
            return None;
        }
        // Intersect the outside endpoint with one boundary named by its
        // outcode (bottom, top, right, left — any works; the loop repeats).
        let (nx, ny, nc) = if c1 != 0 {
            (x1, y1, c1)
        } else {
            (x2, y2, c2)
        };
        let (x, y) = if nc & 8 != 0 {
            (nx + dx * (h - ny) / dy, h)
        } else if nc & 4 != 0 {
            (nx + dx * -ny / dy, 0.0)
        } else if nc & 2 != 0 {
            (w, ny + dy * (w - nx) / dx)
        } else {
            (0.0, ny + dy * -nx / dx)
        };
        if c1 != 0 {
            x1 = x;
            y1 = y;
            c1 = code(x1, y1, w, h);
        } else {
            x2 = x;
            y2 = y;
            c2 = code(x2, y2, w, h);
        }
    }
    None
}

// ---- g-03b/g-04: pixel layer RENDER pass (pure geometry) ----

/// Geometry of one shape in PHYSICAL px relative to the TUI origin.
#[derive(Clone, Debug, PartialEq)]
pub enum PxShape {
    Rect { x: f32, y: f32, w: f32, h: f32 },
    RoundRect { x: f32, y: f32, w: f32, h: f32, r: f32 },
    Circle { cx: f32, cy: f32, r: f32 },
    Poly { pts: Vec<(f32, f32)>, closed: bool },
}

/// One paint-ready primitive of the pixel layer, produced by
/// [`layout_px_cmds`] at draw time: clipped to the TUI bounds, colors
/// resolved to RGBA bytes, and converted from LOGICAL to PHYSICAL px
/// (DPI scaling happens once here — the rasterizer only draws).
/// Coordinates are physical px relative to the TUI origin.
#[derive(Clone, Debug, PartialEq)]
pub enum PxPrim {
    /// Anti-aliased fill (axis-aligned integer rects stay pixel-crisp).
    Fill { shape: PxShape, color: [u8; 4] },
    /// Anti-aliased stroke, `width` in PHYSICAL px.
    Stroke { shape: PxShape, width: f32, color: [u8; 4] },
    /// Decoded image drawn into the physical rect.
    Image { img: PxImageRef, x: f32, y: f32, w: f32, h: f32, alpha: f32 },
    /// Text whose top-left sits at (x, y); `size` is the PHYSICAL font px.
    /// (Text alpha is not applied by the glyph blitter; see tui.md.)
    Text { x: f32, y: f32, size: f32, text: String, color: [u8; 4] },
}

fn px_color(cmd: &PxCommand) -> Option<TuiColor> {
    match cmd {
        PxCommand::Rect { color, .. }
        | PxCommand::FillRect { color, .. }
        | PxCommand::Line { color, .. }
        | PxCommand::Circle { color, .. }
        | PxCommand::Text { color, .. }
        | PxCommand::RoundRect { color, .. }
        | PxCommand::FillRoundRect { color, .. }
        | PxCommand::FillCircle { color, .. }
        | PxCommand::Poly { color, .. }
        | PxCommand::FillPoly { color, .. } => Some(*color),
        PxCommand::Image { .. } => None,
    }
}

fn rgba(c: TuiColor) -> [u8; 4] {
    let [r, g, b] = c.rgb();
    [r, g, b, c.alpha()]
}

/// Normalize negative extents to a positive-size rect.
fn norm_rect(x: f32, y: f32, w: f32, h: f32) -> (f32, f32, f32, f32) {
    (x.min(x + w), y.min(y + h), w.abs(), h.abs())
}

/// Physical stroke width of a logical `width` (0 = 1 physical px hairline;
/// never thinner than 1 physical px so charts stay visible on any DPI).
fn stroke_phys(width: f32, s: f32) -> f32 {
    if width <= 0.0 {
        1.0
    } else {
        (width * s).clamp(1.0, 2000.0)
    }
}

/// Pixel-snap one coordinate of an axis-aligned line so a stroke of
/// `width` physical px covers whole pixel rows/columns (odd widths center
/// on a pixel, even widths sit on a pixel edge) instead of smearing over two.
pub fn snap_stroke_coord(c: f32, width: f32) -> f32 {
    if (width.round() as i64) % 2 != 0 {
        c.floor() + 0.5
    } else {
        c.round()
    }
}

fn snapped_segment(a: (f32, f32), b: (f32, f32), width: f32) -> ((f32, f32), (f32, f32)) {
    let (mut a, mut b) = (a, b);
    if a.1 == b.1 {
        let y = snap_stroke_coord(a.1, width);
        a.1 = y;
        b.1 = y;
    }
    if a.0 == b.0 {
        let x = snap_stroke_coord(a.0, width);
        a.0 = x;
        b.0 = x;
    }
    (a, b)
}

/// Turn a recorded command list into paint-ready primitives: commands are
/// clipped against the TUI's logical bounds `(0,0)-(tui_w,tui_h)` (invisible
/// ones dropped, see [`PxCommand::clipped`]), colors resolved through
/// [`TuiColor::rgb`] (palette stays themeable, RGB stays literal, alpha kept),
/// and every length scaled by the window scale factor `s`. Hairlines are 1
/// PHYSICAL px so charts stay crisp on HiDPI instead of smearing across
/// logical cells.
pub fn layout_px_cmds(
    cmds: &[PxCommand],
    tui_w: f32,
    tui_h: f32,
    s: f32,
) -> Vec<PxPrim> {
    let mut prims = Vec::new();
    // h-02c1: partial_cmp guard — same truth table as the old `!(v > 0.0)`
    // (NaN compares to None, so it is rejected), but lint-clean.
    let gt0 = |v: f32| v.partial_cmp(&0.0) == Some(std::cmp::Ordering::Greater);
    if !gt0(tui_w) || !gt0(tui_h) || !gt0(s) || !s.is_finite() {
        return prims;
    }
    let fill_rect = |x: f32, y: f32, w: f32, h: f32, color: [u8; 4]| PxPrim::Fill {
        shape: PxShape::Rect { x, y, w, h },
        color,
    };
    for cmd in cmds {
        let Some(c) = cmd.clipped(tui_w, tui_h) else { continue };
        let color = px_color(&c).map(rgba);
        if let Some(col) = color {
            if col[3] == 0 {
                continue; // fully transparent: nothing to paint
            }
        }
        let col = color.unwrap_or([0, 0, 0, 255]);
        match c {
            PxCommand::Rect { x, y, w, h, .. } => {
                let (x, y) = (x * s, y * s);
                let (w, h) = ((w * s).max(1.0), (h * s).max(1.0));
                prims.push(fill_rect(x, y, w, 1.0, col));
                prims.push(fill_rect(x, y + h, w, 1.0, col));
                prims.push(fill_rect(x, y, 1.0, h, col));
                prims.push(fill_rect(x + w, y, 1.0, h, col));
            }
            PxCommand::FillRect { x, y, w, h, .. } => {
                prims.push(fill_rect(x * s, y * s, (w * s).max(1.0), (h * s).max(1.0), col));
            }
            PxCommand::Line { x1, y1, x2, y2, .. } => {
                let (a, b) = ((x1 * s, y1 * s), (x2 * s, y2 * s));
                if a == b {
                    prims.push(fill_rect(a.0.floor(), a.1.floor(), 1.0, 1.0, col));
                } else {
                    let (a, b) = snapped_segment(a, b, 1.0);
                    prims.push(PxPrim::Stroke {
                        shape: PxShape::Poly { pts: vec![a, b], closed: false },
                        width: 1.0,
                        color: col,
                    });
                }
            }
            PxCommand::Circle { cx, cy, r, .. } => {
                let (cx, cy, r) = (cx * s, cy * s, r * s);
                if r < 0.5 {
                    prims.push(fill_rect(cx.floor(), cy.floor(), 1.0, 1.0, col));
                } else {
                    prims.push(PxPrim::Stroke {
                        shape: PxShape::Circle { cx, cy, r },
                        width: 1.0,
                        color: col,
                    });
                }
            }
            PxCommand::FillCircle { cx, cy, r, .. } => {
                prims.push(PxPrim::Fill {
                    shape: PxShape::Circle { cx: cx * s, cy: cy * s, r: (r * s).max(0.5) },
                    color: col,
                });
            }
            PxCommand::RoundRect { x, y, w, h, radius, width, .. } => {
                let (x, y, w, h) = norm_rect(x, y, w, h);
                let (x, y, w, h, r) = (x * s, y * s, w * s, h * s, radius.max(0.0) * s);
                let sw = stroke_phys(width, s);
                // CSS border-box semantics: the outline sits INSIDE the
                // given rect, so integer rects + integer widths stay crisp.
                let (iw, ih) = (w - sw, h - sw);
                if iw > 0.0 && ih > 0.0 {
                    prims.push(PxPrim::Stroke {
                        shape: PxShape::RoundRect {
                            x: x + sw * 0.5,
                            y: y + sw * 0.5,
                            w: iw,
                            h: ih,
                            r: (r - sw * 0.5).max(0.0),
                        },
                        width: sw,
                        color: col,
                    });
                } else if w > 0.0 && h > 0.0 {
                    // Thicker than the rect itself: it is solid.
                    prims.push(PxPrim::Fill { shape: PxShape::RoundRect { x, y, w, h, r }, color: col });
                }
            }
            PxCommand::FillRoundRect { x, y, w, h, radius, .. } => {
                let (x, y, w, h) = norm_rect(x, y, w, h);
                let (w, h) = ((w * s).max(1.0), (h * s).max(1.0));
                prims.push(PxPrim::Fill {
                    shape: PxShape::RoundRect { x: x * s, y: y * s, w, h, r: radius.max(0.0) * s },
                    color: col,
                });
            }
            PxCommand::Poly { pts, closed, width, .. } => {
                let sw = stroke_phys(width, s);
                let mut pts: Vec<(f32, f32)> = pts.iter().map(|p| (p.0 * s, p.1 * s)).collect();
                if pts.len() == 2 && !closed {
                    let (a, b) = snapped_segment(pts[0], pts[1], sw);
                    pts = vec![a, b];
                }
                prims.push(PxPrim::Stroke { shape: PxShape::Poly { pts, closed }, width: sw, color: col });
            }
            PxCommand::FillPoly { pts, .. } => {
                let pts: Vec<(f32, f32)> = pts.iter().map(|p| (p.0 * s, p.1 * s)).collect();
                prims.push(PxPrim::Fill { shape: PxShape::Poly { pts, closed: true }, color: col });
            }
            PxCommand::Image { img, x, y, w, h, alpha } => {
                prims.push(PxPrim::Image {
                    img,
                    x: x * s,
                    y: y * s,
                    w: w * s,
                    h: h * s,
                    alpha: alpha.clamp(0.0, 1.0),
                });
            }
            PxCommand::Text { x, y, ref text, size, .. } => {
                prims.push(PxPrim::Text {
                    x: x * s,
                    y: y * s,
                    size: (size * s).max(1.0),
                    text: text.clone(),
                    color: col,
                });
            }
        }
    }
    prims
}

/// g-01: a cell color is either a themeable palette index (0-15, resolved
/// through [`dos_color`] at paint time, so a future theme stays in charge
/// or a fixed RGB triple. Existing plugins pass plain numbers and are
/// unaffected; `"#rrggbb"` strings and `pyro.tui.rgb(r, g, b)` opt into RGB.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TuiColor {
    Palette(u8),
    Rgb([u8; 3]),
    /// g-04: RGB + alpha, produced ONLY by the pixel layer's `"#rrggbbaa"` /
    /// `pyro.tui.rgba()` spellings. Cells ignore the alpha (`rgb()` drops it).
    Rgba([u8; 4]),
}

impl From<u8> for TuiColor {
    fn from(idx: u8) -> Self {
        Self::Palette(idx)
    }
}

impl TuiColor {
    /// Pixels to paint: palette follows the (themeable) palette table —
    /// indices outside 0-15 keep the historical `& 0x0F` mask — RGB is literal.
    pub fn rgb(self) -> [u8; 3] {
        match self {
            Self::Palette(idx) => dos_color(idx),
            Self::Rgb(rgb) => rgb,
            Self::Rgba([r, g, b, _]) => [r, g, b],
        }
    }

    /// g-04: opacity 0-255 (255 for palette/RGB colors).
    pub fn alpha(self) -> u8 {
        match self {
            Self::Rgba([_, _, _, a]) => a,
            _ => 255,
        }
    }

    /// g-04: pixel-layer color string: `"#rrggbb"` or `"#rrggbbaa"`.
    pub fn parse_hex_px(s: &str) -> Result<Self, String> {
        let t = s.trim();
        if let Some(hex) = t.strip_prefix('#') {
            if hex.len() == 8 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                let v = u32::from_str_radix(hex, 16).expect("len/hexdigit checked");
                return Ok(Self::Rgba([(v >> 24) as u8, (v >> 16) as u8, (v >> 8) as u8, v as u8]));
            }
        }
        Self::parse_hex(s).map_err(|_| {
            format!("invalid TUI color {s:?} (expected a palette index 0-15, \"#rrggbb\" or \"#rrggbbaa\")")
        })
    }

    /// g-04: opacity as a canonical channel byte from a 0.0-1.0 float
    /// (NaN -> 0, clamped, rounded) — shared by `pyro.tui.rgba`.
    pub fn alpha_byte(a: f64) -> u8 {
        if a.is_nan() {
            0
        } else {
            (a.clamp(0.0, 1.0) * 255.0).round() as u8
        }
    }

    /// Parse a `"#rrggbb"` color string (case-insensitive, surrounding
    /// whitespace tolerated). Anything else is an error: silently degrading
    /// a typo like `"redd"` to black would hide plugin bugs.
    pub fn parse_hex(s: &str) -> Result<Self, String> {
        let t = s.trim();
        let Some(hex) = t.strip_prefix('#') else {
            return Err(format!(
                "invalid TUI color {s:?} (expected a palette index 0-15 or \"#rrggbb\")"
            ));
        };
        let bytes = hex.as_bytes();
        if bytes.len() != 6 || !hex.as_bytes().iter().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!(
                "invalid TUI color {s:?} (expected \"#rrggbb\" with 6 hex digits)"
            ));
        }
        let v = u32::from_str_radix(hex, 16).expect("len/hexdigit checked");
        Ok(Self::Rgb([(v >> 16) as u8, (v >> 8) as u8, v as u8]))
    }

    /// Clamp-to-byte helper shared by `pyro.tui.rgb` (`NaN`/`-inf` -> 0, `inf` -> 255).
    pub fn clamp_channel(v: f64) -> u8 {
        // h-02c1: NaN and non-positive clamp identically (merged arms).
        if v.is_nan() || v <= 0.0 {
            0
        } else if v >= 255.0 {
            255
        } else {
            v as u8
        }
    }
}

impl Default for TuiCell {
    fn default() -> Self {
        Self {
            ch: ' ',
            fg: TuiColor::Palette(7),
            bg: TuiColor::Palette(1),
        }
    }
}

#[derive(Clone)]
pub struct TuiBox {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
    pub fg: TuiColor,
    #[allow(dead_code)]
    pub bg: TuiColor,
    pub double_line: bool,
}

#[derive(Clone)]
pub struct TuiLine {
    pub x: usize,
    pub y: usize,
    pub len: usize,
    pub horizontal: bool,
    pub fg: TuiColor,
    pub double_line: bool,
}

/// h-02c3b: Rust-side argument bundle for [`PopupTui::fill`] (was a 7-arg
/// positional wall). The Lua surface `pyro.tui.fill(x, y, w, h, ch, fg, bg)`
/// IS the plugin-facing drawing contract and is unchanged — the binding in
/// `lua_vm.rs` builds this struct; only the internal Rust call carries it.
#[derive(Debug, Clone, Copy)]
pub struct FillRequest {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
    pub ch: char,
    pub fg: TuiColor,
    pub bg: TuiColor,
}

impl FillRequest {
    /// Keeps the old positional call ergonomics; colors convert through
    /// `Into<TuiColor>` exactly like the old fn's parameters did.
    pub fn new(
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        ch: char,
        fg: impl Into<TuiColor>,
        bg: impl Into<TuiColor>,
    ) -> Self {
        Self { x, y, w, h, ch, fg: fg.into(), bg: bg.into() }
    }
}

/// h-02c3b: Rust-side argument bundle for [`PopupTui::draw_box`]; same
/// rationale as [`FillRequest`] (the Lua `pyro.tui.box(x, y, w, h, title,
/// fg, bg, dbl)` surface is unchanged).
#[derive(Debug, Clone, Copy)]
pub struct BoxRequest<'a> {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
    pub title: Option<&'a str>,
    pub fg: TuiColor,
    pub bg: TuiColor,
    pub double_line: bool,
}

impl<'a> BoxRequest<'a> {
    /// Plain single-line border; set [`double_line`](Self::double_line) for
    /// the double-line variant (keeps this constructor under 8 args).
    pub fn new(
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        title: Option<&'a str>,
        fg: impl Into<TuiColor>,
        bg: impl Into<TuiColor>,
    ) -> Self {
        Self { x, y, w, h, title, fg: fg.into(), bg: bg.into(), double_line: false }
    }

    #[must_use]
    pub fn double_line(mut self) -> Self {
        self.double_line = true;
        self
    }
}

/// Virtual character-cell screen buffer of a **Popup TUI** (fixed cols x rows,
/// own OS window or embedded overlay) for DOS/Bloomberg-style plugins.
/// The tab-filling **Workarea TUI** kind lives on the terminal-tab engine
/// (`open_terminal_tab` in `editor/workspace.rs`), not in this buffer.
pub struct PopupTui {
    pub active: bool,
    pub is_window: bool,
    pub window_title: String,
    /// m2-05: audit-table context id this popup TUI declared at open time
    /// (`pyro.tui.open { context = "popup.ssh_terminal.list" }`); F1 shows
    /// exactly this context's keys. `None` for popups that pass nothing.
    pub context: Option<String>,
    pub pending_open_window: bool,
    pub pending_close_window: bool,
    pub cols: usize,
    pub rows: usize,
    pub cells: Vec<TuiCell>,
    pub boxes: Vec<TuiBox>,
    pub lines: Vec<TuiLine>,
    /// g-03a: pixel-layer command list, rendered after the cells (g-03b).
    pub px_cmds: Vec<PxCommand>,
    pub on_key_cb: Option<RegistryKey>,
}

impl PopupTui {
    pub fn new() -> Self {
        let cols = 84;
        let rows = 26;
        Self {
            active: false,
            is_window: false,
            window_title: "pyro TUI".to_string(),
            context: None,
            pending_open_window: false,
            pending_close_window: false,
            cols,
            rows,
            cells: vec![TuiCell::default(); cols * rows],
            boxes: Vec::new(),
            lines: Vec::new(),
            px_cmds: Vec::new(),
            on_key_cb: None,
        }
    }

    pub fn open(
        &mut self,
        cols: usize,
        rows: usize,
        is_window: bool,
        title: String,
        on_key_cb: Option<RegistryKey>,
    ) {
        self.cols = cols.clamp(20, 200);
        self.rows = rows.clamp(10, 80);
        self.cells = vec![TuiCell::default(); self.cols * self.rows];
        self.boxes.clear();
        self.lines.clear();
        self.px_cmds.clear();
        self.on_key_cb = on_key_cb;
        self.is_window = is_window;
        self.window_title = title;
        self.pending_open_window = is_window;
        self.pending_close_window = !is_window;
        self.active = true;
    }

    /// m2-01c: the character grid exactly as a plugin painted it — one line
    /// per row, `\0` wide-glyph spacers rendered as blanks, trailing blanks
    /// trimmed. Box/line primitives are vector overlays in the real renderer
    /// (see `paint_tui` in main.rs), so they intentionally contribute no
    /// characters here. Harness-only capture; production draws from `cells`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn screen_text(&self) -> String {
        (0..self.rows)
            .map(|row| {
                let line: String = self.cells[row * self.cols..(row + 1) * self.cols]
                    .iter()
                    .map(|c| if c.ch == '\0' { ' ' } else { c.ch })
                    .collect();
                line.trim_end().to_string()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn close(&mut self) {
        self.active = false;
        if self.is_window {
            self.pending_close_window = true;
        }
        self.is_window = false;
        self.pending_open_window = false;
        self.on_key_cb = None;
        self.context = None;
        self.boxes.clear();
        self.lines.clear();
        self.px_cmds.clear();
    }

    pub fn clear(&mut self, fg: impl Into<TuiColor>, bg: impl Into<TuiColor>) {
        self.cells.fill(TuiCell {
            ch: ' ',
            fg: fg.into(),
            bg: bg.into(),
        });
        self.boxes.clear();
        self.lines.clear();
        self.px_cmds.clear();
    }

    // h-02c3b: the positional LIST at the Lua boundary (`pyro.tui.fill`,
    // `pyro.tui.box`) is the plugin-facing drawing contract and is unchanged;
    // only the Rust-side args are bundled into the request structs below.
    pub fn fill(&mut self, r: &FillRequest) {
        for row in r.y..(r.y + r.h).min(self.rows) {
            for col in r.x..(r.x + r.w).min(self.cols) {
                self.cells[row * self.cols + col] =
                    TuiCell { ch: r.ch, fg: r.fg, bg: r.bg };
            }
        }
    }

    pub fn print(
        &mut self,
        x: usize,
        y: usize,
        text: &str,
        fg: impl Into<TuiColor>,
        bg: impl Into<TuiColor>,
    ) {
        let (fg, bg) = (fg.into(), bg.into());
        if y >= self.rows {
            return;
        }
        let mut col = x;
        for ch in text.chars() {
            if col >= self.cols {
                break;
            }
            if ch == '\n' || ch == '\r' || ch == '\t' {
                continue;
            }
            self.cells[y * self.cols + col] = TuiCell { ch, fg, bg };
            let width = if is_wide_char(ch) { 2 } else { 1 };
            if width == 2 && col + 1 < self.cols {
                // Reserve trailing cell for wide CJK glyph so background matches
                self.cells[y * self.cols + col + 1] = TuiCell { ch: '\0', fg, bg };
            }
            col += width;
        }
    }

    pub fn draw_box(&mut self, r: &BoxRequest) {
        let (fg, bg) = (r.fg, r.bg);
        if r.w < 2 || r.h < 2 {
            return;
        }
        self.fill(&FillRequest {
            x: r.x,
            y: r.y,
            w: r.w,
            h: r.h,
            ch: ' ',
            fg,
            bg,
        });
        self.boxes.push(TuiBox {
            x: r.x,
            y: r.y,
            w: r.w,
            h: r.h,
            fg,
            bg,
            double_line: r.double_line,
        });
        if let Some(t) = r.title {
            if !t.is_empty() && r.w > 4 {
                let max_chars = r.w - 4;
                let clipped: String = t.chars().take(max_chars).collect();
                self.print(r.x + 2, r.y, &clipped, fg, bg);
            }
        }
    }

    pub fn draw_line(
        &mut self,
        x: usize,
        y: usize,
        len: usize,
        horizontal: bool,
        fg: impl Into<TuiColor>,
        double_line: bool,
    ) {
        self.lines.push(TuiLine {
            x,
            y,
            len,
            horizontal,
            fg: fg.into(),
            double_line,
        });
    }

    // ---- g-03a: pixel layer (logical px relative to the TUI origin) ----
    // (The Lua bindings record through `PxSink`/`px_push` since g-04; the
    // typed helpers below stay as the Rust-side API the g-03a tests pin.)

    /// Pixel size of the whole TUI grid: `(cols * PX_CELL_W, rows * PX_CELL_H)`.
    pub fn size_px(&self) -> (f32, f32) {
        (
            self.cols as f32 * PX_CELL_W,
            self.rows as f32 * PX_CELL_H,
        )
    }

    /// Record one pixel command. Returns false (records nothing) for
    /// non-finite coordinates — the API layer turns that into a Lua error.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn px(&mut self, cmd: PxCommand) -> bool {
        px_push(&mut self.px_cmds, cmd).is_ok()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn px_rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: TuiColor) -> bool {
        self.px(PxCommand::Rect { x, y, w, h, color })
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn px_fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: TuiColor) -> bool {
        self.px(PxCommand::FillRect { x, y, w, h, color })
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn px_line(
        &mut self,
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        color: TuiColor,
    ) -> bool {
        self.px(PxCommand::Line { x1, y1, x2, y2, color })
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn px_circle(&mut self, cx: f32, cy: f32, r: f32, color: TuiColor) -> bool {
        self.px(PxCommand::Circle { cx, cy, r, color })
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn px_text(&mut self, x: f32, y: f32, text: &str, size: f32, color: TuiColor) -> bool {
        self.px(PxCommand::Text {
            x,
            y,
            text: text.to_string(),
            size,
            color,
        })
    }
}

pub fn is_wide_char(ch: char) -> bool {
    let c = ch as u32;
    (0x1100..=0x11FF).contains(&c)
        || (0x2E80..=0x9FFF).contains(&c)
        || (0xAC00..=0xD7AF).contains(&c)
        || (0xF900..=0xFAFF).contains(&c)
        || (0xFF01..=0xFF60).contains(&c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_tui_kind_defaults_to_popup_for_old_calls() {
        // m2-07 backward compat: everything a pre-m2-07 plugin could pass.
        assert_eq!(parse_tui_kind(None), Ok(TuiKind::Popup));
        assert_eq!(parse_tui_kind(Some("")), Ok(TuiKind::Popup));
        assert_eq!(parse_tui_kind(Some("   ")), Ok(TuiKind::Popup));
        // Explicit spellings, case- and whitespace-insensitive.
        assert_eq!(parse_tui_kind(Some("popup")), Ok(TuiKind::Popup));
        assert_eq!(parse_tui_kind(Some(" workarea ")), Ok(TuiKind::Workarea));
        assert_eq!(parse_tui_kind(Some("Popup")), Ok(TuiKind::Popup));
        assert_eq!(parse_tui_kind(Some("WORKAREA")), Ok(TuiKind::Workarea));
    }

    #[test]
    fn parse_tui_kind_rejects_unknown_kinds() {
        // A typo must error, not silently open the wrong kind.
        for bad in ["modal", "pane", "window", "work_area", "wordarea"] {
            let err = parse_tui_kind(Some(bad)).unwrap_err();
            assert!(err.contains("unknown TUI kind"), "{bad}: {err}");
        }
        // The forbidden terminology (runbook) is rejected too.
        assert!(parse_tui_kind(Some("modal")).is_err());
    }

    #[test]
    fn tui_kind_as_str_round_trips_through_parse() {
        for kind in [TuiKind::Popup, TuiKind::Workarea] {
            assert_eq!(parse_tui_kind(Some(kind.as_str())), Ok(kind));
        }
    }

    #[test]
    fn g01_palette_colors_stay_themeable_rgb_is_fixed() {
        // Palette indices keep resolving through the palette table at paint
        // time (that is what "themeable" means here); RGB is literal.
        for idx in 0..=15u8 {
            assert_eq!(TuiColor::Palette(idx).rgb(), dos_color(idx));
        }
        // Historical masking for out-of-range numbers is unchanged.
        assert_eq!(TuiColor::Palette(99).rgb(), dos_color(3));
        assert_eq!(TuiColor::from(5u8).rgb(), dos_color(5));
        assert_eq!(TuiColor::Rgb([1, 2, 3]).rgb(), [1, 2, 3]);
        // An RGB that happens to equal a palette entry is still NOT that
        // palette entry: a future theme must never repaint it.
        let navy = dos_color(3);
        assert_ne!(TuiColor::Rgb(navy), TuiColor::Palette(3));
        assert_eq!(TuiColor::Rgb(navy).rgb(), TuiColor::Palette(3).rgb());
    }

    #[test]
    fn g01_parse_hex_matrix() {
        assert_eq!(
            TuiColor::parse_hex("#ff8800").unwrap(),
            TuiColor::Rgb([255, 136, 0])
        );
        assert_eq!(
            TuiColor::parse_hex("#0A0b0C").unwrap(),
            TuiColor::Rgb([10, 11, 12])
        );
        assert_eq!(
            TuiColor::parse_hex("  #abc123  ").unwrap(),
            TuiColor::Rgb([0xab, 0xc1, 0x23])
        );
        for bad in [
            "", "red", "ff8800", "#ff88", "#ff8800zz", "#ff_800", "rgb(1,2,3)", "#",
            "0x123456",
        ] {
            let err = TuiColor::parse_hex(bad).unwrap_err();
            assert!(err.contains("invalid TUI color"), "{bad}: {err}");
        }
    }

    #[test]
    fn g01_rgb_channel_clamping() {
        assert_eq!(TuiColor::clamp_channel(0.0), 0);
        assert_eq!(TuiColor::clamp_channel(255.0), 255);
        assert_eq!(TuiColor::clamp_channel(300.0), 255);
        assert_eq!(TuiColor::clamp_channel(-20.0), 0);
        assert_eq!(TuiColor::clamp_channel(f64::NAN), 0);
        assert_eq!(TuiColor::clamp_channel(12.9), 12); // truncate, never round up
    }

    #[test]
    fn g01_cells_boxes_lines_store_both_color_kinds() {
        let mut tui = PopupTui::new();
        // Backward compat: u8 arguments still land as palette cells, and the
        // default cell colors are untouched.
        let d = TuiCell::default();
        assert_eq!(d.fg, TuiColor::Palette(7));
        assert_eq!(d.bg, TuiColor::Palette(1));
        tui.print(1, 1, "hi", 3u8, 1u8);
        assert_eq!(tui.cells[1 * tui.cols + 1].fg, TuiColor::Palette(3));
        // RGB through the "#rrggbb" spelling, and via a raw triple.
        let red = TuiColor::parse_hex("#ff0000").unwrap();
        tui.print(1, 2, "rgb", red, TuiColor::Rgb([0, 0, 0]));
        assert_eq!(tui.cells[2 * tui.cols + 1].fg, TuiColor::Rgb([255, 0, 0]));
        assert_eq!(tui.cells[2 * tui.cols + 1].bg, TuiColor::Rgb([0, 0, 0]));
        tui.fill(&FillRequest::new(
            0,
            3,
            2,
            1,
            '#',
            7u8,
            TuiColor::parse_hex("#102030").unwrap(),
        ));
        assert_eq!(tui.cells[3 * tui.cols].fg, TuiColor::Palette(7));
        assert_eq!(
            tui.cells[3 * tui.cols].bg,
            TuiColor::Rgb([0x10, 0x20, 0x30])
        );
        // Box / line primitives carry their own kind of color too.
        tui.draw_box(&BoxRequest::new(2, 4, 10, 4, Some("t"), red, 1u8));
        assert_eq!(tui.boxes[0].fg, TuiColor::Rgb([255, 0, 0]));
        tui.draw_line(0, 9, 5, true, 9u8, false);
        assert_eq!(tui.lines[0].fg, TuiColor::Palette(9));
        // clear() retints every cell with whatever pair it is given.
        tui.clear(7u8, TuiColor::Rgb([1, 2, 3]));
        assert!(tui.boxes.is_empty() && tui.lines.is_empty());
        assert_eq!(tui.cells[0].bg, TuiColor::Rgb([1, 2, 3]));
        assert_eq!(tui.cells[0].fg, TuiColor::Palette(7));
    }

    // ---- g-03a: pixel layer (command list, clipping, clear semantics) ----

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn g03a_px_command_list_records_all_shapes_in_order() {
        let mut tui = PopupTui::new();
        assert!(tui.px_rect(1.0, 2.0, 3.0, 4.0, TuiColor::Palette(9)));
        let hex = TuiColor::parse_hex("#102030").unwrap();
        assert!(tui.px_fill_rect(5.0, 6.0, 7.0, 8.0, hex));
        assert!(tui.px_line(0.0, 0.0, 100.0, 50.0, TuiColor::Rgb([1, 2, 3])));
        assert!(tui.px_circle(50.0, 50.0, 25.0, TuiColor::Palette(7)));
        assert!(tui.px_text(3.0, 4.0, "label", 12.0, TuiColor::Palette(15)));
        let cmds = &tui.px_cmds;
        assert_eq!(cmds.len(), 5, "one entry per call, in call order");
        assert_eq!(
            cmds[0],
            PxCommand::Rect { x: 1.0, y: 2.0, w: 3.0, h: 4.0, color: TuiColor::Palette(9) }
        );
        assert_eq!(
            cmds[1],
            PxCommand::FillRect { x: 5.0, y: 6.0, w: 7.0, h: 8.0, color: hex }
        );
        assert_eq!(
            cmds[2],
            PxCommand::Line { x1: 0.0, y1: 0.0, x2: 100.0, y2: 50.0, color: TuiColor::Rgb([1, 2, 3]) }
        );
        assert_eq!(
            cmds[3],
            PxCommand::Circle { cx: 50.0, cy: 50.0, r: 25.0, color: TuiColor::Palette(7) }
        );
        assert_eq!(
            cmds[4],
            PxCommand::Text {
                x: 3.0,
                y: 4.0,
                text: "label".into(),
                size: 12.0,
                color: TuiColor::Palette(15),
            }
        );
    }

    #[test]
    fn g03a_px_list_shares_the_clear_semantics_of_the_cell_grid() {
        let mut tui = PopupTui::new();
        tui.px_rect(1.0, 1.0, 2.0, 2.0, TuiColor::Palette(7));
        tui.clear(7u8, 1u8);
        assert!(tui.px_cmds.is_empty(), "clear() drops the pixel list with the cells");

        tui.px_circle(5.0, 5.0, 2.0, TuiColor::Palette(7));
        tui.close();
        assert!(tui.px_cmds.is_empty(), "close() drops it too");

        tui.px_text(0.0, 0.0, "x", 16.0, TuiColor::Palette(7));
        tui.open(30, 12, false, "t".into(), None);
        assert!(tui.px_cmds.is_empty(), "a fresh open must never inherit commands");
    }

    #[test]
    fn g03a_px_refuses_non_finite_commands() {
        let mut tui = PopupTui::new();
        assert!(!tui.px_rect(f32::NAN, 0.0, 1.0, 1.0, TuiColor::Palette(7)));
        assert!(!tui.px_fill_rect(0.0, 0.0, f32::INFINITY, 1.0, TuiColor::Palette(7)));
        assert!(!tui.px_line(0.0, 0.0, f32::NEG_INFINITY, 1.0, TuiColor::Palette(7)));
        assert!(!tui.px_circle(0.0, 0.0, f32::NAN, TuiColor::Palette(7)));
        assert!(!tui.px_text(0.0, f32::NAN, "x", 16.0, TuiColor::Palette(7)));
        assert!(tui.px_cmds.is_empty(), "a refused command stores nothing");
    }

    #[test]
    fn g03a_size_px_tracks_the_grid() {
        let mut tui = PopupTui::new(); // 84 x 26 default
        let (w, h) = tui.size_px();
        assert!(near(w, 84.0 * PX_CELL_W) && near(h, 26.0 * PX_CELL_H));
        tui.open(100, 30, false, "t".into(), None);
        let (w, h) = tui.size_px();
        assert!(near(w, 840.0) && near(h, 600.0));
    }

    #[test]
    fn g03a_clipping_shrinks_rects() {
        let c = TuiColor::Palette(7);
        // Fully inside: geometry untouched.
        let r = PxCommand::Rect { x: 10.0, y: 10.0, w: 50.0, h: 50.0, color: c }
            .clipped(100.0, 100.0)
            .unwrap();
        assert_eq!(r, PxCommand::Rect { x: 10.0, y: 10.0, w: 50.0, h: 50.0, color: c });
        // Overhanging top-left: shrinks to the corner.
        let r = PxCommand::FillRect { x: -10.0, y: -10.0, w: 50.0, h: 50.0, color: c }
            .clipped(100.0, 100.0)
            .unwrap();
        assert_eq!(r, PxCommand::FillRect { x: 0.0, y: 0.0, w: 40.0, h: 40.0, color: c });
        // Overhanging bottom-right.
        let r = PxCommand::Rect { x: 90.0, y: 90.0, w: 50.0, h: 50.0, color: c }
            .clipped(100.0, 100.0)
            .unwrap();
        assert_eq!(r, PxCommand::Rect { x: 90.0, y: 90.0, w: 10.0, h: 10.0, color: c });
        // Fully outside / zero-area: dropped.
        assert!(PxCommand::FillRect { x: -60.0, y: -60.0, w: 50.0, h: 50.0, color: c }
            .clipped(100.0, 100.0)
            .is_none());
        assert!(PxCommand::FillRect { x: 10.0, y: 10.0, w: 0.0, h: 50.0, color: c }
            .clipped(100.0, 100.0)
            .is_none());
        // Negative extents normalize before clipping.
        let r = PxCommand::Rect { x: 50.0, y: 50.0, w: -20.0, h: -20.0, color: c }
            .clipped(100.0, 100.0)
            .unwrap();
        assert_eq!(r, PxCommand::Rect { x: 30.0, y: 30.0, w: 20.0, h: 20.0, color: c });
        // Degenerate bounds drop everything.
        assert!(PxCommand::Rect { x: 0.0, y: 0.0, w: 10.0, h: 10.0, color: c }
            .clipped(0.0, 100.0)
            .is_none());
    }

    #[test]
    fn g03a_clipping_clips_lines_to_the_bounds() {
        let c = TuiColor::Palette(7);
        let clipped = |x1, y1, x2, y2| {
            PxCommand::Line { x1, y1, x2, y2, color: c }.clipped(100.0, 100.0)
        };
        // Inside: untouched.
        assert_eq!(
            clipped(10.0, 10.0, 20.0, 30.0),
            Some(PxCommand::Line { x1: 10.0, y1: 10.0, x2: 20.0, y2: 30.0, color: c })
        );
        // Fully outside one side: dropped (all four sides).
        assert!(clipped(110.0, 10.0, 120.0, 20.0).is_none());
        assert!(clipped(-30.0, 10.0, -20.0, 20.0).is_none());
        assert!(clipped(10.0, -30.0, 20.0, -20.0).is_none());
        assert!(clipped(10.0, 110.0, 20.0, 120.0).is_none());
        // Crossing horizontally: ends land on the boundary.
        let r = clipped(-10.0, 50.0, 110.0, 50.0).unwrap();
        if let PxCommand::Line { x1, y1, x2, y2, .. } = r {
            assert!(near(x1, 0.0) && near(y1, 50.0) && near(x2, 100.0) && near(y2, 50.0));
        } else {
            panic!("line clip must stay a line");
        }
        // Diagonal through the whole grid: corners of the bounds.
        let r = clipped(-10.0, -10.0, 110.0, 110.0).unwrap();
        if let PxCommand::Line { x1, y1, x2, y2, .. } = r {
            assert!(near(x1, 0.0) && near(y1, 0.0) && near(x2, 100.0) && near(y2, 100.0));
        } else {
            panic!("line clip must stay a line");
        }
        // Partially outside: the visible part survives on the right edge.
        let r = clipped(80.0, 0.0, 120.0, 40.0).unwrap();
        if let PxCommand::Line { x1, y1, x2, y2, .. } = r {
            assert!(near(x1, 80.0) && near(y1, 0.0) && near(x2, 100.0) && near(y2, 20.0));
        } else {
            panic!("line clip must stay a line");
        }
        // Degenerate points: inside survives, outside drops.
        assert!(clipped(10.0, 10.0, 10.0, 10.0).is_some());
        assert!(clipped(200.0, 200.0, 200.0, 200.0).is_none());
    }

    #[test]
    fn g03a_clipping_drops_invisible_circles_and_text() {
        let c = TuiColor::Palette(7);
        // Circles keep their geometry (edge clipping is the scissor's job)
        // but provably-off-grid ones drop.
        assert!(PxCommand::Circle { cx: 10.0, cy: 10.0, r: 5.0, color: c }
            .clipped(100.0, 100.0)
            .is_some());
        assert!(PxCommand::Circle { cx: 110.0, cy: 50.0, r: 5.0, color: c }
            .clipped(100.0, 100.0)
            .is_none());
        assert!(
            PxCommand::Circle { cx: 98.0, cy: 50.0, r: 5.0, color: c }
                .clipped(100.0, 100.0)
                .is_some(),
            "a circle touching the grid from outside paints an arc"
        );
        assert!(PxCommand::Circle { cx: 50.0, cy: 50.0, r: 0.0, color: c }
            .clipped(100.0, 100.0)
            .is_none());
        // Text grows right/down: only a fully out-the-right/bottom origin
        // (or a non-positive size) drops; negative origins stay visible.
        assert!(PxCommand::Text { x: 10.0, y: 10.0, text: "x".into(), size: 16.0, color: c }
            .clipped(100.0, 100.0)
            .is_some());
        assert!(PxCommand::Text { x: 100.0, y: 10.0, text: "x".into(), size: 16.0, color: c }
            .clipped(100.0, 100.0)
            .is_none());
        assert!(PxCommand::Text { x: 10.0, y: 100.0, text: "x".into(), size: 16.0, color: c }
            .clipped(100.0, 100.0)
            .is_none());
        assert!(PxCommand::Text { x: -5.0, y: -5.0, text: "x".into(), size: 16.0, color: c }
            .clipped(100.0, 100.0)
            .is_some());
        assert!(PxCommand::Text { x: 10.0, y: 10.0, text: "x".into(), size: 0.0, color: c }
            .clipped(100.0, 100.0)
            .is_none());
    }

    // ---- g-03b: render-pass layout (clip + DPI + colors) ----

    #[test]
    fn g03b_layout_empty_and_guards() {
        let c = TuiColor::Palette(7);
        assert!(layout_px_cmds(&[], 100.0, 100.0, 1.0).is_empty());
        let cmds = vec![PxCommand::FillRect { x: 1.0, y: 1.0, w: 2.0, h: 2.0, color: c }];
        // No usable bounds/scale = nothing to paint (never a divide-by-zero).
        assert!(layout_px_cmds(&cmds, 0.0, 100.0, 1.0).is_empty());
        assert!(layout_px_cmds(&cmds, 100.0, 100.0, 0.0).is_empty());
        assert!(layout_px_cmds(&cmds, 100.0, 100.0, f32::NAN).is_empty());
    }

    fn fill(x: f32, y: f32, w: f32, h: f32, color: [u8; 3]) -> PxPrim {
        PxPrim::Fill { shape: PxShape::Rect { x, y, w, h }, color: [color[0], color[1], color[2], 255] }
    }

    #[test]
    fn g03b_layout_fillrect_scales_and_resolves_colors() {
        let pal = PxCommand::FillRect { x: 10.0, y: 20.0, w: 30.0, h: 40.0, color: TuiColor::Palette(2) };
        let prims = layout_px_cmds(&[pal], 100.0, 100.0, 2.0);
        assert_eq!(
            prims,
            vec![fill(20.0, 40.0, 60.0, 80.0, dos_color(2))],
            "physical = logical x scale; palette resolves like cells"
        );
        let rgb = PxCommand::FillRect {
            x: 0.0,
            y: 0.0,
            w: 5.0,
            h: 5.0,
            color: TuiColor::Rgb([1, 2, 3]),
        };
        let prims = layout_px_cmds(&[rgb], 100.0, 100.0, 1.0);
        assert!(matches!(&prims[0], PxPrim::Fill { color, .. } if *color == [1, 2, 3, 255]));
        // A sliver never vanishes: minimum 1 physical px on each axis.
        let thin = PxCommand::FillRect { x: 0.0, y: 0.0, w: 0.2, h: 0.2, color: TuiColor::Palette(7) };
        let prims = layout_px_cmds(&[thin], 100.0, 100.0, 1.0);
        assert!(matches!(&prims[0], PxPrim::Fill { shape: PxShape::Rect { w, h, .. }, .. } if *w >= 1.0 && *h >= 1.0));
    }

    #[test]
    fn g03b_layout_clips_and_drops_like_commands_clipped() {
        let c = TuiColor::Palette(9);
        // Fully outside -> no primitive at all.
        let out = PxCommand::FillRect { x: -60.0, y: -60.0, w: 50.0, h: 50.0, color: c };
        assert!(layout_px_cmds(&[out], 100.0, 100.0, 1.0).is_empty());
        // Half outside -> shrunk to the bounds, then DPI-scaled.
        let edge = PxCommand::FillRect { x: -10.0, y: 90.0, w: 50.0, h: 50.0, color: c };
        let prims = layout_px_cmds(&[edge], 100.0, 100.0, 2.0);
        assert_eq!(prims, vec![fill(0.0, 180.0, 80.0, 20.0, dos_color(9))]);
        // A line fully off the right edge is dropped; one crossing the edge
        // comes back at the clipped endpoints.
        let o = PxCommand::Line { x1: 150.0, y1: 10.0, x2: 200.0, y2: 20.0, color: c };
        assert!(layout_px_cmds(&[o], 100.0, 100.0, 1.0).is_empty());
        let x = PxCommand::Line { x1: 50.0, y1: 50.0, x2: 150.0, y2: 50.0, color: c };
        let prims = layout_px_cmds(&[x], 100.0, 100.0, 1.0);
        let PxPrim::Stroke { shape: PxShape::Poly { pts, .. }, .. } = &prims[0] else {
            panic!("line -> stroked poly")
        };
        assert_eq!(pts.last().unwrap().0, 100.0, "clipped at the right edge");
    }

    #[test]
    fn g03b_rect_outline_becomes_four_bars() {
        let r = PxCommand::Rect { x: 0.0, y: 0.0, w: 10.0, h: 10.0, color: TuiColor::Palette(1) };
        let prims = layout_px_cmds(&[r], 100.0, 100.0, 1.0);
        assert_eq!(prims.len(), 4, "top/bottom/left/right bars");
        assert!(prims.iter().all(|p| match p {
            PxPrim::Fill { shape: PxShape::Rect { w, h, .. }, .. } => *w == 1.0 || *h == 1.0,
            _ => false,
        }));
    }

    #[test]
    fn g03b_text_prim_takes_physical_size_and_keeps_negative_origin() {
        let t = PxCommand::Text {
            x: -5.0,
            y: 12.0,
            text: "AAPL".into(),
            size: 16.0,
            color: TuiColor::Rgb([250, 250, 250]),
        };
        let prims = layout_px_cmds(&[t], 100.0, 100.0, 1.5);
        assert_eq!(
            prims,
            vec![PxPrim::Text {
                x: -7.5,
                y: 18.0,
                size: 24.0,
                text: "AAPL".into(),
                color: [250, 250, 250, 255],
            }],
            "partially visible negative origins stay; font size follows DPI"
        );
        // Fully off the right/bottom edge -> dropped (like clipped()).
        let off = PxCommand::Text { x: 100.0, y: 5.0, text: "x".into(), size: 16.0, color: TuiColor::Palette(7) };
        assert!(layout_px_cmds(&[off], 100.0, 100.0, 1.0).is_empty());
    }

    #[test]
    fn g03b_order_is_preserved_and_colors_never_shared_wrong() {
        let cmds = vec![
            PxCommand::FillRect { x: 0.0, y: 0.0, w: 4.0, h: 4.0, color: TuiColor::Rgb([10, 0, 0]) },
            PxCommand::Line { x1: 0.0, y1: 0.0, x2: 4.0, y2: 0.0, color: TuiColor::Rgb([0, 20, 0]) },
            PxCommand::Circle { cx: 50.0, cy: 50.0, r: 5.0, color: TuiColor::Rgb([0, 0, 30]) },
        ];
        let prims = layout_px_cmds(&cmds, 100.0, 100.0, 1.0);
        assert_eq!(prims.len(), 3);
        assert!(matches!(&prims[0], PxPrim::Fill { color, .. } if *color == [10, 0, 0, 255]));
        assert!(matches!(&prims[1], PxPrim::Stroke { color, .. } if *color == [0, 20, 0, 255]));
        assert!(matches!(&prims[2], PxPrim::Stroke { shape: PxShape::Circle { .. }, color, .. } if *color == [0, 0, 30, 255]));
    }

    // ---- g-04 ----

    #[test]
    fn g04_color_alpha_parsing() {
        assert_eq!(TuiColor::parse_hex_px("#102030").unwrap(), TuiColor::Rgb([0x10, 0x20, 0x30]));
        let c = TuiColor::parse_hex_px(" #10203080 ").unwrap();
        assert_eq!(c, TuiColor::Rgba([0x10, 0x20, 0x30, 0x80]));
        assert_eq!(c.alpha(), 0x80);
        assert_eq!(c.rgb(), [0x10, 0x20, 0x30], "cells would drop the alpha");
        assert_eq!(TuiColor::Palette(3).alpha(), 255);
        assert_eq!(TuiColor::Rgb([1, 2, 3]).alpha(), 255);
        for bad in ["#12", "#1234567", "#123456789", "#gggggggg", "red", ""] {
            assert!(TuiColor::parse_hex_px(bad).is_err(), "{bad:?}");
        }
        // Cell colors stay strictly 6-digit (alpha has no meaning there).
        assert!(TuiColor::parse_hex("#10203080").is_err());
        assert_eq!(TuiColor::alpha_byte(0.5), 128);
        assert_eq!(TuiColor::alpha_byte(2.0), 255);
        assert_eq!(TuiColor::alpha_byte(-1.0), 0);
        assert_eq!(TuiColor::alpha_byte(f64::NAN), 0);
    }

    #[test]
    fn g04_layout_carries_alpha_and_drops_transparent() {
        let half = TuiColor::Rgba([1, 2, 3, 100]);
        let prims = layout_px_cmds(
            &[PxCommand::FillRect { x: 0.0, y: 0.0, w: 4.0, h: 4.0, color: half }],
            50.0, 50.0, 1.0,
        );
        assert!(matches!(&prims[0], PxPrim::Fill { color, .. } if *color == [1, 2, 3, 100]));
        let none = TuiColor::Rgba([1, 2, 3, 0]);
        assert!(layout_px_cmds(
            &[PxCommand::FillRect { x: 0.0, y: 0.0, w: 4.0, h: 4.0, color: none }],
            50.0, 50.0, 1.0
        )
        .is_empty());
    }

    #[test]
    fn g04_line_maps_to_stroked_poly_and_axis_lines_snap_to_pixels() {
        let c = TuiColor::Palette(7);
        // 1 physical px horizontal line at integer y: centered on the pixel row.
        let prims = layout_px_cmds(
            &[PxCommand::Line { x1: 10.0, y1: 20.0, x2: 50.0, y2: 20.0, color: c }],
            100.0, 100.0, 1.0,
        );
        let PxPrim::Stroke { shape: PxShape::Poly { pts, closed }, width, .. } = &prims[0] else { panic!() };
        assert!(!closed);
        assert_eq!(*width, 1.0);
        assert_eq!(pts[0].1, 20.5);
        assert_eq!(pts[1].1, 20.5);
        // Diagonals are NOT snapped.
        let prims = layout_px_cmds(
            &[PxCommand::Line { x1: 10.0, y1: 20.0, x2: 50.0, y2: 30.0, color: c }],
            100.0, 100.0, 1.0,
        );
        let PxPrim::Stroke { shape: PxShape::Poly { pts, .. }, .. } = &prims[0] else { panic!() };
        assert_eq!(pts[0], (10.0, 20.0));
        // Snap rule: odd widths center on pixels, even widths on edges.
        assert_eq!(snap_stroke_coord(7.2, 1.0), 7.5);
        assert_eq!(snap_stroke_coord(7.2, 3.0), 7.5);
        assert_eq!(snap_stroke_coord(7.6, 2.0), 8.0);
        assert_eq!(snap_stroke_coord(7.4, 4.0), 7.0);
        // A zero-length line stays one pixel (g-03b behavior).
        let prims = layout_px_cmds(
            &[PxCommand::Line { x1: 5.5, y1: 6.5, x2: 5.5, y2: 6.5, color: c }],
            100.0, 100.0, 1.0,
        );
        assert_eq!(prims, vec![fill(5.0, 6.0, 1.0, 1.0, dos_color(7))]);
    }

    #[test]
    fn g04_polyline_width_scales_with_dpi_and_hairline_stays_physical() {
        let c = TuiColor::Palette(2);
        let pts = vec![(0.0, 0.0), (10.0, 5.0), (20.0, 0.0)];
        let wide = PxCommand::Poly { pts: pts.clone(), closed: false, width: 2.0, color: c };
        let hair = PxCommand::Poly { pts: pts.clone(), closed: true, width: 0.0, color: c };
        let p1 = layout_px_cmds(&[wide.clone()], 100.0, 100.0, 1.0);
        let p2 = layout_px_cmds(&[wide], 100.0, 100.0, 2.0);
        let p3 = layout_px_cmds(&[hair], 100.0, 100.0, 2.0);
        assert!(matches!(&p1[0], PxPrim::Stroke { width, .. } if *width == 2.0));
        let PxPrim::Stroke { width, shape: PxShape::Poly { pts, .. }, .. } = &p2[0] else { panic!() };
        assert_eq!(*width, 4.0, "2 logical px = 4 physical at 2x");
        assert_eq!(pts[1], (20.0, 10.0), "vertices scale");
        assert!(matches!(&p3[0], PxPrim::Stroke { width, shape: PxShape::Poly { closed: true, .. }, .. } if *width == 1.0));
    }

    #[test]
    fn g04_round_rect_outline_sits_inside_the_rect() {
        let c = TuiColor::Palette(9);
        let prims = layout_px_cmds(
            &[PxCommand::RoundRect { x: 10.0, y: 10.0, w: 40.0, h: 20.0, radius: 6.0, width: 2.0, color: c }],
            100.0, 100.0, 1.0,
        );
        let PxPrim::Stroke { shape: PxShape::RoundRect { x, y, w, h, r }, width, .. } = &prims[0] else {
            panic!("{prims:?}")
        };
        assert_eq!((*x, *y, *w, *h, *width), (11.0, 11.0, 38.0, 18.0, 2.0), "inset by half the stroke");
        assert_eq!(*r, 5.0, "radius follows the inset");
        // Stroke thicker than the rect = solid fill of the whole rect.
        let prims = layout_px_cmds(
            &[PxCommand::RoundRect { x: 0.0, y: 0.0, w: 3.0, h: 3.0, radius: 1.0, width: 5.0, color: c }],
            100.0, 100.0, 1.0,
        );
        assert!(matches!(&prims[0], PxPrim::Fill { shape: PxShape::RoundRect { w, .. }, .. } if *w == 3.0));
        // Negative extents normalize; radius scales with DPI.
        let prims = layout_px_cmds(
            &[PxCommand::FillRoundRect { x: 30.0, y: 30.0, w: -20.0, h: -10.0, radius: 4.0, color: c }],
            100.0, 100.0, 2.0,
        );
        assert_eq!(
            prims,
            vec![PxPrim::Fill {
                shape: PxShape::RoundRect { x: 20.0, y: 40.0, w: 40.0, h: 20.0, r: 8.0 },
                color: [dos_color(9)[0], dos_color(9)[1], dos_color(9)[2], 255],
            }]
        );
    }

    #[test]
    fn g04_circles_fill_and_outline() {
        let c = TuiColor::Palette(4);
        let prims = layout_px_cmds(
            &[
                PxCommand::FillCircle { cx: 10.0, cy: 10.0, r: 5.0, color: c },
                PxCommand::Circle { cx: 30.0, cy: 30.0, r: 5.0, color: c },
            ],
            100.0, 100.0, 2.0,
        );
        assert!(matches!(&prims[0], PxPrim::Fill { shape: PxShape::Circle { cx, cy, r }, .. }
            if (*cx, *cy, *r) == (20.0, 20.0, 10.0)));
        assert!(matches!(&prims[1], PxPrim::Stroke { shape: PxShape::Circle { r, .. }, width, .. }
            if *r == 10.0 && *width == 1.0));
        // Off-screen circles are dropped by the bbox test.
        assert!(layout_px_cmds(
            &[PxCommand::FillCircle { cx: -50.0, cy: 0.0, r: 5.0, color: c }],
            100.0, 100.0, 1.0
        )
        .is_empty());
    }

    #[test]
    fn g04_clipping_covers_the_new_variants() {
        let c = TuiColor::Palette(7);
        let poly_in = PxCommand::Poly { pts: vec![(10.0, 10.0), (20.0, 20.0)], closed: false, width: 1.0, color: c };
        assert!(poly_in.clipped(100.0, 100.0).is_some());
        let poly_out = PxCommand::Poly { pts: vec![(200.0, 10.0), (300.0, 20.0)], closed: false, width: 1.0, color: c };
        assert!(poly_out.clipped(100.0, 100.0).is_none());
        // A long segment crossing the box with both ends outside survives.
        let cross = PxCommand::Poly { pts: vec![(-500.0, 50.0), (500.0, 50.0)], closed: false, width: 1.0, color: c };
        assert!(cross.clipped(100.0, 100.0).is_some());
        // A thick stroke whose center misses the box but whose body touches it stays.
        let edge = PxCommand::Poly { pts: vec![(-2.0, 10.0), (-2.0, 40.0)], closed: false, width: 10.0, color: c };
        assert!(edge.clipped(100.0, 100.0).is_some());
        let thin_miss = PxCommand::Poly { pts: vec![(-20.0, 10.0), (-20.0, 40.0)], closed: false, width: 2.0, color: c };
        assert!(thin_miss.clipped(100.0, 100.0).is_none());
        // Degenerate vertex counts draw nothing.
        assert!(PxCommand::Poly { pts: vec![(1.0, 1.0)], closed: false, width: 1.0, color: c }.clipped(9.0, 9.0).is_none());
        assert!(PxCommand::FillPoly { pts: vec![(1.0, 1.0), (5.0, 5.0)], color: c }.clipped(9.0, 9.0).is_none());
        assert!(PxCommand::FillPoly { pts: vec![(1.0, 1.0), (5.0, 1.0), (5.0, 5.0)], color: c }.clipped(9.0, 9.0).is_some());
        // Rounded rects.
        let rr = |x: f32| PxCommand::FillRoundRect { x, y: 0.0, w: 10.0, h: 10.0, radius: 3.0, color: c };
        assert!(rr(95.0).clipped(100.0, 100.0).is_some());
        assert!(rr(100.0).clipped(100.0, 100.0).is_none());
        assert!(rr(-10.0).clipped(100.0, 100.0).is_none());
    }

    #[test]
    fn g04_command_range_and_list_cap_guards() {
        let c = TuiColor::Palette(7);
        let mut list = Vec::new();
        assert!(px_push(&mut list, PxCommand::FillRect { x: 0.0, y: 0.0, w: 1.0, h: 1.0, color: c }).is_ok());
        // absurd magnitudes are refused (rasterizer safety), not clamped
        assert!(px_push(&mut list, PxCommand::Line { x1: 0.0, y1: 0.0, x2: 2.0e6, y2: 0.0, color: c }).is_err());
        assert!(px_push(&mut list, PxCommand::Poly { pts: vec![(0.0, f32::NAN), (1.0, 1.0)], closed: false, width: 1.0, color: c }).is_err());
        assert!(px_push(&mut list, PxCommand::FillCircle { cx: 0.0, cy: 0.0, r: f32::INFINITY, color: c }).is_err());
        assert_eq!(list.len(), 1);
        let big = PxCommand::Poly { pts: vec![(0.0, 0.0); PX_MAX_POLY_POINTS + 1], closed: false, width: 1.0, color: c };
        assert!(px_push(&mut list, big).is_err(), "vertex cap");
        let mut full = vec![PxCommand::FillRect { x: 0.0, y: 0.0, w: 1.0, h: 1.0, color: c }; PX_MAX_COMMANDS];
        assert!(px_push(&mut full, PxCommand::FillRect { x: 0.0, y: 0.0, w: 1.0, h: 1.0, color: c }).is_err(), "list cap");
    }

    #[test]
    fn g04_image_command_layout_scales_and_clamps_alpha() {
        let d = std::env::temp_dir().join(format!("pyro_g04_tui_img_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("i.png");
        image::RgbaImage::new(4, 2).save_with_format(&f, image::ImageFormat::Png).unwrap();
        let img = PxImageRef(std::sync::Arc::new(crate::pixel_layer::decode_png(&std::fs::read(&f).unwrap()).unwrap()));
        let cmd = PxCommand::Image { img: img.clone(), x: 5.0, y: 6.0, w: 8.0, h: 4.0, alpha: 3.0 };
        let prims = layout_px_cmds(&[cmd], 100.0, 100.0, 2.0);
        let PxPrim::Image { x, y, w, h, alpha, .. } = &prims[0] else { panic!() };
        assert_eq!((*x, *y, *w, *h, *alpha), (10.0, 12.0, 16.0, 8.0, 1.0));
        // Invisible images drop out.
        assert!(PxCommand::Image { img: img.clone(), x: 5.0, y: 6.0, w: 8.0, h: 4.0, alpha: 0.0 }.clipped(100.0, 100.0).is_none());
        assert!(PxCommand::Image { img, x: 200.0, y: 6.0, w: 8.0, h: 4.0, alpha: 1.0 }.clipped(100.0, 100.0).is_none());
        let _ = std::fs::remove_dir_all(d);
    }

    /// DPI proof end-to-end through the real rasterizer: the SAME logical
    /// command list at scale 1 and 2 covers the same fraction of the TUI.
    #[test]
    fn g04_dpi_scale_end_to_end_coverage() {
        let cmds = vec![PxCommand::FillRect { x: 10.0, y: 10.0, w: 20.0, h: 10.0, color: TuiColor::Rgb([255, 255, 255]) }];
        for s in [1.0f32, 1.5, 2.0] {
            let (bw, bh) = ((100.0 * s) as u32, (60.0 * s) as u32);
            let mut frame = vec![0u32; (bw * bh) as usize];
            let prims = layout_px_cmds(&cmds, 100.0, 60.0, s);
            crate::pixel_layer::paint_prims(
                &mut frame, &crate::pixel_layer::PaintContext::new(bw, bh), &prims,
                &mut |_, _, _, _, _, _| {},
            );
            let lit = frame.iter().filter(|p| (**p & 0xFF) > 127).count() as f32;
            let want = 20.0 * 10.0 * s * s;
            assert!((lit - want).abs() / want < 0.12, "scale {s}: lit {lit} want ~{want}");
        }
    }
}
