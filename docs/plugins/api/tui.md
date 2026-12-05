# Virtual TUI Subsystem (`pyro.tui`)

`pyro.tui` lets plugins render DOS / Turbo Pascal-inspired character-grid interfaces inside `pyro` overlays or independent tool windows.

> **Two TUI kinds.** `pyro.tui.open { kind = "popup" }` opens a fixed-grid
> **Popup TUI** (its own OS window or a centered overlay; the default when no
> `kind` is passed). `kind = "workarea"` opens a tab-filling **Workarea TUI**
> with `on_input` / `on_resize` / `on_close` (the alias of `pyro.term.create`).
> The `pyro.tui.*` draw calls below paint the Popup TUI grid; a Workarea TUI
> draws via `pyro.term.write`. See [TUI Kinds](/plugins/tui-kinds) for the
> full comparison and minimal examples of each.

## Methods

- `pyro.tui.open(opts[, on_key])` — Opens a **Popup TUI** with options (`title`, `cols` (20..200, default 88), `rows` (10..80, default 26), `window` (own OS window vs overlay), `context`, `on_key`), or — with `kind = "workarea"` — a **Workarea TUI** tab (returns its tab id). Unknown kinds error instead of silently opening a popup.
- `pyro.tui.close()` — Closes the active TUI window.
- `pyro.tui.size()` — Returns the current `{ cols, rows }` dimensions.
- `pyro.tui.size_px()` — Returns `w, h, cell_w, cell_h`: the TUI's extent in **logical pixels** and the pixel size of one cell (currently `8.4 x 20`), for laying out the pixel layer.
- `pyro.tui.clear(fg, bg)` — Clears the TUI buffer with foreground/background colors (palette index `0..15` or `"#rrggbb"`; defaults `7`/`1`).
- `pyro.tui.print(x, y, text, fg, bg)` — Draws text at 1-based `(x, y)` coordinates.
- `pyro.tui.fill(x, y, w, h, ch, fg, bg)` — Fills a rectangle with a character and color pair.
- `pyro.tui.box(x, y, w, h, fg, bg)` — Draws a box border.
- `pyro.tui.hline(x, y, len, fg, bg)` — Draws a horizontal line.
- `pyro.tui.vline(x, y, len, fg, bg)` — Draws a vertical line.
- `pyro.tui.rgb(r, g, b)` — Returns an RGB color as a `"#rrggbb"` string (channels clamped to `0..255`), accepted everywhere a color is. See [Truecolor Colors](#truecolor-colors).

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

## Truecolor Colors

Every color argument (`fg`/`bg` on `print`/`fill`/`box`/`clear`, `fg` on
`hline`/`vline`) accepts either kind:

- **Number** `0..15` — a palette index, resolved at paint time, so palette
  colors keep following the theme. This is what every pre-truecolor plugin
  already passes; nothing about those calls changes.
- **String** `"#rrggbb"` — a fixed RGB triple (case-insensitive). RGB colors
  are *not* themeable: they render exactly as written.

`pyro.tui.rgb(r, g, b)` builds the string form from numbers — useful when a
color is computed (e.g. a price-change heat scale):

```lua
local gain  = pyro.tui.rgb(86, 211, 100)   -- "#56d364"
local loss  = "#f85149"
pyro.tui.print(1, 1, "+2.4%", gain, "#000000")
pyro.tui.print(1, 2, "-1.1%", loss, 1)     -- RGB fg on a palette bg is fine
```

Anything else (a table, `"red"`, a malformed hex like `"#ff88"`) raises a Lua
error instead of silently painting black, so typos surface immediately.

## Pixel Layer

Cells cover text; charts need pixels. `pyro.tui.px.*` records a per-frame
**command list** drawn after the character cells, in **logical pixels**
relative to the TUI origin (DPI scaling happens inside the renderer — you
never multiply by the scale factor). The list is stateless like the grid:
`pyro.tui.clear()` drops it together with the cells, so the redraw loop
stays *clear -> draw*.

- `pyro.tui.px.rect(x, y, w, h[, color])` — 1px rectangle outline.
- `pyro.tui.px.fill_rect(x, y, w, h[, color])` — filled rectangle.
- `pyro.tui.px.line(x1, y1, x2, y2[, color])` — straight line.
- `pyro.tui.px.circle(cx, cy, r[, color])` — circle outline.
- `pyro.tui.px.text(x, y, text[, size][, color])` — pixel-space text
  (`size` in px, default `16`), for labels between grid rows.

Colors accept everything cell colors accept — palette index, `"#rrggbb"`, or
`pyro.tui.rgb(...)` — and default to palette `7` when omitted. Coordinates
must be finite numbers; `NaN`/`inf` raises instead of poisoning the frame.
Commands that fall completely outside the TUI are dropped when drawn; the
renderer clips the rest to the TUI's rect.

```lua
pyro.tui.clear()
-- ... paint the cell table (prices, headers) first ...
local w, h = pyro.tui.size_px()
pyro.tui.px.line(0, h * 0.6, w, h * 0.6, 8)          -- axis
local prev
for i, price in ipairs(prices) do
  local x = (i - 1) * w / (#prices - 1)
  local y = h - (price - lo) / (hi - lo) * h * 0.4
  if prev then pyro.tui.px.line(prev[1], prev[2], x, y, "#56d364") end
  prev = { x, y }
end
```


## Text Rendering (glyph cache)

Popup TUIs and Workarea TUIs (terminal tabs) draw on a fixed monospace grid
(cell = 8.4 x 20 logical px, Fira Code 14 px). Text is **not shaped per
frame**: each distinct `(char, style, font size, DPI scale, quarter-pixel x
phase)` is rasterized once into a small coverage bitmap, kept in a bounded LRU
cache (8192 glyphs / 16 MiB cap, typically well under 100 KiB in use), and
blitted per cell with the cell's colour. Consequences for plugins:

- Redrawing a TUI every frame (`set_interval`, immediate-mode boards/charts)
  costs blits, not text layout; a warm 80x24 repaint is ~4x faster (about 2x at 2.0 HiDPI scale) than the
  old per-span shaping.
- Every character owns its cell: glyph *i* of a row sits at `col * 8.4` px,
  so text lines up exactly with cell backgrounds, boxes and lines. CJK /
  full-width characters take **2 cells**; fallback fonts (e.g. a CJK face) are
  chosen once, at rasterization time, exactly as before.
- Palette colours still resolve at paint time (themeable); `"#rrggbb"` is
  literal. The cache stores colour-free coverage, so colour changes are free.
- A DPI/scale change invalidates the cached rasters of the old scale; a
  different font family drops the whole cache.
- OpenType ligatures that would span several cells are not applied (a
  terminal grid cannot ligate); none of the bundled monospace faces ligated in
  TUI text before.
