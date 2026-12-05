-- tui_chart_demo.moon
-- Bundled example plugin "tui-chart-demo": a quote-board Workarea TUI with a
-- cell table (fake ticking prices, truecolor up/down) plus a pixel-layer line
-- chart and volume bars (g-05). g-05a carries the PURE data/scale layer
-- (deterministic fake tick series, color choice, pixel mappers, table rows,
-- formatters); g-05b adds the live Workarea TUI: an ANSI cell table redrawn
-- statelessly from a coalesced (<= 30 fps) app timer that stops when paused
-- or closed (idle = no CPU). g-05b2 adds the pixel-layer chart/volume
-- overlay: a chart pane on the Workarea TUI pixel layer (pyro.term.px(id),
-- g-04) with grid, axis labels, a px.line price line from Chart.line_points
-- and truecolor volume bars from Chart.volume_bars, repainted statelessly
-- (px.clear + all commands) on the same coalesced frame. Loading this module
-- without a global `pyro` stays a side-effect-free pure Chart module.

Chart = {}

--------------------------------------------------------------------------
-- deterministic PRNG (Lehmer LCG: 16807 * (2^31-2) < 2^53, so the sequence
-- is exact in double-precision Lua numbers and reproducible on every run)
--------------------------------------------------------------------------
Chart.rng = (seed) ->
  s = math.floor(tonumber(seed) or 1) % 2147483646
  if s == 0 then s = 1
  {
    next: ->
      s = (16807 * s) % 2147483647
      return s / 2147483647
  }

--------------------------------------------------------------------------
-- fake price series: multiplicative random walk, bounded per tick
--------------------------------------------------------------------------
Chart.new_series = (opts) ->
  opts = opts or {}
  start = tonumber(opts.start) or 100.0
  {
    seed: math.floor(tonumber(opts.seed) or 42)
    rnd: Chart.rng(opts.seed or 42)
    start: start
    price: start
    vol: tonumber(opts.vol) or 0.02        -- max +/- price move per tick (fraction)
    vol_mean: tonumber(opts.vol_mean) or 10000
    t: 0
    ticks: {}
  }

-- One tick: { t, price, prev_price, change, dir, volume }. t counts 1..n.
Chart.next_tick = (series) ->
  u = series.rnd.next!                     -- move factor in [-1, 1)
  v = series.rnd.next!                     -- volume factor
  prev = series.price
  series.price = prev * (1 + u * series.vol)
  series.t += 1
  tick =
    t: series.t
    price: series.price
    prev_price: prev
    volume: math.floor(series.vol_mean * (0.25 + v * 1.5) + 0.5)
  tick.change = tick.price - prev
  tick.dir = if tick.change > 0 then 1 elseif tick.change < 0 then -1 else 0
  table.insert series.ticks, tick
  return tick

-- Advance the series by n ticks and return the tick list.
Chart.simulate = (series, n) ->
  for i = 1, math.max(0, math.floor(tonumber(n) or 1))
    Chart.next_tick series
  return series.ticks

--------------------------------------------------------------------------
-- truecolor up/down selection (g-01 colors: "#rrggbb" strings)
--------------------------------------------------------------------------
Chart.COLORS = up: "#2ea043", down: "#cf222e", flat: "#8b949e"

-- Accepts a signed change OR a tick.dir (-1/0/1); an optional colors table
-- may override any of up/down/flat individually.
Chart.pick_color = (change_or_dir, colors) ->
  d = tonumber(change_or_dir) or 0
  custom = colors or {}
  if d > 0 then return custom.up or Chart.COLORS.up
  if d < 0 then return custom.down or Chart.COLORS.down
  return custom.flat or Chart.COLORS.flat

