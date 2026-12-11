//! m2-02: keybinding audit — ONE table of `context -> key -> action`, built
//! from the code that actually handles the keys, and rendered to
//! `docs/manual/keybindings.md`.
//!
//! Why a table and not prose: every keybinding lives in a different place
//! (the editor map in `config.rs`, each Popup/Workarea TUI in its plugin), so
//! nobody could tell whether two bindings fight over the same key. A "context"
//! here is an *input owner* (the editor map, one TUI view, one prompt state):
//! a key can only conflict with another key in the same context, because a
//! Popup TUI / Workarea TUI consumes the keystroke before the editor map sees
//! it, and different views never see each other's keys.
//!
//! Every plugin/overlay row carries a `proof`: a substring that must still
//! exist in the source file that handles the key, so a documented key can
//! never drift away from the code. See the tests below.
//!
//! m2-05 (F1 context help) is meant to read this same table.

// m2-05 (F1 context help) is the runtime consumer of this table: the F1
// dialog renders the focused context's rows from `keybinding_table()` and
// never keeps a copy of its own (single source of truth).
#![allow(dead_code)]

use std::borrow::Cow;

use crate::config::DEFAULT_KEYBINDING_PAIRS;

pub const DOC_PATH: &str = "docs/manual/keybindings.md";

type Row = (Cow<'static, str>, &'static str, Option<&'static str>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyBinding {
    /// Chord as the user reads it in the manual ("Ctrl+Shift+K", "Del").
    pub key: Cow<'static, str>,
    /// What it does, phrased as an action.
    pub action: &'static str,
    /// Substring proving the binding exists in the context's source file
    /// (`None` only for the editor context, whose rows ARE the real map).
    pub proof: Option<&'static str>,
}

#[derive(Debug, Clone)]
pub struct KeyContext {
    /// Stable id used by the manual and (later) by the F1 help overlay.
    pub id: &'static str,
    pub title: &'static str,
    /// "Editor" | "Popup TUI" | "Workarea TUI" (terminology is fixed).
    pub kind: &'static str,
    /// Where the keys are handled; the first backticked path is the source file.
    pub source: &'static str,
    pub bindings: Vec<KeyBinding>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    pub context: &'static str,
    pub key: String,
    pub actions: Vec<String>,
}

fn row(key: &'static str, action: &'static str, proof: &'static str) -> Row {
    (Cow::Borrowed(key), action, Some(proof))
}

