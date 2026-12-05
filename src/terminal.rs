use cosmic_text::Color as TextColor;
use std::collections::VecDeque;

const MAX_SCROLLBACK: usize = 2000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TermCell {
    pub ch: char,
    pub fg: TextColor,
    pub bg: Option<[f32; 4]>,
    pub bold: bool,
    pub inverse: bool,
}

impl Default for TermCell {
    fn default() -> Self {
        Self {
            ch: ' ',
            fg: TextColor::rgb(216, 224, 236),
            bg: None,
            bold: false,
            inverse: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AnsiParseState {
    Normal,
    Esc,
    Csi,
    Osc,
    OscEsc,
}

pub struct TerminalSession {
    pub id: usize,
    pub title: String,
    pub title_locked: bool,
    pub cols: usize,
    pub rows: usize,
    pub cursor_col: usize,
    pub cursor_row: usize,
    pub cursor_visible: bool,
    pub scroll_offset: usize,
    pub sel_anchor: Option<(usize, usize)>,
    pub sel_cursor: Option<(usize, usize)>,
    /// ssh-01: scrollback search state (matches live in virtual-row space:
    /// 0..scrollback.len() are scrollback rows, then the visible grid rows).
    pub search_open: bool,
    /// ssh-02: bracketed paste mode (DEC private mode 2004, ESC [ ? 2004 h/l).
    /// While set, pasted text is wrapped in ESC [ 200~ ... ESC [ 201~ so the
    /// application (vim, shells with bracketed-paste support) can tell a paste
    /// from typed keys.
    pub bracketed_paste: bool,
    pub search_query: String,
    /// (virtual_row, col_start, col_end_exclusive) in cell coordinates.
    pub search_matches: Vec<(usize, usize, usize)>,
    pub search_current: usize,
    pub grid: Vec<Vec<TermCell>>,
    /// g-04: pixel-layer command list of this Workarea TUI (logical px
    /// relative to the tab's grid origin), drawn over the cells.
    pub px_cmds: Vec<crate::tui::PxCommand>,
    pub scrollback: VecDeque<Vec<TermCell>>,
    alt_grid: Option<Vec<Vec<TermCell>>>,
    alt_cursor: (usize, usize),
    saved_cursor: (usize, usize),
    scroll_top: usize,
    scroll_bottom: usize,
    cur_fg: Option<TextColor>,
    cur_bg: Option<[f32; 4]>,
    cur_bold: bool,
    cur_inverse: bool,
    parse_state: AnsiParseState,
    csi_params: String,
    osc_buf: String,
    utf8_buf: Vec<u8>,
}

fn ansi_16_rgb(idx: u8) -> (u8, u8, u8) {
    match idx & 0x0F {
        0 => (22, 27, 34),
        1 => (248, 81, 73),
        2 => (63, 185, 80),
        3 => (229, 192, 123),
        4 => (88, 166, 255),
        5 => (188, 140, 255),
        6 => (118, 217, 224),
        7 => (201, 209, 217),
        8 => (110, 118, 129),
        9 => (255, 123, 114),
        10 => (86, 211, 100),
        11 => (242, 204, 96),
        12 => (121, 192, 255),
        13 => (210, 168, 255),
        14 => (165, 243, 252),
        _ => (240, 246, 252),
    }
}

fn xterm_256_rgb(idx: u8) -> (u8, u8, u8) {
    if idx < 16 {
        return ansi_16_rgb(idx);
    }
    if idx < 232 {
        let n = idx - 16;
        let r = n / 36;
        let g = (n % 36) / 6;
        let b = n % 6;
        let map = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
        return (map(r), map(g), map(b));
    }
    let gray = 8 + (idx - 232) * 10;
    (gray, gray, gray)
}

fn rgb_to_linear(r: u8, g: u8, b: u8) -> [f32; 4] {
    [
        (r as f32 / 255.0).powf(2.2),
        (g as f32 / 255.0).powf(2.2),
        (b as f32 / 255.0).powf(2.2),
        1.0,
    ]
}

impl TerminalSession {
    pub fn new(id: usize, title: impl Into<String>, cols: usize, rows: usize) -> Self {
        let cols = cols.max(10);
        let rows = rows.max(4);
        Self {
            id,
            title: title.into(),
            title_locked: false,
            cols,
            rows,
            cursor_col: 0,
            cursor_row: 0,
            cursor_visible: true,
            scroll_offset: 0,
            sel_anchor: None,
            sel_cursor: None,
            search_open: false,
            bracketed_paste: false,
            search_query: String::new(),
            search_matches: Vec::new(),
            search_current: 0,
            grid: vec![vec![TermCell::default(); cols]; rows],
            px_cmds: Vec::new(),
            scrollback: VecDeque::new(),
            alt_grid: None,
            alt_cursor: (0, 0),
            saved_cursor: (0, 0),
            scroll_top: 0,
            scroll_bottom: rows - 1,
            cur_fg: None,
            cur_bg: None,
            cur_bold: false,
            cur_inverse: false,
            parse_state: AnsiParseState::Normal,
            csi_params: String::new(),
            osc_buf: String::new(),
            utf8_buf: Vec::new(),
        }
    }

    pub fn resize(&mut self, new_cols: usize, new_rows: usize) {
        let new_cols = new_cols.max(10);
        let new_rows = new_rows.max(4);
        if new_cols == self.cols && new_rows == self.rows {
            return;
        }
        for row in &mut self.grid {
            row.resize(new_cols, TermCell::default());
        }
        if new_rows > self.rows {
            self.grid.resize(new_rows, vec![TermCell::default(); new_cols]);
        } else if new_rows < self.rows {
            let extra = self.rows - new_rows;
            if self.alt_grid.is_none() {
                let take = extra.min(self.cursor_row);
                for top in self.grid.drain(..take) {
                    Self::push_scrollback_buf(&mut self.scrollback, top);
                }
                self.cursor_row = self.cursor_row.saturating_sub(take);
            }
            self.grid.truncate(new_rows);
        }
        if let Some(ref mut alt) = self.alt_grid {
            for row in alt.iter_mut() {
                row.resize(new_cols, TermCell::default());
            }
            alt.resize(new_rows, vec![TermCell::default(); new_cols]);
        }
        self.clear_selection();
        self.cols = new_cols;
        self.rows = new_rows;
        self.cursor_col = self.cursor_col.min(new_cols - 1);
        self.cursor_row = self.cursor_row.min(new_rows - 1);
        self.scroll_top = 0;
        self.scroll_bottom = new_rows - 1;
    }

    fn push_scrollback_buf(
        scrollback: &mut VecDeque<Vec<TermCell>>,
        row: Vec<TermCell>,
    ) -> Option<Vec<TermCell>> {
        scrollback.push_back(row);
        let mut evicted = None;
        while scrollback.len() > MAX_SCROLLBACK {
            evicted = scrollback.pop_front();
        }
        evicted
    }

    fn push_scrollback(&mut self, row: Vec<TermCell>) -> Option<Vec<TermCell>> {
        if self.alt_grid.is_some() {
            return Some(row);
        }
        Self::push_scrollback_buf(&mut self.scrollback, row)
    }

    fn blank_cell(&self) -> TermCell {
        TermCell {
            ch: ' ',
            fg: self.cur_fg.unwrap_or(TermCell::default().fg),
            bg: self.cur_bg,
            bold: false,
            inverse: false,
        }
    }

    fn scroll_up_region(&mut self) {
        let top = self.scroll_top.min(self.rows - 1);
        let bot = self.scroll_bottom.min(self.rows - 1);
        if top > bot {
            return;
        }
        let blank = self.blank_cell();
        if top == 0 && self.alt_grid.is_none() {
            self.grid[top..=bot].rotate_left(1);
            let old_row = std::mem::take(&mut self.grid[bot]);
            let old_top = if let Some(mut recycled) = self.push_scrollback(old_row) {
                recycled.resize(self.cols, blank);
                recycled.fill(blank);
                recycled
            } else {
                vec![blank; self.cols]
            };
            self.grid[bot] = old_top;
        } else {
            self.grid[top..=bot].rotate_left(1);
            self.grid[bot].fill(blank);
        }
    }

    fn scroll_down_region(&mut self) {
        let top = self.scroll_top.min(self.rows - 1);
        let bot = self.scroll_bottom.min(self.rows - 1);
        if top > bot {
            return;
        }
        let blank = self.blank_cell();
        self.grid[top..=bot].rotate_right(1);
        self.grid[top].fill(blank);
    }

    fn line_feed(&mut self) {
        if self.cursor_row >= self.scroll_bottom {
            self.scroll_up_region();
        } else {
            self.cursor_row = (self.cursor_row + 1).min(self.rows - 1);
        }
    }

    #[inline]
    fn put_ascii(&mut self, b: u8) {
        if self.cursor_col >= self.cols {
            self.cursor_col = 0;
            self.line_feed();
        }
        let default_fg = TermCell::default().fg;
        let cell = TermCell {
            ch: b as char,
            fg: self.cur_fg.unwrap_or(default_fg),
            bg: self.cur_bg,
            bold: self.cur_bold,
            inverse: self.cur_inverse,
        };
        if let Some(row) = self.grid.get_mut(self.cursor_row) {
            if let Some(slot) = row.get_mut(self.cursor_col) {
                *slot = cell;
            }
        }
        self.cursor_col += 1;
    }

    fn put_char(&mut self, ch: char) {
        let wide = is_wide_term_char(ch);
        let needed = if wide { 2 } else { 1 };
        if self.cursor_col + needed > self.cols {
            self.cursor_col = 0;
            self.line_feed();
        }
        let default_fg = TermCell::default().fg;
        let cell = TermCell {
            ch,
            fg: self.cur_fg.unwrap_or(default_fg),
            bg: self.cur_bg,
            bold: self.cur_bold,
            inverse: self.cur_inverse,
        };
        if let Some(row) = self.grid.get_mut(self.cursor_row) {
            if let Some(slot) = row.get_mut(self.cursor_col) {
                *slot = cell;
            }
            if wide {
                if let Some(cont) = row.get_mut(self.cursor_col + 1) {
                    *cont = TermCell { ch: '\0', ..cell };
                }
            }
        }
        self.cursor_col += needed;
    }

    pub fn write_bytes(&mut self, bytes: &[u8]) {
        self.scroll_offset = 0;
        for &b in bytes {
            match self.parse_state {
                AnsiParseState::Normal => {
                    if !self.utf8_buf.is_empty() {
                        self.utf8_buf.push(b);
                        if let Some(ch) = std::str::from_utf8(&self.utf8_buf)
                            .ok()
                            .and_then(|s| s.chars().next())
                        {
                            self.utf8_buf.clear();
                            self.put_char(ch);
                        } else if self.utf8_buf.len() >= 4 {
                            self.utf8_buf.clear();
                        }
                        continue;
                    }
                    if b >= 0x80 {
                        self.utf8_buf.push(b);
                        continue;
                    }
                    match b {
                        0x1B => self.parse_state = AnsiParseState::Esc,
                        b'\r' => self.cursor_col = 0,
                        b'\n' => self.line_feed(),
                        b'\x08' => self.cursor_col = self.cursor_col.saturating_sub(1),
                        b'\t' => {
                            let next = ((self.cursor_col / 8) + 1) * 8;
                            self.cursor_col = next.min(self.cols - 1);
                        }
                        0x07 => {}
                        0x20..=0x7E => self.put_ascii(b),
                        _ => {}
                    }
                }
                AnsiParseState::Esc => match b {
                    b'[' => {
                        self.parse_state = AnsiParseState::Csi;
                        self.csi_params.clear();
                    }
                    b']' => {
                        self.parse_state = AnsiParseState::Osc;
                        self.osc_buf.clear();
                    }
                    b'M' => {
                        if self.cursor_row <= self.scroll_top {
                            self.scroll_down_region();
                        } else {
                            self.cursor_row -= 1;
                        }
                        self.parse_state = AnsiParseState::Normal;
                    }
                    b'7' => {
                        self.saved_cursor = (self.cursor_col, self.cursor_row);
                        self.parse_state = AnsiParseState::Normal;
                    }
                    b'8' => {
                        self.cursor_col = self.saved_cursor.0.min(self.cols - 1);
                        self.cursor_row = self.saved_cursor.1.min(self.rows - 1);
                        self.parse_state = AnsiParseState::Normal;
                    }
                    b'c' => {
                        for row in &mut self.grid {
                            row.fill(TermCell::default());
                        }
                        self.cursor_col = 0;
                        self.cursor_row = 0;
                        self.cur_fg = None;
                        self.cur_bg = None;
                        self.cur_bold = false;
                        self.cur_inverse = false;
                        self.parse_state = AnsiParseState::Normal;
                    }
                    _ => self.parse_state = AnsiParseState::Normal,
                },
                AnsiParseState::Osc => {
                    if b == 0x07 {
                        self.handle_osc();
                        self.parse_state = AnsiParseState::Normal;
                    } else if b == 0x1B {
                        self.parse_state = AnsiParseState::OscEsc;
                    } else if self.osc_buf.len() < 256 {
                        self.osc_buf.push(b as char);
                    }
                }
                AnsiParseState::OscEsc => {
                    if b == b'\\' {
                        self.handle_osc();
                    }
                    self.parse_state = AnsiParseState::Normal;
                }
                AnsiParseState::Csi => {
                    if (0x40..=0x7E).contains(&b) {
                        let cmd = b as char;
                        self.handle_csi(cmd);
                        self.parse_state = AnsiParseState::Normal;
                    } else if self.csi_params.len() < 64 {
                        self.csi_params.push(b as char);
                    }
                }
            }
        }
    }

    fn handle_osc(&mut self) {
        if self.title_locked {
            return;
        }
        if let Some((code, title)) = self.osc_buf.split_once(';') {
            if matches!(code.trim(), "0" | "2") {
                let trimmed = title.trim();
                if !trimmed.is_empty() {
                    self.title = trimmed.to_string();
                }
            }
        }
    }

    fn handle_csi(&mut self, cmd: char) {
        let private = self.csi_params.starts_with('?');
        let cleaned = self.csi_params.trim_start_matches('?');
        let mut params_buf = [0_usize; 16];
        let mut params_len = 0_usize;
        if !cleaned.is_empty() {
            for s in cleaned.split(';') {
                if params_len < params_buf.len() {
                    params_buf[params_len] = s.parse::<usize>().unwrap_or(0);
                    params_len += 1;
                }
            }
        }
        let params = &params_buf[..params_len];
        let p = |idx: usize, default: usize| -> usize {
            params.get(idx).copied().filter(|&v| v > 0).unwrap_or(default)
        };

        match cmd {
            'A' => self.cursor_row = self.cursor_row.saturating_sub(p(0, 1)),
            'B' => self.cursor_row = (self.cursor_row + p(0, 1)).min(self.rows - 1),
            'C' => self.cursor_col = (self.cursor_col + p(0, 1)).min(self.cols - 1),
            'D' => self.cursor_col = self.cursor_col.saturating_sub(p(0, 1)),
            'E' => {
                self.cursor_row = (self.cursor_row + p(0, 1)).min(self.rows - 1);
                self.cursor_col = 0;
            }
            'F' => {
                self.cursor_row = self.cursor_row.saturating_sub(p(0, 1));
                self.cursor_col = 0;
            }
            'G' => self.cursor_col = p(0, 1).saturating_sub(1).min(self.cols - 1),
            'd' => self.cursor_row = p(0, 1).saturating_sub(1).min(self.rows - 1),
            'H' | 'f' => {
                self.cursor_row = p(0, 1).saturating_sub(1).min(self.rows - 1);
                self.cursor_col = p(1, 1).saturating_sub(1).min(self.cols - 1);
            }
            'J' => {
                let mode = params.first().copied().unwrap_or(0);
                let blank = self.blank_cell();
                match mode {
                    0 => {
                        if let Some(row) = self.grid.get_mut(self.cursor_row) {
                            for c in self.cursor_col..self.cols {
                                row[c] = blank;
                            }
                        }
                        for r in (self.cursor_row + 1)..self.rows {
                            self.grid[r].fill(blank);
                        }
                    }
                    1 => {
                        for r in 0..self.cursor_row {
                            self.grid[r].fill(blank);
                        }
                        if let Some(row) = self.grid.get_mut(self.cursor_row) {
                            for c in 0..=self.cursor_col.min(self.cols - 1) {
                                row[c] = blank;
                            }
                        }
                    }
                    2 | 3 => {
                        for r in 0..self.rows {
                            self.grid[r].fill(blank);
                        }
                    }
                    _ => {}
                }
            }
            'K' => {
                let mode = params.first().copied().unwrap_or(0);
                let blank = self.blank_cell();
                if let Some(row) = self.grid.get_mut(self.cursor_row) {
                    match mode {
                        0 => {
                            for c in self.cursor_col..self.cols {
                                row[c] = blank;
                            }
                        }
                        1 => {
                            for c in 0..=self.cursor_col.min(self.cols - 1) {
                                row[c] = blank;
                            }
                        }
                        2 => row.fill(blank),
                        _ => {}
                    }
                }
            }
            'L' => {
                if self.cursor_row >= self.scroll_top && self.cursor_row <= self.scroll_bottom {
                    let bot = self.scroll_bottom.min(self.rows - 1);
                    let n = p(0, 1).min(bot - self.cursor_row + 1);
                    for _ in 0..n {
                        self.grid.remove(bot);
                        self.grid.insert(self.cursor_row, vec![self.blank_cell(); self.cols]);
                    }
                }
            }
            'M' => {
                if self.cursor_row >= self.scroll_top && self.cursor_row <= self.scroll_bottom {
                    let bot = self.scroll_bottom.min(self.rows - 1);
                    let n = p(0, 1).min(bot - self.cursor_row + 1);
                    for _ in 0..n {
                        self.grid.remove(self.cursor_row);
                        self.grid.insert(bot, vec![self.blank_cell(); self.cols]);
                    }
                }
            }
            'S' => {
                let n = p(0, 1).min(self.rows);
                for _ in 0..n {
                    self.scroll_up_region();
                }
            }
            'T' => {
                let n = p(0, 1).min(self.rows);
                for _ in 0..n {
                    self.scroll_down_region();
                }
            }
            '@' => {
                let n = p(0, 1).min(self.cols.saturating_sub(self.cursor_col));
                let blank = self.blank_cell();
                if let Some(row) = self.grid.get_mut(self.cursor_row) {
                    for _ in 0..n {
                        if self.cursor_col < row.len() {
                            row.pop();
                            row.insert(self.cursor_col, blank);
                        }
                    }
                }
            }
            'P' => {
                let n = p(0, 1).min(self.cols.saturating_sub(self.cursor_col));
                let blank = self.blank_cell();
                if let Some(row) = self.grid.get_mut(self.cursor_row) {
                    for _ in 0..n {
                        if self.cursor_col < row.len() {
                            row.remove(self.cursor_col);
                            row.push(blank);
                        }
                    }
                }
            }
            'X' => {
                let n = p(0, 1);
                let blank = self.blank_cell();
                if let Some(row) = self.grid.get_mut(self.cursor_row) {
                    let end = (self.cursor_col + n).min(row.len());
                    for c in self.cursor_col..end {
                        row[c] = blank;
                    }
                }
            }
            'r' => {
                let top = p(0, 1).saturating_sub(1).min(self.rows - 1);
                let bot = p(1, self.rows).saturating_sub(1).min(self.rows - 1);
                if top < bot {
                    self.scroll_top = top;
                    self.scroll_bottom = bot;
                }
                self.cursor_row = 0;
                self.cursor_col = 0;
            }
            'h' if private => {
                for &mode in params {
                    match mode {
                        25 => self.cursor_visible = true,
                        2004 => self.bracketed_paste = true,
                        1049 | 47 | 1047 => {
                            if self.alt_grid.is_none() {
                                self.alt_cursor = (self.cursor_col, self.cursor_row);
                                let old = std::mem::replace(
                                    &mut self.grid,
                                    vec![vec![TermCell::default(); self.cols]; self.rows],
                                );
                                self.alt_grid = Some(old);
                                self.cursor_col = 0;
                                self.cursor_row = 0;
                            }
                        }
                        _ => {}
                    }
                }
            }
            'l' if private => {
                for &mode in params {
                    match mode {
                        25 => self.cursor_visible = false,
                        2004 => self.bracketed_paste = false,
                        1049 | 47 | 1047 => {
                            if let Some(orig) = self.alt_grid.take() {
                                self.grid = orig;
                                self.cursor_col = self.alt_cursor.0.min(self.cols - 1);
                                self.cursor_row = self.alt_cursor.1.min(self.rows - 1);
                            }
                        }
                        _ => {}
                    }
                }
            }
            'm' => self.handle_sgr(params),
            's' if !private => {
                self.saved_cursor = (self.cursor_col, self.cursor_row);
            }
            'u' if !private => {
                self.cursor_col = self.saved_cursor.0.min(self.cols - 1);
                self.cursor_row = self.saved_cursor.1.min(self.rows - 1);
            }
            _ => {}
        }
    }

    fn handle_sgr(&mut self, params: &[usize]) {
        if params.is_empty() {
            self.cur_fg = None;
            self.cur_bg = None;
            self.cur_bold = false;
            self.cur_inverse = false;
            return;
        }
        let mut i = 0;
        while i < params.len() {
            match params[i] {
                0 => {
                    self.cur_fg = None;
                    self.cur_bg = None;
                    self.cur_bold = false;
                    self.cur_inverse = false;
                }
                1 => self.cur_bold = true,
                7 => self.cur_inverse = true,
                22 => self.cur_bold = false,
                27 => self.cur_inverse = false,
                30..=37 => {
                    let (r, g, b) = ansi_16_rgb((params[i] - 30) as u8);
                    self.cur_fg = Some(TextColor::rgb(r, g, b));
                }
                38 => {
                    if params.get(i + 1) == Some(&5) {
                        if let Some(&idx) = params.get(i + 2) {
                            let (r, g, b) = xterm_256_rgb(idx as u8);
                            self.cur_fg = Some(TextColor::rgb(r, g, b));
                        }
                        i += 2;
                    } else if params.get(i + 1) == Some(&2) && i + 4 < params.len() {
                        self.cur_fg = Some(TextColor::rgb(
                            params[i + 2] as u8,
                            params[i + 3] as u8,
                            params[i + 4] as u8,
                        ));
                        i += 4;
                    }
                }
                39 => self.cur_fg = None,
                40..=47 => {
                    let (r, g, b) = ansi_16_rgb((params[i] - 40) as u8);
                    self.cur_bg = Some(rgb_to_linear(r, g, b));
                }
                48 => {
                    if params.get(i + 1) == Some(&5) {
                        if let Some(&idx) = params.get(i + 2) {
                            let (r, g, b) = xterm_256_rgb(idx as u8);
                            self.cur_bg = Some(rgb_to_linear(r, g, b));
                        }
                        i += 2;
                    } else if params.get(i + 1) == Some(&2) && i + 4 < params.len() {
                        self.cur_bg = Some(rgb_to_linear(
                            params[i + 2] as u8,
                            params[i + 3] as u8,
                            params[i + 4] as u8,
                        ));
                        i += 4;
                    }
                }
                49 => self.cur_bg = None,
                90..=97 => {
                    let (r, g, b) = ansi_16_rgb((params[i] - 90 + 8) as u8);
                    self.cur_fg = Some(TextColor::rgb(r, g, b));
                }
                100..=107 => {
                    let (r, g, b) = ansi_16_rgb((params[i] - 100 + 8) as u8);
                    self.cur_bg = Some(rgb_to_linear(r, g, b));
                }
                _ => {}
            }
            i += 1;
        }
    }

    /// Returns the visible row slice (accounting for `scroll_offset` into `scrollback`).
    pub fn visible_row(&self, vis_row: usize) -> Option<&[TermCell]> {
        let sb_len = self.scrollback.len();
        let off = self.scroll_offset.min(sb_len);
        if off == 0 {
            self.grid.get(vis_row).map(|r| r.as_slice())
        } else {
            let virtual_idx = sb_len - off + vis_row;
            if virtual_idx < sb_len {
                self.scrollback.get(virtual_idx).map(|r| r.as_slice())
            } else {
                self.grid.get(virtual_idx - sb_len).map(|r| r.as_slice())
            }
        }
    }

    pub fn clear_selection(&mut self) {
        self.sel_anchor = None;
        self.sel_cursor = None;
    }

    pub fn selection_bounds(&self) -> Option<((usize, usize), (usize, usize))> {
        let a = self.sel_anchor?;
        let b = self.sel_cursor?;
        if a == b {
            return None;
        }
        if a <= b {
            Some((a, b))
        } else {
            Some((b, a))
        }
    }

    pub fn selected_text(&self) -> String {
        let Some(((r0, c0), (r1, c1))) = self.selection_bounds() else {
            return String::new();
        };
        let mut out = String::with_capacity((r1 - r0 + 1) * 32);
        for r in r0..=r1 {
            let Some(cells) = self.visible_row(r) else {
                continue;
            };
            if r > r0 {
                out.push('\n');
            }
            let sc = if r == r0 { c0 } else { 0 };
            let ec = if r == r1 {
                c1.min(cells.len().saturating_sub(1))
            } else {
                cells.len().saturating_sub(1)
            };
            if sc <= ec && sc < cells.len() {
                let row_start = out.len();
                for cell in &cells[sc..=ec] {
                    if cell.ch != '\0' {
                        out.push(cell.ch);
                    }
                }
                let trimmed_len = row_start + out[row_start..].trim_end().len();
                out.truncate(trimmed_len);
            }
        }
        out
    }

    pub fn select_word_at(&mut self, row: usize, col: usize) -> bool {
        let Some(cells) = self.visible_row(row) else {
            return false;
        };
        if cells.is_empty() {
            return false;
        }
        let c = col.min(cells.len() - 1);
        let is_word_ch = |ch: char| !ch.is_whitespace() && ch != '\0';
        if !is_word_ch(cells[c].ch) {
            return false;
        }
        let mut left = c;
        while left > 0 && is_word_ch(cells[left - 1].ch) {
            left -= 1;
        }
        let mut right = c;
        while right + 1 < cells.len() && is_word_ch(cells[right + 1].ch) {
            right += 1;
        }
        self.sel_anchor = Some((row, left));
        self.sel_cursor = Some((row, right));
        true
    }

    pub fn select_line_at(&mut self, row: usize) -> bool {
        let Some(cells) = self.visible_row(row) else {
            return false;
        };
        if cells.is_empty() {
            return false;
        }
        let last_col = cells.len() - 1;
        self.sel_anchor = Some((row, 0));
        self.sel_cursor = Some((row, last_col));
        true
    }

    /// Virtual row index of a visible row under the current `scroll_offset`
    /// (same space as `visible_row`'s internal virtual indexing).
    pub fn visible_vrow(&self, vis_row: usize) -> usize {
        let sb_len = self.scrollback.len();
        let off = self.scroll_offset.min(sb_len);
        sb_len - off + vis_row
    }

    /// Case-insensitive, non-overlapping cell-column spans of `query`
    /// (already lowercased) within one terminal row. Wide chars widen the
    /// span by their continuation cell; \0 continuations never split a match.
    pub fn row_matches(cells: &[TermCell], query_lower: &str) -> Vec<(usize, usize)> {
        if query_lower.is_empty() {
            return Vec::new();
        }
        let mut hay: Vec<char> = Vec::with_capacity(cells.len());
        let mut cols: Vec<usize> = Vec::with_capacity(cells.len());
        for (i, cell) in cells.iter().enumerate() {
            if cell.ch == '\0' {
                continue;
            }
            hay.push(cell.ch.to_lowercase().next().unwrap_or(cell.ch));
            cols.push(i);
        }
        let q: Vec<char> = query_lower.chars().collect();
        if q.is_empty() || hay.len() < q.len() {
            return Vec::new();
        }
        let mut spans = Vec::new();
        let mut i = 0usize;
        while i + q.len() <= hay.len() {
            if hay[i..i + q.len()] == q[..] {
                let start = cols[i];
                let last = cols[i + q.len() - 1];
                let end = last + if is_wide_term_char(cells[last].ch) { 2 } else { 1 };
                spans.push((start, end));
                i += q.len();
            } else {
                i += 1;
            }
        }
        spans
    }

    /// Recompute `search_matches` over scrollback + grid for `search_query`.
    pub fn recompute_search(&mut self) {
        self.search_matches.clear();
        if self.search_query.is_empty() {
            self.search_current = 0;
            return;
        }
        let q = self
            .search_query
            .chars()
            .flat_map(char::to_lowercase)
            .collect::<String>();
        let sb_len = self.scrollback.len();
        for (r, row) in self.scrollback.iter().enumerate() {
            for (sc, ec) in Self::row_matches(row, &q) {
                self.search_matches.push((r, sc, ec));
            }
        }
        for (g, row) in self.grid.iter().enumerate() {
            for (sc, ec) in Self::row_matches(row, &q) {
                self.search_matches.push((sb_len + g, sc, ec));
            }
        }
        self.search_current = self.search_current.min(self.search_matches.len().saturating_sub(1));
    }

    /// Scroll so `vrow` sits inside the viewport (only moves when outside).
    pub fn scroll_to_virtual_row(&mut self, vrow: usize) {
        let sb_len = self.scrollback.len();
        let off = self.scroll_offset.min(sb_len);
        let top = sb_len - off;
        let bottom = top + self.rows.saturating_sub(1);
        if (top..=bottom).contains(&vrow) {
            self.scroll_offset = off;
            return;
        }
        self.scroll_offset = if vrow < sb_len { sb_len - vrow } else { 0 };
    }

    /// Set the query, refresh matches, and jump the viewport to the first hit.
    pub fn search_set_query(&mut self, query: String) {
        self.search_query = query;
        self.recompute_search();
        if let Some(&(vrow, _, _)) = self.search_matches.first() {
            self.search_current = 0;
            self.scroll_to_virtual_row(vrow);
        }
    }

    /// Move the current match by `delta` (wrapping) and scroll it into view.
    pub fn search_goto(&mut self, delta: isize) -> Option<(usize, usize, usize)> {
        let n = self.search_matches.len();
        if n == 0 {
            return None;
        }
        let cur = self.search_current.min(n - 1);
        let next = if delta >= 0 {
            (cur + (delta as usize) % n) % n
        } else {
            (cur + n - ((-delta) as usize) % n) % n
        };
        self.search_current = next;
        let m = self.search_matches[next];
        self.scroll_to_virtual_row(m.0);
        Some(m)
    }

    /// Match spans on a virtual row: ((col_start, col_end), is_current).
    pub fn search_spans_at(&self, vrow: usize) -> Vec<((usize, usize), bool)> {
        self.search_matches
            .iter()
            .enumerate()
            .filter(|(_, (r, _, _))| *r == vrow)
            .map(|(i, (_, sc, ec))| ((*sc, *ec), i == self.search_current))
            .collect()
    }

    pub fn search_status(&self) -> String {
        if self.search_query.is_empty() {
            "Type to find".to_string()
        } else if self.search_matches.is_empty() {
            "No results".to_string()
        } else {
            format!("{}/{}", self.search_current + 1, self.search_matches.len())
        }
    }

    pub fn close_search(&mut self) {
        self.search_open = false;
        self.search_query.clear();
        self.search_matches.clear();
        self.search_current = 0;
    }
}

fn is_wide_term_char(ch: char) -> bool {
    let cp = ch as u32;
    (0x1100..=0x115F).contains(&cp)
        || (0x2E80..=0x9FFF).contains(&cp)
        || (0xAC00..=0xD7AF).contains(&cp)
        || (0xF900..=0xFAFF).contains(&cp)
        || (0xFE10..=0xFE6F).contains(&cp)
        || (0xFF01..=0xFF60).contains(&cp)
        || (0xFFE0..=0xFFE6).contains(&cp)
        || (0x20000..=0x2FFFD).contains(&cp)
}

// ---------------------------------------------------------------------------
// ssh-02: paste helpers (pure).
//
// Real terminals send every pasted newline as a carriage return (the same
// byte typed Enter produces) and, when the application enabled bracketed
// paste mode (ESC [ ? 2004 h), mark the whole paste with
// ESC [ 200~ ... ESC [ 201~ so it never triggers readline/vim keybindings
// mid-clip. Multi-line clips may run as a burst of commands, so the UI asks
// first — paste_needs_confirm / paste_confirm_text drive that prompt.
// ---------------------------------------------------------------------------

/// Bytes to send for a paste of `text`: every CR, LF and CRLF becomes a
/// single CR, everything else passes through untouched. When `bracketed`
/// (mode 2004 set) the result is wrapped in the bracketed-paste markers.
pub fn paste_send_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() + 12);
    if bracketed {
        out.extend_from_slice(b"\x1b[200~");
    }
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\r' => {
                out.push(b'\r');
                if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                    i += 1; // CRLF is one newline
                }
            }
            b'\n' => out.push(b'\r'),
            b => out.push(b),
        }
        i += 1;
    }
    if bracketed {
        out.extend_from_slice(b"\x1b[201~");
    }
    out
}

