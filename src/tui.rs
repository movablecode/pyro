use mlua::RegistryKey;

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
#[derive(Clone, Debug, PartialEq)]
pub enum PxCommand {
    /// 1px rectangle outline.
    Rect { x: f32, y: f32, w: f32, h: f32, color: TuiColor },
    FillRect { x: f32, y: f32, w: f32, h: f32, color: TuiColor },
    Line { x1: f32, y1: f32, x2: f32, y2: f32, color: TuiColor },
    /// Circle outline centered at (cx, cy).
    Circle { cx: f32, cy: f32, r: f32, color: TuiColor },
    Text { x: f32, y: f32, text: String, size: f32, color: TuiColor },
}

impl PxCommand {
    /// Every coordinate (and text size) is a finite number: NaN/inf commands
    /// are refused at record time so a plugin bug can never poison the list.
    pub fn is_finite(&self) -> bool {
        let ok = |v: f32| v.is_finite();
        match self {
            Self::Rect { x, y, w, h, .. } | Self::FillRect { x, y, w, h, .. } => {
                ok(*x) && ok(*y) && ok(*w) && ok(*h)
            }
            Self::Line { x1, y1, x2, y2, .. } => ok(*x1) && ok(*y1) && ok(*x2) && ok(*y2),
            Self::Circle { cx, cy, r, .. } => ok(*cx) && ok(*cy) && ok(*r),
            Self::Text { x, y, size, .. } => ok(*x) && ok(*y) && ok(*size),
        }
    }

