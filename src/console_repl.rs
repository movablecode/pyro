//! Built-in interactive Console REPL tab (line editor, history, command parser,
//! ANSI renderer) built on top of the existing `TerminalSession` workarea tab.
//!
//! No new UI widgets are introduced: output flows through
//! `TerminalSession::write_bytes` (full ANSI color, scrollback, cursor), and
//! keyboard input arrives as raw bytes through the same terminal input path
//! used by `ssh_terminal.moon`.

pub const HISTORY_CAP: usize = 200;
pub const PROMPT: &str = "pyro> ";
pub const DEFAULT_COLS: usize = 100;
pub const DEFAULT_ROWS: usize = 30;
pub const TAB_TITLE: &str = "Console REPL";

/// Parsed command from a submitted REPL line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplCommand {
    Help,
    Clear,
    History,
    PaletteCmd(String),
    Lua(String),
}

/// Actions emitted when raw terminal bytes are fed into [`ConsoleRepl`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplAction {
    /// Raw ANSI bytes to write directly to the `TerminalSession`.
    Output(Vec<u8>),
    /// Clear the screen and redraw the prompt.
    ClearScreen,
    /// Re-render the current input line and cursor position.
    RedrawLine,
    /// Execute a submitted command (Lua or meta/palette command).
    Submit(ReplCommand),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EscState {
    Normal,
    Esc,
    Csi,
    Ss3,
}

/// Classify a trimmed REPL line into a built-in meta command, a Pyro palette
/// command, or a Lua chunk to evaluate in the main VM.
pub fn parse_repl_input(raw: &str) -> Option<ReplCommand> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix(':') {
        let rest = rest.trim();
        if rest.is_empty() {
            return Some(ReplCommand::Help);
        }
        let mut parts = rest.split_whitespace();
        let head = parts.next().unwrap_or("");
        match head {
            "help" | "h" | "?" => return Some(ReplCommand::Help),
            "clear" | "cls" => return Some(ReplCommand::Clear),
            "history" | "hist" => return Some(ReplCommand::History),
            "cmd" => {
                let id = parts.collect::<Vec<_>>().join(" ");
                if id.is_empty() {
                    return Some(ReplCommand::Help);
                }
                return Some(ReplCommand::PaletteCmd(id));
            }
            other => {
                // Allow shorthand `:<palette_id>` (e.g. `:debug_output:open`).
                return Some(ReplCommand::PaletteCmd(other.to_string()));
            }
        }
    }
    Some(ReplCommand::Lua(trimmed.to_string()))
}

pub fn banner_bytes() -> Vec<u8> {
    b"\x1b[1;36mPyro Console REPL\x1b[0m \x1b[90m(type :help for commands, Lua expressions evaluated in main VM)\x1b[0m\r\n"
        .to_vec()
}

pub fn format_help_bytes() -> Vec<u8> {
    let text = concat!(
        "\x1b[1;36mMeta commands:\x1b[0m\r\n",
        "  \x1b[33m:help\x1b[0m, \x1b[33m:h\x1b[0m          Show this help\r\n",
        "  \x1b[33m:clear\x1b[0m              Clear scrollback\r\n",
        "  \x1b[33m:history\x1b[0m            Show command history\r\n",
        "  \x1b[33m:cmd <id>\x1b[0m           Execute a Pyro palette/plugin command (e.g. :cmd debug_output:open)\r\n",
        "  \x1b[33m:<id>\x1b[0m               Shorthand for :cmd <id>\r\n",
        "\x1b[1;36mLua:\x1b[0m\r\n",
        "  Any other line is evaluated via pcall in the main Pyro Lua VM.\r\n",
        "  Expressions (e.g. \x1b[32m1 + 2\x1b[0m, \x1b[32mpyro.debug_output.open()\x1b[0m) print their return value.\r\n",
        "  Captured print(...) output is echoed inline.\r\n",
        "\x1b[1;36mKeys:\x1b[0m\r\n",
        "  Left/Right, Home/End, Ctrl+A/E, Backspace/Delete, Ctrl+U (kill line), Ctrl+L (clear), Ctrl+C (cancel), Up/Down (history)\r\n",
    );
    text.as_bytes().to_vec()
}

pub fn format_result_bytes(result: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for line in result.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        out.extend_from_slice(b"\x1b[32m");
        out.extend_from_slice(line.as_bytes());
        out.extend_from_slice(b"\x1b[0m\r\n");
    }
    out
}

