//! m2-01a: key-input test harness core.
//!
//! A winit-independent way to feed synthetic key events into the editor's
//! real logic. `SynKey` is a pure key model; `chord()`/`parse_chord()` use
//! the exact same chord spelling as `main::format_key_chord`, so commands
//! resolve through the very same keybindings map the app uses
//! (`config::default_keybindings_map()` or a merged one).
//! `EditorHarness` then routes the event exactly like the app's key handler:
//! keybinding hit -> `apply_editor_command` (same `Buffer` methods as
//! `PyroApp::execute_command`), no binding -> plain editing behaviour
//! (same `Buffer` calls as the app's fallback: `insert_typing_str` for
//! typed characters, `insert_newline`/`backspace`/`move_*` for plain named
//! keys).
//!
//! Later sub-items extend this entry point to plugin TUIs (m2-01b) and
//! Popup TUI flows (m2-01c).

use std::collections::HashMap;

use ropey::Rope;

use crate::editor::buffer::Buffer;

/// Named keys that can appear in a key chord or a plain key press,
/// spelled exactly like `format_key_chord` emits them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SynNamed {
    Space,
    Tab,
    Home,
    End,
    PageUp,
    PageDown,
    Enter,
    Escape,
    Backspace,
    Delete,
    Up,
    Down,
    Left,
    Right,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
}

impl SynNamed {
    pub fn spelling(self) -> &'static str {
        match self {
            SynNamed::Space => "space",
            SynNamed::Tab => "tab",
            SynNamed::Home => "home",
            SynNamed::End => "end",
            SynNamed::PageUp => "pageup",
            SynNamed::PageDown => "pagedown",
            SynNamed::Enter => "enter",
            SynNamed::Escape => "escape",
            SynNamed::Backspace => "backspace",
            SynNamed::Delete => "delete",
            SynNamed::Up => "up",
            SynNamed::Down => "down",
            SynNamed::Left => "left",
            SynNamed::Right => "right",
            SynNamed::F1 => "f1",
            SynNamed::F2 => "f2",
            SynNamed::F3 => "f3",
            SynNamed::F4 => "f4",
            SynNamed::F5 => "f5",
            SynNamed::F6 => "f6",
            SynNamed::F7 => "f7",
            SynNamed::F8 => "f8",
            SynNamed::F9 => "f9",
            SynNamed::F10 => "f10",
            SynNamed::F11 => "f11",
            SynNamed::F12 => "f12",
        }
    }

    fn from_spelling(s: &str) -> Option<Self> {
        Some(match s {
            "space" => SynNamed::Space,
            "tab" => SynNamed::Tab,
            "home" => SynNamed::Home,
            "end" => SynNamed::End,
            "pageup" => SynNamed::PageUp,
            "pagedown" => SynNamed::PageDown,
            "enter" => SynNamed::Enter,
            "escape" => SynNamed::Escape,
            "backspace" => SynNamed::Backspace,
            "delete" => SynNamed::Delete,
            "up" => SynNamed::Up,
            "down" => SynNamed::Down,
            "left" => SynNamed::Left,
            "right" => SynNamed::Right,
            "f1" => SynNamed::F1,
            "f2" => SynNamed::F2,
            "f3" => SynNamed::F3,
            "f4" => SynNamed::F4,
            "f5" => SynNamed::F5,
            "f6" => SynNamed::F6,
            "f7" => SynNamed::F7,
            "f8" => SynNamed::F8,
            "f9" => SynNamed::F9,
            "f10" => SynNamed::F10,
            "f11" => SynNamed::F11,
            "f12" => SynNamed::F12,
            _ => return None,
        })
    }

    fn is_function_key(self) -> bool {
        matches!(
            self,
            SynNamed::F1
                | SynNamed::F2
                | SynNamed::F3
                | SynNamed::F4
                | SynNamed::F5
                | SynNamed::F6
                | SynNamed::F7
                | SynNamed::F8
                | SynNamed::F9
                | SynNamed::F10
                | SynNamed::F11
                | SynNamed::F12
        )
    }
}

/// One synthetic key press, free of any winit/event-loop state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SynKey {
    pub kind: SynKind,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SynKind {
    Char(char),
    Named(SynNamed),
}

