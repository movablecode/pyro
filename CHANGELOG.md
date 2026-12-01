# Changelog

All notable changes to `pyro` are grouped by release date and milestone (minor version) in this file.

## [2026-12-02] — v0.5.7

### Fixed
- **SSH Terminal Plugin TUI API Fix (`plugins/ssh_terminal.moon`, `src/config.rs`):**
  - Fixed `pyro.tui.box` (missing title argument), `pyro.tui.print`, `pyro.tui.hline`, and `pyro.tui.vline` calls in `plugins/ssh_terminal.moon` that caused a runtime error and blank gray TUI overlay on `ssh_terminal:open`.
  - Added automatic upgrade in `ensure_default_plugins()` when an older `plugins/ssh_terminal.moon` with the buggy calls is present, and added an integration test invoking `ssh_terminal:open` in `test_pyro_ssh_and_moon_plugin_load`.

---

## [2026-12-02] — v0.5.6

### Fixed
- **Windows ConPTY Exit & Output Drain (`src/ssh.rs`):**
  - Updated `win_pty::pty_read_loop` to use `PeekNamedPipe` + `WaitForSingleObject(h_process)` so ConPTY reader threads detect child process exit without blocking on `ReadFile` before `ClosePseudoConsole`.

---

## [2026-12-01] — v0.5.5

### Added
- **Cross-Platform PTY + OpenSSH Bridge (`src/ssh.rs`, `src/lua_vm.rs`):**
  - Added `SshManager` using zero-dependency OS pseudo-terminals (`posix_openpt` on Unix, ConPTY `CreatePseudoConsole` on Windows) attached to the system `ssh` client, with wake-coalesced `UserEvent::PntWake` UI delivery.
  - Exposed `pyro.ssh.connect(opts)`, `pyro.ssh.send(conn_id, bytes)`, `pyro.ssh.resize(conn_id, cols, rows)`, `pyro.ssh.close(conn_id)`, and `pyro.ssh.list()`, plus `pyro.fs.config_dir()`, `read_text()`, and `write_text()`.
- **MoonScript SSH Terminal & Destinations Sub-GUI (`plugins/ssh_terminal.moon`, `src/config.rs`):**
  - Implemented all SSH destinations (`ssh_hosts.moon`), host filter/manager, inline New Destination form (`Ctrl+N`), Quick Connect (`Ctrl+Q`), Delete (`Ctrl+D`), and tabbed terminal session wiring in MoonScript (`Ctrl+Alt+T` / Command Palette `ssh_terminal:open`).

---

## [2026-12-01] — v0.5.4

### Added
- **Tabbed VT100/ANSI Terminal Emulator Engine (`src/terminal.rs`, `src/editor/workspace.rs`, `src/main.rs`):**
  - Added a zero-dependency pure-Rust VT100/ANSI/xterm-256color/TrueColor terminal screen buffer (`TerminalSession`) with 2,000-line scrollback, alternate screen (`?1049h` / `?1049l`), OSC title updates, and resize reflow.
  - Extended `Workspace` tabs with `TabKind::Editor(buffer_id) | TabKind::Terminal(term_id)` so editor buffers and terminal sessions coexist seamlessly in the same tab bar and dark `UiTheme`.
  - Wired terminal rendering (`render_terminal_to_frame`), status bar (`TERM | WxH | title`), keyboard/Ctrl-chord forwarding (`Ctrl+Shift+V` paste), mouse wheel scrollback, and viewport auto-resize.
- **Terminal Plugin API (`src/lua_vm.rs`):**
  - Exposed `pyro.term.create(opts)`, `pyro.term.write(term_id, bytes)`, `pyro.term.set_title(term_id, title)`, `pyro.term.close(term_id)`, and `pyro.term.list()` with `on_input`, `on_resize`, and `on_close` callbacks.

---

## [2026-12-01] — v0.5.3

### Added
- **Clickable Status Bar Update Indicator (`src/main.rs`):**
  - Clicking the bottom status bar when `Update: vX.Y.Z` is shown now directly opens the `[Update Now]` / `[Later]` self-update modal.