/// Line count the way an editor counts it: a single trailing newline does
/// not add a line. "" -> 0, "ls" -> 1, "ls\n" -> 1, "ls\npwd" -> 2,
/// "ls\n\n" -> 2 (the second line is empty), "\n" -> 1.
pub fn paste_line_count(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let body = normalized.strip_suffix('\n').unwrap_or(&normalized);
    if body.is_empty() {
        1 // the text was a single (possibly empty) line ending in \n
    } else {
        body.split('\n').count()
    }
}

/// A paste that carries more than one line must be confirmed before it
/// reaches the shell: each embedded newline runs like an Enter keypress.
pub fn paste_needs_confirm(text: &str) -> bool {
    paste_line_count(text) > 1
}

/// Up to `max_lines` sanitized lines of `text` for the confirm prompt:
/// tabs become 4 spaces, other control characters are dropped, each line is
/// capped at `max_cols` chars (with an ellipsis), and a tail line says how
/// many lines were left out.
pub fn paste_preview(text: &str, max_lines: usize, max_cols: usize) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let body = normalized.strip_suffix('\n').unwrap_or(&normalized);
    let lines: Vec<&str> = if body.is_empty() {
        vec![""]
    } else {
        body.split('\n').collect()
    };
    let shown = lines.len().min(max_lines.max(1));
    let mut out = String::new();
    for ln in &lines[..shown] {
        let mut s = String::new();
        for ch in ln.chars() {
            if ch == '\t' {
                s.push_str("    ");
            } else if !ch.is_control() {
                s.push(ch);
            }
        }
        let capped: String = s.chars().take(max_cols).collect();
        if capped.chars().count() < s.chars().count() {
            out.push_str(&capped);
            out.push('…');
        } else {
            out.push_str(&capped);
        }
        out.push('\n');
    }
    if lines.len() > shown {
        out.push_str(&format!("\u{2026} {} more lines\n", lines.len() - shown));
    }
    out.trim_end().to_string()
}