impl SynKey {
    pub fn char(c: char) -> Self {
        SynKey { kind: SynKind::Char(c), ctrl: false, shift: false, alt: false }
    }

    pub fn named(n: SynNamed) -> Self {
        SynKey { kind: SynKind::Named(n), ctrl: false, shift: false, alt: false }
    }

    pub fn with(mut self, ctrl: bool, shift: bool, alt: bool) -> Self {
        self.ctrl = ctrl;
        self.shift = shift;
        self.alt = alt;
        self
    }

    /// The keybinding-file spelling of this press, or None when the press is
    /// plain typing/normal navigation (identical contract to
    /// `format_key_chord`: unmodified non-Fn keys never form a chord).
    pub fn chord(&self) -> Option<String> {
        let is_fn = matches!(self.kind, SynKind::Named(n) if n.is_function_key());
        if !self.ctrl && !self.alt && !is_fn {
            return None;
        }
        let name = match self.kind {
            SynKind::Char(c) => c.to_ascii_lowercase().to_string(),
            SynKind::Named(n) => n.spelling().to_string(),
        };
        let mut parts = Vec::new();
        if self.ctrl {
            parts.push("ctrl");
        }
        if self.alt {
            parts.push("alt");
        }
        if self.shift {
            parts.push("shift");
        }
        parts.push(&name);
        Some(parts.join("+"))
    }

    /// Parse a chord string like "ctrl+shift+z", "alt+f3", "f9" (canonical
    /// keybinding-file spelling; modifier order is not enforced, the key
    /// part must be last). Bare "a" / "enter" also parse so tests can write
    /// plain presses; `chord()` still returns None for those.
    pub fn parse(s: &str) -> Option<SynKey> {
        let mut ctrl = false;
        let mut shift = false;
        let mut alt = false;
        let parts: Vec<&str> = s.split('+').collect();
        if parts.is_empty() {
            return None;
        }
        let key_part = parts[parts.len() - 1].to_ascii_lowercase();
        if key_part.is_empty() {
            return None;
        }
        for p in &parts[..parts.len() - 1] {
            match p.to_ascii_lowercase().as_str() {
                "ctrl" if !ctrl => ctrl = true,
                "shift" if !shift => shift = true,
                "alt" if !alt => alt = true,
                _ => return None,
            }
        }
        let kind = if let Some(n) = SynNamed::from_spelling(&key_part) {
            SynKind::Named(n)
        } else {
            let mut it = key_part.chars();
            let c = it.next()?;
            if it.next().is_some() || !c.is_ascii_graphic() {
                return None;
            }
            SynKind::Char(c)
        };
        Some(SynKey { kind, ctrl, shift, alt })
    }
}

/// Resolve a synthetic press through a keybindings map exactly like the app
/// does on key-down: spell the chord, look it up. (Multi-part pending
/// chords like "ctrl+k ctrl+b" are m2-01b scope; single chords only here.)
pub fn resolve_command(
    key_bindings: &HashMap<String, String>,
    ev: &SynKey,
) -> Option<String> {
    ev.chord().and_then(|c| key_bindings.get(&c).cloned())
}

/// Result of running a command through the pure editor dispatch entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandResult {
    /// Buffer mutation performed.
    Handled,
    /// Known command that needs app/window state (tabs, clipboard, dialogs,
    /// find bar, plugin hosts...) - the harness records it but cannot run it.
    NeedsApp,
    /// Not a command this editor dispatch knows.
    Unknown,
}