---

## [2026-12-01] — v0.5.2

### Added
- **In-App Self-Updater with Progress Bar & Auto-Relaunch (`src/main.rs`):**
  - Replaced the manual release-link prompt with an RPCS3-style `[Update Now]` / `[Later]` modal.
  - Clicking `Update Now` downloads the platform-matching GitHub Release archive (`windows-x86_64.zip`, `linux-x86_64.tar.gz`, `macos-arm64.tar.gz`, `macos-x86_64.tar.gz`) in a background thread while rendering a live progress bar (`%` and `MB / MB`) in `pyro`'s dark modal UI.
  - Automatically extracts, replaces the running executable (via a hidden `.cmd` helper on Windows or atomic `rename`+`copy` on Unix), preserves the active session, and relaunches the updated `pyro` binary.

---

## [2026-12-01] — v0.5.1

### Changed
- **Modern Dark TUI Palette (`src/tui.rs`, `plugins/term_file_selector.moon`):**
  - Replaced the bright Turbo Pascal blue (`[0, 0, 170]`) TUI palette with a low-strain modern dark slate palette (`#0F141D` background, `#1E3A5F` selection/header highlight, `#C9D1D9` text, `#E5C07B` directory gold, `#7DD3FC` borders) for `Ctrl+Shift+O` (`Open File TUI`).

---

## [2026-12-01] — v0.5.0 (Milestone 5: Extensible Themes, ST Editing & FTM)

### Added
- **Sublime Text-Compatible Extensible Theme Architecture (`src/theme.rs`):**
  - Two-layer theme model: `.tmTheme` Color Schemes (native `syntect` XML support, zero new crate dependencies) + `.pyro-theme.moon` UI Themes (MoonScript palette tables with fallback to `Pyro Dark`).
  - **On-Demand Lazy Theme Loading:** Startup scans `themes/` and `plugins/*/themes/` filenames only (~0.1ms) and parses only the active Color Scheme and UI Theme.
  - **Bundled Default ST Themes:** Automatically installs `Monokai.tmTheme`, `Dracula.tmTheme`, `One Dark.tmTheme`, `Nord.tmTheme`, `Gruvbox Dark.tmTheme`, `Midnight Blue.pyro-theme.moon`, and `Dracula UI.pyro-theme.moon` into `themes/` on first launch (alongside 7 built-in `syntect` schemes).
  - **Live-Preview Pickers & Plugin API:** Added `Config -> Color Scheme...`, `Config -> UI Theme...`, Command Palette `UI: Select Color Scheme...` / `UI: Select UI Theme...` (with live preview on arrow keys and `Esc` revert), `color_scheme`/`theme` in `pyro_settings.moon`, and `pyro.theme.*` Lua APIs.

---

## [2026-12-01] — v0.4.0 ~ v0.4.23

### Added & Fixed
- **Multi-Cursor Empty-Pair Backspace & Zero-Warning Release Polish (`v0.4.23`):**
  - Added multi-cursor empty-pair `Backspace` support (`()`, `[]`, `{}`, `""`, `''`, `` `` ``) matching single-cursor behavior.
  - Gated `LuaVm::is_pnt_active` with `#[cfg(test)]` so `--release` builds compile with 0 warnings.
- **Multi-Cursor Vertical Line Move (`v0.4.22`):**
  - Added multi-cursor support to `move_lines_vertical` (`Ctrl+Shift+Up/Down` / `Alt+Up/Down`), shifting all active cursors and selections atomically across moved line blocks.
- **Wrap Lines (`Alt+Q`) & Multi-Cursor Number Increment/Decrement (`v0.4.21`):**
  - Added Sublime Text `Alt+Q` (`wrap_lines` at 80 columns, `pyro.buffer.wrap_lines(width?)`) preserving leading indentation.
  - Added multi-cursor `increment_number` / `decrement_number` (`adjust_number_at_cursors`) and `pyro.buffer.increment_number` / `decrement_number` APIs.
