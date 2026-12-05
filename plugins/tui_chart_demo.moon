-- tui_chart_demo.moon
-- Bundled example plugin "tui-chart-demo": a quote-board Workarea TUI with a
-- cell table (fake ticking prices, truecolor up/down) plus a pixel-layer line
-- chart and volume bars (g-05). This file carries the PURE data/scale layer
-- (g-05a): deterministic fake tick series, color choice, pixel mappers, table
-- rows and formatters. No pyro.* calls, no timers, no UI here -- the Workarea
-- TUI that feeds this into pyro.print / pyro.tui.px.* lands with g-05b, and
-- every helper below is unit-tested through mlua.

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
      table.insert bars, { x: cx - w / 2, y: bottom - h, w: w, h: h }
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

{ :Chart }
