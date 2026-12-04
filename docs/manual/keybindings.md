# Key bindings (audit table)

<!-- GENERATED FILE - do not edit by hand. -->
<!-- Source of truth: src/keymap.rs (m2-02). Regenerate with -->
<!--   PYRO_EMIT_KEYBINDINGS_DOC=1 cargo test --bin pyro keybindings_doc -->

Keys are grouped by **context**: the thing that owns the keyboard at that
moment (the editor keymap, one TUI view, one prompt state). A key can only
conflict with another key in the *same* context - a Popup TUI or Workarea TUI
receives the keystroke before the editor keymap, and one view never sees
another view's keys. The same chord doing different things in two contexts is
normal and intentional here.

Audit result: **0** same-context conflict(s) across 12 contexts.

No context binds the same key twice.

## Contexts

- [Editor and global commands](#editor) - Editor, 90 keys
- [FTP/SFTP Site Manager (list)](#popup.ftp_sftp.sites) - Popup TUI, 12 keys
- [FTP/SFTP Site Manager (quick connect)](#popup.ftp_sftp.quick) - Popup TUI, 4 keys
- [FTP/SFTP Site Manager (site form)](#popup.ftp_sftp.form) - Popup TUI, 6 keys
- [FTP/SFTP Transfer Tab (panes)](#workarea.ftp_sftp.transfer) - Workarea TUI, 30 keys
- [FTP/SFTP Transfer Queue View](#workarea.ftp_sftp.queue) - Workarea TUI, 5 keys
- [FTP/SFTP Transfer Log Panel](#workarea.ftp_sftp.log) - Workarea TUI, 3 keys
- [FTP/SFTP Text Prompt](#workarea.ftp_sftp.prompt) - Workarea TUI, 4 keys
- [FTP/SFTP Overwrite Prompt](#workarea.ftp_sftp.overwrite) - Workarea TUI, 5 keys
- [FTP/SFTP Confirm Prompt](#workarea.ftp_sftp.confirm) - Workarea TUI, 3 keys
- [SSH Terminal](#workarea.ssh_terminal) - Workarea TUI, 2 keys
- [Terminal File Selector](#popup.term_file_selector) - Popup TUI, 10 keys

## Editor and global commands

- Context id: `editor`
- Kind: Editor
- Handled in: `src/config.rs` (`DEFAULT_KEYBINDING_PAIRS`; user overrides in `pyro_keybindings.moon`)

| Key | Action |
| --- | --- |
| Alt+1 | switch_tab_1 |
| Alt+2 | switch_tab_2 |
| Alt+3 | switch_tab_3 |
| Alt+4 | switch_tab_4 |
| Alt+5 | switch_tab_5 |
| Alt+6 | switch_tab_6 |
| Alt+7 | switch_tab_7 |
| Alt+8 | switch_tab_8 |
| Alt+9 | switch_tab_9 |
| Alt+F3 | select_all_occurrences |
| Alt+Left | jump_back |
| Alt+Q | wrap_lines |
| Alt+Right | jump_forward |
| Alt+Shift+Down | add_cursor_down |
| Alt+Shift+Up | add_cursor_up |
| Alt+Z | toggle_word_wrap |
| Ctrl+- | zoom_out |
| Ctrl+/ | toggle_comment |
| Ctrl+0 | zoom_reset |
| Ctrl+= | zoom_in |
| Ctrl+A | select_all |
| Ctrl+Alt+Down | add_cursor_down |
| Ctrl+Alt+F | ftp_sftp:open |
| Ctrl+Alt+M | toggle_menu_bar |
| Ctrl+Alt+T | ssh_terminal:open |
| Ctrl+Alt+Up | add_cursor_up |
| Ctrl+B | toggle_sidebar |
| Ctrl+C | copy |
| Ctrl+D | select_word |
| Ctrl+End | doc_end |
| Ctrl+Enter | insert_line_below |
| Ctrl+F | find |
| Ctrl+F2 | toggle_bookmark |
| Ctrl+F9 | sort_lines_case_sensitive |
| Ctrl+G | goto_line |
| Ctrl+H | replace |
| Ctrl+Home | doc_start |
| Ctrl+J | join_lines |
| Ctrl+K then Ctrl+B | toggle_sidebar |
| Ctrl+K then Ctrl+Backspace | delete_to_line_start |
| Ctrl+K then Ctrl+C | center_cursor |
| Ctrl+K then Ctrl+D | skip_and_select_next |
| Ctrl+K then Ctrl+K | delete_to_line_end |
| Ctrl+K then Ctrl+L | to_lowercase |
| Ctrl+K then Ctrl+T | to_title_case |
| Ctrl+K then Ctrl+U | to_uppercase |
| Ctrl+L | select_line |
| Ctrl+M | jump_to_matching_bracket |
| Ctrl+N | new_tab |
| Ctrl+O | open |
| Ctrl+P | goto_anything |
| Ctrl+PageDown | next_tab |
| Ctrl+PageUp | prev_tab |
| Ctrl+R | goto_symbol |
| Ctrl+S | save |
| Ctrl+Shift+D | duplicate_line |
| Ctrl+Shift+Down | move_line_down |
| Ctrl+Shift+End | doc_end_select |
| Ctrl+Shift+Enter | insert_line_above |
| Ctrl+Shift+F | find_in_files |
| Ctrl+Shift+F2 | clear_bookmarks |
| Ctrl+Shift+Home | doc_start_select |
| Ctrl+Shift+J | expand_selection_to_indentation |
| Ctrl+Shift+K | delete_line |
| Ctrl+Shift+L | split_selection_into_lines |
| Ctrl+Shift+M | select_to_matching_bracket |
| Ctrl+Shift+O | term_file_selector:open |
| Ctrl+Shift+P | command_palette |
| Ctrl+Shift+PageDown | move_tab_right |
| Ctrl+Shift+PageUp | move_tab_left |
| Ctrl+Shift+S | save_as |
| Ctrl+Shift+Space | expand_selection |
| Ctrl+Shift+T | reopen_closed_tab |
| Ctrl+Shift+U | soft_redo |
| Ctrl+Shift+Up | move_line_up |
| Ctrl+Shift+V | paste_and_indent |
| Ctrl+Shift+Z | redo |
| Ctrl+T | transpose |
| Ctrl+Tab | next_tab |
| Ctrl+U | soft_undo |
| Ctrl+V | paste |
| Ctrl+W | close_tab |
| Ctrl+X | cut |
| Ctrl+Y | redo |
| Ctrl+Z | undo |
| Ctrl+[ | unindent_lines |
| Ctrl+] | indent_lines |
| F2 | next_bookmark |
| F9 | sort_lines |
| Shift+F2 | prev_bookmark |

## FTP/SFTP Site Manager (list)

- Context id: `popup.ftp_sftp.sites`
- Kind: Popup TUI
- Handled in: `plugins/ftp_sftp.moon` (`on_key`; open with `Ctrl+Alt+F` or command `ftp_sftp:open`)

| Key | Action |
| --- | --- |
| Esc | Close the site manager |
| Up / Down | Move the site cursor |
| PageUp / PageDown | Jump the cursor by 10 |
| Home / End | First / last site |
| Enter | Connect to the selected site |
| Ctrl+N | New site (opens the form) |
| Ctrl+E | Edit the selected site |
| Ctrl+K | Duplicate the selected site |
| Ctrl+D | Delete the selected site |
| Ctrl+O | Quick connect (address bar) |
| Any text | Filter the site list as you type |
| Backspace | Delete one filter character |

## FTP/SFTP Site Manager (quick connect)

- Context id: `popup.ftp_sftp.quick`
- Kind: Popup TUI
- Handled in: `plugins/ftp_sftp.moon` (`on_key`; open with `Ctrl+Alt+F` or command `ftp_sftp:open`)

| Key | Action |
| --- | --- |
| Enter | Connect the typed address (reuses a saved site) |
| Esc | Back to the site list |
| Backspace | Delete one character |
| Any text | Type the address [proto://][user@]host[:port][/dir] |

## FTP/SFTP Site Manager (site form)

- Context id: `popup.ftp_sftp.form`
- Kind: Popup TUI
- Handled in: `plugins/ftp_sftp.moon` (`on_key`; open with `Ctrl+Alt+F` or command `ftp_sftp:open`)

| Key | Action |
| --- | --- |
| Tab / Down | Next field |
| Up | Previous field |
| Enter | Save the site (host is required) |
| Esc | Discard the form |
| Backspace | Delete one character in the field |
| Any text | Type into the current field |

## FTP/SFTP Transfer Tab (panes)

- Context id: `workarea.ftp_sftp.transfer`
- Kind: Workarea TUI
- Handled in: `plugins/ftp_sftp.moon` (`pyro.term.create` `on_input`)

| Key | Action |
| --- | --- |
| Tab | Switch the active pane (local <-> remote) |
| Up / Down | Move the cursor in the active pane |
| PageUp / PageDown | Move the cursor by one page |
| Home / End | First / last entry |
| Space | Toggle the selection at the cursor |
| Ctrl+T | Toggle the selection (alias of Space) |
| Shift+Up / Shift+Down | Extend the selection range |
| Ctrl+A | Select all in the active pane |
| Esc | Clear the pane filter, else its selection |
| / | Filter the active pane as you type |
| Ctrl+H | Show / hide dotfiles in both panes |
| Enter | Enter a directory; upload / download a file |
| Backspace | Up one directory in the active pane |
| U | Upload the selection (or cursor row) |
| D | Download the selection (or cursor row) |
| R / F5 / Ctrl+R | Refresh both panes; reconnect if dropped |
| G | Type a path to jump to in the active pane |
| O | Open the local file under the cursor in the editor |
| E | Edit a remote file locally; saving uploads it back |
| M | Make a directory in the active pane |
| F / F2 | Rename the entry under the cursor |
| C | Chmod the selection (octal prompt) |
| Del | Delete the selection (counted [y/N] prompt first) |
| = / + | Toggle the directory comparison highlight |
| N | Sort by name (press again for descending) |
| S | Sort by size |
| T | Sort by modified time |
| P | Sort by permissions |
| Q | Open the transfer queue view |
| L | Open the transfer log panel |

## FTP/SFTP Transfer Queue View

- Context id: `workarea.ftp_sftp.queue`
- Kind: Workarea TUI
- Handled in: `plugins/ftp_sftp.moon` (`on_input` while `sess.queue_view`)

| Key | Action |
| --- | --- |
| Up / Down | Select a queue item |
| X | Cancel the selected item (drops an active one) |
| C | Cancel every queued / active item |
| T | Re-queue all failed items |
| Q / Esc | Back to the panes |

## FTP/SFTP Transfer Log Panel

- Context id: `workarea.ftp_sftp.log`
- Kind: Workarea TUI
- Handled in: `plugins/ftp_sftp.moon` (`on_input` while `sess.log_view`)

| Key | Action |
| --- | --- |
| Up / Down | Scroll the log |
| C | Clear the log |
| L / Q / Esc | Back to the panes |

## FTP/SFTP Text Prompt

- Context id: `workarea.ftp_sftp.prompt`
- Kind: Workarea TUI
- Handled in: `plugins/ftp_sftp.moon` (`on_input` while a text `prompt_mode` is set: goto, mkdir, rename, chmod, filter)

| Key | Action |
| --- | --- |
| Any text | Type the path / name / octal mode |
| Backspace | Delete one character |
| Enter | Accept the value |
| Esc | Cancel the prompt |

## FTP/SFTP Overwrite Prompt

- Context id: `workarea.ftp_sftp.overwrite`
- Kind: Workarea TUI
- Handled in: `plugins/ftp_sftp.moon` (`apply_conflict_key`); an UPPERCASE key applies the choice to all remaining transfers

| Key | Action |
| --- | --- |
| O | Overwrite the existing file |
| S | Skip this file |
| I | Overwrite only if the source is newer |
| R | Keep both (renames to "file (1).ext") |
| N / Esc | Cancel the whole transfer batch |

## FTP/SFTP Confirm Prompt

- Context id: `workarea.ftp_sftp.confirm`
- Kind: Workarea TUI
- Handled in: `plugins/ftp_sftp.moon` (`on_input` in `confirm_delete` / `confirm_upload` / `confirm_download` / `confirm_resume` / `confirm_edit_upload`)

| Key | Action |
| --- | --- |
| Y / Enter | Yes: run the counted, named action |
| N / Esc | No: cancel it |
| R | (partial file) restart the transfer from byte 0 |

## SSH Terminal

- Context id: `workarea.ssh_terminal`
- Kind: Workarea TUI
- Handled in: `plugins/ssh_terminal.moon` (`on_input`)

| Key | Action |
| --- | --- |
| Any key | Send the keystroke to the remote shell untouched |
| R / Enter | (only after a drop) reconnect the session |

## Terminal File Selector

- Context id: `popup.term_file_selector`
- Kind: Popup TUI
- Handled in: `plugins/term_file_selector.moon` (`on_key`; open with `Ctrl+Shift+O` or command `term_file_selector:open`)

| Key | Action |
| --- | --- |
| Esc | Clear the filter, else close |
| Up / Down | Move the file cursor |
| PageUp / PageDown | Move the cursor by one page |
| Home / End | First / last entry |
| Enter | Enter the directory / select the file |
| Space | Pick the directory under the cursor |
| Backspace | Delete a filter character, else go up a directory |
| Tab | Next drive (when several exist) |
| Ctrl+H | Show / hide dotfiles |
| Any text | Filter the listing as you type |

## Notes

- The editor context is the `pyro_keybindings.moon` map; a user entry replaces
  that one chord and everything else keeps working (see
  [configuration/keybindings.md](configuration/keybindings.md)).
- Two-key chords read `Ctrl+K then Ctrl+B` here and are written
  `"ctrl+k ctrl+b"` in the config file.
- Deliberate cross-context overlaps: `Ctrl+O` opens a file in the editor but
  starts quick-connect in the Site Manager; `Ctrl+T` toggles a file selection in
  the Transfer Tab but transposes characters in the editor. Both are fine - the
  focused context alone decides.
- Fixed while auditing: the Terminal File Selector toggled hidden files on `.`
  whenever the filter was empty - one key, two actions, and a filter could never
  start with a dot. It now uses `Ctrl+H` (the key the SFTP panes already use) and
  `.` always types into the filter.
- Not covered yet (next rows for this table): the SSH plugin's site manager
  Popup TUI, and the core prompt overlays handled in `src/main.rs` (find/replace
  bar, command palette, goto anything / symbol, close and permission dialogs).
- Every plugin row is proven against the source that handles it by
  `keymap::tests`, so deleting or renaming a handler without updating this page
  fails `cargo test --bin pyro keymap`. Rows are the input for the F1 context
  help overlay (m2-05).