/// Body text of the multi-line paste confirmation modal.
pub fn paste_confirm_text(text: &str) -> String {
    let lines = paste_line_count(text);
    let chars = text.chars().count();
    format!(
        "Paste {lines} lines ({chars} chars) into the terminal?\n\n{}\n\nEmbedded newlines run like Enter.   [Y / Enter] Paste   [N / Esc] Cancel",
        paste_preview(text, 6, 72)
    )
}


#[cfg(test)]
mod tests {
    use super::*;

    fn row_cells(s: &str, cols: usize) -> Vec<TermCell> {
        let mut cells: Vec<TermCell> = s
            .chars()
            .map(|ch| {
                let wide = is_wide_term_char(ch);
                let mut v = vec![TermCell { ch, ..TermCell::default() }];
                if wide {
                    v.push(TermCell { ch: '\0', ..TermCell::default() });
                }
                v
            })
            .collect::<Vec<_>>()
            .into_iter()
            .flatten()
            .collect();
        cells.truncate(cols);
        cells.resize(cols, TermCell::default());
        cells
    }

    #[test]
    fn test_search_row_matches_case_insensitive_and_spans() {
        let cells = row_cells("Error: one ERROR two", 32);
        // single row, two case variants, non-overlapping
        let hits = TerminalSession::row_matches(&cells, "error");
        assert_eq!(hits, vec![(0, 5), (11, 16)]);
        // multiple matches on one row + word boundary independent
        let cells2 = row_cells("aaaa", 8);
        assert_eq!(TerminalSession::row_matches(&cells2, "aa"), vec![(0, 2), (2, 4)]);
        // empty query never matches; miss returns none
        assert!(TerminalSession::row_matches(&cells, "").is_empty());
        assert!(TerminalSession::row_matches(&cells, "zzz").is_empty());
    }

