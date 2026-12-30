# Virtual TUI Subsystem (`pyro.tui`)

`pyro.tui` lets plugins render DOS / Turbo Pascal-inspired character-grid interfaces inside `pyro` overlays or independent tool windows.

> **Two TUI kinds.** `pyro.tui.open { kind = "popup" }` opens a fixed-grid
> **Popup TUI** (its own OS window or a centered overlay; the default when no
> `kind` is passed). `kind = "workarea"` opens a tab-filling **Workarea TUI**
> with `on_input` / `on_resize` / `on_close` (the alias of `pyro.term.create`).
> The `pyro.tui.*` draw calls below paint the Popup TUI grid; a Workarea TUI
> draws via `pyro.term.write`. See [TUI Kinds](/plugins/tui-kinds) for the
> full comparison and minimal examples of each.

> **New in 0.6:** truecolor cells, glyph-cache text and the `pyro.tui.px.*`
> pixel layer. [What's new in 0.6](/plugins/whats-new-0.6) summarizes them with
> migration notes; [tui-chart-demo](/plugins/tui-chart-demo) is the worked
> example (a quote board with a live pixel chart).

## Methods

- `pyro.tui.open(opts[, on_key])` — Opens a **Popup TUI** with options (`title`, `cols` (20..200, default 88), `rows` (10..80, default 26), `window` (own OS window vs overlay), `context`, `on_key`, `on_mouse`), or — with `kind = "workarea"` — a **Workarea TUI** tab (returns its tab id). Unknown kinds error instead of silently opening a popup.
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
- `pyro.tui.rgba(r, g, b, a)` — Like `rgb`, plus an opacity `a` in `0.0..1.0`; returns `"#rrggbbaa"`. Only the [pixel layer](#pixel-layer) honors alpha. See [Alpha](#alpha).
- `pyro.tui.px.*` — the anti-aliased pixel layer (shapes, polylines, rounded rects, alpha, PNG images). See [Pixel Layer](#pixel-layer). A Workarea TUI gets the same calls from `pyro.term.px(id)`.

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

Shapes are rasterized **anti-aliased** on the CPU with
[tiny-skia](https://github.com/linebender/tiny-skia) and composited over the
cells in command order (text prims too — a later shape covers an earlier
label and vice versa). A frame with an empty list pays nothing: no layout, no
pixmap. The list is clipped to the TUI's rect; commands completely outside
are dropped.

Cost (optimized build, 120x36-cell TUI = 1008 x 720 logical px): a chart-like
list of two 200-point polylines, 60 bars and 8 grid lines adds about
**3.8 ms per frame at scale 1 and 9.7 ms at scale 2** on top of the cell
paint — comfortably inside a 30 fps redraw budget. Cost scales with the
covered pixel area, not with the command count.

Basic shapes (since the first pixel-layer release):

- `pyro.tui.px.rect(x, y, w, h[, color])` — 1px rectangle outline (pixel-crisp, not anti-aliased).
- `pyro.tui.px.fill_rect(x, y, w, h[, color])` — filled rectangle (integer rects are pixel-crisp; fractional edges are anti-aliased).
- `pyro.tui.px.line(x1, y1, x2, y2[, color[, width]])` — anti-aliased straight line. `width` is in logical px; omitted or `0` = a 1 *physical* pixel hairline (always crisp, also on HiDPI). Axis-aligned lines are pixel-snapped so a 1px grid line is one solid pixel row, not two half-gray ones.
- `pyro.tui.px.circle(cx, cy, r[, color])` — anti-aliased circle outline, 1 physical px.
- `pyro.tui.px.text(x, y, text[, size[, color]])` — pixel-space text
  (`size` in px, default `16`), for labels between grid rows.

New with tiny-skia (g-04):

- `pyro.tui.px.fill_circle(cx, cy, r[, color])` — filled anti-aliased circle (dots, markers, discs).
- `pyro.tui.px.round_rect(x, y, w, h, radius[, color[, width]])` — rounded-rectangle outline. The stroke is drawn **inside** the given rect (CSS border-box), so integer rects and widths stay crisp. `width` in logical px (omitted/`0` = 1 physical px). `radius` is clamped to half the shorter side (a pill). A ring is `round_rect(cx - r, cy - r, 2 * r, 2 * r, r, color, width)`.
- `pyro.tui.px.fill_round_rect(x, y, w, h, radius[, color])` — filled rounded rectangle (badges, cards, panels).
- `pyro.tui.px.polyline(points[, color[, width[, closed]]])` — stroked line through many points; `closed = true` also joins the last point back to the first (polygon outline). Round joins, round caps once `width >= 2` physical px. `points` is either a flat array `{x1, y1, x2, y2, ...}` (cheapest — use this for chart series) or an array of pairs `{ {x1, y1}, {x2, y2}, ... }`. Up to 100000 points; an odd flat count or a non-number raises.
- `pyro.tui.px.fill_polygon(points[, color])` — filled polygon (same `points` spellings; implicitly closed, non-zero winding) — area charts, arrows.
- `pyro.tui.px.image(src, x, y[, w[, h[, alpha[, opts]]]])` — draws a PNG or WebP (see [Images](#images)); returns `true`, or `false, message` when the image can't be used. `opts` is an optional table with multiplicative lighting fields `{ gain = 1.0, tint = "#rrggbb" }`.
- `pyro.tui.px.load_image(path)` — loads/decodes a PNG once and returns `handle, width, height` (or `nil, message`).
- `pyro.tui.px.free_image(handle)` — releases a handle (returns `true` if it was live).
- `pyro.tui.px.clear()` — drops only the pixel list (cells stay); `pyro.tui.clear()` still drops both.
- `pyro.tui.px.size()` — logical `w, h` of the area the commands are relative to (same numbers as `pyro.tui.size_px()` for a Popup TUI).

Colors accept everything cell colors accept — palette index, `"#rrggbb"`, or
`pyro.tui.rgb(...)` — plus alpha (below), and default to palette `7` when
omitted. Coordinates must be finite numbers with magnitude at most
`1000000`; `NaN`/`inf`/out-of-range raises instead of poisoning the frame. A
single TUI holds at most 200000 pixel commands per frame (`clear()` resets).

```lua
pyro.tui.clear()
-- ... paint the cell table (prices, headers) first ...
local w, h = pyro.tui.size_px()
local px = pyro.tui.px
px.fill_round_rect(0, h * 0.5, w, h * 0.5, 10, "#161b22")   -- panel
px.line(0, h * 0.75, w, h * 0.75, "#ffffff26")                -- grid line (alpha)
local flat = {}
for i, price in ipairs(prices) do
  flat[#flat + 1] = (i - 1) * w / (#prices - 1)
  flat[#flat + 1] = h - (price - lo) / (hi - lo) * h * 0.4
end
px.polyline(flat, "#56d364", 2)                               -- 2px AA series
px.fill_circle(flat[#flat - 1], flat[#flat], 4, "#56d364")   -- last-price dot
```

### Alpha

Pixel-layer colors may carry opacity: write `"#rrggbbaa"` (e.g.
`"#56d36433"` = 20% green) or use `pyro.tui.rgba(r, g, b, a)` with
`a` in `0.0..1.0`. Palette indices and `"#rrggbb"` stay fully opaque, and
existing calls are unaffected. Translucent shapes blend over whatever is
below them (cells, earlier shapes, other alpha shapes). `image` takes its
opacity as a 6th argument. Cell colors (`print`, `fill`, ...) remain strict
`"#rrggbb"` — an 8-digit string there is still an error. **Limitation:** the
alpha of a `text` command is not applied (pixel text is always opaque); use an
alpha-free color or draw a translucent shape behind it.

### Images

`image(src, x, y[, w[, h[, alpha[, opts]]]])` draws a PNG or WebP into the logical rect
`(x, y, w, h)`. `src` is a path string or a `load_image` handle. With neither
`w` nor `h` the image is drawn at its natural pixel size in logical px; with
one of them the other follows the aspect ratio. Scaling is bilinear;
transparency in the image blends over the layer below. The optional 7th
argument `opts` supports multiplicative dynamic lighting: `opts.gain`
(number `>= 0`, default `1.0`) scales RGB brightness, and `opts.tint`
(`"#rrggbb"` / `"#rrggbbaa"`, default white) multiplies RGB color. Final
pixel RGB is `clamp(sprite_rgb * tint_rgb * gain, 0, 255)` (cached per
`(image, tint, gain)`); alpha is multiplied by `alpha`.

- **Sandboxed paths.** Only `.png` files whose real path (symlinks and `..`
  resolved) lies under the plugins directory or the current working
  directory (the project) are readable; anything else returns
  `false, "permission denied: ..."`. Relative paths resolve against the
  working directory. Files over 16 MiB or larger than 4096 x 4096 px are
  refused.
- **Decode cache.** Each file is decoded once into a bounded in-memory cache
  (64 images / 96 MiB, least-recently-used out) and re-decoded automatically
  when its mtime or size changes — calling `image(path, ...)` every frame
  is cheap. `load_image` handles (at most 64 live) additionally pin an image
  so the lookup is a table index; free them with `free_image`.
- A bad source type or a non-positive size raises; a missing/denied/corrupt
  file never raises (`false, message`) so a plugin can fall back to drawing a
  shape instead.

### Workarea TUI

A Workarea TUI (`pyro.tui.open { kind = "workarea" }` / `pyro.term.create`)
has its own pixel layer, drawn over the tab's cells and glyphs (under the
cursor and scrollbar) and clipped to the cell grid
`cols * 8.4` x `rows * 20` logical px at the tab's origin:

```lua
local id = pyro.tui.open { kind = "workarea", title = "chart",
  on_resize = function(id, cols, rows) redraw(id, cols, rows) end }
local function redraw(id, cols, rows)
  local px = pyro.term.px(id)       -- same functions as pyro.tui.px
  px.clear()                        -- (or pyro.term.clear(id), which also clears the cells)
  local w, h = px.size()            -- == cols * 8.4, rows * 20
  px.polyline({0, h, w * 0.5, h * 0.2, w, h * 0.6}, "#56d364", 2)
end
```

`pyro.term.px(id)` returns the table (errors for an unknown tab; once the tab
is closed its table's calls raise). `px.clear()` and `pyro.term.clear(id)`
both drop the layer; `pyro.term.write` does not touch it, so a text-only
update keeps the chart. The list lives with the tab: switching tabs and back
shows it again, no redraw needed.

### Structured Keyboard Input (`pyro.term.on_key`)

Workarea TUI tabs can subscribe to structured key events **before** terminal
byte encoding via `pyro.term.on_key(id, fn|nil)` or the `on_key = fn` option
in `pyro.tui.open { kind = "workarea", ... }` / `pyro.term.create`. This lets
plugins handle `Ctrl+0`, `Ctrl+-`, `Ctrl++`, `Ctrl+9`, and other modified keys
that have no VT100 byte representation.

- Event table matches Popup TUI `on_key`: `{ key, text?, ctrl, shift, alt, pressed }`.
- Return `true` to consume the event and suppress byte forwarding to `on_input`.
- Return `false` or `nil` (or omit `on_key`) to preserve existing terminal behavior.
- Errors are logged to stderr and surfaced once via a `TUI Plugin Error` alert.

### Migration notes (pixel layer in development builds -> 0.6.0)

These only matter if you tried the pixel layer in a development build before
0.6.0; the first public release to contain it is 0.6.0. See also
[What's new in 0.6](/plugins/whats-new-0.6#migration-notes).

- Outlines/lines/circles are now anti-aliased (they used to be integer
  Bresenham dots); hairlines stay 1 physical px wide (axis-aligned ones are
  pixel-snapped, so grid lines stay crisp) and the `rect` outline keeps its old
  crisp 4-bar geometry.
- Colors are now exact: the first development build of the pixel layer brightened every
  color (an `"#161b22"` panel came out gray-blue) because already-sRGB bytes
  went through a linear-to-sRGB conversion. Charts tuned against that look
  will appear darker/more saturated now — that is the color you asked for.


## Mouse Input

*New in 0.7.* A TUI can subscribe to the mouse. Nothing changes for a TUI that
does not: no `on_mouse` means no events and no routing work (one nil check), the
editor keeps its own mouse behavior, and PTY terminal tabs (SSH, local shells)
keep selection / paste exactly as before.

| Kind | Subscribe | Unsubscribe |
| :--- | :--- | :--- |
| Popup TUI | `pyro.tui.open { ..., on_mouse = fn }` | close / reopen the popup without `on_mouse` |
| Workarea TUI | `pyro.term.on_mouse(id, fn[, { hover = true }])` (or `on_mouse = fn` in the `pyro.term.create` / `pyro.tui.open { kind = "workarea" }` options) | `pyro.term.on_mouse(id, nil)` |

`pyro.term.on_mouse(id, fn[, opts])` registers or **replaces** the callback and
returns `true`; it raises on an unknown tab id (like `pyro.term.px`). Passing
`{ hover = true }` as the optional third argument opts the Workarea TUI tab
in to unpressed cursor motion (`"move"`) and exit (`"leave"`) events; omitting
it (or passing `{ hover = false }`) keeps the default behavior with no hover
events. Plugins can feature-test hover support with `pyro.term.has_hover`
(`true` when supported, `nil` on older pyro builds). The callback
receives exactly one argument, the event table, and runs in the same VM and
event-loop context as `on_key`. If it raises, the error goes to stderr and a
`TUI Plugin Error` alert is shown **once** per subscription; the session keeps
running and later errors are only logged.

### The event table

```
ev.type    "press" | "release" | "drag" | "wheel" | "move" | "leave"
ev.col     integer, 1-based cell column inside the grid (clamped to 1..cols)
ev.row     integer, 1-based cell row (clamped to 1..rows)
ev.button  "left" | "right" | "middle"      (nil for "wheel" / "move" / "leave")
ev.px_x    number, logical px from grid origin ("move" only; absent otherwise)
ev.px_y    number, logical px from grid origin ("move" only; absent otherwise)
ev.dx      wheel horizontal delta in lines  ("wheel" only; absent otherwise)
ev.dy      wheel vertical delta in lines    ("wheel" only; positive = wheel up)
ev.shift   boolean
ev.ctrl    boolean
ev.alt     boolean
```

Coordinates are in **cells of that TUI's grid** (the same 1-based `(x, y)` the
`pyro.tui.print` calls use), never window pixels. Pixel-precise plugins can
multiply by the cell size from `pyro.tui.size_px()` (`8.4 x 20` logical px).

### When events are delivered

- **press** — a button goes down while the pointer is inside the grid.
- **drag** — the pointer moves to a new position inside the grid **while a
  button is held** (between a delivered `press` and its `release`). Motion
  outside the grid is not delivered.
- **move** — *(opt-in Workarea TUI via `{ hover = true }`)* the pointer moves
  inside the grid while no button is held. Repeated moves within the same cell
  are coalesced. Includes grid-relative logical coordinates `px_x` and `px_y`.
  If the callback does not modify the terminal screen (bytes, pixel layer, or
  title), no redraw is triggered.
- **leave** — *(opt-in Workarea TUI via `{ hover = true }`)* the pointer leaves
  the grid or OS window after hovering a cell (`col`/`row` hold the last hovered
  cell).
- **release** — the held button comes up. It is always delivered, wherever the
  pointer is; `col`/`row` are clamped into the grid so a drag never loses its end.
- **wheel** — scrolling while the pointer is inside the grid. `LineDelta`
  wheels report lines; pixel-precision touchpads are converted with the cell
  height (`pixels / 20`), so `dy` may be fractional.

One button is tracked at a time: a second button pressed during a hold is
ignored. Events are not coalesced; throttle by cell change in the plugin if you
only care about cell transitions.

### Where events go

- **Popup TUI in its own window** — the pointer position inside that window,
  relative to the grid (which is centered in the window).
- **Popup TUI overlay** — the centered overlay in the main window. Clicks
  *outside* the overlay are not delivered to the plugin, and delivering events never
  changes what the editor does with them.
- **Workarea TUI** — only the **active** tab, and only if it has a subscriber,
  using the same grid origin as the terminal-tab click mapping. A delivered
  event is consumed: the tab does not also start a text selection or paste.
  Positions outside the tab's grid (sidebar, tab bar, status bar) are not delivered.

### Example

```moonscript
-- Popup TUI: click to toggle cells, drag to paint.
cells = {}
paint = (c, r, on) -> cells["#{c},#{r}"] = on or nil

pyro.tui.open
  title: "paint"
  cols: 40
  rows: 12
  on_key: (ev) -> pyro.tui.close! if ev.key == "Escape"
  on_mouse: (ev) ->
    switch ev.type
      when "press"
        paint ev.col, ev.row, ev.button == "left"
      when "drag"
        paint ev.col, ev.row, ev.button == "left"
      when "wheel"
        -- ev.dy > 0: wheel up
        nil
    pyro.tui.print ev.col, ev.row, (cells["#{ev.col},#{ev.row}"] and "#" or "."), 7, 1
```

```lua
-- Workarea TUI tab (degrades gracefully on pyro < 0.7).
local id = pyro.term.create({ title = "board", on_input = function() end })
if pyro.term.on_mouse then
  pyro.term.on_mouse(id, function(ev)
    if ev.type == "press" and ev.button == "left" then
      pyro.term.write(id, ("\27[%d;%dH*"):format(ev.row, ev.col))
    end
  end)
else
  -- keyboard-only fallback: pyro < 0.7 has no mouse API
end
```

Plugins that need the API should declare `min_pyro: "0.7.0"` or feature-test
`pyro.term.on_mouse ~= nil` as above. See also
[TUI Kinds](/plugins/tui-kinds#mouse-input).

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

## See also

- [What's new in 0.6](/plugins/whats-new-0.6) — overview and migration notes
- [TUI Kinds: Popup vs Workarea](/plugins/tui-kinds)
- [Mouse Input](#mouse-input) — `on_mouse` / `pyro.term.on_mouse(id, fn)` (0.7)
- [Example Plugin: tui-chart-demo](/plugins/tui-chart-demo) — truecolor cells + `pyro.term.px(id)` chart, end to end
- [Terminal, SSH & SFTP](/plugins/api/term-ssh-sftp) — `pyro.term.px(id)` / `pyro.term.clear(id)`
