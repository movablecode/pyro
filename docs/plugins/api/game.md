# 2D Game Renderer (`pyro.game`)

`pyro.game` is a lightweight, lazy-loaded 2D framebuffer renderer for plugins that need crisp pixel-art graphics in an independent OS window. It writes directly to a 32-bit RGBA framebuffer (no anti-aliasing) and presents via `winit` and `softbuffer` with **zero new crate dependencies**.

> **Status (G1–G5):** Framebuffer surface, primitives, independent window with aspect-ratio-preserving letterboxing, `Ctrl+0` 1:1 reset, `Ctrl+K` game-key mode toggle, sprites (`load_sprite`/`free_sprite`/`sprite`), blend modes (`alpha`/`add`/`mul`/`none`), global `alpha`, tilemaps (`tilemap`/`tiles`), frame loop / input callbacks (`start`/`run`/`stop`/`on_frame`/`on_key`/`on_mouse`/`key_mode`), and bitmap dot-matrix font (`text`/`text_width`). See [Design: `pyro.game`](/design/game-renderer) for the full design.

## Lazy Loading

At editor startup, `pyro.game` does not allocate a framebuffer or create a window. A session that never opens a game incurs zero memory and zero window overhead.

- The surface and OS window are initialized on the first `pyro.game.open(opts)` call.
- Calling any drawing function before `open()` returns an error.
- Calling `pyro.game.close()` releases both the framebuffer and the window; a subsequent `open()` re-initializes them.

## Window Behaviour & Shortcuts

- Opens at the logical resolution 1:1 (default `640×480`), scaled by `scale` when provided.
- **Resizable with aspect-ratio lock:** leftover space is filled with black bars (letterbox/pillarbox).
  - Integer scale factors use nearest-neighbour scaling.
  - Non-integer scale factors use bilinear scaling.
- **`Ctrl+0`:** resets the window size to the exact logical resolution 1:1 (`w × h`).
- **`Ctrl+2`:** resizes the window to exact `2×` integer scaling (`2w × 2h`, nearest-neighbour, no black bars).
- **`Ctrl+3`:** resizes the window to exact `3×` integer scaling (`3w × 3h`, nearest-neighbour, no black bars).
- **`Alt+Enter`:** toggles borderless fullscreen on the game window's current monitor (no exclusive display-mode switch, aspect-ratio preserved with black letterboxing, restores previous size/position on exit; **`F11`** is left free for games).
- **`Ctrl+K`:** toggles the game-key mode hook. In G1 this flips a state flag for input routing; full editor-shortcut suppression and configurable chords are scheduled for G4.

## G1 API Reference

All coordinates are in logical game pixels with `(0, 0)` at the top-left corner.