    #[test]
    fn test_search_row_matches_wide_chars() {
        // '한' occupies cells 0-1, '글' cells 2-3, then " test" from cell 4.
        let cells = row_cells("한글 test", 12);
        let hits = TerminalSession::row_matches(&cells, "글");
        assert_eq!(hits, vec![(2, 4)], "wide match must cover its continuation cell");
        let hits = TerminalSession::row_matches(&cells, "test");
        assert_eq!(hits, vec![(5, 9)]);
    }

    #[test]
    fn test_terminal_scrollback_search_and_navigation() {
        let mut term = TerminalSession::new(1, "ssh", 20, 4);
        term.write_bytes(b"alpha one\r\nbeta two\r\ngamma hey\r\nEND\r\nmore\r\nlast ONE ok\r\n");
        // 6 output lines, 4-row grid: vrow 0-2 scrollback, vrow 3-6 grid.
        assert_eq!(term.scrollback.len(), 3);
        term.search_open = true;
        term.search_set_query("one".into());
        assert_eq!(term.search_matches.len(), 2);
        assert_eq!(term.search_matches[0].0, 0);
        assert_eq!(term.search_matches[1], (5, 5, 8));
        // first hit pulled into view at the top of the viewport
        assert_eq!(term.scroll_offset, 3);
        assert_eq!(term.search_status(), "1/2");
        // Enter -> next match in the grid: viewport snaps back to live rows.
        let m = term.search_goto(1).unwrap();
        assert_eq!(m.0, 5);
        assert_eq!(term.scroll_offset, 0);
        assert_eq!(term.search_status(), "2/2");
        let vis2 = term.visible_row(2).unwrap().iter().map(|c| c.ch).collect::<String>();
        assert!(vis2.starts_with("last ONE ok"));
        // wrapping both directions
        term.search_goto(1);
        assert_eq!(term.search_current, 0);
        term.search_goto(-1);
        assert_eq!(term.search_current, 1);
        // spans carry the current-match flag for rendering
        let spans = term.search_spans_at(5);
        assert_eq!(spans, vec![((5, 8), true)]);
        assert_eq!(term.search_spans_at(0), vec![((6, 9), false)]);
    }