/// Pure editor half of `PyroApp::execute_command`: commands that translate
/// directly into `Buffer` calls, kept in sync with main.rs by
/// `test_harness_editor_commands_match_buffer_calls`. Commands outside this
/// subset report `NeedsApp` so harness tests never silently no-op.
pub fn apply_editor_command(buf: &mut Buffer, cmd: &str) -> CommandResult {
    let pure = match cmd {
        "undo" => buf.undo(),
        "redo" => buf.redo(),
        "select_all" => {
            buf.select_all();
            true
        }
        "select_line" => {
            buf.select_line_extend();
            true
        }
        "delete_line" => {
            buf.delete_line();
            true
        }
        "duplicate_line" => {
            buf.duplicate_line();
            true
        }
        "join_lines" => {
            buf.join_lines();
            true
        }
        "move_line_up" => {
            buf.move_lines_vertical(true);
            true
        }
        "move_line_down" => {
            buf.move_lines_vertical(false);
            true
        }
        "delete_to_line_start" => {
            buf.delete_to_line_start();
            true
        }
        "delete_to_line_end" => {
            buf.delete_to_line_end();
            true
        }
        "insert_line_below" => {
            buf.insert_line_below();
            true
        }
        "insert_line_above" => {
            buf.insert_line_above();
            true
        }
        "to_uppercase" => {
            buf.transform_selection_case(true);
            true
        }
        "to_lowercase" => {
            buf.transform_selection_case(false);
            true
        }
        "sort_lines" => {
            buf.sort_lines();
            true
        }
        "sort_lines_case_sensitive" => {
            buf.sort_lines_case_sensitive();
            true
        }
        "reverse_lines" => {
            buf.reverse_lines();
            true
        }
        "trim_trailing_whitespace" => {
            buf.trim_trailing_whitespace();
            true
        }
        _ => {
            return if APP_COMMANDS.contains(&cmd) {
                CommandResult::NeedsApp
            } else {
                CommandResult::Unknown
            }
        }
    };
    let _ = pure;
    CommandResult::Handled
}

/// Commands the app's `execute_command` routes through window/tab/clipboard
/// state. The pure dispatch knows them (so `NeedsApp` is honest) but cannot
/// run them headless.
const APP_COMMANDS: &[&str] = &[
    "new_tab",
    "close_tab",
    "reopen_closed_tab",
    "open",
    "save",
    "save_as",
    "save_all",
    "quit",
    "copy",
    "cut",
    "paste",
    "paste_and_indent",
    "find",
    "replace",
    "find_in_files",
    "goto_line",
    "goto_anything",
    "goto_symbol",
    "command_palette",
    "jump_back",
    "jump_forward",
    "select_word",
    "toggle_comment",
    "indent_lines",
    "unindent_lines",
    "wrap_lines",
    "transpose",
    "center_cursor",
    "word_count",
    "toggle_sidebar",
    "toggle_menu_bar",
    "zoom_in",
    "zoom_out",
    "zoom_reset",
];

/// What one harness key press did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyOutcome {
    /// Keybinding hit, command executed against the buffer.
    Command(String),
    /// Keybinding hit but the command needs app/window state.
    NeedsApp(String),
    /// Plain editing key applied to the buffer (typing, Enter, Backspace,
    /// unmodified navigation) - same `Buffer` calls as the app's fallback.
    Edit,
    /// No binding and no plain behaviour: key ignored.
    Ignored,
}

// --- m2-01c: Popup TUI harness ------------------------------------------

/// The winit `Key` a synthetic press corresponds to. Single source of truth
/// for both the m2-01a chord parity tests and the m2-01c Popup TUI harness,
/// so a synthetic press feeds the editor and the popup through the very same
/// winit values the app's event loop delivers.
pub fn syn_to_winit_key(ev: &SynKey) -> winit::keyboard::Key {
    use winit::keyboard::{Key as WKey, NamedKey as WNamed};
    match ev.kind {
        SynKind::Char(c) => WKey::Character(c.to_string().into()),
        SynKind::Named(n) => WKey::Named(match n {
            SynNamed::Space => WNamed::Space,
            SynNamed::Tab => WNamed::Tab,
            SynNamed::Home => WNamed::Home,
            SynNamed::End => WNamed::End,
            SynNamed::PageUp => WNamed::PageUp,
            SynNamed::PageDown => WNamed::PageDown,
            SynNamed::Enter => WNamed::Enter,
            SynNamed::Escape => WNamed::Escape,
            SynNamed::Backspace => WNamed::Backspace,
            SynNamed::Delete => WNamed::Delete,
            SynNamed::Up => WNamed::ArrowUp,
            SynNamed::Down => WNamed::ArrowDown,
            SynNamed::Left => WNamed::ArrowLeft,
            SynNamed::Right => WNamed::ArrowRight,
            SynNamed::F1 => WNamed::F1,
            SynNamed::F2 => WNamed::F2,
            SynNamed::F3 => WNamed::F3,
            SynNamed::F4 => WNamed::F4,
            SynNamed::F5 => WNamed::F5,
            SynNamed::F6 => WNamed::F6,
            SynNamed::F7 => WNamed::F7,
            SynNamed::F8 => WNamed::F8,
            SynNamed::F9 => WNamed::F9,
            SynNamed::F10 => WNamed::F10,
            SynNamed::F11 => WNamed::F11,
            SynNamed::F12 => WNamed::F12,
        }),
    }
}