--------------------------------------------------------------------------
-- extents and pixel scales
--------------------------------------------------------------------------
-- min/max over tick[key] (key defaults to "price"); ignores holes/NaN.
Chart.ticks_extent = (ticks, key) ->
  mn, mx = nil, nil
  for tick in *(ticks or {})
    x = tick[key or "price"]
    if type(x) == "number" and x == x
      if mn == nil or x < mn then mn = x
      if mx == nil or x > mx then mx = x
  return mn, mx

-- Headroom for the y-axis: pad both ends by frac * span (default 5%).
-- A flat series gets abs(v)*frac + 1 of padding so the line never sits
-- exactly on the domain edge.
Chart.pad_domain = (mn, mx, frac) ->
  if mn == nil or mx == nil then return nil, nil
  frac = tonumber(frac) or 0.05
  if frac < 0 then frac = 0
  pad = (mx - mn) * frac
  if pad == 0 then pad = math.abs(mx) * frac + 1
  return mn - pad, mx + pad

-- Value -> pixel y inside [top, bottom] (y grows DOWN; y_max maps to top).
-- A degenerate domain puts every value at the vertical center.
Chart.scale_y = (v, y_min, y_max, top, bottom) ->
  if type(v) != "number" or v != v or type(y_min) != "number" or type(y_max) != "number" then return nil
  if type(top) != "number" or type(bottom) != "number" then return nil
  if y_max == y_min then return (top + bottom) / 2
  return bottom - (v - y_min) / (y_max - y_min) * (bottom - top)

-- Tick index (1-based) -> pixel x: points spread edge to edge across
-- [left, right]. One point lands dead center; no points -> nil.
Chart.scale_x = (i, count, left, right) ->
  i = tonumber(i)
  count = tonumber(count)
  if i == nil or count == nil or count <= 0 then return nil
  if count == 1 then return (left + right) / 2
  return left + (right - left) * (i - 1) / (count - 1)

-- {x, y} points for the pixel line chart (px.line chains). scale carries
-- left/right/top/bottom/y_min/y_max; ticks without a numeric key are skipped.
Chart.line_points = (ticks, scale, key) ->
  scale = scale or {}
  pts = {}
  if scale.y_min == nil or scale.y_max == nil then return pts
  n = #(ticks or {})
  for i, tick in ipairs(ticks or {})
    x = Chart.scale_x(i, n, scale.left or 0, scale.right or 0)
    y = Chart.scale_y(tick[key or "price"], scale.y_min, scale.y_max, scale.top or 0, scale.bottom or 0)
    if x and y
      table.insert pts, { x: x, y: y }
  return pts

-- Volume bars anchored to the band's bottom edge. scale carries
-- left/right/top/bottom/max_volume (+ optional bar_frac, default 0.6);
-- each bar is { x, y, w, h } ready for px.fill_rect.
Chart.volume_bars = (ticks, scale, key) ->
  scale = scale or {}
  bars = {}
  n = #(ticks or {})
  maxv = tonumber(scale.max_volume)
  if maxv == nil or maxv <= 0 or n == 0 then return bars
  left = scale.left or 0
  right = scale.right or 0
  top = scale.top or 0
  bottom = scale.bottom or 0
  slot = (right - left) / n
  w = math.max(1, slot * (tonumber(scale.bar_frac) or 0.6))
  for i, tick in ipairs(ticks)
    v = tick[key or "volume"]
    if type(v) == "number" and v > 0
      cx = if n == 1 then (left + right) / 2 else left + slot * (i - 0.5)
      h = math.min(math.max(v / maxv, 0), 1) * (bottom - top)
      table.insert bars, { x: cx - w / 2, y: bottom - h, w: w, h: h,
        dir: tick.dir, color: Chart.pick_color(tick.dir or 0) }
  return bars

--------------------------------------------------------------------------
-- formatters
--------------------------------------------------------------------------
-- Fixed-decimal price; missing/NaN renders as a dashed placeholder.
Chart.fmt_price = (v, digits) ->
  d = math.floor(tonumber(digits) or 2)
  if d < 0 then d = 0
  if type(v) != "number" or v != v
    if d > 0 then return "--." .. string.rep("-", d)
    return "--"
  return string.format("%." .. d .. "f", v)