    #[test]
    fn test_terminal_search_status_and_close() {
        let mut term = TerminalSession::new(2, "s", 20, 4);
        term.write_bytes(b"hello world\r\n");
        term.search_open = true;
        assert_eq!(term.search_status(), "Type to find");
        term.search_set_query("world".into());
        assert_eq!(term.search_status(), "1/1");
        term.search_set_query("nope".into());
        assert_eq!(term.search_status(), "No results");
        assert!(term.search_goto(1).is_none());
        assert!(term.search_goto(-1).is_none());
        // backspace-to-empty clears matches; close resets everything
        term.search_set_query(String::new());
        assert!(term.search_matches.is_empty());
        term.search_open = true;
        term.search_set_query("hello".into());
        term.close_search();
        assert!(!term.search_open);
        assert!(term.search_query.is_empty() && term.search_matches.is_empty());
    }

    #[test]
    fn test_terminal_search_scroll_only_when_outside_view() {
        let mut term = TerminalSession::new(3, "s", 20, 4);
        term.write_bytes(b"l1\r\nl2\r\nl3\r\nl4\r\nl5\r\nl6\r\nl7\r\nl8\r\nl9\r\n");
        // 9 lines, rows=4 -> scrollback 6; vrows 0..9
        assert_eq!(term.scrollback.len(), 6);
        term.search_open = true;
        term.search_set_query("l".into());
        assert_eq!(term.search_matches.len(), 9);
        // match at vrow 0 forces a scroll up
        assert_eq!(term.scroll_offset, 6);
        // jumping to a match already inside the viewport must not move it
        let before = term.scroll_offset;
        term.search_goto(1); // vrow 1 -> vis 1, still visible
        assert_eq!(term.scroll_offset, before);
        let vis1 = term.visible_row(1).unwrap().iter().map(|c| c.ch).collect::<String>();
        assert!(vis1.starts_with('l'));
        // grid matches land with offset 0 and stay visible at the bottom
        term.search_goto(6);
        assert_eq!(term.search_matches[term.search_current].0, 7);
        assert_eq!(term.scroll_offset, 0);
        // visible_vrow maps rendered rows into match space
        assert_eq!(term.visible_vrow(0), 6);
    }

