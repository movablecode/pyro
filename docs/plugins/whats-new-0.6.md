# What's new in 0.6

pyro 0.6.0 is the **TUI graphics** release. The Popup and Workarea TUIs can now
draw immediate-mode quote boards and charts: fixed RGB colors in cells, a much
cheaper text path for per-frame redraws, and a pixel layer with anti-aliased
vector shapes drawn on top of the character grid. Everything is CPU-rendered
(no GPU requirement) and everything is opt-in — **existing plugins keep working
unchanged**.

The worked example is the bundled
[tui-chart-demo](/plugins/tui-chart-demo) plugin: a fake-quote board with a
truecolor cell table, a pixel-layer price line, volume bars and axis labels.
Run it from the Command Palette (**Plugins: TUI Chart Demo (fake quote board)**).

## Highlights

| Change | Why it matters | Reference |
| :--- | :--- | :--- |
| **Truecolor cells** — `"#rrggbb"` strings and `pyro.tui.rgb(r, g, b)` next to the 16 palette indices | Price heat scales, brand colors, anything a 16-color palette cannot express | [Truecolor Colors](/plugins/api/tui#truecolor-colors) |
| **Glyph-cache text** — each glyph is rasterized once and blitted per cell | Redrawing a TUI every frame no longer re-shapes text: a warm 80x24 repaint is about 4x faster at scale 1 and about 2x at scale 2 | [Text Rendering](/plugins/api/tui#text-rendering-glyph-cache) |
| **Pixel layer** — `pyro.tui.px.*` (Popup TUI) and `pyro.term.px(id)` (Workarea TUI) | Charts, sparklines, gauges and images between and over cells, in logical pixels, DPI handled for you | [Pixel Layer](/plugins/api/tui#pixel-layer) |
| **Anti-aliased shapes via tiny-skia** — lines with width, polylines, polygons, rounded rects, circles, alpha, PNG images | Smooth chart series instead of Bresenham dots; translucent grid lines and area fills | [Pixel Layer](/plugins/api/tui#pixel-layer), [Alpha](/plugins/api/tui#alpha), [Images](/plugins/api/tui#images) |
| **`pyro.tui.size_px()`** | Lay out the pixel layer without hard-coding the cell metrics | [Methods](/plugins/api/tui#methods) |

A chart-like frame (two 200-point polylines, 60 bars, 8 grid lines on a 120x36
TUI) costs about 3.8 ms at scale 1 and 9.7 ms at scale 2 on top of the cell
paint, well inside a 30 fps redraw budget; a frame with no pixel commands pays
nothing.

## New API at a glance

Colors (cells and pixel layer):

- `pyro.tui.rgb(r, g, b)` -> `"#rrggbb"`
- `pyro.tui.rgba(r, g, b, a)` -> `"#rrggbbaa"` (`a` in `0.0..1.0`; pixel layer only)
- `pyro.tui.size_px()` -> `w, h, cell_w, cell_h` (logical px)

Pixel layer (`pyro.tui.px.*`, or the same table from `pyro.term.px(id)`):

- Outlines and fills: `rect`, `fill_rect`, `circle`, `fill_circle`, `round_rect`, `fill_round_rect`
- Lines: `line` (optional width), `polyline` (flat or pair arrays, optional closed), `fill_polygon`
- Text: `text`
- Images: `image`, `load_image`, `free_image` (PNG only, sandboxed to the plugins dir and the project)
- Bookkeeping: `clear`, `size`

`pyro.term.clear(id)` also drops a Workarea TUI's pixel layer. Full signatures
and limits are in the [Virtual TUI API](/plugins/api/tui); the Workarea entry
points are in [Terminal, SSH & SFTP](/plugins/api/term-ssh-sftp) and
[TUI Kinds](/plugins/tui-kinds).

## Migration notes

**If you only use the existing cell API, there is nothing to do.**

- **Palette indices are unchanged.** Numbers `0..15` still resolve through the
  themeable 16-color palette at paint time (the historical masking of the
  index is kept), so theme switches still recolor existing plugins. Only the
  new `"#rrggbb"` colors are fixed and never re-toned.
- **Colors are validated.** A malformed color (`"red"`, `"#ff88"`, a table, a
  boolean) now raises a Lua error instead of painting black. Plugins that only
  pass numbers and well-formed hex strings are unaffected.
- **Text sits exactly on the grid.** Glyph *i* of a row is placed at
  `col * 8.4` px. The previous span layout drifted by roughly 0.03 px per
  column, so very wide rows can shift by a sub-pixel amount compared with
  0.5.x. CJK / full-width characters still take two cells; ligatures that
  would span cells are not applied (a terminal grid cannot ligate).
- **Colors in the pixel layer are exact.** During 0.6 development the first
  pixel-layer build converted already-sRGB bytes through a linear-to-sRGB
  step, which **brightened every pixel-layer color** (a `"#161b22"` panel came
  out gray-blue). That is fixed: colors now render as written. If you tuned a
  chart against a development build of the pixel layer, it will look darker and
  more saturated now — retune the colors, not the code.
- **Lines and circles are anti-aliased.** The early pixel layer drew integer
  Bresenham dots. Hairlines (no width) stay one *physical* pixel wide, and
  axis-aligned ones are pixel-snapped so a 1 px grid line is one solid row;
  the `rect` outline keeps its crisp 4-bar geometry.
- **Pixel-layer limits.** Coordinates must be finite and within +-1,000,000; a
  TUI holds at most 200,000 pixel commands per frame (`clear()` resets);
  `polyline` accepts up to 100,000 points; PNGs are limited to 16 MiB and
  4096 x 4096 px. The alpha of a pixel-layer `text` command is not applied.
  Cell colors (`print`, `fill`, ...) stay strict `"#rrggbb"` — no alpha there.
- **Workarea TUIs draw pixels with `pyro.term.px(id)`.** `pyro.term.write`
  does not touch the layer, so a text-only update keeps the chart on screen;
  `px.clear()` (or `pyro.term.clear(id)`) removes it.

## Where to go next

- [Virtual TUI API (`pyro.tui`)](/plugins/api/tui) — every call, with examples
- [TUI Kinds: Popup vs Workarea](/plugins/tui-kinds)
- [Example Plugin: tui-chart-demo](/plugins/tui-chart-demo) — the worked example
- [CHANGELOG](https://github.com/movablecode/pyro/blob/main/CHANGELOG.md) — the full v0.6.0 list
