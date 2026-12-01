# Settings (`pyro_settings.moon`)

`pyro` stores user preferences in `pyro_settings.moon` (or legacy `pyro_settings.lua`) located alongside the `pyro` executable. Saving the settings file with `Ctrl+S` inside `pyro` applies changes immediately.

## Example `pyro_settings.moon`

```moonscript
-- pyro settings (save with Ctrl+S to apply immediately)
{
  font_family: "Fira Code"
  font_size: 16
  line_height: 24
  tab_size: 4
  show_line_numbers: true
  show_menu_bar: true
  show_sidebar: true
  word_wrap: true
  check_update_on_startup: true
  color_scheme: "base16-ocean.dark"
  theme: "Pyro Dark"
  -- Linear RGB background color
  bg_r: 0.015
  bg_g: 0.017
  bg_b: 0.02
  -- Cursor RGB color
  cursor_r: 0.95
  cursor_g: 0.8
  cursor_b: 0.35
}
```

## Available Options

| Key | Default | Description |
| :--- | :--- | :--- |
| `font_family` | `"Fira Code"` | Editor monospace font family |
| `font_size` | `16.0` | Font size in points (zoom clamps between `9.0` and `36.0`) |
| `line_height` | `24.0` | Line height in pixels |
| `tab_size` | `4` | Number of spaces per tab stop |
| `show_line_numbers` | `true` | Show gutter line numbers |
| `show_menu_bar` | `true` | Show top menu bar |
| `show_sidebar` | `true` | Show workspace folder sidebar |
| `word_wrap` | `true` | Enable soft word wrapping |
| `check_update_on_startup` | `true` | Check for newer GitHub releases on startup |
| `color_scheme` | `"base16-ocean.dark"` | Syntax highlighting color scheme |
| `theme` | `"Pyro Dark"` | UI chrome theme name |
| `bg_r`, `bg_g`, `bg_b` | `0.015, 0.017, 0.020` | Editor canvas linear RGB background color |
| `cursor_r`, `cursor_g`, `cursor_b` | `0.95, 0.80, 0.35` | Caret RGB color |