/// The `text` winit reports for a synthetic press: characters carry their
/// produced string (Shift applied to ASCII letters, like a real keypress),
/// named keys carry none. The app's popup shaper matches named keys before
/// consulting `text` and drops control characters in its fallback, so plain
/// characters are all that can differ between passes.
pub fn syn_winit_text(ev: &SynKey) -> Option<String> {
    match ev.kind {
        SynKind::Char(c) => Some(if ev.shift && c.is_ascii_lowercase() {
            c.to_ascii_uppercase().to_string()
        } else {
            c.to_string()
        }),
        SynKind::Named(_) => None,
    }
}

/// Headless Popup TUI flow. A plugin opens through the real Lua VM
/// (`pyro.tui.open`), synthetic presses travel the app's exact two steps
/// (`tui_key_event_fields` -> `LuaVm::dispatch_tui_key` -> the plugin's
/// `on_key(ev)`), and what the plugin painted is captured as text via
/// `PopupTui::screen_text`. App-window effects a real popup needs (opening a
/// winit popup window, redraw flushing) are intentionally out of scope; the
/// plugin logic under test lives entirely in the Lua VM + `PopupTui`.
pub struct PopupHarness {
    pub vm: crate::lua_vm::LuaVm,
    pub tui: std::rc::Rc<std::cell::RefCell<crate::tui::PopupTui>>,
}