-- FileZilla-style compact volume: 999, 1.0K, 1.2M, 1.0B, 1.0T.
Chart.fmt_volume = (v) ->
  if type(v) != "number" or v != v then return "-"
  sign = if v < 0 then "-" else ""
  a = math.abs(v)
  if a >= 1e12 then return sign .. string.format("%.1fT", a / 1e12)
  if a >= 1e9 then return sign .. string.format("%.1fB", a / 1e9)
  if a >= 1e6 then return sign .. string.format("%.1fM", a / 1e6)
  if a >= 1e3 then return sign .. string.format("%.1fK", a / 1e3)
  return sign .. string.format("%.0f", a)

-- Signed percent change of price vs base; "-" base cases stay silent.
Chart.fmt_pct = (price, base) ->
  if type(price) != "number" or type(base) != "number" or base == 0 or base != base or price != price
    return "--"
  return string.format("%+.2f%%", (price - base) / base * 100)

--------------------------------------------------------------------------
-- table rows: latest tick first, capped, one truecolor per row
--------------------------------------------------------------------------
Chart.table_rows = (series, opts) ->
  opts = opts or {}
  ticks = (series and series.ticks) or {}
  limit = math.floor(tonumber(opts.limit) or 10)
  rows = {}
  i = #ticks
  while i >= 1 and #rows < limit
    tick = ticks[i]
    table.insert rows, {
      t: tick.t
      price: tick.price
      price_text: Chart.fmt_price(tick.price, opts.digits)
      pct_text: Chart.fmt_pct(tick.price, tick.prev_price)
      volume_text: Chart.fmt_volume(tick.volume)
      dir: tick.dir
      color: Chart.pick_color(tick.change, opts.colors)
    }
    i -= 1
  return rows

--------------------------------------------------------------------------
-- g-05b: pure helpers for the Workarea TUI (ANSI truecolor table drawing,
-- redraw pacing). All deterministic and mlua-tested; no pyro.* calls.
--------------------------------------------------------------------------

-- g-01 color "#rrggbb" -> 24-bit terminal SGR fg for a cell table.
-- Anything else yields nil so the caller keeps the terminal default fg.
Chart.sgr_fg = (hex) ->
  return nil if type(hex) != "string"
  r, g, b = hex\match "^#(%x%x)(%x%x)(%x%x)$"
  return nil if not r
  return string.format "\x1b[38;2;%d;%d;%dm", tonumber(r, 16), tonumber(g, 16), tonumber(b, 16)

