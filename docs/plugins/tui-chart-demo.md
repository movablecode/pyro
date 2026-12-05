# Example Plugin: tui-chart-demo

`tui-chart-demo` is the fourth bundled plugin (`plugins/builtin/tui_chart_demo/`) and
the smallest end-to-end reference for pyro's modern UI stack: a **Workarea TUI** with a
truecolor ANSI cell table **and** a pixel-layer line chart with volume bars, redrawn
statelessly at a coalesced frame rate from a fake (but deterministic) price feed.

It is deliberately *not* connected to any market data — the series is a seeded random
walk, so every run, every test, and every screenshot shows the same board. What it
demonstrates is the plumbing you will write for real quote boards, dashboards, and
graphs:

- a **pure MoonScript core** (data, scales, layout) with zero `pyro.*` calls, unit-tested without any UI;
- a Workarea TUI opened with `pyro.tui.open({ kind: "workarea" })` that fills a tab and follows `on_resize`;
- truecolor cells (the `"#rrggbb"` colors and 24-bit SGR path) and the pixel layer (`pyro.term.px(id)`);
- an app timer that coalesces redraws and **stops entirely when idle** — a paused or closed demo costs no CPU.

## Running it

Open the Command Palette (`Ctrl+Shift+P`) and run **Plugins: TUI Chart Demo (fake quote
board)** (command id `tui_chart_demo:open`). The manifest activates the plugin lazily on
that command, so it costs nothing until you ask for it.

| Key | Action |
| --- | --- |
| `p` | Pause / resume the ticker (the timer is *cancelled* while paused) |
| `q` / `Esc` | Close the demo tab |

F1 in the tab shows exactly those two keys — the board registers the keymap context
`workarea.tui_chart_demo` (see [Keybindings](/manual/keybindings)).

On tabs at least **84 x 10** the board splits: the pixel chart owns the left pane and
the cell table gets a fixed 40 columns on the right. Narrower tabs fall back to a
full-width table and the header banner says so (`pixel chart: widen (min 84x10)`)
instead of drawing a squashed chart.

## How the file is organized

One module, `plugins/tui_chart_demo.moon`, exports a single table `Chart` and is loaded
by `init.moon` behind the usual `pyro-plugin.moon` manifest. Inside, the code is split
into three clearly-marked layers, from purest to least pure:

| Layer | What it holds | `pyro.*` calls |
| --- | --- | --- |
| Data / scale | `new_series` / `next_tick` / `simulate`, `pick_color`, `scale_x` / `scale_y`, `line_points` / `volume_bars`, `fmt_price` / `fmt_volume` / `fmt_pct`, `table_rows` | none |
| TUI helpers | `sgr_fg` / `pad` / `render_row`, `frame_due`, `ticks_to_advance`, `status_text`, `pane_split`, `chart_layout`, `grid_lines`, `x_label_indices`, `paint_chart` | none |
| UI shell | `draw`, `step`, `open_ui`, key handling, timers | `pyro.tui.open`, `pyro.term.*`, `pyro.timer.*`, `pyro.command` |

The UI shell is wrapped in a guard:

```moon
if pyro and pyro.command
  -- timers, draw(), open_ui(), pyro.command "open", ...

{ :Chart }
```

so loading the file without a global `pyro` (the way the unit tests do) yields a
side-effect-free pure `Chart` module. That one line is what makes the whole plugin
testable headlessly.

## Step 1 — the pure data layer

The fake feed is a **Lehmer LCG** (`16807 * s mod (2^31-1)`). Since `16807 * (2^31-2) < 2^53`,
every product is exact in Lua's double-precision numbers, so the sequence is bit-for-bit
reproducible on any machine — no PRNG dependency, and tests can pin the output:

```moon
Chart.rng = (seed) ->
  s = math.floor(tonumber(seed) or 1) % 2147483646
  if s == 0 then s = 1
  { next: ->
      s = (16807 * s) % 2147483647
      s / 2147483647 }
```