- **Reindent Lines & Goto Anything `@symbol` (`v0.4.20`):**
  - Added `Buffer::reindent_lines` (Command Palette `Edit: Reindent Lines`, `pyro.buffer.reindent_lines(tab_size?)`) to reindent code blocks by `{`/`}` brace depth with atomic undo.
  - Typing `@` inside `Ctrl+P` (Goto Anything) now switches seamlessly into `Goto Symbol in File` mode, matching Sublime Text.
- **Soft Undo / Soft Redo (`Ctrl+U` / `Ctrl+Shift+U`) (`v0.4.19`):**
  - Added Sublime Text-style cursor & selection history (`soft_undo` / `soft_redo`) across `Ctrl+D`, `Ctrl+Shift+L`, `Ctrl+L`, and `Ctrl+Shift+Space`, stepping back through multi-cursor/selection changes before falling back to regular `Undo`/`Redo`.
  - Exposed Command Palette entries and `pyro.buffer.soft_undo` / `pyro.buffer.soft_redo` APIs.
- **Paste & Indent (`Ctrl+Shift+V`) and Expanded Editor FTM (`v0.4.18`):**
  - Added Sublime Text `Ctrl+Shift+V` (`Buffer::paste_and_indent` + `pyro.buffer.paste_and_indent`) to automatically re-indent pasted multi-line blocks to match the target line's indentation.
  - Expanded Editor Floating Menu (FTM) with `Duplicate Line`, `Upper Case`, and `Lower Case`.
- **Smart Bracket-Pair Newline (`v0.4.17`):**
  - Pressing `Enter` between `{}`, `()`, or `[]` (or right after `{`) now expands the block with automatic `+4` indentation and places the closing bracket on the line below, for both single-cursor and multi-cursor editing.
- **`Selection` Pulldown Menu (`v0.4.16`):**
  - Added a top-level `Selection` pulldown menu (`File | Edit | Selection | Project | Config | Help`) with `Split into Lines`, `Add Previous Line`, `Add Next Line`, `Expand to Line`, `Expand to Word`, `Expand to Bracket`, and `Single Selection`.
- **Case Conversions & Case-Sensitive Sort (`v0.4.15`):**
  - Added `Ctrl+F9` (`sort_lines_case_sensitive`), plus multi-cursor-aware `swap_case`, `to_snake_case`, and `to_camel_case` via `transform_selections_with`.
  - Exposed Command Palette entries and `pyro.buffer.sort_lines_case_sensitive`, `swap_case`, `to_snake_case`, and `to_camel_case` APIs.