pub fn format_stdout_bytes(text: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        out.extend_from_slice(line.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    out
}

pub fn format_error_bytes(err: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for line in err.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        out.extend_from_slice(b"\x1b[1;31merror: ");
        out.extend_from_slice(line.as_bytes());
        out.extend_from_slice(b"\x1b[0m\r\n");
    }
    out
}

pub fn format_history_bytes(history: &[String]) -> Vec<u8> {
    if history.is_empty() {
        return b"\x1b[90m(history empty)\x1b[0m\r\n".to_vec();
    }
    let mut out = Vec::new();
    for (i, line) in history.iter().enumerate() {
        let s = format!("\x1b[90m{:>4}\x1b[0m  {}\r\n", i + 1, line);
        out.extend_from_slice(s.as_bytes());
    }
    out
}

/// Pure-state Console REPL session attached to a `TerminalSession` tab ID.
pub struct ConsoleRepl {
    buf: Vec<char>,
    cursor: usize,
    history: Vec<String>,
    history_idx: Option<usize>,
    history_draft: String,
    esc_state: EscState,
    csi_params: Vec<u8>,
    utf8_pending: Vec<u8>,
}

impl Default for ConsoleRepl {
    fn default() -> Self {
        Self::new()
    }
}

impl ConsoleRepl {
    pub fn new() -> Self {
        Self {
            buf: Vec::new(),
            cursor: 0,
            history: Vec::new(),
            history_idx: None,
            history_draft: String::new(),
            esc_state: EscState::Normal,
            csi_params: Vec::new(),
            utf8_pending: Vec::new(),
        }
    }

