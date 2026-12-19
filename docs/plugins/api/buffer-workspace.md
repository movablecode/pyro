# Buffer & Workspace API

## `pyro.buffer`

Manipulate the active editor buffer, cursors, selections, and lines.

> When the active tab is a terminal or Workarea TUI tab (it owns no text buffer), all `pyro.buffer.*` calls operate on the nearest editor tab instead — scanning outwards from the active tab, backwards first — so a plugin running from its own workarea tab can still read and insert into the user's file (v0.7.1). If no editor tab exists, the calls behave as before (empty results / no-op).

### Text & File State
- `pyro.buffer.path()` — Returns the file path of the active buffer (or `nil`).
- `pyro.buffer.is_dirty()` — Returns `true` if the buffer has unsaved changes.
- `pyro.buffer.save()` — Saves the active buffer.
- `pyro.buffer.get_text()` / `pyro.buffer.set_text(text)`
- `pyro.buffer.get_line(line)` / `pyro.buffer.set_line(line, text)`
- `pyro.buffer.line_count()`
- `pyro.buffer.get_selection()`
- `pyro.buffer.insert(text)` / `pyro.buffer.replace_selection(text)` *(also aliased as `pyro.insert`)*

### Cursors & Selections
- `pyro.buffer.cursor()` / `pyro.buffer.set_cursor(line, col)`
- `pyro.buffer.cursor_count()`
- `pyro.buffer.add_cursor_up()` / `pyro.buffer.add_cursor_down()`
- `pyro.buffer.select_line()`
- `pyro.buffer.split_selection_into_lines()`
- `pyro.buffer.select_all_occurrences()`
- `pyro.buffer.expand_selection()` / `pyro.buffer.expand_selection_to_indentation()`
- `pyro.buffer.jump_to_matching_bracket()` / `pyro.buffer.select_to_matching_bracket()`

### Line & Text Transformations
- `pyro.buffer.insert_line_above()` / `pyro.buffer.insert_line_below()`
- `pyro.buffer.delete_line()` / `pyro.buffer.delete_to_line_start()` / `pyro.buffer.delete_to_line_end()`
- `pyro.buffer.duplicate_line()` / `pyro.buffer.move_line_up()` / `pyro.buffer.move_line_down()`
- `pyro.buffer.join_lines()` / `pyro.buffer.sort_lines()` / `pyro.buffer.reverse_lines()` / `pyro.buffer.unique_lines()` / `pyro.buffer.wrap_lines()`
- `pyro.buffer.indent_lines()` / `pyro.buffer.unindent_lines()` / `pyro.buffer.reindent_lines()` / `pyro.buffer.paste_and_indent()`
- `pyro.buffer.toggle_comment()` / `pyro.buffer.trim_trailing_whitespace()` / `pyro.buffer.transpose()`
- `pyro.buffer.to_uppercase()` / `pyro.buffer.to_lowercase()` / `pyro.buffer.to_title_case()`

### Undo & Bookmarks
- `pyro.buffer.undo()` / `pyro.buffer.redo()`
- `pyro.buffer.toggle_bookmark()` / `pyro.buffer.next_bookmark()` / `pyro.buffer.prev_bookmark()` / `pyro.buffer.clear_bookmarks()`

---

## `pyro.workspace`

Manage open tabs and workspace project folders.

### Tabs
- `pyro.workspace.open(path)` — Open a file in a tab.
- `pyro.workspace.new_tab()`
- `pyro.workspace.active_tab()` / `pyro.workspace.tab_count()`
- `pyro.workspace.next_tab()` / `pyro.workspace.prev_tab()`
- `pyro.workspace.move_tab_left()` / `pyro.workspace.move_tab_right()`
- `pyro.workspace.close_tab()` / `pyro.workspace.close_other_tabs()` / `pyro.workspace.close_tabs_to_right()`
- `pyro.workspace.reopen_closed_tab()`
- `pyro.workspace.save_all()`

### Folders & Project
- `pyro.workspace.folders()` — List workspace folders.
- `pyro.workspace.add_folder(path)` / `pyro.workspace.remove_folder(path)`
- `pyro.workspace.project_root()`
