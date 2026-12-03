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

## Timers & Redraw Scheduling

Plugins with idle animation (falling blocks, blinking cursors, clocks) use
interval timers instead of busy loops. Timer callbacks run on the plugin main
Lua VM from the window event loop; the window blocks until the next deadline,
so an idle editor costs nothing.

- `pyro.tui.set_interval(ms, callback)` — Registers a repeating timer and
  returns its numeric `id`.
  - `callback()` is invoked with **no arguments and no return value is used**.
  - `ms` is clamped to `16..60000` milliseconds (~60 FPS floor, 60 s cap).
  - First call fires one interval after registration; the clock is monotonic
    (unaffected by wall-clock changes). If the app was busy and ticks were
    missed, exactly **one** catch-up call runs — never a burst.
  - After every fired callback the window is redrawn automatically; draw into
    the TUI buffer inside the callback (`pyro.tui.print`, `fill`, `box`, ...).
  - If `callback` errors, it is reported once (stderr + `TUI Timer Error`
    alert modal) and that timer is **cancelled**; other timers keep running.
  - Timers are released automatically when the TUI closes (`pyro.tui.close()`
    or window close), when a new TUI session opens (`pyro.tui.open` clears
    stale timers first), and when the owning plugin is deactivated/reloaded.
- `pyro.tui.clear_interval(id)` — Cancels a timer; returns `true` if it
  existed, `false` otherwise.

Minimal falling-block tick:

```lua
local y = 0
pyro.tui.open({ cols = 21, rows = 21, title = "drop" })
local id = pyro.tui.set_interval(120, function()
  pyro.tui.clear()
  pyro.tui.print(10, y % 20, "O", 11, 1)
  y = y + 1
end)
-- stop early: pyro.tui.clear_interval(id)
```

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