    #[test]
    fn test_vt100_ansi_parsing_colors_and_alt_screen() {
        let mut term = TerminalSession::new(1, "ssh:prod", 40, 10);
        term.write_bytes(b"\x1b[32mOK\x1b[0m\r\nNext");
        assert_eq!(term.grid[0][0].ch, 'O');
        assert_eq!(term.grid[0][0].fg, TextColor::rgb(63, 185, 80));
        assert_eq!(term.grid[1][0].ch, 'N');
        assert_eq!((term.cursor_row, term.cursor_col), (1, 4));

        // OSC title
        term.write_bytes(b"\x1b]0;user@host:~\x07");
        assert_eq!(term.title, "user@host:~");

        // Alt screen switch preserves primary grid
        term.write_bytes(b"\x1b[?1049hALT");
        assert_eq!(term.grid[0][0].ch, 'A');
        term.write_bytes(b"\x1b[?1049l");
        assert_eq!(term.grid[0][0].ch, 'O');
    }

    #[test]
    fn test_terminal_scrollback_and_resize() {
        let mut term = TerminalSession::new(1, "perf", 100, 30);
        let mut payload = Vec::with_capacity(256 * 1024);
        for i in 0..5000 {
            use std::fmt::Write;
            let mut line = String::new();
            let _ = write!(
                &mut line,
                "\x1b[32mline {:05}\x1b[0m \x1b[38;2;120;180;255mbenchmark\x1b[0m\r\n",
                i
            );
            payload.extend_from_slice(line.as_bytes());
        }
        term.write_bytes(&payload);
        assert_eq!(term.scrollback.len(), 2000);
        term.resize(120, 40);
        assert_eq!(term.cols, 120);
        assert_eq!(term.rows, 40);
    }