    /// Clip against the TUI's pixel bounds `(0,0)-(w,h)`.
    /// `None` = provably invisible (dropped from the list); rects shrink to
    /// the intersection, lines to their Cohen-Sutherland segment inside the
    /// bounds, circles/text keep their geometry (only their bounding box is
    /// tested — the pixel-exact edge clip is the renderer's scissor).
    #[cfg_attr(not(test), allow(dead_code))] // render pass consumes it in g-03b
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
            Self::Circle { cx, cy, r, color } => {
                // Bounding-box intersection: a circle whose box misses the
                // bounds paints nothing; anything else stays whole.
                if r > 0.0 && cx + r > 0.0 && cx - r < w && cy + r > 0.0 && cy - r < h {
                    Some(Self::Circle { cx, cy, r, color })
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
        }
    }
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

// ---- g-03b: pixel layer RENDER pass (pure geometry) ----

/// One paint-ready primitive of the pixel layer, produced by
/// [`layout_px_cmds`] at draw time: clipped to the TUI bounds, colors
/// resolved to pixels, and converted from LOGICAL to PHYSICAL px
/// (DPI scaling happens once here — the paint pass only blits).
/// Coordinates are physical px relative to the TUI origin.
#[derive(Clone, Debug, PartialEq)]
pub enum PxPrim {
    /// Solid physical-px rect (DPI-scaled extents, at least 1px on each axis).
    FillRect { x: f32, y: f32, w: f32, h: f32, color: [u8; 3] },
    /// 1px dots (rect outlines, lines, circles) at integer physical px.
    Points { pts: Vec<(i32, i32)>, color: [u8; 3] },
    /// Text whose top-left sits at (x, y); `size` is the PHYSICAL font px.
    Text { x: f32, y: f32, size: f32, text: String, color: [u8; 3] },
}

fn px_color(cmd: &PxCommand) -> TuiColor {
    match cmd {
        PxCommand::Rect { color, .. }
        | PxCommand::FillRect { color, .. }
        | PxCommand::Line { color, .. }
        | PxCommand::Circle { color, .. }
        | PxCommand::Text { color, .. } => *color,
    }
}

/// Turn a recorded command list into paint-ready primitives: commands are
/// clipped against the TUI's logical bounds `(0,0)-(tui_w,tui_h)` (invisible
/// ones dropped, see [`PxCommand::clipped`]), colors resolved through
/// [`TuiColor::rgb`] (palette stays themeable, RGB stays literal), and every
/// length scaled by the window scale factor `s`. Outlines become 1 PHYSICAL px
/// so charts stay crisp on HiDPI instead of smearing across logical cells.
pub fn layout_px_cmds(
    cmds: &[PxCommand],
    tui_w: f32,
    tui_h: f32,
    s: f32,
) -> Vec<PxPrim> {
    let mut prims = Vec::new();
    if !(tui_w > 0.0) || !(tui_h > 0.0) || !(s > 0.0) || !s.is_finite() {
        return prims;
    }
    for cmd in cmds {
        let Some(c) = cmd.clipped(tui_w, tui_h) else { continue };
        let color = px_color(&c).rgb();
        match c {
            PxCommand::Rect { x, y, w, h, .. } => {
                let (x, y) = (x * s, y * s);
                let (w, h) = ((w * s).max(1.0), (h * s).max(1.0));
                prims.push(PxPrim::FillRect { x, y, w, h: 1.0, color });
                prims.push(PxPrim::FillRect { x, y: y + h, w, h: 1.0, color });
                prims.push(PxPrim::FillRect { x, y, w: 1.0, h, color });
                prims.push(PxPrim::FillRect { x: x + w, y, w: 1.0, h, color });
            }
            PxCommand::FillRect { x, y, w, h, .. } => {
                prims.push(PxPrim::FillRect {
                    x: x * s,
                    y: y * s,
                    w: (w * s).max(1.0),
                    h: (h * s).max(1.0),
                    color,
                });
            }
            PxCommand::Line { x1, y1, x2, y2, .. } => {
                let pts = bresenham_points(
                    (x1 * s).round() as i32,
                    (y1 * s).round() as i32,
                    (x2 * s).round() as i32,
                    (y2 * s).round() as i32,
                );
                if !pts.is_empty() {
                    prims.push(PxPrim::Points { pts, color });
                }
            }
            PxCommand::Circle { cx, cy, r, .. } => {
                let pts = midpoint_circle_points(
                    (cx * s).round() as i32,
                    (cy * s).round() as i32,
                    (r * s).round() as i32,
                );
                if !pts.is_empty() {
                    prims.push(PxPrim::Points { pts, color });
                }
            }
            PxCommand::Text { x, y, ref text, size, .. } => {
                prims.push(PxPrim::Text {
                    x: x * s,
                    y: y * s,
                    size: (size * s).max(1.0),
                    text: text.clone(),
                    color,
                });
            }
        }
    }
    prims
}

/// Integer line rasterizer (Xiaolin Wu's ancestor): every point on the 8-way
/// Bresenham segment, BOTH endpoints included, consecutive points always
/// touching (Chebyshev distance 1). A point line returns exactly that point.
pub fn bresenham_points(mut x0: i32, mut y0: i32, x1: i32, y1: i32) -> Vec<(i32, i32)> {
    let dx = (x1 - x0).abs();
    let dy = -((y1 - y0).abs());
    let sx = if x0 < x1 { 1 } else { -1 };
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut err = dx + dy;
    let mut pts = Vec::new();
    loop {
        pts.push((x0, y0));
        if x0 == x1 && y0 == y1 {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x0 += sx;
        }
        if e2 <= dx {
            err += dx;
            y0 += sy;
        }
    }
    pts
}

/// Integer circle rasterizer (midpoint algorithm): the 8-symmetric outline
/// points, in sweep order; duplicates at the 45° octant borders are possible
/// (painting a pixel twice is harmless). `r == 0` is a single pixel.
pub fn midpoint_circle_points(cx: i32, cy: i32, r: i32) -> Vec<(i32, i32)> {
    if r < 0 {
        return Vec::new();
    }
    if r == 0 {
        return vec![(cx, cy)];
    }
    let mut pts = Vec::new();
    let (mut x, mut y) = (r, 0i32);
    let mut err = 1 - r;
    while x >= y {
        for (dx, dy) in [
            (x, y),
            (y, x),
            (-x, y),
            (-y, x),
            (x, -y),
            (y, -x),
            (-x, -y),
            (-y, -x),
        ] {
            pts.push((cx + dx, cy + dy));
        }
        y += 1;
        if err < 0 {
            err += 2 * y + 1;
        } else {
            x -= 1;
            err += 2 * (y - x) + 1;
        }
    }
    pts
}

/// g-01: a cell color is either a themeable palette index (0-15, resolved
/// through [`dos_color`] at paint time, so a future theme stays in charge
/// or a fixed RGB triple. Existing plugins pass plain numbers and are
/// unaffected; `"#rrggbb"` strings and `pyro.tui.rgb(r, g, b)` opt into RGB.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TuiColor {
    Palette(u8),
    Rgb([u8; 3]),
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
        if v.is_nan() {
            0
        } else if v <= 0.0 {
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

    pub fn fill(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        ch: char,
        fg: impl Into<TuiColor>,
        bg: impl Into<TuiColor>,
    ) {
        let (fg, bg) = (fg.into(), bg.into());
        for row in y..(y + h).min(self.rows) {
            for col in x..(x + w).min(self.cols) {
                self.cells[row * self.cols + col] = TuiCell { ch, fg, bg };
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

    pub fn draw_box(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        title: Option<&str>,
        fg: impl Into<TuiColor>,
        bg: impl Into<TuiColor>,
        double_line: bool,
    ) {
        let (fg, bg) = (fg.into(), bg.into());
        if w < 2 || h < 2 {
            return;
        }
        self.fill(x, y, w, h, ' ', fg, bg);
        self.boxes.push(TuiBox {
            x,
            y,
            w,
            h,
            fg,
            bg,
            double_line,
        });
        if let Some(t) = title {
            if !t.is_empty() && w > 4 {
                let max_chars = w - 4;
                let clipped: String = t.chars().take(max_chars).collect();
                self.print(x + 2, y, &clipped, fg, bg);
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

    /// Pixel size of the whole TUI grid: `(cols * PX_CELL_W, rows * PX_CELL_H)`.
    pub fn size_px(&self) -> (f32, f32) {
        (
            self.cols as f32 * PX_CELL_W,
            self.rows as f32 * PX_CELL_H,
        )
    }

    /// Record one pixel command. Returns false (records nothing) for
    /// non-finite coordinates — the API layer turns that into a Lua error.
    pub fn px(&mut self, cmd: PxCommand) -> bool {
        if !cmd.is_finite() {
            return false;
        }
        self.px_cmds.push(cmd);
        true
    }

    pub fn px_rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: TuiColor) -> bool {
        self.px(PxCommand::Rect { x, y, w, h, color })
    }

    pub fn px_fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: TuiColor) -> bool {
        self.px(PxCommand::FillRect { x, y, w, h, color })
    }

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

    pub fn px_circle(&mut self, cx: f32, cy: f32, r: f32, color: TuiColor) -> bool {
        self.px(PxCommand::Circle { cx, cy, r, color })
    }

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
        tui.fill(0, 3, 2, 1, '#', 7u8, TuiColor::parse_hex("#102030").unwrap());
        assert_eq!(tui.cells[3 * tui.cols].fg, TuiColor::Palette(7));
        assert_eq!(
            tui.cells[3 * tui.cols].bg,
            TuiColor::Rgb([0x10, 0x20, 0x30])
        );
        // Box / line primitives carry their own kind of color too.
        tui.draw_box(2, 4, 10, 4, Some("t"), red, 1u8, false);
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

    fn px_cmds_all(prims: &[PxPrim]) -> bool {
        !prims.is_empty()
    }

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

    #[test]
    fn g03b_layout_fillrect_scales_and_resolves_colors() {
        let pal = PxCommand::FillRect { x: 10.0, y: 20.0, w: 30.0, h: 40.0, color: TuiColor::Palette(2) };
        let prims = layout_px_cmds(&[pal], 100.0, 100.0, 2.0);
        assert_eq!(
            prims,
            vec![PxPrim::FillRect {
                x: 20.0,
                y: 40.0,
                w: 60.0,
                h: 80.0,
                color: dos_color(2),
            }],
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
        assert!(matches!(prims[0], PxPrim::FillRect { color, .. } if color == [1, 2, 3]));
        // A sliver never vanishes: minimum 1 physical px on each axis.
        let thin = PxCommand::FillRect { x: 0.0, y: 0.0, w: 0.2, h: 0.2, color: TuiColor::Palette(7) };
        let prims = layout_px_cmds(&[thin], 100.0, 100.0, 1.0);
        assert!(matches!(prims[0], PxPrim::FillRect { w, h, .. } if w >= 1.0 && h >= 1.0));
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
        assert_eq!(
            prims,
            vec![PxPrim::FillRect { x: 0.0, y: 180.0, w: 80.0, h: 20.0, color: dos_color(9) }]
        );
        // A line fully off the right edge is dropped; one crossing the edge
        // comes back at the clipped endpoints.
        let o = PxCommand::Line { x1: 150.0, y1: 10.0, x2: 200.0, y2: 20.0, color: c };
        assert!(layout_px_cmds(&[o], 100.0, 100.0, 1.0).is_empty());
        let x = PxCommand::Line { x1: 50.0, y1: 50.0, x2: 150.0, y2: 50.0, color: c };
        let prims = layout_px_cmds(&[x], 100.0, 100.0, 1.0);
        let PxPrim::Points { pts, .. } = &prims[0] else { panic!("line -> points") };
        assert_eq!(*pts.last().unwrap(), (100, 50), "clipped at the right edge");
    }

    #[test]
    fn g03b_rect_outline_becomes_four_bars() {
        let r = PxCommand::Rect { x: 0.0, y: 0.0, w: 10.0, h: 10.0, color: TuiColor::Palette(1) };
        let prims = layout_px_cmds(&[r], 100.0, 100.0, 1.0);
        assert_eq!(prims.len(), 4, "top/bottom/left/right bars");
        assert!(prims.iter().all(|p| matches!(p, PxPrim::FillRect { .. })));
        assert!(prims.iter().all(|p| match p {
            PxPrim::FillRect { w, h, .. } => *w == 1.0 || *h == 1.0,
            _ => false,
        }));
    }

    #[test]
    fn g03b_bresenham_is_dense_and_endpoint_exact() {
        let p = bresenham_points(0, 0, 10, 0);
        assert_eq!(p.first(), Some(&(0, 0)));
        assert_eq!(p.last(), Some(&(10, 0)));
        assert_eq!(p.len(), 11);
        // Single point.
        assert_eq!(bresenham_points(5, 5, 5, 5), vec![(5, 5)]);
        // Steep + reversed: always contiguous, both endpoints hit exactly.
        for (x0, y0, x1, y1) in [(0, 0, 3, 17), (17, 3, 0, 0), (10, 10, -6, 2), (0, 0, 7, 7)] {
            let p = bresenham_points(x0, y0, x1, y1);
            assert_eq!(p.first(), Some(&(x0, y0)));
            assert_eq!(p.last(), Some(&(x1, y1)));
            for w in p.windows(2) {
                let dx = (w[1].0 - w[0].0).abs();
                let dy = (w[1].1 - w[0].1).abs();
                assert!(dx <= 1 && dy <= 1 && dx + dy > 0, "gap in {x0},{y0}->{x1},{y1}");
            }
        }
    }

    #[test]
    fn g03b_circle_points_stay_on_the_radius() {
        // r == 0 is one pixel; negative is nothing.
        assert_eq!(midpoint_circle_points(3, 4, 0), vec![(3, 4)]);
        assert!(midpoint_circle_points(3, 4, -1).is_empty());
        let pts = midpoint_circle_points(50, 50, 10);
        assert!(pts.len() >= 5 * 10, "an r=10 circle draws its whole rim (8 x ~0.71r)");
        for (x, y) in &pts {
            let dx = (*x - 50) as f64;
            let dy = (*y - 50) as f64;
            let d = (dx * dx + dy * dy).sqrt();
            assert!((d - 10.0).abs() <= 1.0, "({x},{y}) off the rim: {d}");
        }
        // 8-way symmetry: a point at (r, 0) and its mirrors exist.
        assert!(pts.contains(&(60, 50)) && pts.contains(&(40, 50)));
        assert!(pts.contains(&(50, 60)) && pts.contains(&(50, 40)));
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
                color: [250, 250, 250],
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
        assert!(px_cmds_all(&prims));
        assert_eq!(prims.len(), 3);
        assert!(matches!(&prims[0], PxPrim::FillRect { color, .. } if *color == [10, 0, 0]));
        assert!(matches!(&prims[1], PxPrim::Points { color, .. } if *color == [0, 20, 0]));
        assert!(matches!(&prims[2], PxPrim::Points { color, .. } if *color == [0, 0, 30]));
    }
}
