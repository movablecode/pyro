# View & Theme API

## `pyro.view`

Control editor UI chrome, zoom, word wrap, and syntax highlighting.

- `pyro.view.sidebar()` / `pyro.view.set_sidebar(visible)` / `pyro.view.toggle_sidebar()`
- `pyro.view.menu_bar()` / `pyro.view.set_menu_bar(visible)` / `pyro.view.toggle_menu_bar()`
- `pyro.view.line_numbers()` / `pyro.view.set_line_numbers(visible)` / `pyro.view.toggle_line_numbers()`
- `pyro.view.toggle_word_wrap()`
- `pyro.view.zoom_in()` / `pyro.view.zoom_out()` / `pyro.view.zoom_reset()`
- `pyro.view.reload_syntax()`

---

## `pyro.theme`

Inspect and switch UI themes and syntax color schemes at runtime.

- `pyro.theme.list_ui_themes()`
- `pyro.theme.get_ui_theme()` / `pyro.theme.set_ui_theme(name)`
- `pyro.theme.list_schemes()`
- `pyro.theme.get_color_scheme()` / `pyro.theme.set_color_scheme(name)`
