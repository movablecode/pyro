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
//! Plugin rows carry a `proof`: a substring that must still exist in the
//! source file that handles the key, so a documented key can never drift away
//! from the code. See the tests below.
//!
//! m2-05 (F1 context help) is meant to read this same table.

// m2-05 (F1 context help) is the runtime consumer of this table; until it
// lands, only the audit tests read it.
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
            ("R / Enter", "(only after a drop) reconnect the session", "Disconnect.reconnect_key(bytes)"),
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
    s.push_str("- Not covered yet (next rows for this table): the SSH plugin's site manager\n");
    s.push_str("  Popup TUI, and the core prompt overlays handled in `src/main.rs` (find/replace\n");
    s.push_str("  bar, command palette, goto anything / symbol, close and permission dialogs).\n");
    s.push_str("- Every plugin row is proven against the source that handles it by\n");
    s.push_str("  `keymap::tests`, so deleting or renaming a handler without updating this page\n");
    s.push_str("  fails `cargo test --bin pyro keymap`. Rows are the input for the F1 context\n");
    s.push_str("  help overlay (m2-05).\n");
    s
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
                    if let Some(v) = tail
                        .trim()
                        .strip_prefix(": \"")
                        .and_then(|r| r.strip_suffix('"'))
                    {
                        shipped.push((key.to_string(), v.to_string()));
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
            if !file.ends_with(".moon") {
                continue; // editor context: pinned by the map test above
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
        assert_eq!(
            got, want,
            "{DOC_PATH} is stale: PYRO_EMIT_KEYBINDINGS_DOC=1 cargo test --bin pyro keybindings_doc"
        );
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