- **Multi-Cursor Auto-Pair & Surround (`v0.4.14`):**
  - Added multi-cursor/multi-selection support to `Buffer::insert_typing_str` so typing `(`, `[`, `{`, `"`, `'`, or `` ` `` surrounds every active selection or auto-pairs at every cursor atomically in one undo group.
- **Column / Box Selection & Copy File Path (`v0.4.13`):**
  - Added Sublime Text-style rectangular column/box selection (`Buffer::select_column_box`) via `MiddleMouse` drag or `Shift+Alt+LeftMouse` drag in the editor.
  - Added Command Palette `File: Copy File Path` (`copy_file_path`).
- **Multi-Cursor Vertical Navigation (`v0.4.12`):**
  - Made `move_up` and `move_down` multi-cursor aware via `move_cursors_multi`, and preserved multiple cursors on `ArrowUp`/`ArrowDown`/`PageUp`/`PageDown` in `PyroApp` instead of collapsing to a single cursor.
- **Multi-Cursor Comment & Case Transforms (`v0.4.11`):**
  - Unified `toggle_comment` (`Ctrl+/`) via `affected_lines_sorted` for full multi-cursor/multi-selection line deduplication and atomic undo.
  - Unified `transform_selection_case` (`Ctrl+K, Ctrl+U/L`) and `to_title_case` (`Ctrl+K, Ctrl+T`) via `transform_selections_with` so all active selections transform atomically in one undo step.
- **Multi-Cursor Line Insertion & Join (`v0.4.10`):**
  - Added multi-cursor support with atomic undo for `Ctrl+Enter` (`insert_line_below`), `Ctrl+Shift+Enter` (`insert_line_above`), and `Ctrl+J` (`join_lines`).
- **Multi-Cursor Indent / Unindent Lines (`v0.4.9`):**
  - Added Sublime Text `Ctrl+]` (`indent_lines`) and `Ctrl+[` (`unindent_lines` / `Shift+Tab`) with full multi-cursor/multi-selection line deduplication and atomic undo, plus Command Palette entries and `pyro.buffer.indent_lines` / `pyro.buffer.unindent_lines`.
- **Multi-Cursor Line Operations (`v0.4.8`):**
  - Added multi-cursor support with atomic undo for `Ctrl+L` (`select_line_extend`), `Ctrl+Shift+K` (`delete_line`, merging overlapping/adjacent line ranges cleanly), and `Ctrl+Shift+D` (`duplicate_line`).
- **Goto Anything `:line` & Multi-Cursor Line-Edge Deletion (`v0.4.7`):**
  - `Ctrl+P` (Goto Anything) now supports Sublime Text `:line` syntax (e.g., `main.rs:42` opens the file and jumps to line 42; `:42` jumps to line 42 in the current file).
  - Added multi-cursor support for `delete_to_line_start` (`Ctrl+Shift+Backspace` / `Ctrl+K, Ctrl+Backspace`) and `delete_to_line_end` (`Ctrl+Shift+Delete` / `Ctrl+K, Ctrl+K`).
- **Multi-Cursor Paste-Per-Cursor & Word Deletion (`v0.4.6`):**
  - Added Sublime Text-style per-cursor paste (`Buffer::paste_str`): when `N` cursors are active and clipboard text has `N` lines, each cursor receives its corresponding line atomically.
  - Added multi-cursor support for `Ctrl+Backspace` (`delete_word_left`) and `Ctrl+Delete` (`delete_word_right`) with atomic undo.
- **Tab Floating Menu (FTM) Expansion (`v0.4.5`):**
  - Expanded Tab right-click Floating Menu to include `New File`, `Reopen Closed Tab`, `Close`, `Close Other Tabs`, `Close Tabs to the Right` (with unsaved-changes modal confirmation), `Save`, `Save As ...`, and `Copy File Path`.
  - Added `Workspace::close_tabs_to_right`, Command Palette `Tab: Close Tabs to the Right`, and `pyro.workspace.close_tabs_to_right()`.
- **Editor Floating Menu (FTM) (`v0.4.4`):**
  - Right-clicking inside the editor opens a dark-themed Floating Menu (`Cut`, `Copy`, `Paste`, `Select All`, `Split into Lines`, `Toggle Comment`, `Find...`, `Command Palette...`), preserving existing single/multi selections when clicked inside a selection or moving the cursor when clicked outside.
  - Unified `floating_menu_layout` and `hit_floating_menu_item` helpers shared by both Tab FTM and Editor FTM.
- **Help Pulldown Menu (`v0.4.3`):**
  - Replaced the top-level `About` menu with a `Help` menu grouping utility and informational actions (`Command Palette...`, `Document Statistics`, `Toggle Menu Bar`, `Check for Updates...`, and `About pyro` at the bottom).
- **Check Update on Startup (`v0.4.2`):**
  - Silently checks GitHub Releases (`https://github.com/movablecode/pyro/releases/latest`) in a background thread on startup (`check_update_on_startup: true` in `pyro_settings.moon`), displaying `[Update: vX.Y.Z]` in the status bar and a clickable download modal when a newer release exists. Also available via `Help -> Check for Updates...` and the Command Palette (`Help: Check for Updates...`).
- **Unsaved Changes Confirmation Modal (`v0.4.1`):**
  - Closing a modified (`dirty`) tab (`Ctrl+W`, middle-click, Tab Floating Menu `Close`, `Close Other Tabs`) or quitting the application (`Quit` / window close button) with unsaved buffers now prompts with a dark-themed 3-button modal (`Save` / `Don't Save` / `Cancel`, shortcuts `Y/S/Enter`, `N/D`, `Esc/C`).
- **On-Demand Lazy PNT (Pyro Network Thread) & In-Process Pub/Sub (`v0.4.0`):**
  - Lazily spawns a dedicated OS thread running `tokio` (`current_thread` + `LocalSet`) and an independent PNT `LuaJIT` VM (with MoonScript + `__FFI`) **only** when a plugin first invokes `pyro.net.*` or `pyro.bus.*` (zero overhead during normal text editing).
  - Added `pyro.net.connect` (`raw`, `line`, `length_u16`, `length_u32` framing), `pyro.net.send`, `pyro.net.close`, and `pyro.net.is_active`.
  - Added `pyro.bus.publish`, `pyro.bus.subscribe` (with `*` and `prefix.*` wildcard matching), `pyro.bus.unsubscribe`, `NetValue` recursive Lua/Rust value bridge, and `AtomicBool` wake coalescing via `winit::EventLoopProxy`.

---

## [2026-12-01] — v0.3.31 ~ v0.3.58

### Added
- **Multi-Cursor & Multi-Selection:**
  - `Ctrl+D` (add next occurrence), `Ctrl+K, Ctrl+D` (skip & select next), `Alt+F3` (select all occurrences), `Ctrl+Shift+L` (split selection into lines), `Alt+Shift+Up/Down` / `Ctrl+Alt+Up/Down` (column cursors), `Ctrl+Click` (add cursor), `Esc` (collapse to primary cursor).
  - Simultaneous typing, `Backspace`, `Delete`, `Enter` (with per-line auto-indent), `Tab`, `←`/`→`, `Home`/`End`, `Ctrl+←`/`Ctrl+→`, multi-selection copy, and atomic Undo.
- **Sublime Text Navigation & Quick Pickers:**
  - `Ctrl+P`: Goto Anything fuzzy file picker across project folders (respecting exclude patterns).
  - `Ctrl+Shift+P`: Dedicated Command Palette with fuzzy subsequence ranking.
  - `Ctrl+R`: Goto Symbol in File (functions, structs, enums, traits, impls, classes, Markdown headings).
  - `Alt+Left` / `Alt+Right`: Cursor jump history across tabs and positions.
  - `Alt+1`..`Alt+9`: Quick tab switching.
  - `Ctrl+F2` / `F2` / `Shift+F2` / `Ctrl+Shift+F2`: Bookmarks with cyan gutter indicators.
- **Editing, Selection & Chord Shortcuts (`Ctrl+K` prefix):**
  - Auto-pairing & surround (`(`, `[`, `{`, `"`, `'`, `` ` ``), overtype skip, atomic empty-pair `Backspace`.
  - `Ctrl+K, Ctrl+B` (sidebar), `Ctrl+K, Ctrl+U/L/T` (Upper/Lower/Title case), `Ctrl+K, Ctrl+K/Backspace` (delete to line end/start), `Ctrl+K, Ctrl+C` (center cursor), `Ctrl+K, Ctrl+D` (skip next).
  - `Ctrl+Shift+Space` (progressive expand selection: word → line → indentation → all), `Ctrl+Shift+J` (expand to indentation), `Ctrl+T` (transpose characters / swap selections).
  - Line operations (`Ctrl+L`, `Ctrl+Shift+K`, `Ctrl+Shift+D`, `Ctrl+/`, `Alt+Up/Down`, `Ctrl+Shift+Up/Down`, `Ctrl+J`, `Ctrl+Enter`, `Ctrl+Shift+Enter`, `F9` sort, `Unique Lines`, `Reverse Lines`, `Title Case`, trim trailing whitespace).
  - Bracket matching highlight & `Ctrl+M` / `Ctrl+Shift+M` jump/select.
- **Find, Replace & View:**
  - `Ctrl+F`, `Ctrl+H`, `Ctrl+G`, `F3`/`Shift+F3` with `Alt+C` (`[Aa]`/`[aa]`) case-sensitivity toggle, `Alt+Enter` Find All (multi-cursor), and viewport match highlights.
  - `Alt+Z` Word Wrap toggle with horizontal scrolling (`scroll_x`), gutter-safe clipping, `Shift+MouseWheel` / touchpad horizontal scroll, and bottom horizontal scrollbar thumb.
  - Vertical 1px indent guides, current-line highlight, font zoom (`Ctrl+=`, `Ctrl+-`, `Ctrl+0`), `Ctrl+Shift+T` reopen closed tab, `File -> Save All`, `Close Other Tabs`.
  - Windows PowerShell helper script `sync_build.ps1`.
- **Undo / Redo:** Coalesced typing/backspace undo groups with clean-point `dirty` flag tracking.

### Performance
- Added `Buffer::edit_version` and cached `VisualRunInfo`, `line_starts`, `line_indents`, and `content_h` so cursor moves, scrolling, and hovers skip full-document text cloning and re-shaping.
- Cached tab bar (`cached_tab_titles`), sidebar (`cached_sidebar_key`, zero-clone `&ws.sidebar_items`), and status bar (`cached_status_key`) `TextBuffer` shaping.
- Switched `GpuState::render` viewport culling, `hit_test_editor`, and `find_visual_cursor` to `partition_point` O(log N) binary search.
- Added Plain-Text fast path in `SyntaxEngine::highlight` to bypass `set_rich_text()` span allocations on `.txt`/`.log` buffers.

### Changed & Fixed
- Updated About dialog (`Author: movablecode / BillyCrew Inc.`, `GitHub`, `https://www.billycrew.com/` clickable browser links, enlarged `560x280` modal with mouse-wheel scroll & scrollbar thumb) and `Cargo.toml` Apache-2.0 metadata.
- Fixed Windows `CRLF` (`\r\n`) rendering line-doubling in `cosmic-text` while preserving `\r\n` on save and atomic CRLF deletion.
- Fixed long-document tail text disappearing after window resize (`GpuState::resize` no longer overwrites `editor_buffer`/`gutter_buffer` with a bounded viewport height, invalidating `editor_cache_key` for a clean full-height re-shape instead).
- Fixed soft-wrap boundary vertical cursor navigation, `hit_test_editor` bottom clicks, scrollbar dragging, `Save` / `Save As` preview promotion and error handling, and eliminated all compiler warnings (50 passing tests).

---

## [2026-11-26] — v0.3.1 ~ v0.3.14

### Added
- Sublime Text-style layout (`Sidebar | Tab Bar + Editor`), sidebar tree (`Ctrl+B`), `.pyro-project.moon` project menus, Tab right-click Floating Menu, bottom Status Bar, mouse wheel & scrollbar dragging.
- Preview (`~`) vs promoted Open tab lifecycle and session persistence.
- Visual soft-wrap cursor navigation (`ArrowUp`/`ArrowDown` with `preferred_visual_x`, `Home`/`End` visual-first) and `--screenshot <path>` CLI export.
- **Virtual TUI Engine (`pyro.tui.*`, `pyro.fs.*`)** and `term_file_selector.moon` plugin (`Ctrl+Shift+O`), including independent OS window mode (`window = true`).
- Modal dialog drag-selection and clipboard copy button.

### Performance & Fixed
- Cached `editor_buffer` and `gutter_buffer` shaping across frames, added viewport Y-culling in `draw_text_buffer`, enabled `opt-level = 3` for `syntect`/`cosmic-text` in dev builds, and implemented incremental line-state syntax caching (`IncrementalHighlightCache`).
- Switched active build/launch to `--release` (`lto = true`).

---

## [2026-11-25] — v0.1.0 ~ v0.3.0

### Added & Changed
- Initial Rust + `winit` + `cosmic-text` + `ropey` + `mlua` (LuaJIT/FFI + MoonScript) editor core with tabs, workspaces, pulldown/collapsible menu bar (`Ctrl+Alt+M`), native file dialogs, and Korean IME support.
- Switched main renderer from `wgpu`+`glyphon` to `softbuffer`+`cosmic-text` CPU 2D blitting (~33MB footprint) with `pyro_settings.moon`, `pyro_keybindings.moon`, `pyro.*` plugin APIs, and `syntect` syntax highlighting.