impl PopupHarness {
    pub fn new() -> mlua::Result<Self> {
        use std::cell::{Cell, RefCell};
        use std::rc::Rc;
        let ws = Rc::new(RefCell::new(crate::editor::workspace::Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(crate::config::PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(crate::tui::PopupTui::new()));
        let vm = crate::lua_vm::LuaVm::new(ws, cfg, reload_flag, tui.clone())?;
        Ok(PopupHarness { vm, tui })
    }

    /// Run plugin source - the chunk that calls `pyro.tui.open(...)`.
    pub fn run_lua(&self, src: &str) -> mlua::Result<()> {
        self.vm.lua.load(src).exec()
    }

    pub fn is_open(&self) -> bool {
        self.tui.borrow().active
    }

    /// Feed one synthetic press into the open popup's `on_key` callback via
    /// the same shaper + dispatch entry the app's winit handler uses. Returns
    /// the shaped `(key_name, text)` the plugin's event table receives.
    pub fn key(&self, ev: &SynKey) -> (&'static str, Option<String>) {
        let wkey = syn_to_winit_key(ev);
        let text = syn_winit_text(ev);
        let (name, txt) = crate::tui_key_event_fields(&wkey, text.as_deref(), ev.ctrl, ev.alt);
        self.vm
            .dispatch_tui_key(&self.tui, name, txt, ev.ctrl, ev.shift, ev.alt);
        (name, txt.map(str::to_owned))
    }

    /// `key()` with the ergonomics tests like: `key_chord("ctrl+g")`.
    pub fn key_chord(&self, s: &str) -> (&'static str, Option<String>) {
        let ev = SynKey::parse(s).expect("popup harness: parseable key spec");
        self.key(&ev)
    }

    /// The plugin-painted grid as text (rows joined by '\n', trailing blanks
    /// trimmed); see `PopupTui::screen_text`.
    pub fn screen(&self) -> String {
        self.tui.borrow().screen_text()
    }
}

/// A headless editor driven by synthetic key events.
pub struct EditorHarness {
    pub buf: Buffer,
    pub tab_size: usize,
    key_bindings: HashMap<String, String>,
}

impl EditorHarness {
    pub fn new() -> Self {
        Self::with_bindings(crate::config::default_keybindings_map())
    }

    pub fn with_bindings(key_bindings: HashMap<String, String>) -> Self {
        EditorHarness {
            buf: Buffer::new(1),
            tab_size: 4,
            key_bindings,
        }
    }

    pub fn with_text(text: &str) -> Self {
        let mut h = Self::new();
        // Baseline content without an undo entry: undo after typing must
        // walk back only the typed keys (set_text would push one).
        h.buf.rope = Rope::from_str(text);
        h
    }

    pub fn text(&self) -> String {
        self.buf.rope.to_string()
    }

    /// Type literal text the way typing does (auto-pair/auto-... included:
    /// one `insert_typing_str` call per character, '\n' presses Enter).
    pub fn type_text(&mut self, s: &str) {
        for c in s.chars() {
            if c == '\n' {
                self.buf.insert_newline();
            } else {
                self.buf.insert_typing_str(&c.to_string());
            }
        }
    }

    /// The dispatch entry: feed one synthetic key press.
    pub fn key(&mut self, ev: &SynKey) -> KeyOutcome {
        if let Some(cmd) = resolve_command(&self.key_bindings, ev) {
            return match apply_editor_command(&mut self.buf, &cmd) {
                CommandResult::Handled => KeyOutcome::Command(cmd),
                CommandResult::NeedsApp | CommandResult::Unknown => {
                    KeyOutcome::NeedsApp(cmd)
                }
            };
        }
        // Plain (unmodified) keys: same Buffer calls as the app's fallback
        // path in the winit handler.
        let SynKind::Named(n) = ev.kind else {
            if !ev.ctrl && !ev.alt {
                if let SynKind::Char(c) = ev.kind {
                    self.buf.insert_typing_str(&c.to_string());
                    return KeyOutcome::Edit;
                }
            }
            return KeyOutcome::Ignored;
        };
        if ev.ctrl || ev.alt {
            return KeyOutcome::Ignored;
        }
        let shift = ev.shift;
        match n {
            SynNamed::Space => self.buf.insert_typing_str(" "),
            SynNamed::Tab => self.buf.indent_or_insert_tab(self.tab_size),
            SynNamed::Enter => self.buf.insert_newline(),
            SynNamed::Backspace => self.buf.backspace(),
            SynNamed::Delete => self.buf.delete_forward(),
            SynNamed::Left => self.buf.move_left(shift),
            SynNamed::Right => self.buf.move_right(shift),
            SynNamed::Up => self.buf.move_up(shift),
            SynNamed::Down => self.buf.move_down(shift),
            SynNamed::Home => self.buf.move_home(shift),
            SynNamed::End => self.buf.move_end(shift),
            _ => return KeyOutcome::Ignored,
        }
        KeyOutcome::Edit
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format_key_chord;
    use winit::keyboard::{Key as WKey, NamedKey as WNamed};

    fn syn_to_winit(ev: &SynKey) -> WKey {
        syn_to_winit_key(ev)
    }

    #[test]
    fn test_syn_chord_exact_format_key_chord_parity() {
        // The harness must spell chords EXACTLY like the app's winit path, or
        // synthetic events would resolve against a different keybindings view.
        let named = [
            SynNamed::Space,
            SynNamed::Tab,
            SynNamed::Home,
            SynNamed::End,
            SynNamed::PageUp,
            SynNamed::PageDown,
            SynNamed::Enter,
            SynNamed::Escape,
            SynNamed::Backspace,
            SynNamed::Delete,
            SynNamed::Up,
            SynNamed::Down,
            SynNamed::Left,
            SynNamed::Right,
            SynNamed::F1,
            SynNamed::F7,
            SynNamed::F12,
        ];
        let mods = [
            (false, false, false),
            (true, false, false),
            (false, true, false),
            (true, true, false),
            (false, false, true),
            (true, false, true),
            (true, true, true),
        ];
        for n in named {
            for (c, s, a) in mods {
                let ev = SynKey::named(n).with(c, s, a);
                assert_eq!(
                    ev.chord(),
                    format_key_chord(c, s, a, &syn_to_winit(&ev)),
                    "chord parity for {:?} {:?}",
                    n,
                    (c, s, a)
                );
            }
        }
        for ch in ['a', 'k', 'z', 'F', '3', '/', '['] {
            for (c, s, a) in mods {
                let ev = SynKey::char(ch).with(c, s, a);
                assert_eq!(
                    ev.chord(),
                    format_key_chord(c, s, a, &syn_to_winit(&ev)),
                    "chord parity for {:?} {:?}",
                    ch,
                    (c, s, a)
                );
            }
        }
    }

    #[test]
    fn test_parse_chord_round_trip_and_rejects() {
        for s in [
            "ctrl+z",
            "ctrl+shift+z",
            "ctrl+alt+t",
            "alt+f3",
            "f9",
            "ctrl+shift+up",
            "ctrl+/",
            "ctrl+pagedown",
            "ctrl+enter",
        ] {
            let ev = SynKey::parse(s).unwrap_or_else(|| panic!("parse {s}"));
            assert_eq!(ev.chord().as_deref(), Some(s), "round-trip {s}");
        }
        // Modifier order is not enforced when parsing; chord() canonicalizes.
        let ev = SynKey::parse("shift+ctrl+z").unwrap();
        assert_eq!(ev.chord().as_deref(), Some("ctrl+shift+z"));
        // Plain presses parse but never form chords (same contract as the app).
        let plain = SynKey::parse("a").unwrap();
        assert_eq!(plain.chord(), None);
        let enter = SynKey::parse("enter").unwrap();
        assert_eq!(enter.chord(), None);
        for bad in ["", "+", "ctrl+", "ctrl+alt+", "super+z", "ctrl+shift+ctrl+z", "ctrl+ab", "ctrl+é", "ctrl+shift"] {
            assert_eq!(SynKey::parse(bad), None, "parse({bad:?}) must reject");
        }
    }

    #[test]
    fn test_resolve_command_through_real_keybindings_map() {
        let kb = crate::config::default_keybindings_map();
        let cmd = |s: &str| resolve_command(&kb, &SynKey::parse(s).unwrap());
        assert_eq!(cmd("ctrl+z").as_deref(), Some("undo"));
        assert_eq!(cmd("ctrl+shift+z").as_deref(), Some("redo"));
        assert_eq!(cmd("ctrl+y").as_deref(), Some("redo"));
        assert_eq!(cmd("f9").as_deref(), Some("sort_lines"));
        assert_eq!(cmd("ctrl+shift+k").as_deref(), Some("delete_line"));
        assert_eq!(cmd("a"), None, "plain typing is never a command");
        assert_eq!(cmd("enter"), None);
        assert_eq!(cmd("ctrl+q"), None, "unbound chord");
        // Every single-chord default binding must resolve through the harness
        // (two-part chords like "ctrl+k ctrl+b" are m2-01b scope and skip).
        for (chord, command) in &kb {
            if chord.contains(' ') {
                continue;
            }
            let ev = SynKey::parse(chord)
                .unwrap_or_else(|| panic!("default chord {chord:?} must parse"));
            assert_eq!(
                resolve_command(&kb, &ev).as_deref(),
                Some(command.as_str()),
                "default chord {chord:?} must resolve through the harness"
            );
        }
    }

    #[test]
    fn test_flow_editor_typing_and_undo_via_harness() {
        // PROOF FLOW 1 (m2-01): synthetic keys drive the real Buffer through
        // the harness dispatch; typing+undo (+redo) assert buffer state.
        let mut h = EditorHarness::new();
        h.type_text("hello");
        h.key(&SynKey::named(SynNamed::Space)); // plain Space types a space
        h.type_text("world");
        assert_eq!(h.text(), "hello world");

        // ed-03 grouping: one word = one undo step, Space its own step.
        let z = SynKey::parse("ctrl+z").unwrap();
        assert_eq!(h.key(&z), KeyOutcome::Command("undo".into()));
        assert_eq!(h.text(), "hello ");
        h.key(&z);
        assert_eq!(h.text(), "hello");
        h.key(&z);
        assert_eq!(h.text(), "");

        let shift_z = SynKey::parse("ctrl+shift+z").unwrap();
        assert_eq!(h.key(&shift_z), KeyOutcome::Command("redo".into()));
        assert_eq!(h.text(), "hello");
        h.key(&shift_z);
        h.key(&shift_z);
        assert_eq!(h.text(), "hello world");
    }

    #[test]
    fn test_flow_editor_commands_and_plain_keys_share_app_semantics() {
        // Command path: chords from the REAL map drive Buffer line ops.
        let mut h = EditorHarness::with_text("b\na\nc\n");
        let dk = SynKey::parse("ctrl+shift+k").unwrap();
        assert_eq!(h.key(&dk), KeyOutcome::Command("delete_line".into()));
        assert_eq!(h.text(), "a\nc\n");

        // Plain navigation + selection: Shift+End extends, typing replaces.
        let mut h = EditorHarness::with_text("fn main() {}\n");
        h.key(&SynKey::parse("end").unwrap());
        h.key(&SynKey::named(SynNamed::End).with(false, true, false)); // Shift+End
        h.type_text(" // hi");
        assert_eq!(h.text(), "fn main() {} // hi\n");

        // Bound-but-not-pure commands surface as NeedsApp, never silent no-ops.
        let save = SynKey::parse("ctrl+s").unwrap();
        let mut h = EditorHarness::new();
        assert_eq!(h.key(&save), KeyOutcome::NeedsApp("save".into()));

        // Backspace/Delete/Tab on the plain path use the real Buffer calls.
        let mut h = EditorHarness::with_text("ab");
        h.key(&SynKey::parse("end").unwrap()); // cursor after the 'b'
        h.key(&SynKey::named(SynNamed::Backspace));
        assert_eq!(h.text(), "a");
        h.key(&SynKey::char('x'));
        h.type_text("(t");
        assert_eq!(h.text(), "ax(t)", "auto-pair comes from the real typing path");
    }

    #[test]
    fn test_flow_popup_open_keys_close_via_harness() {
        // PROOF FLOW 2 (m2-01c): a Lua plugin Popup TUI opens, takes keys,
        // and closes through synthetic events on the real Lua VM + dispatch.
        let h = PopupHarness::new().expect("popup TUI harness");
        h.run_lua(
            r#"
            hits = 0
            last = "none"
            pyro.tui.open({ cols = 40, rows = 10, window = false, title = "counter" }, function(ev)
                if ev.key == "Escape" then pyro.tui.close() return end
                hits = hits + 1
                if ev.key == "Char" then last = "char:" .. (ev.text or "?") end
                if ev.ctrl then last = last .. "+ctrl" end
                pyro.tui.clear(7, 1)
                pyro.tui.print(1, 1, "hits=" .. hits, 7, 1)
                pyro.tui.print(1, 2, "last=" .. last, 7, 1)
            end)
        "#,
        )
        .expect("popup plugin script must run");
        assert!(h.is_open(), "pyro.tui.open must activate the Popup TUI");
        assert!(h.screen().trim().is_empty(), "fresh TUI is blank before the first key");

        assert_eq!(h.key_chord("a"), ("Char", Some("a".into())));
        let s = h.screen();
        assert!(s.contains("hits=1") && s.contains("last=char:a"), "{s}");

        assert_eq!(h.key_chord("b"), ("Char", Some("b".into())));
        assert!(h.screen().contains("hits=2"));

        // Named navigation keys reach the plugin with popup spellings.
        assert_eq!(h.key_chord("down"), ("Down", None));
        let s = h.screen();
        assert!(s.contains("hits=3") && s.contains("last=char:b"), "{s}");

        // Modifier state reaches the plugin's event table.
        assert_eq!(h.key_chord("ctrl+n"), ("Char", Some("n".into())));
        assert!(h.screen().contains("last=char:n+ctrl"), "{}", h.screen());

        // Escape closes: the plugin receives nothing afterwards, keys no-op.
        assert_eq!(h.key_chord("escape"), ("Escape", None));
        assert!(!h.is_open(), "pyro.tui.close must deactivate the Popup TUI");
        assert_eq!(h.key_chord("c"), ("Char", Some("c".into())));
        assert!(!h.is_open());
        assert!(h.screen().contains("hits=4"), "keys after close must no-op");

        // A plugin re-open starts a fresh session (new state, new callback).
        h.run_lua(
            r#"
            hits = 0
            pyro.tui.open({ cols = 30, rows = 10 }, function(ev)
                hits = hits + 1
                pyro.tui.clear(7, 1)
                pyro.tui.print(1, 1, "hits=" .. hits, 7, 1)
            end)
        "#,
        )
        .expect("re-open must run");
        assert!(h.is_open());
        h.key_chord("x");
        assert!(
            h.screen().contains("hits=1"),
            "re-opened TUI must start fresh: {}",
            h.screen()
        );
    }

    #[test]
    fn test_syn_tui_event_matches_app_handler() {
        // The harness must shape popup key events exactly like the app's
        // winit handler (the inline match as of m2-01c, reproduced here as an
        // INDEPENDENT copy pinning the app's contract; main.rs now routes
        // through the shared `tui_key_event_fields`) - same key names, same
        // text, and the Lua event table must carry the same modifier flags.
        fn app_contract(
            wkey: &WKey,
            text: Option<&str>,
            ctrl: bool,
            alt: bool,
        ) -> (&'static str, Option<String>) {
            let (name, t): (&'static str, Option<&str>) = match wkey {
                WKey::Named(WNamed::Escape) => ("Escape", None),
                WKey::Named(WNamed::ArrowUp) => ("Up", None),
                WKey::Named(WNamed::ArrowDown) => ("Down", None),
                WKey::Named(WNamed::ArrowLeft) => ("Left", None),
                WKey::Named(WNamed::ArrowRight) => ("Right", None),
                WKey::Named(WNamed::Enter) => ("Enter", None),
                WKey::Named(WNamed::Backspace) => ("Backspace", None),
                WKey::Named(WNamed::Tab) => ("Tab", None),
                WKey::Named(WNamed::PageUp) => ("PageUp", None),
                WKey::Named(WNamed::PageDown) => ("PageDown", None),
                WKey::Named(WNamed::Home) => ("Home", None),
                WKey::Named(WNamed::End) => ("End", None),
                WKey::Named(WNamed::Space) => ("Space", Some(" ")),
                WKey::Character(c) if ctrl || alt => ("Char", Some(c.as_str())),
                _ => {
                    let txt = text.filter(|t| !t.chars().any(char::is_control));
                    ("Char", txt)
                }
            };
            (name, t.map(str::to_owned))
        }

        let h = PopupHarness::new().expect("popup TUI harness");
        // The plugin mirrors its event table into a global, so the test checks
        // what Lua actually received, not just what Rust handed to dispatch.
        h.run_lua(
            r#"
            seen = {}
            pyro.tui.open({ cols = 40, rows = 10 }, function(ev)
                seen.key = ev.key
                seen.text = ev.text
                seen.ctrl = ev.ctrl
                seen.shift = ev.shift
                seen.alt = ev.alt
            end)
        "#,
        )
        .expect("mirror plugin script");

        let cases: Vec<SynKey> = vec![
            SynKey::parse("escape").unwrap(),
            SynKey::parse("up").unwrap(),
            SynKey::parse("down").unwrap(),
            SynKey::parse("left").unwrap(),
            SynKey::parse("right").unwrap(),
            SynKey::parse("enter").unwrap(),
            SynKey::parse("backspace").unwrap(),
            SynKey::parse("tab").unwrap(),
            SynKey::parse("pageup").unwrap(),
            SynKey::parse("pagedown").unwrap(),
            SynKey::parse("home").unwrap(),
            SynKey::parse("end").unwrap(),
            SynKey::parse("space").unwrap(),
            SynKey::parse("delete").unwrap(), // no popup name: Char with no text
            SynKey::parse("f5").unwrap(),     // same for function keys
            SynKey::char('a').with(false, false, false),
            SynKey::char('a').with(false, true, false), // shift+a types 'A'
            SynKey::char('k').with(true, true, false), // ctrl branch reports the logical char
            SynKey::char('x').with(false, false, true),
            SynKey::char('/').with(true, false, false),
        ];
        for ev in cases {
            let wkey = syn_to_winit(&ev);
            let text = syn_winit_text(&ev);
            let expected = app_contract(&wkey, text.as_deref(), ev.ctrl, ev.alt);
            let shaped = h.key(&ev);
            assert_eq!(shaped, expected, "popup shaping parity for {ev:?}");

            let lua: (String, Option<String>, bool, bool, bool) = h
                .vm
                .lua
                .load("return seen.key, seen.text, seen.ctrl, seen.shift, seen.alt")
                .eval()
                .expect("read event mirror back from Lua");
            assert_eq!(lua.0, shaped.0, "ev.key for {ev:?}");
            assert_eq!(lua.1, shaped.1, "ev.text for {ev:?}");
            assert_eq!(
                (lua.2, lua.3, lua.4),
                (ev.ctrl, ev.shift, ev.alt),
                "modifier flags for {ev:?}"
            );
        }
    }
}