    #[test]
    #[ignore = "release perf benchmark: run with `cargo test --release -- --ignored --nocapture`"]
    fn perf_terminal_vt100_throughput_linearity() {
        let make_payload = |lines: usize| {
            let mut payload = Vec::with_capacity(lines * 56);
            for i in 0..lines {
                use std::fmt::Write;
                let mut line = String::new();
                let _ = write!(
                    &mut line,
                    "\x1b[32mline {:05}\x1b[0m \x1b[38;2;120;180;255mbenchmark\x1b[0m\r\n",
                    i
                );
                payload.extend_from_slice(line.as_bytes());
            }
            payload
        };

        let p500 = make_payload(500);
        let p5000 = make_payload(5000);

        let mut t1 = TerminalSession::new(1, "p500", 100, 30);
        let s1 = std::time::Instant::now();
        t1.write_bytes(&p500);
        let e500 = s1.elapsed();

        let mut t2 = TerminalSession::new(2, "p5000", 100, 30);
        let s2 = std::time::Instant::now();
        t2.write_bytes(&p5000);
        let e5000 = s2.elapsed();

        eprintln!("perf_terminal_vt100_throughput_linearity: 500={e500:?}, 5000={e5000:?}");
        if !e500.is_zero() {
            assert!(
                e5000.as_secs_f64() <= e500.as_secs_f64() * 25.0,
                "5000-line VT100 should scale linearly vs 500: 500={e500:?}, 5000={e5000:?}"
            );
        }
    }

    #[test]
    fn test_terminal_wide_cjk_and_csi_erase() {
        let mut term = TerminalSession::new(1, "cjk", 20, 5);
        term.write_bytes("가나ab".as_bytes());
        assert_eq!(term.cursor_col, 6);
        assert_eq!(term.grid[0][0].ch, '가');
        assert_eq!(term.grid[0][1].ch, '\0');
        assert_eq!(term.grid[0][2].ch, '나');
        assert_eq!(term.grid[0][4].ch, 'a');
        term.write_bytes(b"\x1b[1;3H\x1b[K");
        assert_eq!(term.grid[0][0].ch, '가');
        assert_eq!(term.grid[0][2].ch, ' ');
    }

    #[test]
    fn test_terminal_selection_extract_text() {
        let mut term = TerminalSession::new(1, "sel", 20, 4);
        term.write_bytes(b"hello world\r\nsecond line");
        term.sel_anchor = Some((0, 6));
        term.sel_cursor = Some((1, 5));
        assert_eq!(term.selected_text(), "world\nsecond");
        term.clear_selection();
        assert_eq!(term.selected_text(), "");
    }

    #[test]
    fn test_terminal_csi_ich_dch_ech() {
        let mut term = TerminalSession::new(1, "csi", 10, 3);
        term.write_bytes(b"abcdef");
        term.write_bytes(b"\x1b[1;3H\x1b[2@XY");
        let r0: String = term.grid[0].iter().take(8).map(|c| c.ch).collect();
        assert_eq!(r0, "abXYcdef");
        term.write_bytes(b"\x1b[1;3H\x1b[2P");
        let r0b: String = term.grid[0].iter().take(6).map(|c| c.ch).collect();
        assert_eq!(r0b, "abcdef");
        term.write_bytes(b"\x1b[1;2H\x1b[3X");
        let r0c: String = term.grid[0].iter().take(6).map(|c| c.ch).collect();
        assert_eq!(r0c, "a   ef");
        term.write_bytes(b"\x1b[1;5H\x1b[1E#");
        assert_eq!(term.grid[1][0].ch, '#');
        term.write_bytes(b"\x1b[1F$");
        assert_eq!(term.grid[0][0].ch, '$');
    }

    #[test]
    fn test_terminal_select_word_and_line() {
        let mut term = TerminalSession::new(1, "t", 40, 5);
        term.write_bytes(b"ssh smlee@192.168.45.62 ok\r\n");
        assert!(term.select_word_at(0, 8));
        assert_eq!(term.selected_text(), "smlee@192.168.45.62");
        assert!(term.select_line_at(0));
        assert_eq!(term.selected_text(), "ssh smlee@192.168.45.62 ok");
    }

    #[test]
    fn test_terminal_osc_title_and_lock() {
        let mut term = TerminalSession::new(1, "ssh:prod", 40, 5);
        // OSC 8 hyperlink must NOT overwrite tab title
        term.write_bytes(b"\x1b]8;;https://example.com\x07link\x1b]8;;\x07");
        assert_eq!(term.title, "ssh:prod");
        // OSC 0 / OSC 2 updates unlocked tab title
        term.write_bytes(b"\x1b]0;smlee@prod: ~\x07");
        assert_eq!(term.title, "smlee@prod: ~");
        // Manual rename locks title against further OSC 0/2 overrides
        term.title = "My Prod".into();
        term.title_locked = true;
        term.write_bytes(b"\x1b]2;ignored-title\x07");
        assert_eq!(term.title, "My Prod");
    }

    #[test]
    fn test_terminal_scrollback_navigation() {
        let mut term = TerminalSession::new(1, "sb", 20, 4);
        for i in 0..10 {
            term.write_bytes(format!("line {i}\r\n").as_bytes());
        }
        assert!(!term.scrollback.is_empty());
        let max_sb = term.scrollback.len();
        term.scroll_offset = max_sb;
        let top_row: String = term.visible_row(0).unwrap().iter().take(6).map(|c| c.ch).collect();
        assert_eq!(top_row, "line 0");
        term.scroll_offset = 0;
        let bot_row: String = term.visible_row(2).unwrap().iter().take(6).map(|c| c.ch).collect();
        assert_eq!(bot_row, "line 9");
    }

    #[test]
    fn test_terminal_csi_scroll_su_sd_and_region_guards() {
        let mut term = TerminalSession::new(1, "su_sd", 10, 4);
        term.write_bytes(b"r0\r\nr1\r\nr2\r\nr3");
        // CSI 1 S (Scroll Up 1)
        term.write_bytes(b"\x1b[1S");
        assert_eq!(term.grid[0][0].ch, 'r');
        assert_eq!(term.grid[0][1].ch, '1');
        // CSI 1 T (Scroll Down 1)
        term.write_bytes(b"\x1b[1T");
        assert_eq!(term.grid[0][0].ch, ' ');
        assert_eq!(term.grid[1][1].ch, '1');
        // Out-of-region CSI L/M must not panic
        term.write_bytes(b"\x1b[2;3r\x1b[1;1H\x1b[2L\x1b[2M");
        assert_eq!(term.grid.len(), 4);
    }

