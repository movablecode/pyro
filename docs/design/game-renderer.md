# Design: `pyro.game` — 2D game renderer (lightweight, lazy)

Status: proposed 2026-12-25. Owner decisions included (marked `[확정]`).

## 1. Goal
Give pyro a **2D game rendering engine** that is light enough to live inside the
editor and loads **only when a plugin actually uses it**.

- `[확정]` No new third-party dependencies: reuse `winit 0.30`, `softbuffer 0.4`,
  `image 0.25 (png)`, `mlua/LuaJIT`. (tiny-skia is already present too, but the
  game surface writes a raw 32-bit framebuffer directly — no anti-aliasing, so
  pixels stay crisp.)
- `[확정]` Lazy: `pyro.game` is a stub at startup. The first `pyro.game.*` call
  (usually `open`) allocates the surface and creates the window. A session that
  never opens a game pays **zero** memory and zero window cost.
- `[확정]` Windowed game (independent OS window), not fullscreen, no audio.
- `[확정]` Tilemaps, sprites, blend modes are required.
- `[확정]` Bitmap dot-matrix font for text (not the editor's smooth font).

## 2. Surface model
- `pyro.game.open{ w=640, h=480, scale=1, title="...", fps=30 }`
  - `[확정]` default logical resolution **640 x 480**; a plugin may pick any size.
  - The game renders into a **logical w x h framebuffer** (u32 RGBA).
  - `scale` = integer window magnification (default 1). Window opens at
    **w x h logical px, 1:1 exact match** (`[확정]`).
- `pyro.game.close()`, `pyro.game.size() -> w, h`, `pyro.game.resize(w, h)`.
- Present: `pyro.game.present()` (or automatic at end of `on_frame`).

## 3. Window behaviour (`[확정]`)
- Opens at exactly `w x h` (logical px, 1:1). The window is **resizable**.
- On resize: **aspect ratio is preserved**; any leftover area is filled with
  **black bars** (letterbox/pillarbox). Integer or fractional scaling is allowed
  for the resized case (nearest-neighbour when the scale is integral; bilinear
  otherwise).
- **Integer-scale hotkeys**:
  - `Ctrl+0` resets the window to the exact logical size 1:1 (`w x h`).
  - `Ctrl+2` resizes the window to exact `2x` integer scale (`2w x 2h`, nearest-neighbour, zero black bars).
  - `Ctrl+3` resizes the window to exact `3x` integer scale (`3w x 3h`, nearest-neighbour, zero black bars).
  (Chosen because `Ctrl+0`/`Ctrl+2`/`Ctrl+3` are chords that do not clash with plain game keys.)
- **Game-key mode**: a chord (e.g. `Ctrl+K` like a sidebar toggle) enters a
  "game key mode" — while active, game keys are delivered to the game window and
  editor shortcuts are suppressed, so a game can bind any plain key safely.
  The chord is configurable per game (`open{ key_mode = "ctrl+k" }`); default
  `Ctrl+K`. Pressing it again leaves the mode.

## 4. Drawing API (all coordinates in game pixels)
- Clear / pixels: `clear(color)`, `pixel(x,y,color)`, `fill(x,y,w,h,color)`,
  `line(x1,y1,x2,y2,color)`, `rect(x,y,w,h,color)`, `fill_rect`, `circle`,
  `fill_circle`, `poly(points,color)`, `fill_poly(points,color)`.
- Sprites: `load_sprite(path) -> handle, w, h`, `free_sprite(h)`,
  `sprite(h, x, y[, {flip_x, flip_y, alpha, sx, sy}])`.
  PNG only (same sandbox rule as `px.image`: plugin dir or cwd).
- Tilemaps: `tilemap{ tileset=<sprite handle>, tile_w=16, tile_h=16, cols, rows }`
  then `tiles(map, camera_x, camera_y)` where `map` is a flat array of tile
  indices (0 = empty). `tileset` is a sprite sheet.
- Blend modes: `blend("alpha"|"add"|"mul"|"none")` — applied to subsequent
  sprite/tile draws.
- Text: `text(x, y, str, color[, size])` using the **bitmap font**
  (8x8 ASCII + 16x16 Hangul glyph atlas; the atlas is a PNG asset shipped with
  the engine or with the plugin). `text_width(str)` helper.
- Global: `alpha(a)`, `clip(x,y,w,h)`, `rgb(r,g,b)`, `rgba(r,g,b,a)`.
- Color spellings: `"#rrggbb"`, `"#rrggbbaa"`, palette index 0-15 (same as TUI).

## 5. Loop and input
- `on_frame(fn(dt_ms))` — called at `fps` (default 30, 16..60 range). Uses the
  same timer mechanism as `pyro.tui.set_interval` (16ms floor).
- `on_key(fn(ev))` — `ev = { key, text, ctrl, shift, alt }` (same shape as the
  TUI key event).
- `on_mouse(fn(ev))` — `ev = { type="press|release|drag|wheel", x, y, button }`
  in game pixels.
- `on_resize(fn(w, h))` — logical size did not change; the window did. The
  engine handles letterboxing itself; the callback is informational.

## 6. Lazy loading
- At startup `pyro.game` exists as a **stub table** whose functions error only
  if called before init; the first call initialises the module:
  `GameSurface` (framebuffer) + winit window + softbuffer surface.
- Rust side keeps `Option<GameSurface>`; the event loop checks it once per
  redraw/key event. No surface → no work.
- `close()` drops the surface and window; a later `open()` re-initialises.

## 7. Implementation layout
```
src/game/mod.rs       GameSurface: framebuffer, clear, pixel/shape primitives
src/game/sprite.rs    PNG decode cache, nearest/bilinear blit, blend modes
src/game/tilemap.rs   tileset slicing + tile blit with camera offset
src/game/font.rs      bitmap font (8x8 ASCII + 16x16 Hangul atlas)
src/game/window.rs    winit window + softbuffer present, resize/letterbox,
                      Ctrl+0 reset, Ctrl+K key mode
src/lua_vm.rs         pyro.game bindings (lazy stub -> init on first call)
src/main.rs           event loop: optional game surface routing
```
- Existing TUI/px paths untouched (the game window is a separate winit window
  and a separate softbuffer surface).
- `design/game-renderer.md` (this file) is the reference.

## 8. Performance budget
- 640x480 = 307,200 px; 30 fps → 9.2M px/s. CPU blit in Rust handles hundreds of
  millions of px/s; frame budget target < 2 ms at 640x480.
- Bench gate: 640x480, 240 tiles (16px) + 64 sprites → frame < 2 ms.

## 9. Milestones
| M | Content | Verify |
|---|---|---|
| G1 | `open/close/size`, window at exact w x h, `clear/fill/pixel/line/rect`, `present`, lazy init | window opens 640x480, shapes drawn (shot test) |
| G2 | `load_sprite/sprite` (nearest, alpha), `blend(alpha/add/mul)` | pixel-level sprite/blend tests |
| G3 | `tilemap` + `tiles()` with camera | tile blit test |
| G4 | `on_frame(dt)` loop, `on_key/on_mouse`, Ctrl+0 reset, Ctrl+K key mode | 30fps timer, key input, resize letterbox test |
| G5 | bitmap font `text` (ASCII 8x8 + Hangul 16x16 atlas) | text render test |
| G6 | ROTTK-1 rewritten on top of `pyro.game` (map/battle/portraits) | play test |

## 10. Decisions (owner-confirmed 2026-12-25)
- `[확정]` logical resolution chosen by the plugin; default **640x480**.
- `[확정]` bitmap dot-matrix font for text.
- `[확정]` ROTTK-1 is rewritten from scratch on the game renderer.
- `[확정]` window opens at 1:1 logical size; resizable with aspect-ratio lock
  and black bars; `Ctrl+0` resets to 1:1; chord-based game-key mode (default
  `Ctrl+K`).
- `[확정]` lazy load: nothing loads until `pyro.game` is first used.
- `[확정]` no new dependencies; no audio/fullscreen for now.
