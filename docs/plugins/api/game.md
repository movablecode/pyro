# 2D Game Renderer (`pyro.game`)

`pyro.game` is a lightweight, lazy-loaded 2D framebuffer renderer for plugins that need crisp pixel-art graphics in an independent OS window. It writes directly to a 32-bit RGBA framebuffer (no anti-aliasing) and presents via `winit` and `softbuffer` with **zero new crate dependencies**.

> **Status (G1):** Framebuffer surface, basic drawing primitives, independent window with aspect-ratio-preserving letterboxing, `Ctrl+0` 1:1 reset, and `Ctrl+K` game-key mode toggle hook. Sprites, tilemaps, frame/input callbacks, and bitmap font rendering are scheduled for G2–G5. See [Design: `pyro.game`](/design/game-renderer) for the full design.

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
- **`Ctrl+K`:** toggles the game-key mode hook. In G1 this flips a state flag for input routing; full editor-shortcut suppression and configurable chords are scheduled for G4.

## G1 API Reference

All coordinates are in logical game pixels with `(0, 0)` at the top-left corner.

| Function | Signature | Description |
| :--- | :--- | :--- |
| `open` | `pyro.game.open(opts)` | Initializes the framebuffer and opens the game window. Options: `w` (default `640`), `h` (default `480`), `scale` (default `1`), `title` (window title), `fps` (default `30`). |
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

## Milestones

| Milestone | Scope | Status |
| :--- | :--- | :--- |
| **G1** | `open`/`close`/`size`/`is_open`, window 1:1 + letterbox resize, `Ctrl+0` reset, `Ctrl+K` hook, primitives (`clear`, `pixel`, `fill`/`fill_rect`, `rect`, `line`, `circle`, `fill_circle`, `clip`), `present`, lazy init | Current |
| **G2** | `load_sprite`/`free_sprite`/`sprite` (PNG, nearest, alpha), `blend("alpha"\|"add"\|"mul"\|"none")` | Planned |
| **G3** | `tilemap` + `tiles(map, camera_x, camera_y)` | Planned |
| **G4** | `on_frame(dt_ms)` loop, `on_key`/`on_mouse`/`on_resize`, full `Ctrl+K` game-key mode routing | Planned |
| **G5** | Bitmap dot-matrix font (`text`, `text_width` — 8×8 ASCII + 16×16 Hangul atlas) | Planned |
| **G6** | ROTTK-1 rewrite on `pyro.game` | Planned |