    #[test]
    fn test_terminal_cursor_save_restore() {
        let mut term = TerminalSession::new(1, "decsc", 20, 10);
        term.write_bytes(b"\x1b[4;7H\x1b7\x1b[1;1H\x1b8X");
        assert_eq!(term.grid[3][6].ch, 'X');
        term.write_bytes(b"\x1b[6;9H\x1b[s\x1b[2;2H\x1b[uY");
        assert_eq!(term.grid[5][8].ch, 'Y');
    }

    #[test]
    fn test_terminal_resize_while_in_alt_screen() {
        let mut term = TerminalSession::new(1, "alt_rsz", 40, 10);
        term.write_bytes(b"shell\r\n\x1b[?1049h");
        term.resize(60, 15);
        term.write_bytes(b"\x1b[?1049l");
        assert_eq!(term.grid.len(), 15);
        assert_eq!(term.grid[0].len(), 60);
    }

    #[test]
    fn test_scrollback_eviction_and_subregion_scroll_reuse() {
        let mut term = TerminalSession::new(1, "evict", 20, 4);
        // Push past MAX_SCROLLBACK (2000) to exercise evicted-row recycling
        for i in 0..2010 {
            let line = format!("row-{i:04}\r\n");
            term.write_bytes(line.as_bytes());
        }
        assert_eq!(term.scrollback.len(), MAX_SCROLLBACK);
        let oldest: String = term.scrollback.front().unwrap().iter().take(8).map(|c| c.ch).collect();
        assert_eq!(oldest, "row-0007");

        // Subregion scroll (rows 2..=3, top != 0) must not push to scrollback
        let sb_before = term.scrollback.len();
        term.write_bytes(b"\x1b[2;3r\x1b[3;1HsubA\r\nsubB\r\n");
        assert_eq!(term.scrollback.len(), sb_before);

        // Single-buffer selected_text multi-line trim
        term.sel_anchor = Some((0, 0));
        term.sel_cursor = Some((1, 5));
        let sel = term.selected_text();
        assert!(sel.contains('\n'));
    }

    #[test]
    fn test_ris_reset_and_shrink_resize_scrollback() {
        let mut term = TerminalSession::new(2, "ris", 20, 8);
        term.write_bytes(b"line1\r\nline2\r\nline3\r\nline4\r\nline5");
        term.resize(20, 4);
        assert!(term.scrollback.len() >= 2);
        term.write_bytes(b"\x1bc");
        assert_eq!(term.cursor_row, 0);
        assert_eq!(term.cursor_col, 0);
        assert!(term.grid.iter().all(|r| r.iter().all(|c| c.ch == ' ')));
    }

    // ---- ssh-02: paste helpers -------------------------------------------

    #[test]
    fn test_paste_send_bytes_normalizes_all_newlines_to_cr() {
        // CRLF collapses to one CR, lone LF and lone CR become CR, the rest
        // of the stream (incl. UTF-8) passes through byte-identical.
        assert_eq!(
            paste_send_bytes("a\r\nb\nc\rd", false),
            b"a\rb\rc\rd".to_vec()
        );
        assert_eq!(paste_send_bytes("ls -la\n", false), b"ls -la\r".to_vec());
        assert_eq!(paste_send_bytes("한글\nok", false), "한글\rok".as_bytes().to_vec());
        assert_eq!(paste_send_bytes("", false), Vec::<u8>::new());
        // No markers when the app never requested bracketed paste.
        assert!(!paste_send_bytes("x\ny", false).starts_with(b"\x1b["));
    }

    #[test]
    fn test_paste_send_bytes_bracketed_wrap() {
        assert_eq!(
            paste_send_bytes("echo hi\n", true),
            b"\x1b[200~echo hi\r\x1b[201~".to_vec()
        );
        // Multiline clips are wrapped as ONE paste, newlines already CR'd.
        assert_eq!(
            paste_send_bytes("a\r\nb", true),
            b"\x1b[200~a\rb\x1b[201~".to_vec()
        );
    }

    #[test]
    fn test_bracketed_paste_mode_tracks_parser() {
        let mut term = TerminalSession::new(9, "bp", 20, 8);
        assert!(!term.bracketed_paste);
        term.write_bytes(b"\x1b[?2004h");
        assert!(term.bracketed_paste);
        // Other private modes never disturb it.
        term.write_bytes(b"\x1b[?25l\x1b[?1049h");
        assert!(term.bracketed_paste);
        term.write_bytes(b"\x1b[?2004l");
        assert!(!term.bracketed_paste);
        // And the mode survives an alt-screen enter/exit cycle.
        term.write_bytes(b"\x1b[?2004h\x1b[?1049h\x1b[?1049l");
        assert!(term.bracketed_paste);
    }

    #[test]
    fn test_paste_line_count_and_confirm_rule() {
        assert_eq!(paste_line_count(""), 0);
        assert_eq!(paste_line_count("ls"), 1);
        assert_eq!(paste_line_count("ls\n"), 1); // trailing NL is not a line
        assert_eq!(paste_line_count("ls\r\n"), 1);
        assert_eq!(paste_line_count("\n"), 1);
        assert_eq!(paste_line_count("ls\npwd"), 2);
        assert_eq!(paste_line_count("a\r\nb\r\nc"), 3);
        assert_eq!(paste_line_count("a\n\n"), 2); // second line is empty
        // PuTTY-style instant paste: one command stays unconfirmed even
        // with its trailing newline; anything multi-line must be asked.
        assert!(!paste_needs_confirm("ls -la"));
        assert!(!paste_needs_confirm("ls -la\n"));
        assert!(!paste_needs_confirm("ls -la\r\n"));
        assert!(!paste_needs_confirm("\n")); // a lone newline is still one line
        assert!(paste_needs_confirm("ls\npwd\n"));
        assert!(paste_needs_confirm("make\r\nmake install\n"));
        assert!(!paste_needs_confirm(""));
    }

    #[test]
    fn test_paste_preview_sanitizes_and_caps() {
        let text = "first\tline\r\nsecond\r\nthird\r\nfourth\r\nfifth\r\nsixth\r\nseventh";
        let p = paste_preview(text, 3, 72);
        let lines: Vec<&str> = p.split('\n').collect();
        assert_eq!(lines[0], "first    line"); // tab -> 4 spaces
        assert_eq!(lines[1], "second");
        assert_eq!(lines[2], "third");
        assert_eq!(lines[3], "\u{2026} 4 more lines"); // 7 lines, 3 shown
        // Per-line cap with ellipsis; control chars (other than tab) dropped.
        let long = "x".repeat(100);
        let p2 = paste_preview(&long, 6, 8);
        assert_eq!(p2, "xxxxxxxx\u{2026}");
        let p3 = paste_preview("a\u{7}b\tc", 6, 72);
        assert_eq!(p3, "ab    c");
    }

    #[test]
    fn test_paste_confirm_text_counts_and_hint() {
        let t = paste_confirm_text("one\ntwo\nthree\n");
        assert!(t.starts_with("Paste 3 lines (14 chars) into the terminal?"));
        assert!(t.contains("one"));
        assert!(t.contains("three"));
        assert!(t.contains("[Y / Enter] Paste"));
        assert!(t.contains("[N / Esc] Cancel"));
    }
}
