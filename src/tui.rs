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

/// g-01: a cell color is either a themeable palette index (0-15, resolved
/// through [`dos_color`] at paint time, so a future theme stays in charge)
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
    }

    pub fn clear(&mut self, fg: impl Into<TuiColor>, bg: impl Into<TuiColor>) {
        self.cells.fill(TuiCell {
            ch: ' ',
            fg: fg.into(),
            bg: bg.into(),
        });
        self.boxes.clear();
        self.lines.clear();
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
}