-- Truncate/pad to exactly `width` columns (plain text; never contains ANSI).
Chart.pad = (text, width) ->
  w = math.floor(tonumber(width) or 0)
  return "" if w <= 0
  s = tostring(text or "")
  return s\sub(1, w) if #s >= w
  return s .. string.rep(" ", w - #s)

-- One table_rows() row -> a full-width screen line: SGR, fixed columns,
-- reset. Unknown/absent colors render uncolored.
Chart.render_row = (row, width) ->
  line = Chart.pad(string.format(" #%d  %10s  %8s  %8s",
    math.floor(tonumber(row and row.t) or 0),
    tostring(row and row.price_text or ""),
    tostring(row and row.pct_text or ""),
    tostring(row and row.volume_text or "")), width)
  sgr = Chart.sgr_fg(row and row.color)
  return if sgr then sgr .. line .. "\x1b[0m" else line

-- Redraw coalescing: draw only once at least min_interval_ms has passed
-- since last_ms (nil last_ms = first frame is always due; a missing clock
-- never draws). The demo drives this from its app timer, so repaints never
-- exceed the frame budget (<= 30 fps).
Chart.frame_due = (now_ms, last_ms, min_interval_ms) ->
  min_ms = math.floor(tonumber(min_interval_ms) or 0)
  if min_ms < 0 then min_ms = 0
  return true if last_ms == nil
  now = tonumber(now_ms)
  return false if now == nil
  last = tonumber(last_ms)
  return true if last == nil
  return (now - last) >= min_ms

-- Simulation ticks owed for elapsed_ms at tick_ms per tick, capped at
-- max_catchup so a long stall never fast-forwards the feed forever.
Chart.ticks_to_advance = (elapsed_ms, tick_ms, max_catchup) ->
  e = tonumber(elapsed_ms) or 0
  t = tonumber(tick_ms) or 0
  cap = math.floor(tonumber(max_catchup) or 0)
  return 0 if e <= 0 or t <= 0 or cap <= 0
  n = math.floor(e / t)
  return math.min(n, cap)

-- Footer line: run/pause state, fps cap, tick count, last price + change.
Chart.status_text = (opts) ->
  opts = opts or {}
  frame = math.max(1, math.floor(tonumber(opts.min_frame_ms) or 40))
  fps = math.floor(1000 / frame)
  mode = if opts.paused then "PAUSED p:resume" else "RUNNING p:pause"
  txt = " #{mode}  ~#{fps}fps cap  tick #{math.floor(tonumber(opts.t) or 0)}  last #{Chart.fmt_price(opts.price, opts.digits)} #{Chart.fmt_pct(opts.price, opts.base)}  q:close"
  if opts.width then return Chart.pad(txt, opts.width)
  return txt

--------------------------------------------------------------------------
-- g-05b2: pure helpers for the Workarea TUI pixel chart (drawn through the
-- g-04 pixel layer, pyro.term.px(id)). Split, layout, axes, and painting
-- are deterministic; paint_chart() takes the px table (a recorder in the
-- mlua tests) so the chart needs no UI. Clearing the px list per frame
-- stays the UI's job. No pyro.* calls in this section.
--------------------------------------------------------------------------

-- Fixed table-pane width (its rows are ~36 columns); the chart takes the
-- rest. Below the minimums there is no room for a readable chart + axes,
-- so the board falls back to the full-width cell table.
Chart.CHART_MIN_COLS = 84
Chart.CHART_MIN_ROWS = 10
Chart.CHART_TABLE_W = 40

-- Horizontal split for a cols x rows Workarea TUI:
-- { chart, chart_cols, table_cols } (chart_cols 0 when the chart hides).
Chart.pane_split = (cols, rows) ->
  c = math.floor(tonumber(cols) or 0)
  r = math.floor(tonumber(rows) or 0)
  if c < Chart.CHART_MIN_COLS or r < Chart.CHART_MIN_ROWS or c - Chart.CHART_TABLE_W < 44
    return { chart: false, chart_cols: 0, table_cols: math.max(c, 0) }
  { chart: true, chart_cols: c - Chart.CHART_TABLE_W, table_cols: Chart.CHART_TABLE_W }

-- The newest n ticks, oldest -> newest (the chart window). Never mutates.
Chart.recent_ticks = (ticks, n) ->
  list = ticks or {}
  n = math.floor(tonumber(n) or 0)
  return {} if n <= 0
  out = {}
  for i = math.max(1, #list - n + 1), #list
    table.insert out, list[i]
  return out

-- Panel layout in logical px inside a w x h chart region (origin top-left):
-- price labels in the left margin, the line chart above, the volume band
-- under it, x tick labels in the bottom padding. nil = too small to draw.
Chart.chart_layout = (w, h, opts) ->
  opts = opts or {}
  w = tonumber(w) or 0
  h = tonumber(h) or 0
  return nil if w < 200 or h < 90
  label_w = tonumber(opts.label_w) or 58
  pad_right = tonumber(opts.pad_right) or 10
  pad_top = tonumber(opts.pad_top) or 10
  pad_bottom = tonumber(opts.pad_bottom) or 22
  gap = tonumber(opts.gap) or 8
  vol_frac = tonumber(opts.volume_frac) or 0.22
  vol_h = math.max(10, math.floor((h - pad_top - pad_bottom - gap) * vol_frac))
  vol_bottom = h - pad_bottom
  vol_top = vol_bottom - vol_h
  return nil if vol_top - gap <= pad_top + 10
  {
    plot_left: label_w, plot_right: w - pad_right
    plot_top: pad_top, plot_bottom: vol_top - gap
    vol_left: label_w, vol_right: w - pad_right
    vol_top: vol_top, vol_bottom: vol_bottom
  }

-- Evenly spaced axis lines bottom (y_min) -> top (y_max); each entry is
-- { value, y } with y from scale_y (screen y grows DOWN). count is clamped
-- to 1..12; a flat domain yields one centered line; no domain -> none.
Chart.grid_lines = (y_min, y_max, top, bottom, count) ->
  if type(y_min) != "number" or type(y_max) != "number" or y_min != y_min or y_max != y_max
    return {}
  lines = {}
  if y_max == y_min
    table.insert lines, { value: y_min, y: (top + bottom) / 2 }
    return lines
  n = math.floor(tonumber(count) or 5)
  n = math.max(1, math.min(12, n))
  for i = 1, n
    frac = if n == 1 then 0.5 else (i - 1) / (n - 1)
    v = y_min + (y_max - y_min) * frac
    table.insert lines, { value: v, y: Chart.scale_y(v, y_min, y_max, top, bottom) }
  return lines

-- Up to `want` evenly spread 1-based tick indices for x labels, always
-- starting at the first tick; appends the last tick when the leftover gap
-- is at least half a step (so labels never crowd the right edge).
Chart.x_label_indices = (n_ticks, want) ->
  n = math.floor(tonumber(n_ticks) or 0)
  return {} if n <= 0
  k = math.max(2, math.floor(tonumber(want) or 4))
  step = math.max(1, math.ceil(n / k))
  out = {}
  i = 1
  while i <= n
    table.insert out, i
    i += step
  if out[#out] != n and n - out[#out] >= math.ceil(step / 2)
    table.insert out, n
  return out

-- Paint one chart frame through a px API table (the pyro.term.px(id) shape
-- or a test recorder). Drawn in order: panel background + border, price
-- grid lines + labels, volume bars (px.fill_rect from Chart.volume_bars,
-- truecolor by tick.dir), x-label grid + tick numbers, the price line
-- (px.line from consecutive Chart.line_points) and a last-price marker +
-- label. Returns true when it painted; a too-small panel, no ticks, or a
-- missing px table record nothing. The caller px.clear()s once per frame.
Chart.paint_chart = (px, ticks, opts) ->
  opts = opts or {}
  return false if px == nil
  lay = Chart.chart_layout(opts.w, opts.h, opts)
  ticks = ticks or {}
  return false if not lay or #ticks == 0
  x0 = tonumber(opts.x0) or 0
  y0 = tonumber(opts.y0) or 0
  w = tonumber(opts.w) or 0
  h = tonumber(opts.h) or 0
  digits = tonumber(opts.digits) or 2
  grid_col = "#30363d"
  label_col = "#8b949e"
  px.fill_rect x0, y0, w, h, "#161b22"
  px.rect x0 + 1, y0 + 1, w - 2, h - 2, grid_col
  -- price domain with headroom, then the horizontal grid + price labels
  mn, mx = Chart.ticks_extent ticks, "price"
  y_min, y_max = Chart.pad_domain(mn, mx, 0.05)
  plot = {
    left: lay.plot_left, right: lay.plot_right
    top: lay.plot_top, bottom: lay.plot_bottom
    y_min: y_min, y_max: y_max
  }
  grid = Chart.grid_lines(y_min, y_max, plot.top, plot.bottom,
    math.floor((lay.plot_bottom - lay.plot_top) / 46))
  for g in *grid
    gy = y0 + g.y
    px.line x0 + lay.plot_left, gy, x0 + lay.plot_right, gy, grid_col
    px.text x0 + 4, math.max(y0 + 1, gy - 14), Chart.fmt_price(g.value, digits), 12, label_col
  -- volume band: bars from Chart.volume_bars, colored by tick.dir
  _, max_vol = Chart.ticks_extent ticks, "volume"
  for b in *Chart.volume_bars(ticks, {
    left: lay.vol_left, right: lay.vol_right
    top: lay.vol_top, bottom: lay.vol_bottom
    max_volume: max_vol
  })
    px.fill_rect x0 + b.x, y0 + b.y, b.w, b.h, b.color or Chart.COLORS.flat
  px.line x0 + lay.vol_left, y0 + lay.vol_bottom, x0 + lay.vol_right, y0 + lay.vol_bottom, grid_col
  -- x labels (tick numbers) with faint vertical grid lines
  for i in *Chart.x_label_indices(#ticks, math.floor((lay.plot_right - lay.plot_left) / 90))
    lx = Chart.scale_x(i, #ticks, lay.plot_left, lay.plot_right)
    if lx
      px.line x0 + lx, y0 + lay.plot_top, x0 + lx, y0 + lay.plot_bottom, "#21262d"
      t = ticks[i].t
      if t != nil
        px.text lx - 12, y0 + h - 16, tostring(math.floor(t)), 12, label_col
  -- the price line: one px.line per consecutive point pair, colored by the
  -- window's overall trend (green up / red down / grey flat)
  line_col = opts.line_color or Chart.pick_color((ticks[#ticks].price or 0) - (ticks[1].price or 0))
  pts = Chart.line_points ticks, plot, "price"
  for i = 2, #pts
    px.line x0 + pts[i - 1].x, y0 + pts[i - 1].y, x0 + pts[i].x, y0 + pts[i].y, line_col
  if #pts > 0
    last = pts[#pts]
    px.circle x0 + last.x, y0 + last.y, 3, line_col
    px.text x0 + lay.plot_left + 8, y0 + 2, Chart.fmt_price(ticks[#ticks].price, digits), 14, line_col
  return true

--------------------------------------------------------------------------
-- g-05b: the live UI. One command opens a Workarea TUI (tab-filling ANSI
-- grid, on_resize) showing the fake quote table; an app-scoped pyro.timer
-- drives coalesced stateless redraws and simply stops while paused or when
-- the tab closes, so an idle demo costs nothing. Without a global `pyro`
-- this whole section is skipped (pure-module loads keep working).
--------------------------------------------------------------------------
if pyro and pyro.command
  MIN_FRAME_MS = 40 -- 25 fps ceiling: redraws never exceed 30 fps
  TICK_MS = 500 -- fake feed: one new tick per 500 ms while running
  MAX_CATCHUP = 8
  CHART_TICKS = 60 -- the pixel chart shows the newest 60 ticks

  app =
    term_id: nil
    timer_id: nil
    series: nil
    cols: 100
    rows: 30
    paused: false
    sim_ms: 0 -- running time not yet converted into ticks
    clock: 0
    last_frame: nil

  draw = ->
    return unless app.term_id and app.series
    cols = math.max(app.cols, 60)
    rows = math.max(app.rows, 6)
    split = Chart.pane_split cols, rows
    table_w = if split.chart then split.table_cols else cols
    pad_left = if split.chart then string.rep(" ", split.chart_cols) else ""
    list_h = math.max(1, rows - 3) -- header, column header, footer
    first = app.series.ticks[1]
    list_rows = Chart.table_rows app.series, limit: list_h
    buf = { "\x1b[?25l\x1b[H" }
    -- g-05b2: the pixel chart takes the left pane when the tab is wide
    -- enough; the banner says what is actually on screen.
    note = if split.chart then "pixel chart live" else "pixel chart: widen (min 84x10)"
    hdr = " TUI CHART DEMO (fake feed) | seed 42 | #{note} "
    table.insert buf, "\x1b[1;37;44m" .. Chart.pad(hdr, cols) .. "\x1b[0m\x1b[K\r\n"
    table.insert buf, "\x1b[1;36m" .. pad_left .. Chart.pad("   T        Price       Chg       Vol", table_w) .. "\x1b[0m\x1b[K\r\n"
    for r in *list_rows
      table.insert buf, pad_left .. Chart.render_row(r, table_w) .. "\x1b[K\r\n"
    for i = #list_rows + 1, list_h
      table.insert buf, "\x1b[K\r\n"
    foot = Chart.status_text
      paused: app.paused
      min_frame_ms: MIN_FRAME_MS
      t: app.series.t
      price: app.series.price
      digits: 2
      base: first and first.price
      width: cols
    table.insert buf, "\x1b[1;32m" .. foot .. "\x1b[0m\x1b[K"
    -- g-05b2: the Workarea TUI pixel layer is redrawn statelessly exactly
    -- like the cells: px.clear() once per frame, then every command again,
    -- on the same coalesced (<= 30 fps) schedule. The px size() is the
    -- renderer's own cols*8.4 x rows*20, so logical px cannot drift.
    if split.chart
      pcall ->
        px = pyro.term.px app.term_id
        px.clear!
        pw, ph = px.size!
        cw, chh = pw / cols, ph / rows
        Chart.paint_chart px, Chart.recent_ticks(app.series.ticks, CHART_TICKS),
          x0: 0, y0: 2 * chh, w: split.chart_cols * cw, h: (rows - 3) * chh
    else
      pcall -> pyro.term.px(app.term_id).clear!
    pyro.term.write app.term_id, table.concat(buf)

  step = ->
    return unless app.term_id
    app.clock += MIN_FRAME_MS
    return unless Chart.frame_due app.clock, app.last_frame, MIN_FRAME_MS
    app.last_frame = app.clock
    unless app.paused
      app.sim_ms += MIN_FRAME_MS
      n = Chart.ticks_to_advance app.sim_ms, TICK_MS, MAX_CATCHUP
      if n > 0
        Chart.simulate app.series, n
        app.sim_ms -= n * TICK_MS
    draw!

  stop_timer = ->
    if app.timer_id
      pyro.timer.cancel app.timer_id
      app.timer_id = nil

  start_timer = ->
    return if app.timer_id
    app.timer_id = pyro.timer.every MIN_FRAME_MS, step

  close_ui = ->
    stop_timer!
    if app.term_id
      tid = app.term_id
      app.term_id = nil
      pyro.term.close tid

  toggle_pause = ->
    app.paused = not app.paused
    if app.paused then stop_timer! else start_timer!
    draw!

  on_key = (bytes) ->
    if bytes == "p" or bytes == "P"
      toggle_pause!
    elseif bytes == "q" or bytes == "\x1b"
      close_ui!

  open_ui = ->
    return if app.term_id -- one board at a time; the tab is already open
    app.series = Chart.new_series seed: 42, start: 100.0
    Chart.simulate app.series, 24 -- the table never starts empty
    app.paused = false
    app.sim_ms = 0
    app.clock = 0
    app.last_frame = nil
    app.term_id = pyro.tui.open
      -- Workarea TUI (fills the tab, follows it via on_resize).
      kind: "workarea"
      title: "chart demo"
      -- F1 in this tab shows this board's keys (m2-05 context audit).
      context: "workarea.tui_chart_demo"
      cols: 100
      rows: 30
      on_input: (tid, bytes) -> on_key bytes
      on_resize: (tid, cols, rows) ->
        app.cols, app.rows = cols, rows
        draw!
      on_close: (tid) ->
        stop_timer!
        app.term_id = nil

    start_timer!
    draw!

  pyro.command "open", open_ui, "Plugins: TUI Chart Demo (fake quote board)"

{ :Chart }