fn rows(list: Vec<(&'static str, &'static str, &'static str)>) -> Vec<Row> {
    list.into_iter().map(|(k, a, p)| row(k, a, p)).collect()
}

impl KeyContext {
    fn new(
        id: &'static str,
        title: &'static str,
        kind: &'static str,
        source: &'static str,
        bindings: Vec<Row>,
    ) -> Self {
        Self {
            id,
            title,
            kind,
            source,
            bindings: bindings
                .into_iter()
                .map(|(key, action, proof)| KeyBinding { key, action, proof })
                .collect(),
        }
    }
}

/// The editor context: the real default chords, in declaration order, so a
/// chord written twice in `DEFAULT_KEYBINDING_PAIRS` stays visible here (the
/// HashMap the app uses would silently keep only the last one).
pub fn editor_context() -> KeyContext {
    KeyContext::new(
        "editor",
        "Editor and global commands",
        "Editor",
        "`src/config.rs` (`DEFAULT_KEYBINDING_PAIRS`; user overrides in `pyro_keybindings.moon`)",
        DEFAULT_KEYBINDING_PAIRS
            .iter()
            .map(|&(k, v)| (Cow::Owned(k.to_string()), v, None))
            .collect(),
    )
}

const SORT_PROOF: &str = r##"colmap = { n: "name", s: "size", t: "modified", p: "perms" }"##;

/// The one table, in the order the manual shows it.
pub fn keybinding_table() -> Vec<KeyContext> {
    let mut table = vec![editor_context()];
    let sites = "`plugins/ftp_sftp.moon` (`on_key`; open with `Ctrl+Alt+F` or command `ftp_sftp:open`)";

    table.push(KeyContext::new(
        "popup.ftp_sftp.sites",
        "FTP/SFTP Site Manager (list)",
        "Popup TUI",
        sites,
        rows(vec![
            ("Esc", "Close the site manager", r##"if key == "Escape""##),
            ("Up / Down", "Move the site cursor", r##"key == "Up""##),
            ("PageUp / PageDown", "Jump the cursor by 10", r##"key == "PageUp""##),
            ("Home / End", "First / last site", r##"key == "Home""##),
            ("Enter", "Connect to the selected site", r##"key == "Enter""##),
            ("Ctrl+N", "New site (opens the form)", r##"ctrl_ch == "n""##),
            ("Ctrl+E", "Edit the selected site", r##"ctrl_ch == "e""##),
            ("Ctrl+K", "Duplicate the selected site", r##"ctrl_ch == "k""##),
            ("Ctrl+D", "Delete the selected site", r##"ctrl_ch == "d""##),
            ("Ctrl+O", "Quick connect (address bar)", r##"ctrl_ch == "o""##),
            ("Any text", "Filter the site list as you type", "ui.filter\\lower!"),
            ("Backspace", "Delete one filter character", r##"key == "Backspace""##),
        ]),
    ));

    table.push(KeyContext::new(
        "popup.ftp_sftp.quick",
        "FTP/SFTP Site Manager (quick connect)",
        "Popup TUI",
        sites,
        rows(vec![
            ("Enter", "Connect the typed address (reuses a saved site)", "Sites.parse_quick ui.quick"),
            ("Esc", "Back to the site list", "ui.mode = \"list\""),
            ("Backspace", "Delete one character", "ui.quick = ui.quick\\sub(1, #ui.quick - 1)"),
            ("Any text", "Type the address [proto://][user@]host[:port][/dir]", "ui.quick ..= ev.text"),
        ]),
    ));

    table.push(KeyContext::new(
        "popup.ftp_sftp.form",
        "FTP/SFTP Site Manager (site form)",
        "Popup TUI",
        sites,
        rows(vec![
            ("Tab / Down", "Next field", r##"key == "Tab" or key == "Down""##),
            ("Up", "Previous field", "ui.form_idx = if ui.form_idx <= 1"),
            ("Enter", "Save the site (host is required)", "ui.status_msg = \"Saved"),
            ("Esc", "Discard the form", "ui.edit_idx = nil"),
            ("Backspace", "Delete one character in the field", "ui.form[cur_k] = v\\sub(1, #v - 1)"),
            ("Any text", "Type into the current field", "(ui.form[cur_k] or \"\") .. ev.text"),
        ]),
    ));

    table.push(KeyContext::new(
        "workarea.ftp_sftp.transfer",
        "FTP/SFTP Transfer Tab (panes)",
        "Workarea TUI",
        "`plugins/ftp_sftp.moon` (`pyro.term.create` `on_input`)",
        rows(vec![
            ("Tab", "Switch the active pane (local <-> remote)", "bytes == \"\\t\""),
            ("Up / Down", "Move the cursor in the active pane", "\"\\x1b[A\" -- Up"),
            ("PageUp / PageDown", "Move the cursor by one page", "\"\\x1b[5~\" -- PageUp"),
            ("Home / End", "First / last entry", "\"\\x1b[H\" -- Home"),
            ("Space", "Toggle the selection at the cursor", "bytes == \" \" or bytes == \"\\x14\""),
            ("Ctrl+T", "Toggle the selection (alias of Space)", "bytes == \" \" or bytes == \"\\x14\""),
            ("Shift+Up / Shift+Down", "Extend the selection range", "\"\\x1b[1;2A\""),
            ("Ctrl+A", "Select all in the active pane", "\"\\x01\" -- Ctrl+A"),
            ("Esc", "Clear the pane filter, else its selection", "\"\\x1b\" -- Esc: clear"),
            ("/", "Filter the active pane as you type", "bytes == \"/\""),
            ("Ctrl+H", "Show / hide dotfiles in both panes", "\"\\x08\" -- sftp-11"),
            ("Enter", "Enter a directory; upload / download a file", "\"\\r\" -- Enter"),
            ("Backspace", "Up one directory in the active pane", "\"\\x7f\" -- Backspace"),
            ("U", "Upload the selection (or cursor row)", "bytes == \"u\" or bytes == \"U\""),
            ("D", "Download the selection (or cursor row)", "bytes == \"d\" or bytes == \"D\""),
            ("R / F5 / Ctrl+R", "Refresh both panes; reconnect if dropped", "\"\\x1b[15~\" or bytes == \"\\x12\""),
            ("G", "Type a path to jump to in the active pane", "bytes == \"g\" or bytes == \"G\""),
            ("O", "Open the local file under the cursor in the editor", "bytes == \"o\" or bytes == \"O\""),
            ("E", "Edit a remote file locally; saving uploads it back", "bytes == \"e\" or bytes == \"E\""),
            ("M", "Make a directory in the active pane", "bytes == \"m\" or bytes == \"M\""),
            ("F / F2", "Rename the entry under the cursor", "bytes == \"f\" or bytes == \"F\" or bytes == \"\\x1b[OQ\""),
            ("C", "Chmod the selection (octal prompt)", "\"C\" -- chmod (octal prompt)"),
            ("Del", "Delete the selection (counted [y/N] prompt first)", "\"\\x1b[3~\" -- Delete"),
            ("= / +", "Toggle the directory comparison highlight", "bytes == \"=\" or bytes == \"+\""),
            ("N", "Sort by name (press again for descending)", SORT_PROOF),
            ("S", "Sort by size", SORT_PROOF),
            ("T", "Sort by modified time", SORT_PROOF),
            ("P", "Sort by permissions", SORT_PROOF),
            ("Q", "Open the transfer queue view", "-- Transfer Queue view"),
            ("L", "Open the transfer log panel", "-- Transfer Log view"),
            ("Ctrl+E", "Cross-open: open an SSH terminal tab at the remote pane's current folder (ssh-10)", "bytes == \"\\x05\""),
        ]),
    ));

    table.push(KeyContext::new(
        "workarea.ftp_sftp.queue",
        "FTP/SFTP Transfer Queue View",
        "Workarea TUI",
        "`plugins/ftp_sftp.moon` (`on_input` while `sess.queue_view`)",
        rows(vec![
            ("Up / Down", "Select a queue item", "sess.queue_sel -= 1"),
            ("X", "Cancel the selected item (drops an active one)", "bytes == \"x\" or bytes == \"X\""),
            ("C", "Cancel every queued / active item", "TransferQueue.cancel_all"),
            ("T", "Re-queue all failed items", "TransferQueue.retry_failed"),
            ("Q / Esc", "Back to the panes", "bytes == \"q\" or bytes == \"Q\" or bytes == \"\\x1b\""),
        ]),
    ));

    table.push(KeyContext::new(
        "workarea.ftp_sftp.log",
        "FTP/SFTP Transfer Log Panel",
        "Workarea TUI",
        "`plugins/ftp_sftp.moon` (`on_input` while `sess.log_view`)",
        rows(vec![
            ("Up / Down", "Scroll the log", "sess.log_sel -= 1"),
            ("C", "Clear the log", "TransferLog.new!"),
            ("L / Q / Esc", "Back to the panes", "bytes == \"l\" or bytes == \"L\" or bytes == \"q\""),
        ]),
    ));

    table.push(KeyContext::new(
        "workarea.ftp_sftp.prompt",
        "FTP/SFTP Text Prompt",
        "Workarea TUI",
        "`plugins/ftp_sftp.moon` (`on_input` while a text `prompt_mode` is set: goto, mkdir, rename, chmod, filter)",
        rows(vec![
            ("Any text", "Type the path / name / octal mode", "sess.prompt_text ..= bytes"),
            ("Backspace", "Delete one character", "sess.prompt_text\\sub(1, #sess.prompt_text - 1)"),
            ("Enter", "Accept the value", "if val and val ~= \"\""),
            ("Esc", "Cancel the prompt", "if bytes == \"\\x1b\""),
        ]),
    ));

    table.push(KeyContext::new(
        "workarea.ftp_sftp.overwrite",
        "FTP/SFTP Overwrite Prompt",
        "Workarea TUI",
        "`plugins/ftp_sftp.moon` (`apply_conflict_key`); an UPPERCASE key applies the choice to all remaining transfers",
        rows(vec![
            ("O", "Overwrite the existing file", "OverwritePolicy.key_policy"),
            ("S", "Skip this file", "OverwritePolicy.key_policy"),
            ("I", "Overwrite only if the source is newer", "OverwritePolicy.key_policy"),
            ("R", "Keep both (renames to \"file (1).ext\")", "OverwritePolicy.key_policy"),
            ("N / Esc", "Cancel the whole transfer batch", "key == \"n\" or key == \"N\" or key == \"\\x1b\""),
        ]),
    ));

    table.push(KeyContext::new(
        "workarea.ftp_sftp.confirm",
        "FTP/SFTP Confirm Prompt",
        "Workarea TUI",
        "`plugins/ftp_sftp.moon` (`on_input` in `confirm_delete` / `confirm_upload` / `confirm_download` / `confirm_resume` / `confirm_edit_upload`)",
        rows(vec![
            ("Y / Enter", "Yes: run the counted, named action", "bytes == \"\\r\" or bytes == \"y\" or bytes == \"Y\""),
            ("N / Esc", "No: cancel it", "bytes == \"\\x1b\" or bytes == \"n\" or bytes == \"N\""),
            ("R", "(partial file) restart the transfer from byte 0", "sess.status = \"Restarting"),
        ]),
    ));

    table.push(KeyContext::new(
        "workarea.ssh_terminal",
        "SSH Terminal",
        "Workarea TUI",
        "`plugins/ssh_terminal.moon` (`on_input`)",
        rows(vec![
            ("Any key", "Send the keystroke to the remote shell untouched", "pyro.ssh.send conn_id, bytes"),
            ("R / Enter", "(only after a drop or a refused check) re-run the host key check + reconnect", "check_and_connect!"),
            ("F2", "Rename this SSH tab (type the new name in the Popup TUI)", "bytes == \"\\x1bOQ\""),
            ("F3", "Toggle the session log; the timestamped log file path is shown in the tab", "bytes == \"\\x1bOR\""),
            ("F4", "Cross-open: probe this tab's current directory and open an SFTP Dual-Pane tab there (ssh-10)", "bytes == \"\\x1bOS\""),
            ("Ctrl+W", "Close the tab; while a session is live a confirm Popup TUI asks first", "on_close_request: (tid) ->"),
        ]),
    ));

    table.push(KeyContext::new(
        "workarea.term_profiles",
        "Local Terminal (shell + split panes)",
        "Workarea TUI",
        "`src/term_group.rs` (`route_key`; open a tab with `pyro.term_profiles.open()`, term-01/term-02)",
        rows(vec![
            ("Ctrl+Shift+D", "Split the focused pane left/right; the new pane gets its own shell", "Some('d') => Cmd::SplitH"),
            ("Ctrl+Shift+O", "Split the focused pane top/bottom; the new pane gets its own shell", "Some('o') => Cmd::SplitV"),
            ("Ctrl+Shift+W", "Close the focused pane; closing the last pane closes the tab", "Some('w') => Cmd::ClosePane"),
            ("Alt+Right", "Focus the next pane (visual order, wraps)", "key_name == \"Right\" && alt && !ctrl"),
            ("Alt+Left", "Focus the previous pane (visual order, wraps)", "key_name == \"Left\" && alt && !ctrl"),
            ("Any other key", "Goes to the focused pane's shell untouched - Ctrl+D included (EOF belongs to the shell)", "Cmd::Pane"),
        ]),
    ));

    table.push(KeyContext::new(
        "workarea.tui_chart_demo",
        "TUI Chart Demo (fake quotes)",
        "Workarea TUI",
        "`plugins/tui_chart_demo.moon` (`on_key`; open with command `tui_chart_demo:open`)",
        rows(vec![
            ("p", "Pause / resume the ticker (timer stops while paused)", "bytes == \"p\" or bytes == \"P\""),
            ("q / Esc", "Close the demo tab", "pyro.term.close tid"),
        ]),
    ));

    let ssh_sites = "`plugins/ssh_terminal.moon` (`on_key`; open with `Ctrl+Alt+T` or command `ssh_terminal:open`)";
    table.push(KeyContext::new(
        "popup.ssh_terminal.list",
        "SSH Site Manager (host list)",
        "Popup TUI",
        ssh_sites,
        rows(vec![
            ("Esc", "Close the site manager", "close_ui!"),
            ("Up / Down", "Move the host cursor", "state.selected -= 1 if state.selected > 1"),
            ("PageUp / PageDown", "Jump the cursor by 10", "state.selected = math.max(1, state.selected - 10)"),
            ("Home / End", "First / last host", "state.selected = 1 if #state.filtered > 0"),
            ("Enter", "Connect the selected host in a terminal tab", "connect_host cur.host"),
            ("Ctrl+Q", "Quick connect (address bar)", "ctrl_ch == \"q\""),
            ("Ctrl+N", "New host (opens the form)", "ctrl_ch == \"n\""),
            ("Ctrl+E", "Edit the selected host", "ctrl_ch == \"e\""),
            ("Ctrl+K", "Clone the selected host (\"(Copy)\")", "ctrl_ch == \"k\""),
            ("Ctrl+D", "Delete the selected host", "ctrl_ch == \"d\""),
            ("Ctrl+F", "(ssh-09b) Toggle this site's saved -L/-R forwards on/off", "ctrl_ch == \"f\""),
            ("Any text", "Filter the host list as you type", "state.filter ..= ev.text"),
            ("Backspace", "Delete one filter character", "state.filter = state.filter\\sub(1, #state.filter - 1)"),
        ]),
    ));

    table.push(KeyContext::new(
        "popup.ssh_terminal.quick",
        "SSH Site Manager (quick connect)",
        "Popup TUI",
        ssh_sites,
        rows(vec![
            ("Enter", "Connect the typed target user@host[:port]", "parse_quick_target state.quick_input"),
            ("Ctrl+P", "(ssh-09b) Scan the input for -L forward specs (on/off)", "state.parse_local = not state.parse_local"),
            ("Ctrl+R", "(ssh-09b) Scan the input for -R forward specs (on/off)", "state.parse_remote = not state.parse_remote"),
            ("Esc", "Back to the host list", "state.mode = \"list\""),
            ("Backspace", "Delete one character", "state.quick_input\\sub(1, #state.quick_input - 1) if #state.quick_input > 0"),
            ("Any text", "Type the target", "state.quick_input ..= ev.text"),
        ]),
    ));

    table.push(KeyContext::new(
        "popup.ssh_terminal.form",
        "SSH Site Manager (host form)",
        "Popup TUI",
        ssh_sites,
        rows(vec![
            ("Tab / Down", "Next field", "key == \"Tab\" or key == \"Down\""),
            ("Up", "Previous field", "state.form_idx = if state.form_idx <= 1 then #field_keys else state.form_idx - 1"),
            ("Enter", "Save the host (host is required)", "state.status_msg = \"Saved '#{entry.name}' to ssh_hosts.moon\""),
            ("Esc", "Discard the form", "state.edit_idx = nil"),
            ("Backspace", "Delete one character in the field", "state.form[cur_k] = v\\sub(1, #v - 1) if #v > 0"),
            ("Any text", "Type into the current field", "state.form[cur_k] = (state.form[cur_k] or \"\") .. ev.text"),
        ]),
    ));

    table.push(KeyContext::new(
        "popup.ssh_terminal.forwards",
        "SSH Saved Forwards (ssh-09b)",
        "Popup TUI",
        ssh_sites,
        rows(vec![
            ("Up / Down", "Move the forward cursor", "state.fwd_sel -= 1 if state.fwd_sel > 1"),
            ("Enter / Space", "Toggle the selected forward (saved to disk at once)", "Forwards.toggle h, r.key"),
            ("Esc", "Back to the host list", "state.mode = \"list\""),
        ]),
    ));

    table.push(KeyContext::new(
        "popup.ssh_terminal.hostkey",
        "SSH Host Key Check (ssh-04b)",
        "Popup TUI",
        "`plugins/ssh_terminal.moon` (`HostKeyPrompt.show_trust` / `show_warning`; opens before any SSH dial when the peer key is new or mismatched)",
        rows(vec![
            ("y", "(new key) trust it, save to known_hosts, connect", "ev.text == \"y\" or ev.text == \"Y\""),
            ("N / Esc", "Cancel: the tab refuses to dial", "finish false, \"host key not accepted\""),
            ("Text + Enter", "(mismatch) only the full word yes + Enter connects ONCE, never saved", "HostKeyGate.override_ok(typed)"),
            ("Backspace", "Correct the typed override word", "typed = typed\\sub(1, #typed - 1) if #typed > 0"),
        ]),
    ));

    table.push(KeyContext::new(
        "popup.ssh_terminal.rename",
        "SSH Rename Tab (ssh-06)",
        "Popup TUI",
        "`plugins/ssh_terminal.moon` (`RenamePrompt.open`; F2 in an SSH terminal tab)",
        rows(vec![
            ("Enter", "Apply the typed name; blank keeps the old one", "Sessions.rename Sessions.list, tid, typed"),
            ("Esc", "Cancel: the tab keeps its name", "pyro.tui.close!"),
            ("Backspace", "Delete one character", "typed = typed\\sub(1, #typed - 1) if #typed > 0"),
            ("Any text", "Type the new tab name", "typed ..= ev.text"),
        ]),
    ));

    table.push(KeyContext::new(
        "popup.ssh_terminal.tabclose",
        "SSH Close Confirm (ssh-06)",
        "Popup TUI",
        "`plugins/ssh_terminal.moon` (`ClosePrompt.open`; opens on Ctrl+W / tab close while a session is live)",
        rows(vec![
            ("y / Enter", "Close the tab anyway: kills the SSH session", "pyro.term.close tid"),
            ("N / Esc", "Keep the tab open", "pyro.tui.close!"),
        ]),
    ));

    table.push(KeyContext::new(
        "popup.term_file_selector",
        "Terminal File Selector",
        "Popup TUI",
        "`plugins/term_file_selector.moon` (`on_key`; open with `Ctrl+Shift+O` or command `term_file_selector:open`)",
        rows(vec![
            ("Esc", "Clear the filter, else close", "when \"Escape\""),
            ("Up / Down", "Move the file cursor", "when \"Up\""),
            ("PageUp / PageDown", "Move the cursor by one page", "when \"PageUp\""),
            ("Home / End", "First / last entry", "when \"Home\""),
            ("Enter", "Enter the directory / select the file", "when \"Enter\""),
            ("Space", "Pick the directory under the cursor", "when \"Space\""),
            ("Backspace", "Delete a filter character, else go up a directory", "when \"Backspace\""),
            ("Tab", "Next drive (when several exist)", "when \"Tab\""),
            ("Ctrl+H", "Show / hide dotfiles", "ev.text\\lower! == \"h\""),
            ("Any text", "Filter the listing as you type", "state.filter ..= ev.text"),
        ]),
    ));

    // Core prompt overlays and confirmation dialogs, handled in `src/main.rs`
    // (m2-02-keymap-followup). These never reach the editor keymap: while the
    // overlay owns the keyboard its handler returns before the keymap runs.
    table.push(KeyContext::new(
        "overlay.search_bar",
        "Find / Replace / Go to Line Bar",
        "Prompt Overlay",
        "`src/main.rs` (`KeyboardInput` while `self.search_bar` is set; opened with `Ctrl+F` find, `Ctrl+H` replace, `Ctrl+G` go to line)",
        rows(vec![
            ("Esc", "Close the bar", "close_bar = true;"),
            ("Enter", "Find next; in replace mode: replace current; in go-to-line: jump and close", "Key::Named(NamedKey::Enter) => match sb.mode {"),
            ("Shift+Enter", "Find previous", "run_find = Some((sb.query.clone(), !shift, false));"),
            ("Alt+Enter", "Select all matches (find field) / replace all (replace field)", "find_all_query = Some(sb.query.clone());"),
            ("Tab", "(replace mode) Switch between the find and replace fields", "sb.focus_replace = !sb.focus_replace;"),
            ("F3 / Shift+F3", "Next / previous match", "Key::Named(NamedKey::F3) => {"),
            ("Any text", "Type the query (live search; digits only in go-to-line)", "sb.query.push_str(text);"),
            ("Backspace", "Delete one character (keeps searching live)", "sb.query.pop();"),
            ("Ctrl+Backspace", "Clear the field", "sb.query.clear();"),
            ("Ctrl+U", "Clear the focused field", "sb.replace_query.clear();"),
            ("Ctrl+V", "Paste into the field (go-to-line: digits only)", "sb.query.push_str(&clean);"),
            ("Ctrl+F", "Switch to find mode", "sb.mode = SearchMode::Find;"),
            ("Ctrl+H", "Switch to replace mode", "sb.mode = SearchMode::Replace;"),
            ("Ctrl+G", "Switch to go-to-line mode", "sb.mode = SearchMode::GotoLine;"),
            ("Alt+C / Alt+W / Alt+R", "Toggle case / whole word / regex", "\"c\" => Some(&mut sb.case_sensitive),"),
        ]),
    ));

    table.push(KeyContext::new(
        "overlay.palette",
        "Command Palette & Go-To Lists",
        "Prompt Overlay",
        "`src/main.rs` (`KeyboardInput` while `self.palette` is set; `Ctrl+Shift+P` commands, `Ctrl+P` files, `Ctrl+R` symbols; the theme / bus-grant / package lists share these keys)",
        rows(vec![
            ("Esc", "Close the palette (restores a previewed theme)", "self.palette = None;"),
            ("Up / Down", "Move the selection (wraps)", "pal.selected = (pal.selected + 1) % max_vis;"),
            ("Tab / Shift+Tab", "Next / previous entry", "Key::Named(NamedKey::Tab) => {"),
            ("Home / End", "First / last visible entry", "pal.selected = max_vis.saturating_sub(1);"),
            ("Enter", "Run the selected entry", "let chosen = pal.filtered.get(pal.selected).map(|i| i.id.clone());"),
            ("Any text", "Filter the list live", "pal.query.push_str(text);"),
            ("Space", "Type a space", "pal.query.push(' ');"),
            ("Backspace", "Delete one character", "pal.query.pop();"),
            ("Ctrl+Backspace", "Clear the query", "pal.query.clear();"),
        ]),
    ));

    table.push(KeyContext::new(
        "overlay.palette.goto_anything",
        "Go To Anything (file list)",
        "Prompt Overlay",
        "`src/main.rs` (`KeyboardInput` while the palette mode is `Files`; `Ctrl+P` / command `goto_anything`)",
        rows(vec![
            ("Enter", "Open the selected file (honors a typed :line)", "parse_goto_file_query(&raw_query)"),
            ("@", "Type @ to switch to the current file's symbol list", "pal.query.starts_with('@')"),
            ("file.ext:42", "Name a file plus line; Enter opens at that line", "parse_goto_file_query(&raw_query)"),
        ]),
    ));

    table.push(KeyContext::new(
        "dialog.close",
        "Unsaved-Changes Close Dialog",
        "Dialog",
        "`src/main.rs` (`KeyboardInput` while a close confirmation is shown; the mouse buttons match the keys)",
        rows(vec![
            ("Enter / Y / S", "Save, then close", "\"y\" | \"s\" => self.resolve_close_modal(CloseChoice::Save, event_loop),"),
            ("N / D", "Close without saving", "\"n\" | \"d\" => self.resolve_close_modal(CloseChoice::DontSave, event_loop),"),
            ("Esc / C", "Cancel - keep the tab open", "\"c\" => self.resolve_close_modal(CloseChoice::Cancel, event_loop),"),
        ]),
    ));

    table.push(KeyContext::new(
        "dialog.permission",
        "Plugin Permission Dialog",
        "Dialog",
        "`src/main.rs` (`KeyboardInput` while a plugin permission request is pending)",
        rows(vec![
            ("Enter / Y / A", "Allow the requested capability (persisted)", "\"y\" | \"a\" => self.resolve_permission_modal(true, Some(event_loop)),"),
            ("N / D", "Deny it", "\"n\" | \"d\" => self.resolve_permission_modal(false, Some(event_loop)),"),
            ("Esc", "Deny (same as No)", "Key::Named(NamedKey::Escape) => self.resolve_permission_modal(false, Some(event_loop)),"),
        ]),
    ));

    table.push(KeyContext::new(
        "dialog.reload",
        "File Changed on Disk Dialog",
        "Dialog",
        "`src/main.rs` (`KeyboardInput` while the ed-12 reload prompt is shown; the paste confirm uses the same y/n pair)",
        rows(vec![
            ("Enter / Y", "Reload from disk (discards my edits)", "\"y\" => self.resolve_reload_modal(true),"),
            ("N / Esc", "Keep my version", "\"n\" => self.resolve_reload_modal(false),"),
        ]),
    ));

    table
}

/// Every key handled twice inside one context - the only kind of keybinding
/// conflict that can actually bite, since TUIs own the keyboard while open.
pub fn duplicate_bindings(table: &[KeyContext]) -> Vec<Conflict> {
    let mut out = Vec::new();
    for ctx in table {
        let mut seen: Vec<(String, Vec<String>)> = Vec::new();
        for kb in &ctx.bindings {
            // "Up / Down" documents two keys; each half is its own key.
            for part in kb.key.split(" / ").map(|p| p.trim().to_lowercase()) {
                if part.is_empty() || part == "any key" || part == "any text" {
                    continue;
                }
                match seen.iter_mut().find(|(k, _)| *k == part) {
                    Some((_, actions)) => actions.push(kb.action.to_string()),
                    None => seen.push((part, vec![kb.action.to_string()])),
                }
            }
        }
        for (key, actions) in seen {
            if actions.len() > 1 {
                out.push(Conflict { context: ctx.id, key, actions });
            }
        }
    }
    out
}

/// Spell a raw chord ("ctrl+shift+pagedown", "ctrl+k ctrl+b") for the manual.
pub fn spell_chord(chord: &str) -> String {
    chord
        .split(' ')
        .map(|part| {
            part
                .split('+')
                .map(|tok| match tok {
                    "ctrl" => "Ctrl".to_string(),
                    "alt" => "Alt".to_string(),
                    "shift" => "Shift".to_string(),
                    "space" => "Space".to_string(),
                    "enter" => "Enter".to_string(),
                    "escape" => "Esc".to_string(),
                    "backspace" => "Backspace".to_string(),
                    "delete" => "Del".to_string(),
                    "tab" => "Tab".to_string(),
                    "home" => "Home".to_string(),
                    "end" => "End".to_string(),
                    "pageup" => "PageUp".to_string(),
                    "pagedown" => "PageDown".to_string(),
                    "up" => "Up".to_string(),
                    "down" => "Down".to_string(),
                    "left" => "Left".to_string(),
                    "right" => "Right".to_string(),
                    other => other.to_uppercase(),
                })
                .collect::<Vec<_>>()
                .join("+")
        })
        .collect::<Vec<_>>()
        .join(" then ")
}

/// The manual page, generated from `keybinding_table()`.
pub fn render_doc(table: &[KeyContext]) -> String {
    let mut s = String::new();
    s.push_str("# Key bindings (audit table)\n\n");
    s.push_str("<!-- GENERATED FILE - do not edit by hand. -->\n");
    s.push_str("<!-- Source of truth: src/keymap.rs (m2-02). Regenerate with -->\n");
    s.push_str("<!--   PYRO_EMIT_KEYBINDINGS_DOC=1 cargo test --bin pyro keybindings_doc -->\n\n");
    s.push_str("Keys are grouped by **context**: the thing that owns the keyboard at that\n");
    s.push_str("moment (the editor keymap, one TUI view, one prompt state). A key can only\n");
    s.push_str("conflict with another key in the *same* context - a Popup TUI or Workarea TUI\n");
    s.push_str("receives the keystroke before the editor keymap, and one view never sees\n");
    s.push_str("another view's keys. The same chord doing different things in two contexts is\n");
    s.push_str("normal and intentional here.\n\n");
    let conflicts = duplicate_bindings(table);
    s.push_str(&format!(
        "Audit result: **{}** same-context conflict(s) across {} contexts.\n\n",
        conflicts.len(),
        table.len()
    ));
    if conflicts.is_empty() {
        s.push_str("No context binds the same key twice.\n\n");
    } else {
        for c in &conflicts {
            s.push_str(&format!(
                "- `{}` binds `{}` to: {}\n",
                c.context,
                c.key,
                c.actions.join(" | ")
            ));
        }
        s.push('\n');
    }
    s.push_str("## Contexts\n\n");
    for ctx in table {
        s.push_str(&format!(
            "- [{}](#{}) - {}, {} keys\n",
            ctx.title,
            ctx.id,
            ctx.kind,
            ctx.bindings.len()
        ));
    }
    for ctx in table {
        s.push_str(&format!("\n## {}\n\n", ctx.title));
        s.push_str(&format!("- Context id: `{}`\n", ctx.id));
        s.push_str(&format!("- Kind: {}\n", ctx.kind));
        s.push_str(&format!("- Handled in: {}\n\n", ctx.source));
        s.push_str("| Key | Action |\n| --- | --- |\n");
        let mut keyed: Vec<(String, &str)> = ctx
            .bindings
            .iter()
            .map(|kb| {
                let k = if ctx.id == "editor" {
                    spell_chord(&kb.key)
                } else {
                    kb.key.to_string()
                };
                (k, kb.action)
            })
            .collect();
        if ctx.id == "editor" {
            keyed.sort();
        }
        for (k, action) in keyed {
            s.push_str(&format!("| {} | {} |\n", k, action));
        }
    }
    s.push_str("\n## Notes\n\n");
    s.push_str("- The editor context is the `pyro_keybindings.moon` map; a user entry replaces\n");
    s.push_str("  that one chord and everything else keeps working (see\n");
    s.push_str("  [configuration/keybindings.md](configuration/keybindings.md)).\n");
    s.push_str("- Two-key chords read `Ctrl+K then Ctrl+B` here and are written\n");
    s.push_str("  `\"ctrl+k ctrl+b\"` in the config file.\n");
    s.push_str("- Deliberate cross-context overlaps: `Ctrl+O` opens a file in the editor but\n");
    s.push_str("  starts quick-connect in the Site Manager; `Ctrl+T` toggles a file selection in\n");
    s.push_str("  the Transfer Tab but transposes characters in the editor. Both are fine - the\n");
    s.push_str("  focused context alone decides.\n");
    s.push_str("- Fixed while auditing: the Terminal File Selector toggled hidden files on `.`\n");
    s.push_str("  whenever the filter was empty - one key, two actions, and a filter could never\n");
    s.push_str("  start with a dot. It now uses `Ctrl+H` (the key the SFTP panes already use) and\n");
    s.push_str("  `.` always types into the filter.\n");
    s.push_str("- The core prompt overlays (find/replace/go-to-line bar, palette) and the\n");
    s.push_str("  confirmation dialogs are handled in `src/main.rs`, not in a plugin; their\n");
    s.push_str("  rows are proven against that file by the same source-proof test.\n");
    s.push_str("- One palette handler serves several lists (commands, files, symbols, themes,\n");
    s.push_str("  bus grants, packages); they share the palette keys above - only Enter differs.\n");
    s.push_str("- Not covered yet: the app update-prompt dialog and the plain info dialogs\n");
    s.push_str("  (closed by Esc / Enter / Space).\n");
    s.push_str("- Every plugin row is proven against the source that handles it by\n");
    s.push_str("  `keymap::tests`, so deleting or renaming a handler without updating this page\n");
    s.push_str("  fails `cargo test --bin pyro keymap`. Rows are the input for the F1 context\n");
    s.push_str("  help overlay (m2-05).\n");
    s
}

// ---------------------------------------------------------------------------
// m2-05: F1 context help overlay - the runtime consumer of this table.
// ---------------------------------------------------------------------------

/// Find one context by its stable id (the same id the manual anchors use).
pub fn context_by_id<'a>(table: &'a [KeyContext], id: &str) -> Option<&'a KeyContext> {
    table.iter().find(|c| c.id == id)
}

/// Which audit-table context owns the keyboard right now. Only the owners
/// the host still sees when F1 arrives can appear here: a plugin Popup TUI
/// (it takes the keyboard before the editor keymap does), else the focused
/// plugin Workarea TUI tab, else the editor keymap. The prompt overlays and
/// dialogs consume their own keys before any keymap runs, so F1 never fires
/// while one of them holds the keyboard.
pub fn focused_context_id(popup: Option<&str>, workarea: Option<&str>) -> String {
    popup.or(workarea).unwrap_or("editor").to_string()
}

/// Title of the F1 context help dialog for one context.
pub fn help_title(ctx: &KeyContext) -> String {
    format!("F1 Help - {} ({})", ctx.title, ctx.kind)
}

/// One line per binding: the key exactly as the manual spells it, then the
/// action. Editor chords go through `spell_chord` (and sort), every other
/// context keeps the table's order.
fn help_rows(ctx: &KeyContext) -> String {
    let mut keyed: Vec<(String, &str)> = ctx
        .bindings
        .iter()
        .map(|kb| {
            let k = if ctx.id == "editor" {
                spell_chord(&kb.key)
            } else {
                kb.key.to_string()
            };
            (k, kb.action)
        })
        .collect();
    if ctx.id == "editor" {
        keyed.sort();
    }
    keyed.iter().map(|(k, action)| format!("{k:<20}{action}\n")).collect()
}

/// Modal body for one context: its keys, then the closing keys and the
/// pointer to the full audit table. The modal body is monospace, so the
/// fixed key column aligns.
pub fn help_body(ctx: &KeyContext) -> String {
    let mut s = help_rows(ctx);
    s.push_str(&format!("\n[Esc / F1 / Enter] close - full audit table: {DOC_PATH}"));
    s
}

/// Body for a focused context with no audit rows (a plugin popup that did
/// not declare a `context` at `pyro.tui.open` time): list every context of
/// the table, so the dialog stays informative instead of empty.
pub fn context_index_body(table: &[KeyContext], missing_id: &str) -> String {
    let mut s = format!("No audit rows for `{missing_id}` yet.\n\nContexts in the audit table:\n");
    for ctx in table {
        s.push_str(&format!("{:<36}{} ({})\n", ctx.id, ctx.title, ctx.kind));
    }
    s.push_str(&format!("\n[Esc / F1 / Enter] close - full audit table: {DOC_PATH}"));
    s
}

/// The F1 dialog's (title, body) for a context id. Unknown ids fall back to
/// an index built from the same table.
pub fn help_dialog_for(table: &[KeyContext], context_id: &str) -> (String, String) {
    match context_by_id(table, context_id) {
        Some(ctx) => (help_title(ctx), help_body(ctx)),
        None => (
            "F1 Help - Key Bindings (context index)".to_string(),
            context_index_body(table, context_id),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kb(key: &'static str, action: &'static str) -> KeyBinding {
        KeyBinding { key: Cow::Borrowed(key), action, proof: None }
    }

    fn ctx_with(id: &'static str, keys: Vec<(&'static str, &'static str)>) -> KeyContext {
        KeyContext {
            id,
            title: "t",
            kind: "Editor",
            source: "`src/config.rs`",
            bindings: keys.into_iter().map(|(k, a)| kb(k, a)).collect(),
        }
    }

    #[test]
    fn test_no_duplicate_key_inside_a_context() {
        let conflicts = duplicate_bindings(&keybinding_table());
        assert!(conflicts.is_empty(), "same-context key conflicts: {conflicts:?}");
    }

    #[test]
    fn test_conflict_detector_actually_fails_on_a_duplicate() {
        // The audit is only worth having if it can fail: one key, two actions.
        let bad = vec![ctx_with(
            "editor",
            vec![("ctrl+g", "goto_line"), ("ctrl+g", "goto_symbol")],
        )];
        let conflicts = duplicate_bindings(&bad);
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].key, "ctrl+g");
        assert_eq!(conflicts[0].actions, vec!["goto_line", "goto_symbol"]);
        // Halves of a documented pair are checked too ("Up / Down" vs "Down").
        let bad2 = vec![ctx_with("x", vec![("Up / Down", "move"), ("Down", "other")])];
        assert_eq!(duplicate_bindings(&bad2).len(), 1);
        // The same key in two contexts is NOT a conflict.
        let ok = vec![ctx_with("a", vec![("ctrl+g", "x")]), ctx_with("b", vec![("ctrl+g", "y")])];
        assert!(duplicate_bindings(&ok).is_empty());
    }

    #[test]
    fn test_core_overlays_and_ssh_site_manager_are_covered() {
        // m2-02-keymap-followup: F1 context help (m2-05) looks contexts up by
        // id, so the SSH site manager and the core prompt overlays must stay
        // in the table.
        let ids: Vec<&str> = keybinding_table().iter().map(|c| c.id).collect();
        for want in [
            "popup.ssh_terminal.list",
            "popup.ssh_terminal.quick",
            "popup.ssh_terminal.form",
            "popup.ssh_terminal.forwards",
            "overlay.search_bar",
            "overlay.palette",
            "overlay.palette.goto_anything",
            "dialog.close",
            "dialog.permission",
            "dialog.reload",
        ] {
            assert!(ids.contains(&want), "context `{want}` missing from the table");
        }
    }

    #[test]
    fn test_editor_context_is_the_real_default_map() {
        // Both directions: the manual can neither drop nor invent editor chords.
        let ctx = editor_context();
        assert_eq!(ctx.bindings.len(), DEFAULT_KEYBINDING_PAIRS.len());
        for (k, v) in DEFAULT_KEYBINDING_PAIRS {
            assert!(
                ctx.bindings
                    .iter()
                    .any(|b| b.key.as_ref() == *k && b.action == *v),
                "default chord {k} -> {v} missing from the audit table"
            );
        }
        // ...and every row came from the map, nothing was hand-added.
        for b in &ctx.bindings {
            assert!(
                DEFAULT_KEYBINDING_PAIRS.iter().any(|&(k, v)| k == b.key.as_ref() && v == b.action),
                "audit table has an editor chord that is not a default: {}",
                b.key
            );
        }
    }

    #[test]
    fn test_default_pairs_match_the_shipped_keybindings_file() {
        // DEFAULT_KEYBINDINGS_MOON is what lands on disk on first run; drift
        // here means the shipped file and the compiled-in map disagree.
        let mut shipped: Vec<(String, String)> = Vec::new();
        for line in crate::config::DEFAULT_KEYBINDINGS_MOON.lines() {
            if let Some(rest) = line.trim().strip_prefix("[\"") {
                if let Some((key, tail)) = rest.split_once("\"]") {
                    let v = tail
                        .trim()
                        .strip_prefix(": \"")
                        .and_then(|r| r.strip_suffix('"'));
                    if let Some(v) = v {
                        // ed-17b2a: keys with a backslash are Lua string
                        // literals in the shipped file ("ctrl+\\"), the
                        // pairs table spells the parsed key (ctrl+\).
                        shipped.push((key.replace("\\\\", "\\"), v.to_string()));
                    }
                }
            }
        }
        let want: Vec<(String, String)> = DEFAULT_KEYBINDING_PAIRS
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        assert_eq!(
            shipped, want,
            "shipped pyro_keybindings.moon drifted from DEFAULT_KEYBINDING_PAIRS"
        );
    }

    #[test]
    fn test_documented_plugin_keys_exist_in_their_source() {
        for ctx in keybinding_table() {
            let file = ctx
                .source
                .split('`')
                .nth(1)
                .unwrap_or_else(|| panic!("{}: source must name a file", ctx.id));
            if ctx.id == "editor" {
                continue; // editor context: pinned by the map test above
            }
            // Plugin rows prove against .moon, core overlay/dialog rows against
            // the Rust file that owns the keyboard (src/main.rs).
            if !file.ends_with(".moon") && !file.ends_with(".rs") {
                continue;
            }
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(file);
            let src = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {file}: {e}"));
            for kb in &ctx.bindings {
                let proof = kb.proof.unwrap_or_else(|| {
                    panic!("{}: key {} has no proof", ctx.id, kb.key)
                });
                assert!(
                    src.contains(proof),
                    "{}: documented key `{}` ({}) is no longer handled in {}: `{}` not found",
                    ctx.id,
                    kb.key,
                    kb.action,
                    file,
                    proof
                );
            }
        }
    }

    #[test]
    fn test_keybindings_doc_is_up_to_date() {
        let want = render_doc(&keybinding_table());
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(DOC_PATH);
        if std::env::var("PYRO_EMIT_KEYBINDINGS_DOC").is_ok() {
            std::fs::write(&path, &want).expect("emit keybindings doc");
            return;
        }
        let got = std::fs::read_to_string(&path).unwrap_or_else(|_| {
            panic!("{DOC_PATH} missing: PYRO_EMIT_KEYBINDINGS_DOC=1 cargo test --bin pyro keybindings_doc")
        });
        // Windows checkouts may convert LF -> CRLF (git autocrlf); compare line endings-agnostic.
        let got = got.replace("\r\n", "\n");
        assert_eq!(
            got, want,
            "{DOC_PATH} is stale: PYRO_EMIT_KEYBINDINGS_DOC=1 cargo test --bin pyro keybindings_doc"
        );
    }

    #[test]
    fn test_f1_help_shows_the_focused_context_keys() {
        // Single source of truth: for every context, the F1 dialog carries
        // that context's title and EVERY key/action row of the table.
        let table = keybinding_table();
        for ctx in &table {
            let (title, body) = help_dialog_for(&table, ctx.id);
            assert_eq!(title, help_title(ctx));
            for kb in &ctx.bindings {
                assert!(body.contains(kb.action), "{}: F1 body misses action `{}`", ctx.id, kb.action);
                if ctx.id != "editor" {
                    // the editor context spells its chords for the user
                    assert!(body.contains(kb.key.as_ref()), "{}: F1 body misses key `{}`", ctx.id, kb.key);
                }
            }
            assert!(body.contains(DOC_PATH), "{}: F1 body must point at the audit table", ctx.id);
        }
    }

    #[test]
    fn test_f1_help_editor_spells_chords_and_includes_f1_itself() {
        let table = keybinding_table();
        let (_, body) = help_dialog_for(&table, "editor");
        assert!(body.contains("Ctrl+Shift+PageDown"), "chords spelled like the manual");
        assert!(body.contains("F1"), "the F1 row itself is listed in the editor help");
        assert!(body.contains("help:context"));
        for (_, action) in DEFAULT_KEYBINDING_PAIRS {
            assert!(body.contains(action), "editor help misses command `{action}`");
        }
    }

    #[test]
    fn test_focused_context_id_prefers_the_owner_on_top() {
        assert_eq!(
            focused_context_id(Some("popup.ssh_terminal.list"), Some("workarea.ssh_terminal")),
            "popup.ssh_terminal.list"
        );
        assert_eq!(focused_context_id(None, Some("workarea.ftp_sftp.transfer")), "workarea.ftp_sftp.transfer");
        assert_eq!(focused_context_id(None, None), "editor");
    }

    #[test]
    fn test_f1_help_unknown_context_lists_the_table() {
        let table = keybinding_table();
        let (title, body) = help_dialog_for(&table, "popup.mystery");
        assert!(title.contains("context index"));
        assert!(body.contains("popup.mystery"));
        for ctx in &table {
            assert!(body.contains(ctx.id), "context index misses {}", ctx.id);
        }
    }

    #[test]
    fn test_plugin_declared_f1_contexts_exist_in_the_table() {
        // The `context` strings the bundled plugins pass to pyro.tui.open /
        // pyro.term.create must be real ids of this table, or their F1 help
        // silently degrades to the index.
        let table = keybinding_table();
        let needle = "context: \"";
        for file in ["plugins/ssh_terminal.moon", "plugins/ftp_sftp.moon", "plugins/term_file_selector.moon"] {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(file);
            let src = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {file}: {e}"));
            let mut declared = 0;
            let mut rest = src.as_str();
            while let Some(i) = rest.find(needle) {
                let tail = &rest[i + needle.len()..];
                if let Some(end) = tail.find('"') {
                    let id = &tail[..end];
                    assert!(
                        context_by_id(&table, id).is_some(),
                        "{file}: plugin declares context `{id}` that is not in the audit table"
                    );
                    declared += 1;
                }
                rest = tail;
            }
            assert!(declared > 0, "{file}: no F1 context declared");
        }
    }

    #[test]
    fn test_spell_chord_is_what_the_manual_shows() {
        assert_eq!(spell_chord("ctrl+shift+pagedown"), "Ctrl+Shift+PageDown");
        assert_eq!(spell_chord("ctrl+k ctrl+b"), "Ctrl+K then Ctrl+B");
        assert_eq!(spell_chord("alt+f3"), "Alt+F3");
        assert_eq!(spell_chord("ctrl+/"), "Ctrl+/");
        assert_eq!(spell_chord("delete"), "Del");
        assert_eq!(spell_chord("ctrl+shift+enter"), "Ctrl+Shift+Enter");
    }
}
