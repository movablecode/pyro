# Virtual TUI Subsystem (`pyro.tui`)

`pyro.tui` lets plugins render DOS / Turbo Pascal-inspired character-grid interfaces inside `pyro` overlays or independent tool windows.

## Methods

- `pyro.tui.open(opts)` — Opens a TUI window/overlay with options (`title`, `cols`, `rows`, `on_render`, `on_key`, etc.).
- `pyro.tui.close()` — Closes the active TUI window.
- `pyro.tui.size()` — Returns the current `{ cols, rows }` dimensions.
- `pyro.tui.clear(fg, bg)` — Clears the TUI buffer with foreground/background color indices (`0..15`).
- `pyro.tui.print(x, y, text, fg, bg)` — Draws text at 1-based `(x, y)` coordinates.
- `pyro.tui.fill(x, y, w, h, ch, fg, bg)` — Fills a rectangle with a character and color pair.
- `pyro.tui.box(x, y, w, h, fg, bg)` — Draws a box border.
- `pyro.tui.hline(x, y, len, fg, bg)` — Draws a horizontal line.
- `pyro.tui.vline(x, y, len, fg, bg)` — Draws a vertical line.

## Standard 16-Color Palette Indices

Plugins such as `term_file_selector.moon` use standard CGA/DOS color indices `0..15`:

| Index | Color | Index | Color |
| :--- | :--- | :--- | :--- |
| `0` | Black | `8` | Dark Gray |
| `1` | Blue | `9` | Light Blue |
| `2` | Green | `10` | Light Green |
| `3` | Cyan | `11` | Light Cyan |
| `4` | Red | `12` | Light Red |
| `5` | Magenta | `13` | Light Magenta |
| `6` | Brown | `14` | Yellow |
| `7` | Light Gray | `15` | White |