`Chart.new_series` / `Chart.next_tick` turn that into a multiplicative random walk:
each tick is `{ t, price, prev_price, change, dir, volume }` with the per-tick move
clamped to ±2%. Colors are g-01 truecolor strings (`Chart.COLORS = up: "#2ea043", down:
"#cf222e", flat: "#8b949e"`), picked from a signed change **or** `tick.dir`.

The pixel mappers are the interesting part: they emit tables in exactly the shape the
pixel API consumes, so the UI layer contains no arithmetic at all.

```moon
-- {x, y} points for the pixel line chart (px.line chains).
Chart.line_points = (ticks, scale, key) -> ...

-- Volume bars anchored to the band's bottom edge; each bar is
-- { x, y, w, h, dir, color } ready for px.fill_rect.
Chart.volume_bars = (ticks, scale, key) -> ...
```

`scale_y` maps a price to pixel y (y grows **down**; a degenerate/flat domain centers
the line), `scale_x` spreads tick indices edge-to-edge, and `pad_domain` adds 5 %
headroom so the line never touches the frame. Formatters round out the layer:
`fmt_price` (fixed decimals, `--.--` placeholder for NaN), `fmt_volume` (`1.2K` / `3.4M`
compaction), `fmt_pct` (signed percent).

## Step 2 — the Workarea TUI cell table

Opening the board is a textbook Workarea TUI: `kind: "workarea"` fills a tab's content
area, input arrives as raw bytes via `on_input`, and `on_resize(cols, rows)` keeps the
model's size current:

```moon
app.term_id = pyro.tui.open
  kind: "workarea"                              -- fills a tab, follows on_resize
  title: "chart demo"
  context: "workarea.tui_chart_demo"            -- F1 shows this board's keys
  on_input:  (tid, bytes) -> on_key bytes
  on_resize: (tid, cols, rows) ->
    app.cols, app.rows = cols, rows
    draw!
  on_close:  (tid) -> stop_timer!; app.term_id = nil
```

Frames are driven by an **app-scoped** `pyro.timer.every 40` (the same timers the SFTP
plugin's keepalive uses — unlike `pyro.tui.set_interval` they are not bound to a Popup
TUI). Two pure helpers keep the loop honest:

```moon
return unless Chart.frame_due app.clock, app.last_frame, MIN_FRAME_MS  -- <=30 fps ceiling
n = Chart.ticks_to_advance app.sim_ms, TICK_MS, MAX_CATCHUP            -- catch-up clamp
```

`frame_due` coalesces bursts of timer ticks into at most one repaint per interval;
`ticks_to_advance` converts elapsed time into simulation ticks but clamps the catch-up
(8 ticks), so a backgrounded tab resumes at near-real-time instead of fast-forwarding
forever. Pausing **cancels the timer** (`pyro.timer.cancel`) rather than idling it, and
`on_close` cancels too — idle really means zero CPU.

Each repaint is stateless: home the cursor, print every line, clear to end of line,
never scroll. Rows come from the pure layer and carry their own 24-bit SGR sequence,
built from the g-01 hex colors:

```moon
Chart.sgr_fg = (hex) ->
  r, g, b = hex\match "^#(%x%x)(%x%x)(%x%x)$"
  return nil if not r
  string.format "\x1b[38;2;%d;%d;%dm", tonumber(r, 16), tonumber(g, 16), tonumber(b, 16)
```

A malformed color yields `nil`, so the row simply renders in the terminal default
instead of painting garbage.

## Step 3 — the pixel chart (`pyro.term.px(id)`)

The chart is the pixel layer of the *same* tab — `pyro.term.px(id)` exposes the exact
same `px.*` API as `pyro.tui.px.*` in a Popup TUI, over the cell grid. The rules are
the stateless-redraw rules: `px.clear()` once per frame, then every command again, on
the same coalesced schedule as the cells.

