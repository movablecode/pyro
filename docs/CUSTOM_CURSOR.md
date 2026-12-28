# Custom OS Cursor API (`pyro.term.set_cursor`, `pyro.tui.set_cursor`)

Allows plugins to change the **hardware OS mouse pointer** using `winit` 0.30 `CustomCursor` — zero extra per-frame drawing, zero double-pointer lag, and instant OS movement without redrawing the game frame.

## Capability Flag
```lua
if pyro.term.has_cursor then ... end
if pyro.tui.has_cursor then ... end
```

## API
```lua
local ok, err = pyro.term.set_cursor(term_id, spec, opts)
local ok, err = pyro.tui.set_cursor(popup_id, spec, opts)
```
- `spec`:
  - `"default"` — restore Pyro / OS default cursor.
  - `"none"` (or `"hidden"`) — hide OS cursor while inside the content area.
  - Relative image path (`.png` or `.webp`, verified strictly inside plugin root via `pixel_layer::resolve_image_path`).
- `opts` (optional table):
  - `hot_x` (u16, default `0`) — logical hotspot X offset.
  - `hot_y` (u16, default `0`) — logical hotspot Y offset.
  - `size` (u32, default `32`) — logical target square size (scaled by DPI, clamped to `[1, 128]`).
- Returns:
  - `true, nil` on success
  - `false, reason` on invalid format, path traversal, missing file, decode error, or unknown tab id.

## Scope & Lifecycle
- Applies **only** while the pointer is strictly inside the active tab's content area (or Popup TUI).
- Restores the default cursor immediately over menu bar, tab bar, sidebar, status bar, other tabs, and floating overlays.
- Decoded RGBA bitmaps and `winit::window::CustomCursor` handles are cached per `(canonical_path, target_px, hot_x, hot_y)` so mouse movement never re-decodes images.
- `release_plugin()` evicts cached cursor bitmaps and clears specs owned by that plugin.

## Cross-OS Notes (winit 0.30)
- **Windows**: Supported (RGBA custom cursor clamped to `<= 128px`). *Not runtime-verified on Windows in this Linux build environment.*
- **macOS**: Supported via `NSCursor` in winit 0.30. *Not runtime-verified on macOS in this Linux build environment.*
- **Linux X11**: Supported via Xcursor RGBA. *Build-verified here; requires `libasound2-dev` for full audio build.*
- **Linux Wayland**: Supported via `wl_cursor`/surface in winit 0.30 (compositor-dependent). *Not runtime-verified under a live Wayland compositor here.*