| Function | Signature | Description |
| :--- | :--- | :--- |
| `open` | `pyro.game.open(opts)` | Initializes the framebuffer and opens the game window. Options: `w` (default `640`), `h` (default `480`), `scale` (default `1`, integer `1..=8`, or `"auto"` to pick the largest integer scale fitting the primary monitor's work area after subtracting taskbar and window chrome), `fullscreen` (default `false`, opens in borderless fullscreen), `title` (window title), `fps` (default `30`), `backend` (`"gpu"` default or `"cpu"`), `compositor` (`"cpu"` default, `"gpu"`, or `"auto"` — explicit opt-in: only games passing `"gpu"` or `"auto"` enable the batched GPU compositor), `sprite_filter` (`"smooth"` default = integer nearest / fractional bilinear on both CPU and GPU; `"crisp"` = always nearest on both CPU and GPU). |
| `sprite_filter` | `pyro.game.sprite_filter() -> "smooth" \| "crisp"` | Returns the current sprite scaling filter mode (default `"smooth"`). |
| `set_sprite_filter` | `pyro.game.set_sprite_filter("smooth" \| "crisp") -> "smooth" \| "crisp"` | Switches sprite scaling filter mode at runtime for both CPU and GPU compositors. |
| `has_gpu_compositor` | capability flag | `true` when the opt-in GPU sprite/shape compositor (`compositor = "cpu" \| "gpu" \| "auto"`) is supported. |
| `compositor` | `pyro.game.compositor() -> "cpu" \| "gpu"` | Returns the active compositor mode (defaults strictly to `"cpu"` unless a game explicitly opts into `"gpu"` or `"auto"` on an active GPU backend). Independent of display `backend`. |
| `set_compositor` | `pyro.game.set_compositor("cpu" \| "gpu" \| "auto") -> "cpu" \| "gpu"` | Switches compositor mode at runtime. Requesting `"gpu"` or `"auto"` without an active GPU (`wgpu`) backend safely stays on `"cpu"`. |
| `has_fullscreen` | capability flag | `true` when borderless fullscreen (`set_fullscreen`/`is_fullscreen`/`Alt+Enter`) is supported. |
| `set_fullscreen` | `pyro.game.set_fullscreen(bool) -> bool` | Toggles borderless fullscreen on the game window's current monitor (restores previous size/position when turning off). |
| `is_fullscreen` | `pyro.game.is_fullscreen() -> bool` | Returns whether the game window is currently in borderless fullscreen. |
| `close` | `pyro.game.close()` | Closes the game window and frees the framebuffer. |
| `size` | `pyro.game.size() -> w, h` | Returns the logical width and height in pixels. |
| `is_open` | `pyro.game.is_open() -> bool` | Returns `true` if the game surface and window are currently open. |
| `clear` | `pyro.game.clear(color)` | Fills the entire framebuffer with `color`. |
| `pixel` | `pyro.game.pixel(x, y, color)` | Draws a single pixel at `(x, y)` (respects clipping). |
| `fill` / `fill_rect` | `pyro.game.fill(x, y, w, h, color)` | Draws a filled rectangle (`fill_rect` is an alias). |
| `rect` | `pyro.game.rect(x, y, w, h, color)` | Draws a 1 px rectangle outline. |
| `line` | `pyro.game.line(x1, y1, x2, y2, color)` | Draws a 1 px line between `(x1, y1)` and `(x2, y2)`. |
| `circle` | `pyro.game.circle(cx, cy, r, color)` | Draws a 1 px circle outline centered at `(cx, cy)` with radius `r`. |
| `fill_circle` | `pyro.game.fill_circle(cx, cy, r, color)` | Draws a filled circle centered at `(cx, cy)` with radius `r`. |
| `clip` | `pyro.game.clip(x, y, w, h)` / `clip()` | Restricts subsequent draws to the given rectangle; call with no arguments to clear the clip region. |
| `present` | `pyro.game.present()` | Presents the current framebuffer to the game window. |
| `blend` | `pyro.game.blend(mode)` | Sets blend mode for subsequent sprite/tile draws: `"alpha"` (default, src-over), `"add"`, `"mul"`, or `"none"`. |
| `alpha` | `pyro.game.alpha(a)` | Sets global alpha multiplier (`0.0..=1.0`) applied to subsequent sprite and tile draws. |
| `load_sprite` | `pyro.game.load_sprite(path) -> handle, w, h` | Loads a `.png`/`.webp` sprite (sandboxed to plugins dir / cwd, LRU-cached). Color-type-3 indexed PNGs (with optional `tRNS` alpha, e.g. 193-entry palette = transparent + 64 colors × alpha 85/170/255) stay stored in memory as **1 byte/pixel + per-image palette** (~4× less RAM than RGBA). Returns `nil, err` on failure. |
| `free_sprite` | `pyro.game.free_sprite(handle)` | Releases a sprite handle. |
| `sprite_info` | `pyro.game.sprite_info(handle) -> table \| nil` | Returns `{ w, h, indexed, palette_len, bytes }` describing the sprite's resident storage. |
| `memory_info` | `pyro.game.memory_info([log]) -> table` | Returns live memory stats: `{ sprite_count, indexed_count, rgba_count, index_bytes, palette_bytes, rgba_bytes, total_sprite_bytes, cache_count, cache_cap, fb_bytes, gpu_fb_tex_bytes, font_count }`. When `log == true`, also writes a one-line summary to `Debug Output`. |
| `has_indexed_sprites` | capability flag | `true` when 8-bit indexed PNG sprites stay 1 byte/pixel + palette in memory. |
| `has_apng` | capability flag | `true` when lazy indexed APNG animation loading (`load_anim`/`free_anim`/`sprite` `opts.frame`) is supported. |
| `load_anim` | `pyro.game.load_anim(path) -> handle, w, h, frames, delays` | Loads an APNG (`acTL`) animation lazily (keeps compressed bytes + 1-byte/pixel canvas in memory; decodes sequentially on demand). `delays` is a 1-based array of frame durations in ms. Works inside `.pak` archives and across CPU/GPU backends. |
| `free_anim` | `pyro.game.free_anim(handle)` | Releases an APNG animation handle (`free_sprite(handle)` also works). |
| `sprite` | `pyro.game.sprite(handle, x, y[, opts])` | Blits a sprite at `(x, y)`. Options: `flip_x`, `flip_y`, `alpha`, `sx`, `sy` (integer scale uses nearest; fractional uses bilinear), `gain` (`>= 0`, default `1.0`), `tint` (`"#rrggbb"`/`"#rrggbbaa"`, default white; same meaning as `px.image`), `src = { x, y, w, h }` (atlas sub-rectangle, works with flip/scale/tint). |
| `tilemap` | `pyro.game.tilemap({ tileset, tile_w, tile_h, cols, rows }) -> handle` | Creates a tilemap descriptor reusing a sprite handle as the tileset sheet. |
| `tiles` | `pyro.game.tiles(handle, map, cam_x, cam_y)` | Draws a flat 1-based tile array (`0` = empty) with pixel camera offset `(cam_x, cam_y)` and viewport culling. |
| `on_frame` | `pyro.game.on_frame(fn)` | Registers `fn(dt_sec)` called each frame while the loop is running (`nil` clears). |
| `on_key` | `pyro.game.on_key(fn)` | Registers `fn(key, mods, pressed)` where `mods = { ctrl, shift, alt }` (`nil` clears). |
| `on_mouse` | `pyro.game.on_mouse(fn)` | Registers `fn(x, y, button, pressed)` in logical game pixels; clicks inside black bars are ignored (`nil` clears). |
| `on_mouse_move` | `pyro.game.on_mouse_move(fn)` | Registers `fn(x, y, inside)` for game-window mouse hover in logical pixels (coalesced to at most once per frame; `inside=false` on leave; works across `Ctrl+0/2/3` scales and letterboxing; `nil` clears). |
| `set_cursor` | `pyro.game.set_cursor(spec)` | Changes the game window's OS hardware cursor: `nil`/`"default"` (arrow), named system shapes (`"pointer"`, `"text"`, `"crosshair"`, `"wait"`, `"grab"`, `"not-allowed"`, `"help"`, `"move"`, resize shapes), `"hidden"`/`"none"`, or `{ image = "cursor.png", hot_x, hot_y, size }` (plugin-root PNG/WebP). |
| `has_sprite_tint` / `has_sprite_src` | capability flags | `true` when `sprite` opts `gain`/`tint` and `src` are supported. |
| `has_palette` | capability flag | `true` when the palette + Bayer 8×8 ordered dither filter API is supported. |
| `palette` | `pyro.game.palette(spec[, opts]) -> color_count` | Configures and toggles the N-color palette + Bayer 8×8 ordered dither filter (disabled by default). `spec` may be `nil`/`false` (disable), `true` (enable with current or default 64-color 4×4×4 cube palette), an array of hex strings / `0..=15` indices (1..=256 colors), a sandboxed PNG path string (unique visible RGB colors, up to 256), or an options table `{ colors, path\|file\|png, enabled, dither, strength, auto }`. |
| `palette_enabled` | `pyro.game.palette_enabled([bool]) -> bool` | Queries or toggles the palette filter on/off at runtime without rebuilding the 32³ LUT. |
| `palette_dither` | `pyro.game.palette_dither([strength\|bool]) -> number` | Queries or sets Bayer 8×8 dither strength (`0.0` = nearest only, `1.0` = standard, clamped `0.0..=2.0`; `false` = `0.0`, `true` = `1.0`). |
| `palette_apply` | `pyro.game.palette_apply([x, y, w, h])` | Immediately applies the palette + Bayer 8×8 filter to the logical framebuffer (respecting `clip` or an optional rect) and marks this frame as applied so `present()` will **not** re-filter text/UI drawn afterward. |
| `palette_info` | `pyro.game.palette_info() -> table` | Returns `{ enabled, colors, strength, auto, lut_size, applied }`. |
| `key_mode` | `pyro.game.key_mode([bool]) -> bool` | Queries or sets the `Ctrl+K` game-key mode flag. |
| `start` / `run` | `pyro.game.start([opts])` | Opens (if needed) and starts the non-blocking frame loop inside pyro's event loop. Options: `w`, `h`, `scale` (integer `1..=8` or `"auto"`), `title`, `fps` (default `60`), `on_frame`, `on_key`, `on_mouse`. (`run` is a non-blocking alias so the editor UI never stalls.) |
| `stop` | `pyro.game.stop()` | Stops the frame loop without closing the window. |
| `profile` | `pyro.game.profile([bool]) -> bool` | Queries or toggles per-stage frame loop timing diagnostics (off by default; can also be enabled via `PYRO_GAME_PROFILE=1`). Zero overhead when off. Logs slow stages (`>= 50 ms`, including Lua/draw breakdown for `callback`) immediately and emits a 1-second summary splitting `cb` into `lua` and `draw` by category (`sprite`, `fill` [incl. `clear`/`pixel`/`rect`], `line`, `text`, `dither`, `other` [incl. `circle`/`fill_circle`/`tiles`]) with `n`/`sum`/`avg`/`max` to `Debug Output` / diag logs. |
| `text` | `pyro.game.text(x, y, str, color[, opts]) -> advance_px` | Draws text using the active custom font (if set via `set_font`), per-call `opts.font`, or the built-in bitmap dot-matrix font (8×8 ASCII + 16×16 KS X 1001 Hangul). `opts`: `{ scale = 1..8, font = handle }` or integer scale. |
| `text_width` | `pyro.game.text_width(str[, opts]) -> px` | Returns pixel width using `opts.font`, the active custom font, or the built-in bitmap font (`8 * scale` per ASCII char, `16 * scale` per Hangul syllable). |
| `has_custom_font` | capability flag | `true` when custom TTF/OTF font loading (`load_font`/`set_font`/`free_font`) is supported. |
| `load_font` | `pyro.game.load_font(path[, size[, opts]]) -> handle, line_h` | Loads a `.ttf` or `.otf` font sandboxed to plugin/workspace roots (default `size = 12`). `opts`: `{ threshold = true\|false, aa = false\|true }` (`threshold = true` by default for crisp pixel fonts). Returns `nil, err` on failure. |
| `set_font` | `pyro.game.set_font(handle \| nil) -> bool` | Sets the active font for subsequent `text`/`text_width` calls, or `nil` to revert to the built-in bitmap font. |
| `free_font` | `pyro.game.free_font(handle)` | Releases a loaded font handle (clears active font if it matches). |

## Palette + Bayer 8×8 Ordered Dither Filter

The optional post-process filter quantizes the logical game framebuffer (`GameSurface`, e.g. `1280×720`) to a custom palette of up to 256 colors (default **64-color** 4×4×4 RGB cube) using a **32³ RGB lookup table** and an integer **Bayer 8×8 ordered dither** matrix.

- **Off by default:** sessions that do not call `pyro.game.palette(...)` incur zero allocation and zero frame overhead.
- **Logical pixel locked:** filtering runs on `GameSurface` *before* window scaling (`Ctrl+0` / `Ctrl+2` / `Ctrl+3`), so the dither pattern stays crisp and works identically on both CPU (`softbuffer`) and GPU (`wgpu`) backends.
- **Exclude text / UI from filtering:** call `pyro.game.palette_apply()` right after drawing the game scene, then draw dialogue/UI text on top, then call `pyro.game.present()`. `present()` detects that `palette_apply()` already ran for the frame and skips re-filtering. If `palette_apply()` is not called manually, `present()` auto-applies the filter across the full framebuffer when `auto = true` (default).
- **Per-room palette swap:** call `pyro.game.palette({ "#0b0f16", ... })` or `pyro.game.palette("rooms/forest.png")` whenever switching rooms.

```lua
pyro.game.open({ w = 1280, h = 720, title = "Dither Demo" })
pyro.game.palette({ "#0b0f16", "#24344c", "#e5c07b", "#f0f6fc" }, { dither = 1.0 })

pyro.game.on_frame(function(dt)
  -- 1. Draw scene / tiles / sprites
  draw_world()
  -- 2. Apply palette + Bayer 8x8 dither (locked to logical pixels)
  pyro.game.palette_apply()
  -- 3. Draw crisp UI / Hangul dialogue on top (unfiltered!)
  pyro.game.text(40, 620, "대사는 필터를 거치지 않습니다.", "#ffffff", { scale = 2 })
  pyro.game.present()
end)
```

## Custom TTF/OTF Fonts (e.g. Galmuri11 Bold)

Plugins can load their own `.ttf` / `.otf` fonts from the plugin directory with zero extra dependencies (`cosmic-text` is reused internally) and full Unicode coverage — including all 11,172 precomposed Hangul syllables (`U+AC00..=U+D7A3`), Jamo, ASCII, and symbols. Rendering runs on `GameSurface`, so both CPU and GPU backends produce identical output.

- **Default unchanged:** if `set_font` / `opts.font` are not used, `text` and `text_width` keep using the built-in 8×8 ASCII + 16×16 Hangul bitmap font.
- **Pixel-art crispness:** `threshold = true` (default) snaps glyph coverage at `>= 128` for sharp pixel fonts such as Galmuri11 Bold; pass `{ aa = true }` for smooth anti-aliased rendering.
- **Path sandboxing:** font paths must stay within the plugin root / workspace directory (`..` escapes are rejected).
- **Licensing note:** font files (such as **Galmuri11 Bold**, licensed under the **SIL Open Font License 1.1**) are provided by the plugin and are **not** bundled into pyro.

```lua
local font, line_h = pyro.game.load_font("fonts/Galmuri11-Bold.ttf", 11)
assert(font, line_h)
pyro.game.set_font(font)
pyro.game.text(24, 24, "안녕하세요! 뷁홝힣", "#ffffff")
```

## Bitmap Font Coverage & Limits

- **ASCII (`Font8x8`):** Built-in 8×8 1bpp glyphs for printable ASCII `0x20..=0x7E` (95 characters).
- **Hangul (`HangulFont`):** Embedded `assets/fonts/hangul16.bin` (84,608 bytes / 82.6 KB) containing 2,350 KS X 1001 precomposed Hangul syllables at 16×16 1bpp, generated offline via `tools/gen_hangul_font.py` from Noto Sans CJK KR.
- Characters outside printable ASCII and KS X 1001 Hangul are safely skipped without panicking.

## Color Syntax

Every `color` argument accepts the same formats as `pyro.tui`:

- **Hex string (opaque):** `"#rrggbb"` (case-insensitive, e.g. `"#1a1d28"`, `"#ffd400"`).
- **Hex string (with alpha):** `"#rrggbbaa"` (case-insensitive, e.g. `"#388bfd80"`).
- **Palette index:** integer `0..=15` matching the built-in 16-color TUI palette (see [`pyro.tui` palette indices](/plugins/api/tui#standard-16-color-palette-indices)).

## Minimal Example

```lua
pyro.game.open({
  w = 640,
  h = 480,
  scale = 1,
  title = "Hello pyro.game",
  fps = 30,
})

pyro.game.clear("#10141c")
pyro.game.fill_rect(40, 40, 200, 120, "#24344c")
pyro.game.rect(40, 40, 200, 120, "#e5c07b")
pyro.game.fill_circle(320, 240, 48, "#388bfd")
pyro.game.circle(320, 240, 48, "#f0f6fc")
pyro.game.line(40, 420, 600, 420, "#56d364")
pyro.game.present()
```

## Frame Loop Profiler (`PYRO_GAME_PROFILE=1` / `pyro.game.profile(true)`)

The frame loop profiler is **off by default** (zero overhead when disabled: a single relaxed atomic load, no timers or allocations).

Enable it either before launch or dynamically from Lua:

```bash
PYRO_GAME_PROFILE=1 pyro
```

```lua
pyro.game.profile(true)   -- enable
pyro.game.profile(false)  -- disable
pyro.game.profile()       -- query current state
```

Every second (when at least one sample is recorded), a summary line is written to `Debug Output` and the diag log:

```text
[pyro.game.prof] 1s summary: frames=60 gap(avg=16.67 max=17.40)ms cb(sum=500.00 avg=8.33 max=16.20)ms lua(sum=120.00 avg=2.00 max=4.10)ms draw(calls=1440 sum=380.00 avg=6.33 max=12.10)ms sprite(n=900 sum=210.00 avg=0.23 max=0.80)ms fill(n=240 sum=40.00 avg=0.17 max=0.50)ms line(n=60 sum=5.00 avg=0.08 max=0.20)ms text(n=120 sum=30.00 avg=0.25 max=0.60)ms dither(n=60 sum=90.00 avg=1.50 max=1.90)ms other(n=60 sum=5.00 avg=0.08 max=0.25)ms sync(avg=0.05 max=0.12)ms acq(avg=0.20 max=0.40)ms pres(n=60 avg=1.00 max=2.10)ms redraw(n=12 avg=0.80 max=1.50)ms
```

- `cb`: total `on_frame(dt)` callback time (`sum`/`avg`/`max` per frame).
- `lua`: non-draw portion of `cb` (`max(0, cb - draw)` per frame).
- `draw`: total draw call time across all categories (`calls` total in the window, `sum`/`avg`/`max` per frame).
- Per-category buckets (`n` = calls, `sum` = total ms, `avg` = ms per call, `max` = max single call ms):
  - `sprite`: `pyro.game.sprite` (static sprites and APNG animation frames)
  - `fill`: `clear`, `pixel`, `fill`, `fill_rect`, `rect`
  - `line`: `line`
  - `text`: `text` (custom TTF/OTF and built-in bitmap font)
  - `dither`: palette + Bayer 8×8 filter inside `palette_apply` and auto-apply in `present`
  - `other`: `circle`, `fill_circle`, `tiles`
- Any single stage or callback `>= 50 ms` immediately logs a `[pyro.game.prof] SLOW ...` line; for `callback`, it includes the Lua/draw breakdown for that frame.

## Milestones

| Milestone | Scope | Status |
| :--- | :--- | :--- |
| **G1** | `open`/`close`/`size`/`is_open`, window 1:1 + letterbox resize, `Ctrl+0` reset, `Ctrl+K` hook, primitives (`clear`, `pixel`, `fill`/`fill_rect`, `rect`, `line`, `circle`, `fill_circle`, `clip`), `present`, lazy init | Done |
| **G2** | `load_sprite`/`free_sprite`/`sprite` (PNG, LRU cache, nearest/bilinear, flip, alpha), `blend("alpha"\|"add"\|"mul"\|"none")`, `alpha(a)` | Done |
| **G3** | `tilemap` + `tiles(handle, map, cam_x, cam_y)` with camera offset & culling | Done |
| **G4** | `on_frame(dt_sec)` loop, `on_key`/`on_mouse`, `start`/`run`/`stop`, `key_mode`, `Ctrl+0` reset, `Ctrl+K` toggle, logical mouse mapping | Done |
| **G5** | Bitmap dot-matrix font (`text`, `text_width` — 8×8 ASCII + 16×16 Hangul KS X 1001 atlas) | Done |
| **G6** | ROTTK-1 rewrite on `pyro.game` | Planned |