```moon
if split.chart
  pcall ->
    px = pyro.term.px app.term_id
    px.clear!
    pw, ph = px.size!                                   -- the renderer's own size
    cw, chh = pw / cols, ph / rows                      -- logical px per cell
    Chart.paint_chart px, Chart.recent_ticks(app.series.ticks, CHART_TICKS),
      x0: 0, y0: 2 * chh, w: split.chart_cols * cw, h: (rows - 3) * chh
```

Three details worth stealing:

- **The split is a pure decision.** `Chart.pane_split(cols, rows)` returns
  `{ chart, chart_cols, table_cols }`; the drawing code just obeys it. Because the
  fallback (`chart: false`) is computed, not guessed, the banner text and the layout
  can never disagree.
- **Sizes come from `px.size()`, never from constants.** Deriving `cw`/`chh` from the
  renderer's own pixel size means logical px cannot drift from the cell grid the px
  coordinates are relative to. The chart region starts at `y0 = 2 * chh` — right under
  the header and column-header rows painted by the cells — and stops 3 rows short so
  it never overlaps the footer.
- **The painter takes the px table as a parameter.**
  `Chart.paint_chart(px, ticks, opts)` draws panel background + border, price grid
  lines with `fmt_price` labels in the left margin (`grid_lines`), volume bars via
  `px.fill_rect` colored per `tick.dir`, x tick labels with faint vertical grid lines
  (`x_label_indices`), the price line as one `px.line` per consecutive `line_points`
  pair colored by the window's overall trend, and a last-price circle + label. The
  production code passes the real `px` table; the tests pass a **recorder** that
  captures the call list, so the whole chart is proven without a window.

The chart window is bounded (`Chart.recent_ticks(ticks, 60)`): the newest 60 ticks,
oldest→newest, so the x scale stays readable no matter how long the board runs.

## How it is tested

Three `mlua` tests in `src/lua_vm.rs` exercise all three layers headlessly:

- `test_tui_chart_demo_pure_data_scale_helpers` — the data/scale layer: exact replay of
  the seeded series, color selection, pixel-exact `scale_x`/`scale_y`/`line_points`/
  `volume_bars` geometry, formatters.
- `test_tui_chart_demo_workarea_ui_helpers_and_wiring` — ANSI row rendering, frame
  coalescing and catch-up math, plus a **wiring contract**: the manifest exists, the
  `tui_chart_demo:open` command is declared, the source opens a `kind: "workarea"` TUI
  with the `workarea.tui_chart_demo` context.
- `test_tui_chart_demo_pixel_chart_helpers` — pane split, chart layout, grid/label
  indices, and a px-recorder run of `paint_chart` asserting the actual draw commands.

All deterministic (fixed seeds, no wall-clock in the pure layer, no network, no window).

## Patterns worth stealing

- **Pure core, thin shell.** Everything computable lives in `Chart` with no `pyro.*`;
  the guarded UI section only moves bytes around.
- **Stateless redraw.** Cells: home + reprint. Pixels: `px.clear` + re-issue every
  command. A dropped frame is never a corrupted frame.
- **Timers that stop.** Pause and close cancel the timer; idle costs nothing.
- **Coalesce + clamp.** One repaint per frame budget, catch-up ticks clamped — bursts
  and stalls degrade gracefully.
- **Colors are strings end to end.** `"#rrggbb"` from the data layer all the way to
  SGR or the pixel API; a bad color is `nil`, not a crash.
- **Honest fallbacks.** Too narrow for the chart? Say so in the banner; never draw a
  lie.
- **A px recorder in tests** buys you rendering coverage without any UI.

## See also

- [TUI Kinds: Popup vs Workarea](/plugins/tui-kinds) — the two TUI kinds this demo uses one of
- [Virtual TUI API — Pixel Layer](/plugins/api/tui#pixel-layer) — every `px.*` call the chart uses
- [Terminal, SSH & SFTP APIs](/plugins/api/term-ssh-sftp) — `pyro.term.*` / `pyro.term.px(id)`
- [Built-in Plugin Walkthrough](/plugins/examples) — the three client plugins
- [Built-in Plugins (manual)](/manual/built-in-plugins) — how bundled plugins ship and load