    pub fn line(&self) -> String {
        self.buf.iter().collect()
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn history(&self) -> &[String] {
        &self.history
    }

    /// Render the current prompt + input buffer + cursor position using ANSI escapes.
    pub fn render_prompt_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.buf.len() + 32);
        out.extend_from_slice(b"\r\x1b[2K\x1b[1;36m");
        out.extend_from_slice(PROMPT.as_bytes());
        out.extend_from_slice(b"\x1b[0m");
        let line = self.line();
        out.extend_from_slice(line.as_bytes());
        let tail = self.buf.len().saturating_sub(self.cursor);
        if tail > 0 {
            out.extend_from_slice(format!("\x1b[{tail}D").as_bytes());
        }
        out
    }

    pub fn push_history(&mut self, entry: &str) {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            return;
        }
        if self.history.last().map(String::as_str) == Some(trimmed) {
            return;
        }
        self.history.push(trimmed.to_string());
        if self.history.len() > HISTORY_CAP {
            let excess = self.history.len() - HISTORY_CAP;
            self.history.drain(0..excess);
        }
    }

    fn set_line(&mut self, s: &str) {
        self.buf = s.chars().collect();
        self.cursor = self.buf.len();
    }

    fn history_up(&mut self) -> bool {
        if self.history.is_empty() {
            return false;
        }
        match self.history_idx {
            None => {
                self.history_draft = self.line();
                let idx = self.history.len() - 1;
                self.history_idx = Some(idx);
                let s = self.history[idx].clone();
                self.set_line(&s);
                true
            }
            Some(0) => false,
            Some(idx) => {
                let next = idx - 1;
                self.history_idx = Some(next);
                let s = self.history[next].clone();
                self.set_line(&s);
                true
            }
        }
    }

    fn history_down(&mut self) -> bool {
        match self.history_idx {
            None => false,
            Some(idx) => {
                if idx + 1 >= self.history.len() {
                    self.history_idx = None;
                    let draft = std::mem::take(&mut self.history_draft);
                    self.set_line(&draft);
                } else {
                    let next = idx + 1;
                    self.history_idx = Some(next);
                    let s = self.history[next].clone();
                    self.set_line(&s);
                }
                true
            }
        }
    }

    /// Feed raw terminal input bytes (from keyboard or paste) into the line editor.
    pub fn feed_bytes(&mut self, data: &[u8]) -> Vec<ReplAction> {
        let mut actions = Vec::new();
        let mut dirty = false;

        for &b in data {
            match self.esc_state {
                EscState::Normal => {
                    if !self.utf8_pending.is_empty() {
                        self.utf8_pending.push(b);
                        match std::str::from_utf8(&self.utf8_pending) {
                            Ok(s) => {
                                for ch in s.chars() {
                                    self.buf.insert(self.cursor, ch);
                                    self.cursor += 1;
                                    dirty = true;
                                }
                                self.utf8_pending.clear();
                            }
                            Err(e) if e.error_len().is_some() => {
                                self.utf8_pending.clear();
                            }
                            Err(_) => {}
                        }
                        continue;
                    }

                    match b {
                        0x1b => {
                            self.esc_state = EscState::Esc;
                            self.csi_params.clear();
                        }
                        b'\r' | b'\n' => {
                            if dirty {
                                actions.push(ReplAction::RedrawLine);
                                dirty = false;
                            }
                            let submitted = self.line();
                            self.buf.clear();
                            self.cursor = 0;
                            self.history_idx = None;
                            self.history_draft.clear();
                            actions.push(ReplAction::Output(b"\r\n".to_vec()));
                            if let Some(cmd) = parse_repl_input(&submitted) {
                                self.push_history(&submitted);
                                actions.push(ReplAction::Submit(cmd));
                            } else {
                                actions.push(ReplAction::RedrawLine);
                            }
                        }
                        0x7f | 0x08 => {
                            // Backspace
                            if self.cursor > 0 {
                                self.cursor -= 1;
                                self.buf.remove(self.cursor);
                                dirty = true;
                            }
                        }
                        0x01 => {
                            // Ctrl+A (Home)
                            if self.cursor != 0 {
                                self.cursor = 0;
                                dirty = true;
                            }
                        }
                        0x05 => {
                            // Ctrl+E (End)
                            if self.cursor != self.buf.len() {
                                self.cursor = self.buf.len();
                                dirty = true;
                            }
                        }
                        0x15 => {
                            // Ctrl+U (kill line before cursor)
                            if self.cursor > 0 {
                                self.buf.drain(0..self.cursor);
                                self.cursor = 0;
                                dirty = true;
                            }
                        }
                        0x0c => {
                            // Ctrl+L (clear screen)
                            dirty = false;
                            actions.push(ReplAction::ClearScreen);
                        }
                        0x03 => {
                            // Ctrl+C (cancel current line)
                            self.buf.clear();
                            self.cursor = 0;
                            self.history_idx = None;
                            self.history_draft.clear();
                            dirty = false;
                            actions.push(ReplAction::Output(b"^C\r\n".to_vec()));
                            actions.push(ReplAction::RedrawLine);
                        }
                        0x20..=0x7e => {
                            self.buf.insert(self.cursor, b as char);
                            self.cursor += 1;
                            dirty = true;
                        }
                        0x80..=0xff => {
                            self.utf8_pending.push(b);
                        }
                        _ => {}
                    }
                }
                EscState::Esc => match b {
                    b'[' => {
                        self.esc_state = EscState::Csi;
                        self.csi_params.clear();
                    }
                    b'O' => {
                        self.esc_state = EscState::Ss3;
                    }
                    _ => {
                        self.esc_state = EscState::Normal;
                    }
                },
                EscState::Ss3 => {
                    match b {
                        b'H' => {
                            self.cursor = 0;
                            dirty = true;
                        }
                        b'F' => {
                            self.cursor = self.buf.len();
                            dirty = true;
                        }
                        _ => {}
                    }
                    self.esc_state = EscState::Normal;
                }
                EscState::Csi => {
                    if (0x40..=0x7e).contains(&b) {
                        match b {
                            b'A' => {
                                if self.history_up() {
                                    dirty = true;
                                }
                            }
                            b'B' => {
                                if self.history_down() {
                                    dirty = true;
                                }
                            }
                            b'C' => {
                                if self.cursor < self.buf.len() {
                                    self.cursor += 1;
                                    dirty = true;
                                }
                            }
                            b'D' => {
                                if self.cursor > 0 {
                                    self.cursor -= 1;
                                    dirty = true;
                                }
                            }
                            b'H' => {
                                self.cursor = 0;
                                dirty = true;
                            }
                            b'F' => {
                                self.cursor = self.buf.len();
                                dirty = true;
                            }
                            b'~' => match self.csi_params.as_slice() {
                                b"3" => {
                                    // Delete
                                    if self.cursor < self.buf.len() {
                                        self.buf.remove(self.cursor);
                                        dirty = true;
                                    }
                                }
                                b"1" | b"7" => {
                                    self.cursor = 0;
                                    dirty = true;
                                }
                                b"4" | b"8" => {
                                    self.cursor = self.buf.len();
                                    dirty = true;
                                }
                                _ => {}
                            },
                            _ => {}
                        }
                        self.esc_state = EscState::Normal;
                        self.csi_params.clear();
                    } else if self.csi_params.len() < 16 {
                        self.csi_params.push(b);
                    }
                }
            }
        }

        if dirty {
            actions.push(ReplAction::RedrawLine);
        }
        actions
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_meta_palette_and_lua() {
        assert_eq!(parse_repl_input("   "), None);
        assert_eq!(parse_repl_input(":help"), Some(ReplCommand::Help));
        assert_eq!(parse_repl_input(":h"), Some(ReplCommand::Help));
        assert_eq!(parse_repl_input(":clear"), Some(ReplCommand::Clear));
        assert_eq!(parse_repl_input(":history"), Some(ReplCommand::History));
        assert_eq!(
            parse_repl_input(":cmd debug_output:open"),
            Some(ReplCommand::PaletteCmd("debug_output:open".into()))
        );
        assert_eq!(
            parse_repl_input(":debug_output:open"),
            Some(ReplCommand::PaletteCmd("debug_output:open".into()))
        );
        assert_eq!(
            parse_repl_input("1 + 2"),
            Some(ReplCommand::Lua("1 + 2".into()))
        );
    }

    #[test]
    fn line_editing_cursor_and_submit() {
        let mut r = ConsoleRepl::new();
        let _ = r.feed_bytes(b"1 + 3");
        assert_eq!(r.line(), "1 + 3");
        assert_eq!(r.cursor(), 5);

        // Left, Backspace, '2'
        let _ = r.feed_bytes(b"\x1b[D");
        assert_eq!(r.cursor(), 4);
        let _ = r.feed_bytes(b"\x1b[C\x7f2");
        assert_eq!(r.line(), "1 + 2");

        // Home, End, Delete
        let _ = r.feed_bytes(b"\x1b[H\x1b[3~");
        assert_eq!(r.line(), " + 2");
        let _ = r.feed_bytes(b"1\x1b[F");
        assert_eq!(r.line(), "1 + 2");
        assert_eq!(r.cursor(), 5);

        let acts = r.feed_bytes(b"\r");
        assert!(acts.contains(&ReplAction::Submit(ReplCommand::Lua("1 + 2".into()))));
        assert_eq!(r.line(), "");
        assert_eq!(r.history(), &["1 + 2".to_string()]);
    }

    #[test]
    fn history_navigation_dedup_and_cap() {
        let mut r = ConsoleRepl::new();
        let _ = r.feed_bytes(b"a\r");
        let _ = r.feed_bytes(b"a\r"); // dedup consecutive
        let _ = r.feed_bytes(b"b\r");
        assert_eq!(r.history(), &["a".to_string(), "b".to_string()]);

        let _ = r.feed_bytes(b"draft");
        let _ = r.feed_bytes(b"\x1b[A");
        assert_eq!(r.line(), "b");
        let _ = r.feed_bytes(b"\x1b[A");
        assert_eq!(r.line(), "a");
        let _ = r.feed_bytes(b"\x1b[B");
        assert_eq!(r.line(), "b");
        let _ = r.feed_bytes(b"\x1b[B");
        assert_eq!(r.line(), "draft");

        for i in 0..250 {
            r.push_history(&format!("cmd_{i}"));
        }
        assert_eq!(r.history().len(), HISTORY_CAP);
        assert_eq!(r.history().last().unwrap(), "cmd_249");
    }

    #[test]
    fn ctrl_shortcuts_and_utf8() {
        let mut r = ConsoleRepl::new();
        let _ = r.feed_bytes("안녕".as_bytes());
        assert_eq!(r.line(), "안녕");
        assert_eq!(r.cursor(), 2);

        let acts = r.feed_bytes(b"\x0c");
        assert_eq!(acts, vec![ReplAction::ClearScreen]);

        let _ = r.feed_bytes(b"\x01\x15"); // Home + kill
        assert_eq!(r.line(), "안녕");
        let _ = r.feed_bytes(b"\x05\x15"); // End + kill
        assert_eq!(r.line(), "");

        let _ = r.feed_bytes(b"oops");
        let acts = r.feed_bytes(b"\x03");
        assert!(acts.contains(&ReplAction::Output(b"^C\r\n".to_vec())));
        assert_eq!(r.line(), "");
    }
}
