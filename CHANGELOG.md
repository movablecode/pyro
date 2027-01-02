# Changelog

All notable changes to `pyro` are grouped by release date and milestone (minor version) in this file.

## [0.9.41] - 2027-01-02

### Added
- Match GPU compositor sprite scaling to CPU rules: integer scales stay nearest-neighbor (`mode 1/2`), fractional scales use bilinear color interpolation (`mode 4/5`).
- Indexed sprites (`mode == 5u`) look up all 4 neighboring texels in `pal_tex` separately and interpolate **RGBA colors** (preserving `tRNS` alpha, `src_rect` clamping, and `flip_x`/`flip_y`) — never interpolating palette indices.
- Add `sprite_filter = "smooth" | "crisp"` option (default `"smooth"`), `pyro.game.sprite_filter()`, and `pyro.game.set_sprite_filter("smooth"|"crisp")` shared across both CPU and GPU compositors (`"crisp"` forces nearest-neighbor at all scales).
- Add `test_gpu_bilinear_indexed_and_rgba_parity` and `test_pyro_game_sprite_filter_api`, and update `docs/plugins/api/game.md`.

## [0.9.40] - 2027-01-02

### Fixed
- Fix GPU compositor sRGB double-encoding brightness shift on sRGB swapchains (e.g. Windows Vulkan `Bgra8UnormSrgb`, `(44, 21, 8)` → `(115, 81, 50)`).
- Keep `comp_rt_tex` render view as `Rgba8Unorm` (raw sRGB bytes, no write encode) and sample it via an `Rgba8UnormSrgb` view when presenting to an sRGB swapchain (`comp_rt_srgb` tracked for format changes), matching `fb_tex` 1:1 with 0 error.
- Add `test_gpu_compositor_srgb_surface_no_double_encoding` reproducing the double-encode shift and verifying 0 channel error across all 256 byte values on both sRGB and linear swapchains.

## [0.9.39] - 2027-01-02

### Added
- Add `pyro.plugin.read_text(rel)`, `pyro.plugin.exists(rel)`, and `pyro.plugin.list([rel_dir])` reading through the current plugin's `PakStack` (`patch` > `code` > `assets`) or unpacked dev folder, strictly rejecting empty (except `list`), NUL, leading `/` or `\`, Windows drive letters, and `..` traversal.
- Enforce topological load order for `manifest.dependencies` across all plugin tiers (`load_plugins_dir`) and report missing/incompatible versions via `pyro.log` (`[pyro-plugin] DEP_WARN: ...`) and the plugin load modal.
- Log startup (`LOAD_ERROR`) and reload (`RELOAD_ERROR`) plugin load errors to `pyro.log` in addition to the editor modal.
- Add `docs/plugins/api/plugin.md` and 3 unit tests covering 3-layer `PakStack`, dev folder + path rejection, and dependency ordering/warnings.

## [0.9.38] - 2027-01-02

### Changed
- **Breaking default change:** Default `compositor` is now **`"cpu"`** (explicit opt-in: games must pass `compositor = "gpu"` or `"auto"` to enable the GPU compositor; `compositor()`, `set_compositor()`, and `has_gpu_compositor` are preserved).

### Added
- Extend batched GPU compositor to cover `text` (built-in 8×8 ASCII, 16×16 Hangul, and custom TTF/OTF `GameFont` as `R8Uint` 1 B/px glyph masks), `circle`/`fill_circle` (exact midpoint/scanline `Fill`), `tiles` (culled `R8Uint` tileset quads), and indexed `APNG anim` frames keyed by `(handle, frame_idx)`.
- Record `PaletteDither` commands with pixel-exact CPU reference parity (`mismatched == 0`), keeping safe `has_cpu_fallback = true` when `palette_apply`/auto-dither fires until the ping-pong post-process shader pass is verified on real GPU hardware.
- Add `test_draw_list_cpu_parity_v0938_all_rest_ops` and lock default `"cpu"` in `test_compositor_mode_defaults_to_cpu` / `test_pyro_game_compositor_api_and_default_cpu`.

## [0.9.37] - 2027-01-02

### Added
- **Batched GPU sprite/shape compositor (`src/game/gpu_compositor.rs`)**: reuses existing `wgpu 25` with zero new dependencies.
- Default `CompositorMode::Auto` enables GPU compositing automatically when the `gpu` display backend is active (no Lua changes required); adds `open({ compositor = "auto"|"gpu"|"cpu" })`, `compositor()`, `set_compositor()`, and `has_gpu_compositor` for explicit opt-out and safe CPU fallback.
- Keeps 8-bit indexed sprites **1 byte/pixel** on GPU (`R8Uint` + 256×1 `Rgba8Unorm` palette LUT texture sampled in WGSL, preserving `tRNS` alpha); single render-pass / single `queue.submit` batching via `VertexStepMode::Instance`, hardware blend states (`Alpha`/`Add`/`Mul`/`None`), and hardware scissor `ClipRect`.
- Adds pixel-exact CPU reference parity test (`test_draw_list_cpu_parity_all_core_ops`), `R8Uint` memory test, and `compositor` API tests. (Follow-up v0.9.38: GPU `text`, `circle`, `tiles`, `palette_apply`/dither, and `APNG` frames.)

## [0.9.36] - 2027-01-02

### Added
- **Frame profiler callback breakdown (`src/game/loop_state.rs`, `src/lua_vm.rs`, `src/main.rs`)**: splits `callback` into `lua` vs `draw` total and per-kind draw buckets (`sprite`, `fill`, `line`, `text`, `dither`, `other`) with `n`/`sum`/`avg`/`max` in the 1s summary and immediate breakdown logging on slow callbacks (`>= 50 ms`).
- Off by default with a single relaxed atomic load (`is_profile_enabled()`) when disabled.
- Updated `docs/plugins/api/game.md` with exact `PYRO_GAME_PROFILE=1` / `pyro.game.profile([bool])` summary format and category mapping.

## [0.9.35] - 2027-01-02

### Fixed
- Route `pixel_layer`, `sprite`, `audio`, and `ttf_font` loaders through `PakStack` so assets in `<plugin>.assets.pak` load via relative paths from `<plugin>.code.pak` and `patch.pak` overrides win.
- Key `sprite` LRU cache by `stack:{plugin}#{layer_tag}::{norm}` to prevent patch-layer override collisions.
- Add virtual `.pak`/`PakStack` support to `GameFont::load_sandboxed` and `resolve_game_path_via_pak_stack` for `load_sprite`, `load_anim`, and `load_font`.

## [2027-01-01] — v0.9.34

### Added
- **Lazy sequential indexed-palette APNG animation loader (`src/game/apng.rs`, reusing `png 0.18.1`, zero new dependencies)**: `pyro.game.has_apng`, `load_anim(path) -> handle, w, h, frames, delays`, `free_anim(handle)`, and `sprite(handle, x, y, { frame = i, ... })`. Full `acTL`/`fcTL` support (sub-rect, `dispose_op`: NONE/BACKGROUND/PREVIOUS, `blend_op`: SOURCE/OVER). Color-type-3 + `tRNS` stays 1 byte/pixel + palette through decode and compositing (no RGBA expansion; 854×480 × 30 frames uses `452,488 B` resident vs `49,190,400 B` full RGBA, ~108.7× less RAM). Works inside `.pak`/`PakStack` and identically on CPU/GPU; ordinary single-frame PNGs are unchanged.

## [2027-01-01] — v0.9.33

### Added
- **Game window borderless fullscreen toggle**: `pyro.game.has_fullscreen`, `set_fullscreen(bool)`, `is_fullscreen() -> bool`, `open`/`start` `{ fullscreen = true }`, and `Alt+Enter` shortcut on the game window (leaving `F11` free for games). Uses `Fullscreen::Borderless(current_monitor)` (no exclusive mode switch), restores previous size/position on exit, keeps aspect-ratio black letterboxing and accurate logical mouse coords/cursor on both CPU and GPU backends.

## [2027-01-01] — v0.9.32

### Changed
- **Live `PakStack` plugin loader wiring (`src/pak.rs`, `src/lua_vm.rs`)**: wired `PakStack` into the live plugin loader (`load_plugins_dir`, `read_plugin_source`, `install_pak_scoped_require`, `read_virtual_bytes`) with companion `<plugin>.<layer>.pak` priority order (`assets` < `audio` < `data` < `code` < other < `patch`), preserving single-pak and dev-directory precedence.
- **Live delta atomic multi-pak updates (`src/package_mgr.rs`)**: wired `apply_pak_updates` / `install_multi_pak_from_index` into `install_from_index_package` with persisted per-pak state (`.pak-states/<name>.json`) and `requires`/`min_assets_version` checks.

## [2027-01-01] — v0.9.31

### Added
- **`pyro.game.memory_info([log])`**: reports `{ sprite_count, indexed_count, rgba_count, index_bytes, palette_bytes, rgba_bytes, total_sprite_bytes, cache_count, cache_cap, fb_bytes, gpu_fb_tex_bytes, font_count }`, and optionally logs a 1-line summary to `Debug Output` when `log == true`. GPU backend verified to allocate only 1 `fb_tex` (zero per-sprite GPU textures).
- **Multi-PAK overlay & delta atomic updates (`src/pak.rs`, `src/package_mgr.rs`)**: adds `PakStack` ordered overlay (later layers override earlier; legacy single-pak fully compatible), `PakLayerSpec` index schema with minimum version requirement checking, SHA-256 delta skipping, `.tmp` staging with `PakArchive::open` verification, and atomic rollback on failure.

## [2027-01-01] — v0.9.30

### Added
- **8-bit indexed PNG sprite storage (`src/game/sprite.rs`, `src/game/tilemap.rs`, `src/game/palette.rs`, `src/lua_vm.rs`)**: color-type-3 indexed PNGs (including 1/2/4-bit packed) are stored as `SpriteData::Indexed { indices, palette }` (1 byte/pixel + per-image ARGB palette with `tRNS` alpha preserved) without expanding to RGBA (~3.95× memory reduction on a 256×256 193-color sprite). Reuses existing `png` crate (zero new downloads). Adds `pyro.game.sprite_info(handle)` and `pyro.game.has_indexed_sprites = true`. Existing RGBA PNG & WebP paths are unchanged.

## [2027-01-01] — v0.9.29

### Added
- **Custom TTF/OTF font loading for `pyro.game` (`src/game/ttf_font.rs`, reusing `cosmic-text`, zero new dependencies)**: `has_custom_font`, `load_font(path, size, opts)`, `set_font(handle|nil)`, `free_font(handle)`, and per-call `opts.font` on `text`/`text_width`. Supports full Unicode Hangul (11,172 syllables + Jamo + ASCII), crisp pixel-font thresholding (default, e.g. Galmuri11 Bold OFL) or optional AA (`aa = true`), plugin-dir sandboxing, and identical CPU/GPU rendering on `GameSurface`. Built-in bitmap font remains the default.

## [2027-01-01] — v0.9.28

### Added
- **`pyro.game` frame loop stage profiler (`pyro.game.profile([bool])`, `PYRO_GAME_PROFILE=1`)**: optional per-stage diagnostic timing (off by default, zero overhead) measuring `gap`, `callback`, `sync`, `present_acquire` (`get_current_texture()`), `present_total`, and `editor_redraw`. Immediately logs slow stages (`>= 50 ms`) and emits a 1-second summary to `Debug Output` / diag logs.

### Fixed
- **Debug Output append-only tailing**: Debug Output tab now uses append-only tailing (`format_append_since`, `append_log_tail`, `set_text_no_undo`) instead of rebuilding the full log and pushing it to the undo stack on every new line. Trims only leading lines beyond 2000 and preserves scroll/cursor position when scrolled up.
- **`pyro.game` loop catch-up debt**: `GameLoop::step()` discards catch-up `accumulator` debt (`>= interval`) after frame stalls so early event-loop wakeups cannot fire rapid back-to-back burst frames; preserves sub-interval phase and exact `since_fire` `dt` reporting.

## [2027-01-01] — v0.9.27

### Added
- **`pyro.game` `scale = "auto"` work-area integer scaling**: `pyro.game.open` / `pyro.game.start` support `scale = "auto"`, picking the largest integer scale (`1..=8`) that fits the primary monitor's usable work area after subtracting DPI-scaled taskbar and window chrome; `fit_auto_scale` pure helper with unit tests. Numeric `scale` and `Ctrl+0/2/3` shortcuts are unchanged.

## [2027-01-01] — v0.9.26

### Fixed
- **`pyro.game` loop `dt` double-counting after a frame hitch (`src/game/loop_state.rs`)**: fixed double-counting of `dt` that caused games to run 5–16× too fast after frame hitches; a separate `since_fire` accumulator now reports exact elapsed time since the last fired frame while `accumulator` handles cadence only.

## [2027-01-01] — v0.9.25

### Added
- **Palette quantization + Bayer 8×8 ordered dither filter (`src/game/palette.rs`, `src/game/mod.rs`, `src/lua_vm.rs`)**: optional logical-framebuffer post-process filter (disabled by default, zero overhead when unused) supporting custom palettes up to 256 colors (default 64-color 4×4×4 RGB cube) via a 32³ RGB LUT and integer Bayer 8×8 matrix. Adds `pyro.game.has_palette`, `palette`, `palette_enabled`, `palette_dither`, `palette_apply`, and `palette_info`. Runs before window scaling so pixels stay crisp across CPU/GPU backends and text/UI drawn after `palette_apply()` remains unfiltered.

### Fixed
- **`pyro.command` argument validation & docs alignment (`src/lua_vm.rs`, `docs/plugins/api/commands.md`, `docs/plugins/quickstart.md`, `docs/manual/terminal/local-terminal.md`)**: validates `pyro.command(name, fn, desc)` argument types (raises a Lua runtime error on non-string `name`, non-function `fn`, or non-string/non-nil `desc`) and aligns documentation to the `(name, fn, desc)` signature.
- **Docs**: `docs/plugins/api/game.md` updated for the palette and Bayer 8×8 ordered dither API.

## [2027-01-01] — v0.9.24

### Added
- **Game sprite tint/gain + atlas sub-rect (`src/game/sprite.rs`, `src/lua_vm.rs`)**: `pyro.game.sprite` now accepts `gain` (`>= 0`, default `1.0`), `tint` (`"#rrggbb"`/`"#rrggbbaa"`, default white; same semantics as `px.image`) and `src = { x, y, w, h }` sub-rectangles (compose with flip/scale/alpha/blend). Defaults are pixel-identical to the previous path. Capability flags `pyro.game.has_sprite_tint` / `has_sprite_src`.
- **Game-window mouse hover + OS cursor shape (`src/main.rs`, `src/game/window.rs`, `src/lua_vm.rs`)**: `pyro.game.on_mouse_move(fn)` delivers logical `(x, y, inside)` coalesced to one call per frame (leave included, correct across `Ctrl+0/2/3` and letterboxing, plugin-scoped); `pyro.game.set_cursor(nil | "default" | named system shape | "hidden" | { image, hot_x, hot_y, size })` switches the OS hardware cursor on the game window.

### Fixed
- **Game loop cadence (`src/game/loop_state.rs`)**: the next frame deadline is scheduled from the previous scheduled instant + interval instead of `now + interval`, so callback/render time no longer stretches the interval (60 fps target no longer dropped to ~45 fps); far-behind frames re-anchor without bursting and the accumulator keeps its remainder.
- **Docs**: `docs/plugins/api/game.md` updated for the new sprite opts, hover callback, cursor API and capability flags.

## [2026-12-31] — v0.9.23

### Security & Fixed
- **Rust-authoritative plugin scope across all callbacks (`src/lua_vm.rs`, `src/tui.rs`)**:
  - Replaced mutable Lua `_current_plugin` trust with Rust-authoritative active plugin tracking to block `_current_plugin` spoofing.
  - Applied `with_plugin_scope` across Workarea, Popup, timer, and game callbacks so plugin `permissions.fs` and scoped APIs consistently resolve to the owning plugin.

## [2026-12-30] — v0.9.22

### Added
- **Image viewer core support (`src/pixel_layer.rs`, `src/lua_vm.rs`, `src/main.rs`, `src/instance_ipc.rs`, `src/shot.rs`)**:
  - `fs`-scoped `px.image` / `px.load_image` for PNG/WebP outside the default roots when a plugin declares/has `permissions.fs = true`.
  - `on_filetype(ext, path)` lazy plugin dispatch with binary/undecodable error suppression.
  - Structured `pyro.term.on_key` hook for Workarea TUI tabs with plugin ID scoping for `pyro.on` / `term.on_key` callbacks.
  - Last Instance localhost IPC forwarding (`instances.tsv`) for single-window file handoff.
  - Routed `shot.open_file` through `open_file_or_dispatch`.

## [2026-12-30] — v0.9.21

### Fixed
- **Debug Output tab auto-tail (`src/main.rs`)**: `sync_live_debug_output_tab()` now sets `ensure_cursor_visible` after refreshing the tab, so the viewport follows the newest line like `tail -f` while the game keeps logging.

## [2026-12-30] — v0.9.20

### Fixed
- **Update All hardening (`src/main.rs`, `src/lua_vm.rs`)**: closes active game windows before updating, reports thread spawn errors, supports `Esc` cancellation, recovers cleanly on plugin reload, and throttles progress UI redraws.

## [2026-12-30] — v0.9.19

### Added
- **`Tools ▸ Plugins ▸ Update All` (`src/package_mgr.rs`, `src/menu.rs`, `src/main.rs`)**: refreshes the plugin index, computes outdated installed plugins, automatically deactivates running targets before updating, displays a live progress modal, and summarizes results.

## [2026-12-30] — v0.9.18

### Fixed
- **Drain pending game window ops on startup (`src/main.rs`)**: `about_to_wait` now drains pending `open`/`close`/`present` requests even when the game loop isn't running yet, fixing synchronous `pyro.game.start()` during startup.
- **Unified `close_game_window` cleanup (`src/main.rs`, `src/lua_vm.rs`, `src/game/window.rs`)**: centralizes close paths, dispatches `on_close` once, logs `[pyro.game] closed` to `pyro.log` / Debug Output, and keeps the game's Debug Output tab open after exit.

## [2026-12-30] — v0.9.17

### Fixed
- **Console REPL `shot` input routing (`src/shot.rs`)**: routes `shot.term_input` / `type_text` through `emit_term_input_focused` so Console REPL receives scripted input properly.
- **Terminal shrink resize preserves banner/prompt (`src/terminal.rs`)**: discards empty trailing rows first when shrinking height so banner and prompt lines aren't pushed out of view.

## [2026-12-30] — v0.9.16

### Added
- **Interactive Console REPL tab (`src/console_repl.rs`, `src/lua_vm.rs`, `src/main.rs`, `docs/TAB_INTERFACES.md`)**: adds an interactive Lua Console REPL tab and documents Pyro's tab interface architecture.

## [2026-12-30] — v0.9.15

### Fixed
- **DPI-independent game window sizing (`src/game/window.rs`)**: switched game window creation and integer-scale resize (`Ctrl+0`/`Ctrl+2`/`Ctrl+3`) from `LogicalSize` to `PhysicalSize` so high-DPI displays don't multiply window dimensions unexpectedly.

### Added
- **GPU fail-open hardening & capability negotiation (`src/game/window.rs`, `src/gpu_backend.rs`, `docs/PYRO_ROBUSTNESS.md`)**: hardened `wgpu` uncaptured error / device-lost handling with single-boundary capability negotiation and documented cross-system robustness principles.

## [2026-12-30] — v0.9.14

### Fixed
- **Surface `max_texture_dimension_2d` panic on high-DPI / large windows (`src/game/window.rs`, `src/gpu_backend.rs`)**: requests adapter limits via `using_resolution(adapter.limits())` instead of capping at `downlevel_defaults()` (`2048px`), clamps `SurfaceConfiguration` dimensions to `max_texture_dimension_2d`, and catches `configure` validation errors so oversized surfaces fail open cleanly to CPU instead of panicking.

## [2026-12-30] — v0.9.13

### Added
- **`pyro.debug_output.log(level, msg)` and `open({ title })` (`src/lua_vm.rs`, `src/main.rs`, `docs/DEBUG_OUTPUT.md`)**: allows Lua plugins/games to emit structured log lines directly into the Debug Output tab/ring buffer and open a named per-game Debug Output tab.
- **GPU backend probe stage in window title & step-by-step `log_diag` (`src/game/window.rs`)**: displays the current GPU initialization probe stage in the game window title and records each probe step in `pyro.log` / Debug Output for instant diagnostics if driver initialization stalls.

## [2026-12-30] — v0.9.12

### Added
- **Per-game live Debug Output tabs (`src/console.rs`, `src/main.rs`, `src/lua_vm.rs`, `docs/DEBUG_OUTPUT.md`)**: auto-opens a read-only `Debug Output: <game title>` tab on `pyro.game.start` (reused on relaunch of the same game, scoped from each tab's `start_seq`). Tabs remain open after the game closes, and the ring buffer continues collecting even when tabs are closed.
- **Mirroring & access API**: mirrors `log_diag` lines into `ConsoleLog`, logs `present()` errors/fallbacks/panics, adds `pyro.debug_output.open()` Lua API, and adds the `Debug: Output` command palette entry.
- **Deduplicated startup log**: avoids duplicate startup log entries.

## [2026-12-30] — v0.9.11

### Changed
- **Windows native DX12 enabled (`Cargo.toml`, `src/gpu_backend.rs`, `src/game/window.rs`)**: upgraded `wgpu` from `24` to `25` with explicit native backends (`wgsl`, `vulkan`, `dx12`, `metal`, `gles`, `webgpu`), eliminating the `wgpu-hal 24.0.4` / `gpu-allocator 0.27` (`windows 0.54` vs `0.58`) compile failure. Default `pyro.game` backend remains `"gpu"` with fail-open `"cpu"` fallback.
- **Migrated deprecated `wgpu` calls**: updated `request_adapter` (`Result`), `request_device` (`trace: wgpu::Trace::Off`), and replaced `ImageCopyTexture` / `ImageDataLayout` with `TexelCopyTextureInfo` / `TexelCopyBufferLayout`.

### Added
- **Diagnostic file logging (`pyro.log`, `src/main.rs`, `src/game/window.rs`)**: writes startup, `pyro.game` backend init result (requested/active backend, full `adapter.get_info()`, surface caps & chosen format/alpha/present mode, fallback/failure reason), `present()` errors, `SurfaceError::Lost`/`Outdated`, and panic messages (while preserving the default panic hook) to `%LOCALAPPDATA%\pyro\pyro.log` on Windows or `$XDG_STATE_HOME/pyro/pyro.log` (`~/.local/state/pyro/pyro.log`) on Linux/macOS.
- **Adapter details in `pyro.game.backend_info()` (`src/game/mod.rs`, `src/lua_vm.rs`)**: added `adapter_name` and `adapter_backend` fields.

### Fixed
- **Prevent past `ControlFlow::WaitUntil(deadline)` spin (`src/main.rs`)**: re-read `Instant::now()` after `dispatch_game_frame` / `sync_game_window` and clamp `deadline` to at least `now + 1ms` to avoid Win32 message-pump starvation when a frame takes longer than the frame interval.

## [2026-12-30] — v0.9.10

### Changed
- **`wgpu` feature flags (`Cargo.toml`)**: explicitly keep `wgsl`, `vulkan-portability` (`vulkan`), `metal`, `angle` (`gles`), and `webgpu` (`default-features = false`); `dx12` remains disabled on `wgpu 24` due to upstream `gpu-allocator 0.27` (`windows 0.54`) vs `wgpu-hal 24.0.4` (`windows 0.58`) mismatch.
- **Diagnostic note (`docs/GPU_BACKEND.md`)**: documented `backend = "cpu"` fallback option to isolate `wgpu` / `GpuPresenter` issues on real hardware.

## [2026-12-29] — v0.9.9

### Added
- **Lock-free SPSC ring buffer (`src/audio/stream.rs`)**: replaced `Mutex<RingBuf>` + `try_lock` with a zero-lock atomic single-producer/single-consumer `SpscRing` (`Acquire`/`Release` indices, `drain_all`, concurrent stress unit test) so the `cpal` audio callback never locks or blocks while pulling streamed samples.
- **Real `pyro.sound.seek` & `pyro.music.seek(sec)` (`src/audio/stream.rs`, `src/audio/mod.rs`, `src/lua_vm.rs`)**: wired non-blocking Ogg granule-based seek (`StreamHandle::seek_sec`) and cached clip seek; `pyro.music.pause()`/`resume()` now preserves and restores playback position across resume.
- **`.pak` Opus streaming (`src/audio/decoder.rs`, `src/audio/stream.rs`, `src/audio/mod.rs`)**: added `ArcCursor` + `open_decoder_from_arc_bytes` + `StreamSource::Bytes` so streamed music/ambient tracks inside `.pak` archives stream directly from compressed `Arc<[u8]>` bytes without full PCM RAM decode.

## [2026-12-29] — v0.9.8

### Added
- **`pyro.game` `wgpu` GPU backend (enabled by default via `gpu` feature, `src/gpu_backend.rs`, `src/game/window.rs`, `src/shaders/sprite_lit.wgsl`)**: `GameWindow` now presents frames via `wgpu 24` textured quads (WGSL aspect-ratio-preserving letterbox blit) when `backend = "gpu"` (the new default) and gracefully fails open to CPU `softbuffer` whenever no adapter/driver is available or under headless CI/unit tests.
- **Backend selection & query API (`src/game/mod.rs`, `src/lua_vm.rs`)**: `pyro.game.start({ backend = "gpu" | "cpu" })` and `pyro.game.open({ backend = "gpu" | "cpu" })` (precedence: explicit option > `PYRO_GAME_BACKEND` env > default `"gpu"`), plus `pyro.game.backend()` and `pyro.game.backend_info()` (`{ requested, active, gpu_compiled, fallback_reason }`).
- **Docs**: updated `docs/GPU_BACKEND.md` for default `gpu` feature, `pyro.game` runtime option, and fail-open fallback semantics.

## [2026-12-29] — v0.9.7

### Added
- **Pure-Rust Ogg Opus audio & streaming engine (`src/audio/`, `audio-opus` default feature, `ogg 0.9` + `rusty-opus 1.2`)**: zero C/CMake dependency (preserves `manylinux2014` glibc 2.17 ABI). Hybrid decode: short SFX/voice cached (16 MiB LRU for voice), `music`/`ambient` streamed via dedicated background decode thread + bounded 48 kHz stereo `f32` ring buffer. Magic-byte format detection (`RIFF/WAVE`, `OggS`+`OpusHead`), `OpusHead.pre_skip` parsing (no hardcoded 312), seamless looping with 80 ms pre-roll on seek, `.pak` audio support (`.wav`/`.opus`/`.ogg`), and `pyro.sound.*` extensions (`duration`, `position`, `is_playing`, `voice`, `duck`, `cache_stats`, `on_end`). Includes `tools/encode_audio.py`, `docs/AUDIO_OPUS.md`, and `tests/opus_poc.rs`.
- **High-level `pyro.music.*` track library API (`src/lua_vm.rs`)**: adds `register`, `unregister`, `preload`, `set_playlist`, `play`, `queue_next`, `stop`, `pause`, `resume`, `seek`, `volume`, `set_duck`, `current`, and `on_end` built on `pyro.sound.*` (full backward compatibility preserved).
- **`pyro.game` `.pak` & WebP sprite loading (`src/game/sprite.rs`)**: `SpriteCache::load_png_sandboxed` now supports `.pak` archive paths via `crate::pak::split_pak_path` + `open_or_get_under_roots` and decodes both PNG and WebP via magic-byte detection (`image::guess_format`, reusing existing `webp` feature).
- **`pyro.game.on_close(fn)` callback (`src/lua_vm.rs`, `src/main.rs`)**: invoked when the independent game OS window receives `CloseRequested` (also accepted as `on_close` in `pyro.game.start` opts), eliminating `is_open()` polling.
- **Manifest dependency checker (`src/plugin_manifest.rs`)**: adds `check_dependencies` reusing `package_mgr::version_satisfies` as the single source of truth (no duplicate semver semantics).
- **`1280×720` SW blit benchmark (`src/game/sprite.rs`)**: measured **`10.07 ms/frame` (`99.3 fps` over 120 frames)** in `--release` (full-screen background + 4× `256×512` alpha sprites) — 6.6 ms headroom within a 60 fps (`16.67 ms`) budget.

### Changed
- **Real-time safe `cpal` callbacks (`src/audio/mod.rs`)**: switched `mixer_cb.lock()` to non-blocking `try_lock()` and pre-allocated fixed scratch buffers for `I16`/`U16` output (no blocking or heap allocation inside the audio callback).
- **Synced root `VERSION` file**: updated stale `0.8.6` to `0.9.7` to match `Cargo.toml`.

## [2026-12-29] — v0.9.6

### Fixed
- **Empty/data directories no longer shadow `.pak` plugins (`src/lua_vm.rs`, `fix/pak-dir-shadow`)**: directories without `pyro-plugin.moon` (such as `installed/bequest/settings.lua` created at runtime) are skipped instead of being recorded in `seen_names`, so `installed/bequest.pak` remains discoverable on restart. Logs a warning when a real plugin directory shadows a `.pak` of the same name.
- **Regression test**: added `test_restart_pak_and_empty_dir_shadow_standalone` covering `bequest/settings.lua` alongside `bequest.pak`.

## [2026-12-29] — v0.9.5

### Fixed
- **`tools/pyro_pak.py` `SKIP_FILES` path matching bug**: changed `fn in SKIP_FILES` (basename-only, which accidentally dropped nested modules like `engine/settings.lua` in `bequest` v1.0.20/v1.0.21 `.pak` archives) to root-relative `rel in SKIP_FILES` so only root `./settings.lua` is skipped.
- **`tools/pyro_pak.py verify` required-module check**: parses direct `require(...)` calls in `init.lua` (ignoring comments and `pcall(require, ...)`) and fails verification if any required module is missing from the archive. Added `tools/test_pyro_pak.py`.

## [2026-12-29] — v0.9.4 (RC)

### Added
- **Package manager `.pak` install/update/rollback (`feat/pak-install`)**: supports `pak_url` and `pak_sha256` index fields, atomic `.pak.bak` rollback on update failure, and `remove_installed_plugin` support for `.pak` plugins.

## [2026-12-29] — v0.9.3

### Added
- **PAK plugin packaging (`src/pak.rs`, `tools/pyro_pak.py`, `docs/PLUGIN_PAK.md`)**: a plugin can ship as a single `.pak` (zip container) — `plugins/installed/<name>.pak`. No disk extraction: Lua `require`, images (`.png`/`.webp`) and audio (`.wav`) are read straight from the archive in memory. A directory of the same name always takes precedence (live dev editing). Path traversal / absolute paths / drive prefixes rejected; corrupt `.pak` fails open. `pyro_pak.py pack|verify|list|hash` builds packs and prints code/art/audio SHA-256 buckets for split-pack incremental downloads.

## [2026-12-28] — v0.9.2

### Added
- **OS Custom Cursor API (`src/cursor_api.rs`, `src/lua_vm.rs`, `src/main.rs`, `docs/CUSTOM_CURSOR.md`)**:
  - Added `pyro.term.set_cursor(id, spec[, opts])` and `pyro.tui.set_cursor(id, spec[, opts])` plus `has_cursor` capability flags using `winit` 0.30 `CustomCursor` (hardware OS pointer, zero redraw lag, zero double pointer).
  - DPI-keyed RGBA bitmap & handle cache, strict plugin-root path guard, content-area scope guard, and owner cleanup / handle eviction on `release_plugin()`.

### Fixed
- **Overlay Z-order & mouse capture (`src/main.rs`, `src/tui_mouse.rs`)**:
  - Unified overlay Z-order with render order so menus, modals, and floating overlays capture mouse input first without leaking clicks to underlying workarea TUIs/games.
- **Plugin close memory leak (`src/pixel_layer.rs`, `src/lua_vm.rs`)**:
  - Evicted closed plugin's `ImageCache` prefix entries and purged dead `LitCache` entries inside `release_plugin()`.

### Notes
- `feat-opus` (Opus audio decoder) is intentionally deferred to the next release.

## [2026-12-28] — v0.9.1

### Added
- **In-app Console log (`src/console.rs`, `src/menu.rs`, `src/lua_vm.rs`, `src/main.rs`)**:
  - Added bounded 2000-line `ConsoleLog` ring buffer (`STDOUT` / `STDERR` / `INFO`) mirroring Lua `print()`, plugin/timer/mouse errors, and startup diagnostics without swallowing real stdout/stderr.
  - Added `Tools > Console` menu item, Command Palette entries (`console:open`, `console:clear`, `console:save`), and `Ctrl+Shift+C` outside terminal/SSH tabs (terminal/SSH tabs retain `Ctrl+Shift+C` selection copy).
  - Console opens in a read-only tab titled `"Console"`.
  - `save_to_file()` drops the console mutex before disk I/O, and `log_stdout`/`log_stderr` use fallible `writeln!` to avoid broken-pipe panics.
- **Opt-in Workarea TUI hover events (`src/tui_mouse.rs`, `src/lua_vm.rs`, `src/terminal.rs`, `src/main.rs`)**:
  - Extended `pyro.term.on_mouse(id, fn[, { hover = true }])` with opt-in `"move"` (cell + grid-relative `px_x`/`px_y`, same-cell coalesced) and `"leave"` events, plus `pyro.term.has_hover` capability flag.
  - Added `dirty_gen` tracking so hover callbacks that make no visual changes skip redraws.
- **Timer liveness for Workarea TUIs (`src/lua_vm.rs`)**:
  - Kept `tui_scoped` timers alive while either a popup TUI or a Workarea TUI tab is active, and logged a warning to Console when dropped.

### Fixed
- **Menu dropdown rendering & Plugin menu items (`src/main.rs`, `src/menu.rs`, `src/shot.rs`)**:
  - Reset `dropdown_buffers` font size/wrap state on menu dropdowns and added Plugin menu items.
  - Added `shot.close_modal()` and `shot.open_menu()` helpers for automated menu screenshots.

## [2026-12-28] — v0.8.11

### Added
- **Plugin dependencies (`package_mgr.rs`, `main.rs`)**:
  - Added `dependencies: BTreeMap<String, String>` to `IndexPackage` (parsed from and serialized to `index.json`).
  - Added `version_satisfies(version, req)` supporting `>=`, `>`, `<=`, `<`, `=`, `^` (0.x-aware), `~`, bare semver, `*`, and space/comma-separated AND constraints.
  - Added `install_with_dependencies(...)` with lock-version skip, recursive transitive installation (depth limit 8, cycle guard), and clear missing-dependency errors.
  - Updated `install_package_from_cache` in `src/main.rs` to install dependencies first and report them in the install modal.

## [2026-12-27] — v0.8.10

### Added
- **Lazy audio engine & `pyro.sound.*` API (`b61eacd`, `603d8d2`)**:
  - Added `src/audio.rs` with a built-in PCM 16-bit WAV decoder (mono/stereo, 22050/44100/48000 Hz), 4-channel mixer (`music`: 1, `ambient`: 1, `sfx`: 8 concurrent, `voice`: 1), linear resampling, fade-in/out envelopes, sandboxed plugin-relative path resolution (with `assets/sfx/<id>.wav` auto-probe), lazy `cpal` output backend (`default = ["audio"]`), fail-open `Ok(false)` when no device is available or `audio` is disabled, and `release_plugin` cleanup on plugin deactivation.
  - Added Lua bindings `pyro.sound.{available,load,unload,play,music,ambient,stop,volume}` in `src/lua_vm.rs`, docs in `docs/plugins/api/sound.md` (linked from `docs/index.md`), and Lua-level + Rust unit tests with 6 generated WAV fixtures (`tools/gen_test_wav.py`, `tests/fixtures/audio/`).
  - Updated Linux build requirements in `README.md` (`libasound2-dev` / `alsa-lib-devel`) and CI workflows (`.github/workflows/ci.yml`, `.github/workflows/release.yml` manylinux2014 `yum install -y alsa-lib-devel`).

## [2026-12-27] — v0.8.9

### Added
- **Pixel layer dynamic lighting (`cb41ac4`)**: Extended `pyro.tui.px.image(src, x, y [, w [, h [, alpha [, opts]]]])` with an optional 7th `opts` table supporting multiplicative `tint` (`"#rrggbb"` / `"#rrggbbaa"`, default white) and brightness `gain` (finite number `>= 0`, default `1.0`). Added `tint`/`gain` to `PxCommand::Image`/`PxPrim::Image`, a zero-overhead identity fast path, premultiplied-safe `apply_light_pixmap`, and a bounded 32-entry `LIT_CACHE` keyed by `Weak<PxImage>` pointer + quantized `(tint, gain)`.

## [2026-12-27] — v0.8.8

### Added
- **Pixel layer WebP decoding (`3cdefac`)**: Enabled the `webp` feature on `image` `0.25` (`image-webp v0.2.5`), generalized `pixel_layer::decode_png` into `decode_image` (magic-byte detection restricted to PNG/WebP with existing dimension/allocation limits and alpha premultiplication; `decode_png` retained as a thin wrapper), allowed `.webp` case-insensitively in `resolve_image_path`, and switched `ImageCache::get` to `decode_image`. Non-PNG/WebP formats (`.gif`, `.jpg`, `.jpeg`) remain rejected.

## [2026-12-27] — v0.8.7

### Fixed
- **Workarea TUI plugin cleanup on last tab close (`ddf38ee`)**: Closing the last Workarea TUI tab owned by a plugin (`emit_term_close`, `pyro.term.close`, `Ctrl+W`, tab `X`) now deactivates the owning plugin (`on_close` runs before `on_deactivate`, clears `_ENV`/timers/bus/`package.loaded`, marks lazy entry `activated = false`), so reopening `solitaire`, `rottk2`, or `rottk-1` starts cleanly instead of resuming stale state. Multi-tab plugins stay active until their last Workarea tab closes; plugins can opt out with `keep_alive = true`.

### Added
- **Default `Ctrl+W` / tab-close confirmation modal for Workarea TUI tabs (`ddf38ee`)**: Pressing `Ctrl+W` or closing a Workarea TUI tab now opens a confirmation modal (`Close` / `Cancel`; `Y`/`Enter` closes, `N`/`Esc` cancels, all keys consumed while open) unless the plugin handles `on_close_request` (e.g. `ssh_terminal`'s `ClosePrompt`) or explicitly opts out with `confirm_close = false`.

## [2026-12-26] — v0.8.6

### Fixed
- **Release packaging**: Updated `Cargo.lock` to match `0.8.6` so `--locked` CI release builds succeed (fixes `v0.8.5` release build failure where `Cargo.lock` remained at `0.8.4`). Includes `Ctrl+2` / `Ctrl+3` integer scaling hotkeys from `v0.8.5`.

## [2026-12-26] — v0.8.5

### Added
- **`pyro.game` integer scaling hotkeys (`Ctrl+2` / `Ctrl+3`)**: Added `scaled_logical_size` and `GameWindow::resize_to_scale` in `src/game/window.rs` and wired `Ctrl+2` (`2×`) and `Ctrl+3` (`3×`) alongside `Ctrl+0` (`1:1`) in `src/main.rs` so the game window inner size resizes to exact integer multiples of the logical resolution. Updated `docs/plugins/api/game.md` and `docs/design/game-renderer.md` with unit tests.

## [2026-12-25] — v0.8.4

### Added
- **`pyro.game` 2D game renderer (G1–G5)**: lazy-loaded, independent-window 2D framebuffer engine for game plugins — `GameSurface` primitives (clear/pixel/fill/line/rect/circle, clip, global alpha), winit window at 1:1 logical resolution with aspect-preserving black bars on resize, `Ctrl+0` (reset to 1:1) and `Ctrl+K` (game-key mode), PNG sprite loading with LRU cache + nearest/bilinear blit, blend modes (`alpha`/`add`/`mul`/`none`), tilemap drawing with camera + culling, frame loop (`on_frame(dt)`, `on_key`, `on_mouse`, logical mouse mapping), and bitmap dot-matrix fonts (8×8 ASCII + 16×16 KS X 1001 Hangul, 2,350 glyphs). Lua API: `pyro.game.*`. No new crates; TUI/px/editor paths unchanged.

## [2026-12-25] — v0.8.3

### Added
- **Auto-reload after plugin installation**: Extracted `EditorApp::reload_plugins_and_bindings()` from `package_reload_plugins` and invoked it automatically right after both index (`install_package_from_cache`) and local archive (`package_install_local_archive`) plugin installs so newly installed plugins appear immediately in the Command Palette, key bindings, and menus. Reload errors (if any) are surfaced in the install confirmation modal, and high-risk permission warnings remain intact.
- **`standalone` plugin manifest flag**: Added `PluginManifest.standalone: bool` (defaults to `false` when omitted for full backward compatibility; non-boolean values are rejected).
- **`Tools -> Plugins ▸` dynamic submenu**: Lists installed/loaded `standalone: true` plugins that declare at least one command (sorted case-insensitively) and runs `commands[0].id` directly on click or Enter. Supports both normal and collapsed menu bar modes as well as keyboard navigation (`ArrowRight`/`ArrowLeft`/`ArrowUp`/`ArrowDown`/`Enter`/`Escape`).

## [2026-12-19] — v0.8.1

### Added
- `pyro.clipboard` plugin API (`pyro.clipboard.set_text(s) -> ok, err`, `pyro.clipboard.get_text() -> text, err`), backed by the app's shared `AppClipboard` instance (`src/clipboard.rs`) so plugins share the same OS/Wayland/X11 clipboard lifecycle as editor and terminal copy/paste. No manifest permission is required; backend errors are returned as strings without throwing. Docs: `docs/plugins/api/clipboard.md`.

## [2026-12-19] — v0.8.0

### Added
- **Startup async plugin index refresh**: When `pyro` starts and the cached plugin index is missing or older than `plugin_index_ttl_hours`, `resumed()` spawns a single non-blocking background refresh (`spawn_index_refresh(false)`). Errors while offline do not block startup or show modals, keeping `Package: Install Plugin...` ready immediately.
- **Installed badge & grouping in `Package: Install Plugin...`**: Reads `plugins.lock` to append `[installed v<ver>]` to already-installed packages and sorts uninstalled packages first while keeping installed packages at the bottom (preserving relative order within each group).
- **Plugin launcher (`Package: Open Plugin...`) & command ownership**: `LuaVm::list_plugin_commands_detailed()` surfaces each command's owning plugin (`plugin` or `plugin_id` in `pyro._command_meta`, backward-compatible with older entries). The Command Palette now renders plugin commands as `Plugin: <id>  —  <desc>  [<plugin>]`, and `Package: Open Plugin...` lists all discovered plugins (`builtin`, `installed`, `local`) alphabetically — launching directly when a plugin has 1 command, opening a sub-palette when it has multiple, or showing an info modal when it registers none.

## [2026-12-19] — v0.7.2

### Fixed
- TUI mouse input: `release` events were delivered with the stale `press` cell instead of the cell under the cursor when the button was let go. While a mouse hold was active, drag (`CursorMoved`) events were consumed by the TUI mouse router before the global cursor position was updated, so the subsequent `MouseInput` release — which carries no position of its own — read the position cached at press time. Drawing tools that size themselves by the drag distance (e.g. ascii-drawer rect/line/arrow) therefore always committed at their minimum size no matter how far the drag went. The router now refreshes the global cursor position on every routed `CursorMoved` (drag events themselves were always correct). Found via real-mouse testing on v0.7.1.

## [2026-12-19] — v0.7.1

### Fixed
- Lua `pyro.buffer.*` (and `pyro.insert`/`pyro.replace_selection`): while a terminal/workarea TUI tab is active, every buffer call silently did nothing (`get_text()` returned `""`, `insert()` was a no-op) because the active tab owns no text buffer. Plugins that open a Workarea TUI tab (e.g. ascii-drawer) and then insert their result into the editor reported success while writing nothing. These bindings now fall back to the nearest editor tab (scanning outwards from the active tab, backwards first) via the new `Workspace::lua_text_buffer()`/`lua_text_buffer_mut()` helpers. Editor input routing and all other `active_buffer()` consumers are unchanged; when no editor tab exists the bindings still behave as before (empty/None).

## [2026-12-19] — v0.7.0

### Added
- TUI mouse input API (opt-in; unsubscribed TUIs, PTY terminal tabs and editor mouse behavior are unchanged). A Popup TUI subscribes with `pyro.tui.open { on_mouse = fn }`, a Workarea TUI tab with `pyro.term.on_mouse(id, fn)` (`nil` unsubscribes; unknown tab ids raise). The callback receives one event table `{ type = "press"|"release"|"drag"|"wheel", col, row, button, dx, dy, shift, ctrl, alt }` with 1-based, grid-clamped cell coordinates; `drag` is delivered only while a button is held (no hover events), `release` is always delivered, and pixel wheel deltas are converted to lines using the cell height. Routing covers Popup TUI windows, Popup TUI overlays (clicks outside are not delivered) and the active subscribed Workarea TUI tab. The routing decisions are a pure, unit-tested module (`src/tui_mouse.rs`, 21 new tests). Docs: new "Mouse Input" section in `docs/plugins/api/tui.md`, pointer in `docs/plugins/tui-kinds.md`.

## [2026-12-19] — v0.6.20

### Fixed
- Plugins: bundled builtin plugins (`ftp_sftp`, `ssh_terminal`, `term_file_selector`, `tui_chart_demo`) can no longer be shadowed by same-named copies in `plugins/local/` or `plugins/installed/` — builtins are loaded first and shadowing copies are skipped with a `WARN` log. Legacy flat `plugins/local/<builtin>.moon` files (leftovers of the pre-0.6 layout) are now automatically quarantined to `pyro_legacy_plugins/` (sibling of `plugins/`, outside the scan tree) at startup, fixing multi-hundred-ms-per-file boot delays and silently stale builtin plugins.
- Migration: modified stale bundled flat `.moon` files at the exe root now move to `pyro_legacy_plugins/` instead of `plugins/local/` so they can never shadow builtins again; non-bundled user `.moon` files still migrate to `plugins/local/` untouched.
- Windows: fixed `RefCell already borrowed` panic when quit (`request_quit`) re-entered from window-proc callbacks while the workspace was borrowed. The quit plan is now pure logic (`plan_quit_step`), re-entries are deferred and retried from `about_to_wait`, and `save_session()` no longer panics under borrow.


## [2026-12-14] — v0.6.19

### Fixed
- Resolved Linux x86_64 GLIBC incompatibility (v0.6.18 required `GLIBC_2.43` on `libm.so.6` and `GLIBC_2.38` on `libc.so.6`, failing on Mint 22 and EL8).
- Linux CI and release builds now compile and test inside digest-pinned `quay.io/pypa/manylinux2014_x86_64` (`glibc 2.17`, `x86-64` v1 baseline) via Docker on `ubuntu-24.04` with a separate cache namespace, preserving Windows and macOS jobs.

### Added
- Added `tools/check_linux_abi.py` ELF ABI guard enforcing hard `GLIBC <= 2.17`, `GCC <= 4.2.0`, numeric version ordering, `WEAK` symbol handling, core `DT_NEEDED` allowlist, and `x86-64-v2+` rejection.
- Added 8 fixture tests in `tools/test_check_linux_abi.py`.

## [2026-12-12] — v0.6.18 (M4 SSH/terminal complete)

Milestone M4 complete. Everything in v0.6.12 plus:

### Added
- ssh-10: cross-open SFTP <-> SSH (Ctrl+E opens SSH at the remote pane folder; F4 opens SFTP at the shell's current dir via pwd probe).
- term-01: local terminal profiles (detect bash/zsh/pwsh/cmd, default profile, new tab with profile).
- term-02: local terminal split panes (left/right, top/bottom, focus move, close pane; per-pane profile shells).
- m4-docs: manual pages for ssh-04..term-02 + regenerated keymap table.

## [2026-12-11] — v0.6.12

### Fixed
- win-fix-01: **Windows checkouts are LF.** Windows CI checked the repo out with CRLF (no `.gitattributes` + the Git-for-Windows default `core.autocrlf=true`), so the ssh_terminal plugin's source-pinning tests (`dial only on a gate pass`, `scrub notice survives the open_ui reset`) died on a stray `\r` inside the exact multi-line wiring patterns they scan for — Linux/macOS stayed green. `.gitattributes` now forces LF checkouts for text files (binaries byte-exact), and a new drift-guard test keeps every `plugins/*.moon` CR-free on all platforms and pins the exact LF wiring snippets. No runtime behaviour change.

## [2026-12-11] — v0.6.11

### Added
- ssh-09b: **remote forwarding (`-R`) + per-site saved forwards with an on/off switch.** Sites can now carry `remote_forwards` (`ssh -R [bind:]port:host:port`, validated parse-once-reject-all like `-L`) alongside `local_forwards`, plus a `forwards_off` key set: **Ctrl+F** in the site manager opens the forward manager (↑/↓, Enter/Space flips one forward, saved immediately — an off forward stays in the file and simply isn't dialed). List rows and the details pane show the tally (`[fw 2 on, 1 off]`), the form grows semicolon-separated `Loc Fwds -L` / `Rem Fwds -R` fields, and quick connect gains **Ctrl+P** / **Ctrl+R** option scanning (`bc@db -L 8080:localhost:80 -R 9000:0.0.0.0:3000`). `pyro.ssh.connect` accepts `remote_forwards`; `pyro.ssh.local_forwards(id)` rows carry `kind = "L" | "R"`; `pyro.ssh.start_local_forward` / `stop_local_forward` take a spec of either flag (L wins on same-text).

## [2026-12-11] — v0.6.12 (M4 SSH/terminal, interim)

Supersedes the v0.6.9 tag, whose release build failed on Windows (no assets were published). Contains everything listed under v0.6.9 plus:

### Added
- ssh-09a: local port forwarding (-L) - forward spec parse/validate/serialize (IPv6 binds), start/stop per session.
- ssh-09b: remote forwarding (-R) + saved forwards per site with an on/off toggle.

### Fixed
- win-fix-01: Windows checkouts converted plugin sources to CRLF, breaking two SSH wiring checks; `.gitattributes` now forces LF, with a drift-guard test.

## [2026-12-11] — v0.6.9 (M4 SSH/terminal, interim)

Interim release of milestone M4 progress (user request). Remaining M4 items (port forwarding, SFTP<->SSH cross-open, terminal profiles, split panes, docs) follow.

### Added
- ssh-04a/04b: host key checking - known_hosts store (comma lists, [host]:port, IPv6, comments); pre-dial key probe; first connect shows the fingerprint and asks [y/N]; a changed key is a hard warning and refused by default.
- ssh-05: key-file and ssh-agent auth; passwords are never persisted (stored ones are scrubbed/migrated); password auto-type removed.
- ssh-06: multiple SSH sessions as tabs, F2 rename, Ctrl+W close confirms while connected.
- ssh-07: F3 session log to file (<config>/ssh-logs/ssh-<stamp>-<label>.log, one per tab; path shown in the tab).
- ssh-08a: per-session charset (UTF-8 / EUC-KR) decoded in the terminal byte stream.
- ssh-08b: wide-char audit - emoji/pictographs take two cells in the terminal grid like the editor.

## [2026-12-11] — v0.6.2 (M2 finish)

### Added
- m2-01b: Workarea TUI key-input test harness (`SynKey::workarea_bytes`, `WorkareaHarness` screen-buffer asserts) with real `ftp_sftp.moon` proof flows (Space-select -> `u` [y/N] confirm -> queue view -> cancel, resize/on_resize). Completes milestone M2 (stabilization).

## [2026-12-11] — v0.6.1

Patch release: Linux clipboard fix.

### Fixed
- Linux Ctrl+V / Edit > Paste did nothing (X11 clipboard dropped per operation; Wayland read stale XWayland selection). Pyro now keeps one clipboard for the whole app lifetime: on X11 (and Windows/macOS) a single long-lived `arboard` instance, so text copied in Pyro is no longer lost when the per-operation instance was dropped; on a native Wayland session the clipboard is bound to the window's `wl_display` through `smithay-clipboard` (works on GNOME/Mutter too), falling back to `arboard` if that fails. Every copy/cut/paste site (editor, find bar, terminal, dialogs) uses it, Paste now redraws, and a failed clipboard read shows a status-bar notice instead of silently doing nothing.

## [2026-12-05] — v0.6.0 (M5 TUI graphics)

Milestone M5: the TUI renderer grows up for immediate-mode quote boards and charts (`auto/g-01`, `g-02`, `g-03a/b`, `g-04`, `g-05a/b1/b2/c`). Existing plugins run unchanged; everything below is opt-in. Migration notes: [What's new in 0.6](docs/plugins/whats-new-0.6.md).

### Highlights
- **Why it matters:** a plugin can now draw a live quote board — colored cell table plus an anti-aliased price chart with volume bars — redrawing every frame in immediate mode, on the CPU, without a GPU and without re-shaping text each frame. The bundled `tui-chart-demo` plugin is the worked example.
- **Truecolor cells:** `"#rrggbb"` strings and `pyro.tui.rgb(r, g, b)` next to the 16 palette indices; palette colors stay themeable, RGB is fixed.
- **Glyph-cache text rendering:** every (char, style, size, DPI scale, x phase) is rasterized once and blitted per cell — a warm 80x24 repaint is about 4x faster at scale 1 and about 2x at scale 2; CJK / fallback fonts still work.
- **Pixel layer:** `pyro.tui.px.*` draws in logical pixels over the cells (basic shapes, then tiny-skia advanced shapes) for Popup TUIs, and `pyro.term.px(id)` gives Workarea TUIs the same layer.
- **Anti-aliased lines:** the pixel layer is rasterized by `tiny-skia`, so lines, polylines, circles, polygons and rounded rects are anti-aliased (hairlines stay 1 physical px and crisp), with per-command alpha and PNG images.
- **Colour fix (g-03b -> g-04):** pixel-layer colors were run through a linear-to-sRGB conversion although the bytes were already sRGB, which **brightened every color** (`#161b22` came out gray-blue). Colors now render as written, so a chart tuned against the brightened look will appear darker and more saturated — retune the colors.
- **Popup / Workarea TUI kinds:** both kinds share the truecolor, glyph-cache and pixel-layer paths.

### Truecolor cells (`src/tui.rs`, `src/lua_vm.rs`) — g-01
- **Colors:** cell `fg`/`bg` (`clear`, `print`, `fill`, `box`, `hline`, `vline`) accept a palette index (numbers, unchanged and themeable at paint time) or a fixed `"#rrggbb"` string; `pyro.tui.rgb(r, g, b)` builds the string with clamped channels. Malformed colors (`"red"`, `"#ff88"`, a table, a boolean) raise a Lua error instead of painting black.

### Glyph-cache text (`src/glyph_cache.rs`, `src/main.rs`) — g-02
- **Cache:** a bounded LRU `GlyphCache` (8192 glyphs / 16 MiB) holds colour-free coverage bitmaps; Popup TUI and Workarea TUI text no longer shape cosmic-text spans every frame. Wide characters own two cells; a scale-factor change invalidates the old scale.
- **Grid-exact cells:** glyphs sit exactly at `col * 8.4` px (the old span advance drifted about 0.03 px per column); a legacy-vs-cache pixel-equality test passes at 1.0 / 1.5 / 2.0 scale.
- **Shots:** `PYRO_SHOT_CJK_FONT` opts one OS fallback font into headless shot mode for CJK proof screenshots.

### Pixel layer (`src/tui.rs`, `src/lua_vm.rs`, `src/main.rs`) — g-03a/b
- **Model + API:** per-TUI pixel command list (`px.rect` / `fill_rect` / `line` / `circle` / `text`) in logical px relative to the TUI origin; colors in every cell-color spelling; NaN/inf coordinates are refused; `pyro.tui.size_px()` returns `w, h, cell_w, cell_h`; the list is dropped with `clear()` / `open()` / `close()`.
- **Render pass:** the list is clipped to the TUI rect, DPI-scaled once inside the renderer and painted after cells and glyphs, for both the Popup TUI overlay and the own-window popup.

### tiny-skia pixel layer (`src/pixel_layer.rs`, `Cargo.toml`) — g-04
- **Shapes:** anti-aliased `line` (with width), `polyline` (flat or pair arrays, closed/open), `fill_polygon`, `round_rect` / `fill_round_rect`, `circle` / `fill_circle`; composited in command order in one reused premultiplied pixmap (an empty list costs nothing).
- **Alpha:** `"#rrggbbaa"` and `pyro.tui.rgba(r, g, b, a)` on pixel-layer colors; cells stay strict.
- **Images:** sandboxed PNG draw `px.image(path|handle, x, y, w?, h?, alpha?)` with `load_image` / `free_image` (`.png` under the plugins dir or the project only, 16 MiB / 4096 px caps, bounded LRU decode cache, at most 64 handles).
- **Workarea pixel layer:** Workarea TUIs (terminal tabs) get the same API through `pyro.term.px(id)`, drawn over cells and glyphs and clipped to the cell grid; `px.clear()` / `pyro.term.clear(id)` drop it.
- **Dependency / cost:** `tiny-skia` (default features off; already in the lockfile through winit) is now a direct dependency, release binary +86 KB (+0.53%); a chart-like frame costs about 3.8 ms at scale 1 and 9.7 ms at scale 2.

### tui-chart-demo (`plugins/tui_chart_demo.moon`, `docs/plugins/tui-chart-demo.md`) — g-05a/b1/b2/c
- **Pure core (g-05a):** deterministic fake price series (Lehmer LCG), scales, line/bar point builders, formatters, truecolor up/down/flat picks — unit-tested without any UI.
- **Quote board (g-05b1):** bundled plugin registered (`tui_chart_demo:open`, F1 context `workarea.tui_chart_demo`, `p` pauses the timer, `q` / `Esc` closes), truecolor ANSI cell table redrawn at a coalesced <= 30 fps with no idle CPU.
- **Pixel chart (g-05b2):** price line, volume bars, grid and axis labels and a last-price marker painted via `pyro.term.px(id)` each frame; narrow tabs fall back to the table with an honest banner.
- **Docs (g-05c):** a walkthrough page with the manual and sidebar links.

### Docs
- README and docs home describe the TUI graphics engine; new [What's new in 0.6](docs/plugins/whats-new-0.6.md) page with migration notes; `docs/plugins/api/tui.md` documents every new call (truecolor, pixel layer, alpha, images, Workarea, glyph cache); `tui-kinds`, `term-ssh-sftp`, plugin overview, built-in plugins and examples pages updated and linked to tui-chart-demo.

### Tests
- 542 passing, 9 ignored (was 472 passing, 6 ignored at v0.5.116): color parsing and backward compat, glyph cache (LRU, key axes, pixel equality), pixel command model/clipping/DPI, tiny-skia mapping, alpha, image sandbox and decode cache, Lua API, Popup and Workarea real paint passes, chart-demo core and wiring.

## [2026-12-05] — v0.5.116 (M3 editor project-level)

Milestone M3: project-level editing — quick open, find/replace across files, a sidebar file tree with file operations, split view, persisted recent files and word autocomplete (`auto/ed-14`, `ed-15a/b1/b2`, `ed-16a1/a2/b1/b2`, `ed-17a/b1/b2a/b2b/b2c`, `ed-18`, `ed-19a/b`).

### Quick open (`src/editor/workspace.rs`, `src/main.rs`)
- **Ctrl+P recency ranking:** a pure most-recently-used list (front-insert, dedupe, capped, separator-insensitive) is touched whenever a file is opened or previewed; matches that were used recently rank up and an empty query shows the MRU order. Hidden/build folders (`.git`, `target`, `node_modules`) stay out of the project file scan.

### Find / Replace in files (`src/editor/find_files.rs`, `src/main.rs`)
- **Find in Files engine:** pure folder search (regex / case / whole word, ignore rules, size cap, binary sniff, depth and hit caps) returning a results model with 1-based lines, columns and trimmed snippets; Ctrl+Shift+F delegates to it.
- **Replace in Files:** literal splice or regex capture expansion (`$0..$9`, `${name}`) with the same rules as buffer replace-all, byte-exact line endings (CRLF, missing final newline). The palette shows a hits/files summary header, then a replace-with prompt and a counted confirm dialog (count, total size, file list, `[y/N]`, default No). Applying re-reads every file so edits made after planning are skipped, never clobbered; clean open buffers reload silently, dirty ones are never touched.

### Sidebar file tree (`src/editor/filetree.rs`, `src/editor/treeops.rs`, `src/editor/workspace.rs`, `src/main.rs`)
- **Tree panel:** keyboard navigation (Up/Down/Home/End, Right expands/descends, Left collapses/ascends, Enter opens, Esc returns), mouse expand/open, and the tree follows the active tab (reveal with minimal keep-visible scroll).
- **File operations:** right-click context menu with New File, New Folder, Rename and Delete (project roots also offer Remove Folder). Names are validated (one path component, no illegal characters), collisions are refused before touching the disk and nothing is ever overwritten; Delete shows a counted confirm (files, folders, total size, path, `[y/N]`) and never follows symlinks. Open buffers, expansion state and the recent lists follow a rename; clean buffers over a deleted path close, dirty ones stay open.

### Split view (`src/editor/split.rs`, `src/main.rs`, `src/keymap.rs`)
- **Panes:** the editor area splits right or down (nestable) into panes over the same file; each pane has its own caret, selection and scroll. Commands: View → Split Right (`Ctrl+\`), Split Down (`Ctrl+Alt+\`), Focus Next/Previous Pane (`Ctrl+Alt+Right/Left`), Close Pane (`Ctrl+Alt+W`); chords are in the key table and the manual's keybinding page.
- **Per-pane rendering (ed-17b2c):** every pane draws its own line-number gutter and text clipped to its rect; the focused pane shows the live caret, the others show a dimmed caret and selection at their own position. The wheel scrolls the pane under the pointer; word-wrap follows the focused pane's width. Single-pane rendering is unchanged (pixel-identical).
- **Mouse:** clicking a pane focuses it and places the caret inside it; dividers are grabbed within a few pixels and drag-resize, clamped to 10%..90%.

### Recent files (`src/config.rs`, `src/editor/workspace.rs`)
- **Persisted recents:** the MRU list is saved with the session (capped, entries missing on disk pruned on restore) and File → Open Recent… lists it.

### Autocomplete (`src/editor/autocomplete.rs`, `src/main.rs`)
- **Word completion:** candidates come from the words of all open buffers, ranked by exact-case prefix, case-insensitive prefix, frequency, current-buffer/recency and length. A popup opens at the caret after two typed characters; `Tab`/`Enter` accept, `Up`/`Down` choose, `Esc` dismisses, typing re-filters live and closes when nothing matches.

### Tests
- 472 passing, 6 ignored (was 364 at v0.5.115): quick-open ranking, find/replace engines and wiring, tree model/ops, split layout/hit-test/drag/render planning, recent files round-trip, autocomplete ranking.

## [2026-12-05] — v0.5.115 (M2 stabilization)

Milestone M2: automated testing harness, one audited keybinding table with F1 context help, CI on every push, explicit TUI kinds in the plugin API, and user-manual coverage for the editor, SFTP and SSH (`auto/m2-01a/c`, `m2-02`, `m2-03`, `m2-04a..c`, `m2-05..08`). `m2-01b` was abandoned and is not part of this release.

### Testing harness (`src/harness.rs`, `src/main.rs`, `src/tui.rs`, `src/sftp.rs`, `src/lua_vm.rs`)
- **Key-input harness:** a winit-independent dispatch entry drives the real editor key path, with an end-to-end typing/undo proof flow.
- **Popup TUI harness:** a shared popup key-event shaper plus `PopupHarness` (open / keys / close) with parity tests against the live path.
- **FTP end-to-end:** upload, download, cut-and-resume, forced-drop reconnect and the overwrite prompt run against a scriptable in-process mock server.

### Keybindings & F1 help (`src/keymap.rs`, `docs/manual/keybindings.md`)
- **Keybinding conflict audit:** one context -> key -> action table (editor, popups, Workarea TUI tabs, SSH site manager, core prompts/dialogs) with duplicate, proof and doc-drift tests; `docs/manual/keybindings.md` is generated from it.
- **File selector:** `.` no longer doubles as the hidden-files toggle (it always types into the filter, so dot-names can be searched); `Ctrl+H` toggles hidden files, the same key as the SFTP panes.
- **F1 context help:** the dialog lists the focused context's keys live from the table (Popup TUI > Workarea TUI tab > editor); plugins declare a `context` at `tui.open`/`term.create`, unknown contexts fall back to a context index.

### CI (`.github/workflows/ci.yml`)
- `cargo test --locked --bin pyro` runs on Linux, macOS and Windows for every push to `main` and `auto/stack` and for PRs to `main`; 30-minute job timeout; failing-test summary is surfaced as annotations.

### TUI kinds API (`src/lua_vm.rs`, `src/tui.rs`, `plugins/*.moon`)
- **`pyro.tui.open{ kind = "popup" | "workarea" }`:** a missing kind means popup, an unknown kind is an error; workarea shares one creator with the kept `pyro.term.create` entry point (alias parity tested). Internal types renamed to `PopupTui` / `WorkareaTuiCallbacks`; the bundled plugins now pass `kind` explicitly.

### Docs
- **User manual:** FTP/SFTP client guide (setup/sites, panes and file operations, transfers/queue/log), editor guides (caret/selection/box-select, undo grouping/line ops/auto-pair, encodings/large files/hot exit/external changes), SSH terminal guide (destinations, search bar, paste confirmation, disconnect/reconnect).
- **Plugin docs:** new "TUI kinds" page (Popup TUI vs Workarea TUI, sizing, resize, focus, keys, timers) linked from the `pyro.tui` / `pyro.term.create` API pages; quickstart popup example corrected.

### Fixes
- Keybindings doc freshness test tolerates CRLF checkouts (Windows CI).

### Tests
- 364 passing, 6 ignored (was 337 at v0.5.114): harness flows, keymap audit/drift, F1 help, TUI kind parse matrix, FTP mock end-to-end.

## [2026-12-04] — v0.5.114 (M1)

Milestone M1: window-state memory, editor hardening and SSH terminal polish (`auto/win-01a/b`, `auto/ed-09`, `auto/ed-11..13`, `auto/ssh-01..03`).

### Added — Window (`src/config.rs`, `src/main.rs`)
- **Remember window position and size:** the main window restores its size, position and maximized state on start (saved on quit/relaunch/focus loss and, debounced at 500 ms, on move/resize/scale change); un-maximizing returns to the previous normal size. A malformed or missing state file falls back to the defaults.
- **Never restore onto a lost display:** the saved placement is validated against the connected monitors first — a rearranged monitor is followed, a DPI change keeps the logical size, and an unplugged display (or less than 100x40 px of the title bar visible) centers the window on the primary monitor. Popup TUI windows open centered over the main window.

### Added — Editor (`src/editor/*`, `src/main.rs`)
- **Large files:** files over 32 MB open as a bounded read-only preview (first 8 MB, `[read-only]` tab); editing is refused and saving over the original is blocked, use Save As.
- **External change detection:** clean buffers whose file changed on disk are reloaded silently; for a modified active buffer a Reload / Keep Mine prompt appears (a declined state never nags twice). Your own saves are never treated as external.
- **Go to line / go to symbol:** `Ctrl+G` jumps to a line (clamped, 1-based); `Ctrl+R` symbol outline now uses per-language rules for Rust, Python, JS/TS, Lua, Go and Markdown (comments never show up as symbols).

### Fixed — Editor
- **Auto-indent / auto-close:** `Enter` and `Ctrl+Enter` keep CRLF line endings in CRLF files, the smart-bracket indent uses a single tab on tab-indented lines, and typing a closing bracket/quote with several carets hops over the existing one at every caret (one undo step).

### Added — SSH terminal (`src/terminal.rs`, `src/main.rs`, `plugins/ssh_terminal.moon`)
- **Scrollback search:** `Ctrl+Shift+F` opens a Find bar over the terminal tab; matches filter live and are highlighted (current match in orange), `Enter` / `Shift+Enter` move next/previous, `Esc` closes. Case-insensitive, never splits a wide (CJK) glyph, scrolls only when the match is off-screen.
- **Bracketed paste:** pasting into the terminal honours the remote app's bracketed-paste mode, and a multi-line paste asks for confirmation first.
- **Disconnect detection:** a dropped SSH session shows a yellow `Press [r] or [Enter] to reconnect` banner and reconnects on the key; the logic is a pure, tested layer. The helper is defined before `connect_host` so the close/input callbacks resolve it as a local (it was a nil global in the merged ssh-03 code).

### Tests
- 337 passing, 6 ignored (was 278 at v0.5.113): pure tests for window geometry/monitor fitting, large-file plan, external-change decision table, outline rules, CRLF/multi-caret auto-indent, terminal scrollback search and paste, SSH disconnect layer.

## [2026-12-04] — v0.5.113

Interim release: integrates the first batch of the SFTP and editor hardening work (`auto/sftp-08..14`, `auto/ed-01..08`, `auto/ed-10`).

### Added — SFTP/FTP plugin (`plugins/ftp_sftp.moon`, `src/sftp.rs`, `src/lua_vm.rs`)
- **Resume interrupted transfers:** when a partial copy exists on the target, the confirm prompt offers `y` Resume / `r` Restart / `Esc` Cancel; resume uses FTP `REST` and SFTP reget/reput.
- **Keepalive + auto-reconnect:** a silent 45 s idle keepalive; a dropped connection reconnects automatically (3 attempts, 1 s base with exponential backoff capped at 30 s) with a `Reconnecting (2/3)...` status line. A manual `r`/F5 resets the policy.
- **Site manager:** `Ctrl+O` quick-connect (`[proto://][user@]host[:port][/dir]`, IPv6 in brackets), `Ctrl+K` clone site (clash-free names) and `Ctrl+D` delete site, and each saved site remembers its last remote folder (falls back to the server default if it no longer exists).
- **Pane filter:** `/` filters the active pane as you type (`Esc` clears); `Ctrl+H` toggles hidden files in both panes; pane titles show the filter/hidden state.
- **Edit remote files:** `e` downloads the file to a scratch copy, opens it in the editor and uploads it back on every save; if the server copy changed meanwhile you get an `[y/N]` prompt before overwriting.
- **Transfer log:** `l` opens a timestamped log of queued/done/failed/cancelled transfers with the failure reason (`c` clears, `l` returns).
- **Directory comparison:** `=` highlights differences between the two panes (newer / older / size differs / type differs / missing on the other side) with row colours, markers, a legend and a footer summary.
- New Lua binding `pyro.fs.mtime`, app-scoped `pyro.timer.after/every/cancel`.

### Added — Editor (`src/editor/*`, `src/main.rs`, `src/config.rs`)
- **Find/replace:** regex, case-sensitive and whole-word options, match count, wrap-around notice, replace-all with count (new `regex` dependency).
- **Keyboard column (box) selection:** `Alt+Shift+Arrows` build/extend a rectangular selection; `Alt+Shift+Up/Down` extends an active box; `Esc` or any plain caret move resets it.
- **Encoding and line endings:** detects UTF-8, UTF-8 with BOM, UTF-16 LE/BE and EUC-KR; the status bar shows the encoding and line ending and clicking cycles the conversion; saving re-encodes to the detected target (never a silent transcode; binary files are still refused). New `convert_line_ending` / `set_encoding` commands.
- **Hot exit:** unsaved buffers and open tabs are autosaved to the session file (2 s debounce), so a crash or kill restores them on restart; explicit saves are never rewritten needlessly.
- **Line operations:** `Ctrl+Shift+D` duplicate, `Ctrl+Shift+K` delete, `Ctrl+J` join, `Ctrl+Shift+Up/Down` move, `Ctrl+/` toggle comment, `Ctrl+]` / `Ctrl+[` indent/unindent, `Ctrl+L` select line, `Ctrl+Home/End` (+Shift) document start/end.

### Fixed — Editor
- **Undo/redo grouping:** a typed word is one undo step; a caret reposition or paste always starts a new step; selection and caret are restored on undo/redo.
- **Selection:** unshifted `Ctrl+Left/Right` collapses the selection to its movement edge; click-count (double/triple click) logic made a pure helper with tests.
- **Toggle comment** places the marker at each line's own indent, with correct per-language prefixes.
- **Multi-cursor:** auto-pair is decided per caret and a bare caret never loses a typed character; a word typed at N carets is one undo step; `Ctrl+Click` toggles a caret off; `Ctrl+D` wraps and de-duplicates; `Esc` collapses to one caret.
- **Caret movement edge cases** (line boundaries, blank lines, tabs, CJK/emoji, CRLF, trailing newline) are now covered by tests.

### Tests
- 278 passing, 5 ignored (was 181 at v0.5.111): pure-module tests for resume, reconnect backoff, sites, filter, remote edit, transfer log, compare, caret/selection, undo grouping, search, line ops, multi-cursor, column selection, encodings (EUC-KR bijection) and session serialization. Windows-sensitive tests avoid `/`-only paths and POSIX permission assumptions.

## [2026-12-04] — v0.5.112

### Fixed
- **Windows release build:** `test_bundled_ftp_sftp_pane_sort_and_columns` derived the plugin directory with a `/`-only pattern, so on Windows (`\` paths) it passed `nil` to `pyro.fs.list_dir` and failed the v0.5.111 Windows job. The test now splits on `/` or `\`, and only asserts POSIX permission digits on Unix (Windows reports an empty `perms`, which hides the column). v0.5.111 never published; v0.5.112 ships the same SFTP features.

## [2026-12-04] — v0.5.111

### Added
- **SFTP/FTP plugin — FileZilla-style basics (`plugins/ftp_sftp.moon`, `src/lua_vm.rs`, `src/sftp.rs`):**
  - **Multi-selection:** Space/Ctrl+T toggles a row, Shift+↑/↓ extends a range, Ctrl+A selects all, Esc clears; each pane footer shows the selected count and total size.
  - **Bulk transfer with confirm:** `u` uploads / `d` downloads the selection (or the cursor row). One counted `[y/N]` prompt (default No) lists item count, total size and target path before anything moves.
  - **Overwrite policy:** when the target exists, choose `O` overwrite, `S` skip, `I` overwrite if newer, `R` rename to `name (1).ext`; uppercase applies the choice to all remaining files.
  - **Transfer queue:** `q` opens the queue (queued/active/done/failed) with per-item and total progress; `x` cancels one, `c` cancels all, `t` retries failed.
  - **Recursive directories:** directories in the selection upload/download recursively (remote trees are scanned in stages, Esc cancels) and are included in the confirm count.
  - **File operations:** `m` mkdir, `f`/F2 rename, `c` chmod (octal), `Del` delete with a counted confirm — in both panes.
  - **Sortable columns:** `n`/`s`/`t`/`p` sort by name/size/modified/permissions (press again to reverse, directories first); modified and permission columns shown when the server provides them.

### Fixed
- **Plugin list modal (`src/main.rs`):** `Package: List Installed Plugins` sizes table columns to their content instead of fixed widths, so the header and separator no longer wrap in the default window; very narrow windows fall back to per-plugin `key: value` blocks.

### Tests
- 181 passing (was 162): pure-helper tests for selection, bulk confirm, overwrite policy, transfer queue, recursive plans, file-op builders and sorting; plugin-table width/shaping tests; extra editor caret geometry coverage.

## [2026-12-04] — v0.5.110

### Fixed
- **Editor caret and selection position (`src/main.rs`):** editor text is now always shaped with `Shaping::Advanced`. With cosmic-text 0.12.1, `Shaping::Basic` restarted glyph byte offsets at every word boundary on lines with spaces, so the caret jumped several columns after a space, one-character selections were too wide, and clicking past the end of a line did not land on the line end. Gutter, status, and terminal buffers are unchanged.

### Tests
- **Caret geometry regression (`test_rich_span_shaping_caret_geometry`):** drives real JSON/MoonScript highlighting through layout and hit-testing, and checks monotonic glyph offsets, one-column caret moves, selection width, line-end clicks including trailing spaces, and wrapped rows. The test fails with the previous Basic shaping and passes with the fix.

## [2026-12-04] — v0.5.109

### Added
- **Built-in `movablecode` plugin index channel (`src/package_mgr.rs`):** the signed `movablecode/pyro-plugin-index` catalog (`https://raw.githubusercontent.com/movablecode/pyro-plugin-index/main/index.json`, pinned Ed25519 key `41414666c6b1bc30c8a509f9a2f73175d3f1ed6e6a2187fa8f26769759bb04a2`, `allow_unsigned: false`) is now the compiled-in default channel, so plugins such as Tetris install with no `pyro_settings.moon` step. User-configured channels keep first-wins precedence; a hand-added entry with the built-in name or URL is deduplicated (the user entry wins) and unrelated channels are preserved. Forged/unsigned index revisions remain rejected with the verified cache kept. Covered by new regression tests (`effective_channels`, blank/existing-settings refresh, forged-signature rejection).

### Fixed
- **Plugin index refresh (`src/package_mgr.rs`, `src/main.rs`):** the legacy `official` channel (`pyro-plugins/index`, HTTP 404) is no longer fetched by default; explicitly configured user channels and their trust pins are kept unchanged. Refresh now tracks verification per channel: channels that fall back to cache are reported as `Index partial - stale: <channels>`, and `Offline` appears only when every channel is offline. Signature and checksum checks are unchanged.

### Tests
- **Package update regression coverage (`src/package_mgr.rs`):** deterministic local-fixture tests prove a valid v1→v2 update replaces incumbent files and the lock entry exactly once with zero staging/temp residue, and that a replacement download failing the index `sha256` fails strictly while preserving incumbent files, lock entry, and installed tree byte-for-byte.

### Notes
- **Manual upgrade (verified for this release):** download the v0.5.109 release archive, stop `pyro`, replace the `pyro` executable in place, and relaunch — settings, keybindings, `plugins/installed/`, and caches carry over with no migration step. Any existing hand-added `movablecode` `plugin_indexes` entry in `pyro_settings.moon` keeps working unchanged (it now simply supersedes the built-in; no duplicate fetches). Self-update users upgrade via `Package`/release auto-update as usual.

## [2026-12-04] — v0.5.108

### Fixed
- Synchronize both loopback connections before testing PNT plugin isolation. Use a stoppable test listener and bounded readiness checks so a cancelled connection cannot hang release CI.

## [2026-12-04] — v0.5.107

### Fixed
- **PNT Lua Registry Leak-Test Metric (`src/pnt/mod.rs`):** `count_lua_registry_int_keys` now discounts only the exact `luaL_ref` free-list chain (head `registry[0]` in the pinned vendored LuaJIT) instead of counting every numeric registry key. `luaL_unref` retains released slots as integer-valued chain entries, which made `test_natural_tcp_close_and_connect_error_zero_registry_leak` see phantom `+3` registry keys on macOS-arm64 CI (v0.5.106 Release failure) despite zero real leaks. Live references — including integer-valued ones — are still counted, so genuine leaks still fail the assertion. Added `test_registry_int_keys_metric_tracks_live_refs_not_free_list_slots` proving retained free-list slots are discounted, slot reuse stays exact, and un-expired live references are still detected.

### Notes
- v0.5.106 TUI interval timers (`pyro.tui.set_interval`/`clear_interval`) carried forward unchanged.

## [2026-12-03] — v0.5.106

### Added & Fixed
- **TUI Interval Timers (`v0.5.106`, `src/lua_vm.rs`, `src/main.rs`, `docs/plugins/api/tui.md`):**
  - Added `pyro.tui.set_interval(ms, callback)` and `pyro.tui.clear_interval(id)` so idle-animation plugins (clocks, blinking cursors, falling blocks) tick without busy loops: `ms` is clamped to `16..60000`, scheduling uses the monotonic clock, missed ticks collapse to exactly one catch-up call, and every fired callback auto-redraws the TUI window.
  - Timer callbacks run on the plugin main Lua VM from the winit `about_to_wait` handler; a callback error is reported once (stderr + `TUI Timer Error` alert modal) and cancels only that timer. Timers are released on TUI close, cleared before a new `pyro.tui.open` session, and dropped when the owning plugin is deactivated or reloaded.
  - Event loop stays non-busy: `arm_tui_timer_wakeup` re-arms `ControlFlow::WaitUntil(next due)` after every wake (falling back to `ControlFlow::Wait` with no pending timers) so a stale past deadline can never spin the loop, and redraws happen only when a callback actually fired.
  - Added 5 tests in `src/lua_vm.rs` covering registration clamping/clear, repeat firing and clear-on-close, single-shot error reporting and stop, reentrant `set_interval` safety, and stale-timer clearing on reopen/plugin release.

## [2026-12-02] — v0.5.6 ~ v0.5.105

### Added & Fixed
- **Test Suite Hygiene & Boundary Coverage (`v0.5.105`):**
  - Isolated 13 fixed-name temporary directories/files across tests (`config.rs`, `theme.rs`, `sftp.rs`, `buffer.rs`, `workspace.rs`, `lua_vm.rs`) with `std::process::id()` to eliminate cross-process test race conditions.
  - Added `test_fuzzy_score_and_url_boundaries` in `src/main.rs` covering empty/oversized fuzzy queries and out-of-bounds/punctuated URL detection.
- **Bundled MoonScript Plugins Refinement (`v0.5.104`, `plugins/*.moon`):**
  - Added `on_deactivate` cleanup to `term_file_selector.moon` so deactivating while open closes the TUI and clears cached entry/callback references (verified in `test_bundled_plugins_pad_right_zero_negative_and_deactivate`).
  - Precomputed empty-row padding strings (`blank_l`, `blank_r`) outside the row loop in `ftp_sftp.moon`'s `render_session` instead of calling `string.rep` per empty row.
  - Short-circuited empty filter queries before building lowercase search strings in `ssh_terminal.moon` and `ftp_sftp.moon`.
- **Theme & Config Refinement (`v0.5.103`, `src/theme.rs`, `src/config.rs`):**
  - Borrowed `scope_str` as `Option<&str>` in `parse_tmtheme_str` instead of allocating a `String` per scope rule, and added `test_parse_tmtheme_edge_cases`.
  - Wrote directly to the output buffer with `std::fmt::Write` in `lua_quote` and `save_session_file` instead of allocating intermediate `format!` strings per line.
- **Terminal & SFTP/FTP Refinement (`v0.5.102`, `src/terminal.rs`, `src/sftp.rs`):**
  - Replaced repeated `O(N log N)` `to_lowercase()` allocations in `SftpBackend::list_dir` and `FtpBackend::list_dir` with a shared `sort_remote_entries` helper using `sort_by_cached_key`.
  - Replaced full-buffer `to_ascii_lowercase()` allocation in `SftpBackend::wait_for_prompt` with a zero-allocation `eq_ignore_ascii_case` suffix check, and added `test_sort_remote_entries_dirs_first_case_insensitive`.
  - Removed intermediate `Vec` allocation in `Terminal::resize` when draining top rows into scrollback via `push_scrollback_buf`.
- **Editor Buffer & Multi-Cursor Refinement (`v0.5.101`, `src/editor/buffer.rs`):**
  - Added LF fast-path in `extra_render_info` so `char_to_byte` (`O(log N)`) is used directly when no `\r` exists in the rope instead of scanning `rope.slice(..x)` up to 4 times per cursor (`O(K * N)`).
  - Extracted shared `find_all_char_ranges` helper for `find_match_with_case` and `replace_all_with_case`, dropping the raw rope `String` before scanning on case-insensitive searches and avoiding redundant rope slice extraction on case-sensitive replacements.
  - Replaced linear `hay[..abs_b].chars().count()` in `select_next_occurrence` with `self.rope.byte_to_char(abs_b)`, and added `test_extra_render_info_lf_crlf_and_find_replace_boundaries`.
- **Main Render & Pointer Refinement (`v0.5.100`, `src/main.rs`):**
  - Scaled `rects` in place in `GpuState::render` instead of allocating a second `Vec<Rect>` (`scaled_rects`) on every frame.
  - Skipped no-op `MouseWheel` redraws when terminal `scroll_offset` is unchanged or wheel deltas are zero, and merged adjacent `config.borrow()` calls during `scrollbar_dragging`.
  - Added `test_ui_theme_light_line_highlight_blended_and_readable`.
- **Lua VM Refinement (`v0.5.99`, `src/lua_vm.rs`):**
  - Expired Lua registry values immediately when `SshEvent::Closed` removes closed session callbacks in `dispatch_pnt_events`.
  - Silenced `dead_code` warning on `LuaVm::add_bus_grant` under `--features shot` and added `test_bus_grant_add_dedup_and_revoke_persist`.
- **PNT Value & Bus Refinement (`v0.5.98`, `src/pnt/value.rs`, `src/pnt/bus.rs`):**
  - Eliminated the redundant first `pairs()` traversal in `NetValue::from_lua` when `raw_len() == 0` (all string-keyed maps and empty tables) and extracted `lua_key_to_string`.
  - Added `test_net_value_empty_and_mixed_table` and wildcard edge-case assertions in `test_topic_matches_wildcards`.
- **Screenshot Polish & Light-Theme Rect Fix (`v0.5.97`, `src/main.rs`, `src/shot.rs`, `tools/shots/*.moon`):**
  - Wired `GpuState::render` current-line highlight rect to `self.ui_theme.current_line_bg` (fixing hardcoded dark `[0.020, 0.025, 0.034, 1.0]` over light themes like `InspiredGitHub`).
  - Unified all 7 PNG/GIF assets to `1200x750`, started `multi-cursor.gif` and `auto-update.gif` on active feature frames with 1s end holds, added `shot.snap_scroll()`, and replaced `/tmp/pyro-demo*` display paths with `~/projects/pyro` and `/srv/app` (plus `ls -lA` in SSH).
- **Clean Demo Screenshots, Light-Theme Highlight Fix & Sanitizer (`v0.5.96`, `src/theme.rs`, `src/shot.rs`, `tools/shots/*.moon`, `README.md`, `docs/`):**
  - Fixed `UiTheme::apply_color_scheme_canvas` in `src/theme.rs` to alpha-blend `line_highlight` over `editor_bg` (fixing opaque dark bar over light themes like `InspiredGitHub`) and added a subtle light-bg tint fallback.
  - Updated `pyro-shot` (`src/shot.rs`) to build a clean `/tmp/pyro-demo` workspace via `git archive` + `/tmp/pyro-demo-remote` dummy remote dir and enforce `assert_no_sensitive_text` on every captured frame.
  - Replaced `themes.png` with full-screen cycling `themes.gif`, updated hero/gallery placement in `README.md`, and republished clean screenshots to `docs/public/screenshots/`.
- **Headless Screenshot & GIF Generator (`v0.5.95`, `src/shot.rs`, `src/main.rs`, `tools/shots/*.moon`):**
  - Added opt-in `shot` Cargo feature (`default = []`, excluded from release builds) with `RenderTarget::Headless` reusing `GpuState::render` and `PyroApp::render_current_frame` with bundled fonts only.
  - Added MoonScript scenario runner (`cargo run --features shot -- --shot tools/shots`), `oxipng` PNG optimization, and `gif` palette-quantized GIF encoding.
  - Generated and verified all 7 showcase assets in `assets/screenshots/` (`edit-complex-code.png`, `multi-cursor.gif`, `themes.png`, `plugins-palette.png`, `ssh-terminal.png`, `sftp-tui.png`, `auto-update.gif`) and linked them in `README.md` and VitePress `docs/index.md`.
- **Terminal & SFTP Refinement Round 13 (`v0.5.94`, `src/terminal.rs`, `src/sftp.rs`):**
  - Reused existing `grid` row allocations in `ESC c` (RIS reset) via `row.fill(TermCell::default())` instead of reallocating all rows.
  - Replaced repeated `grid.remove(0)` shifts on shrink `resize` with single `grid.drain(..take)`.
  - Added clean fast-path in `strip_ansi` when input contains neither `ESC` (`0x1b`) nor `\r`, plus `test_ris_reset_and_shrink_resize_scrollback` and clean UTF-8 `strip_ansi` coverage.
- **Editor Buffer/Undo Refinement Round 12 (`v0.5.93`, `src/editor/buffer.rs`):**
  - Replaced per-char `rope.char(i)` B-tree lookups in `matching_bracket_pair` with chunked `rope.slice(..).chars()` / `rope.chars_at(pos).prev()` iteration and eliminated the duplicate `rope.char(idx)` lookup.
  - Deferred `cursor_line`/`cursor_col`/`selection_anchor` clamping until after the `undo`/`redo` group loop instead of recalculating line/char bounds on every entry in multi-cursor groups.
  - Added `test_matching_bracket_chunk_iter_and_multi_cursor_undo_group`.
- **Main Render & Input Refinement Round 11 (`v0.5.92`, `src/main.rs`):**
  - Deferred `workspace` borrow and `cur_line_text` allocation in `KeyboardInput` exclusively to visual navigation keys (`ArrowUp`/`ArrowDown`/`PageUp`/`PageDown`/`Home`/`End`), eliminating 2 `String` allocations and redundant `cursor_count()` borrows on every keystroke.
  - Used `Cow<str>` for tab titles in `GpuState::render` to avoid cloning `title` on cache hits.
  - Skipped redundant `request_redraw()` on no-op `Ime::Preedit` and `Ime::Disabled` events.
- **Lua VM Refinement Round 10 (`v0.5.91`, `src/lua_vm.rs`):**
  - Short-circuited `activate_for_command` and `activate_for_event` with `any(...)` before collecting `Vec<usize>` to eliminate per-event/command heap allocations when no inactive plugin matches.
  - Returned early in `drain_pending_alerts` when `_pending_alerts` is empty (`raw_len() == 0`) to avoid allocating a new Lua table every poll tick.
  - Freed overwritten `RegistryKey` in `capture_main_deactivate_hook` when replacing an existing hook.
  - Added `test_lazy_event_command_no_match_and_drain_alerts_empty`.
- **PNT Refinement Round 9 (`v0.5.90`, `src/pnt/mod.rs`):**
  - Reused `moonscript_loadstring` + `func.set_environment` directly in `compile_conn_handler`, removing per-connection Lua wrapper chunk compilation and `require("moonscript.base")` lookup.
  - Deduplicated `MAX_UI_QUEUE` bounded `push_back` logic in `push_ui_event`.
  - Added deterministic unit tests `test_push_ui_event_bounded_cap_and_coalesce` and `test_compile_conn_handler_moonscript_uses_loadstring`.
- **Test Suite Refinement Round 8 (`v0.5.89`, `src/lua_vm.rs`, `src/pnt/mod.rs`, `src/main.rs`):**
  - Replaced blind `thread::sleep(200ms)`/`80ms` holds in mock TCP test servers with deterministic `mpsc::sync_channel` handshakes (`done_tx`/`done_rx`) + `join()`.
  - Scoped fixed test temp directories (`pyro_find_in_files_test`, `pyro_menu_palette_regression`, `pyro_test_vm_both`) by `std::process::id()` to prevent cross-process collisions.
- **Bundled Plugins Refinement Round 7 (`v0.5.88`, `plugins/*.moon`, `src/lua_vm.rs`):**
  - Guarded `pad_right(s, width)` against `width <= 0` in `ssh_terminal`, `ftp_sftp`, and `term_file_selector` (preventing Lua `sub(1, -1)` overflow on narrow panes).
  - Surfaced `pcall` runtime errors to `status_msg` in `load_hosts` and added `on_deactivate` TUI cleanup hooks to `ssh_terminal` and `ftp_sftp`.
- **Syntax / Theme / Config Refinement Round 6 (`v0.5.87`, `src/syntax.rs`, `src/theme.rs`, `src/config.rs`):**
  - Extended `collect_and_sort_themes` to scan 3-tier plugin directories (`plugins/{local,installed,builtin}/*/themes/`) in addition to flat `plugins/*/themes/`.
  - Extracted `SyntaxEngine::resolve_syntax` to deduplicate syntax lookup across `syntax_name`/`highlight`, logged `add_from_folder` errors instead of ignoring, and preserved `plugin_index_ttl_hours`/`plugin_auto_update` in `save_settings_file`.
- **Terminal / SSH / SFTP Refinement Round 5 (`v0.5.86`, `src/terminal.rs`):**
  - Replaced `Vec::remove`/`insert` + `vec![blank; cols]` allocations in `scroll_up_region` / `scroll_down_region` with `rotate_left`/`rotate_right` in-place row reuse and evicted scrollback buffer recycling.
  - Eliminated temporary `String` allocations in `selected_text` (single preallocated buffer with in-place `truncate`) and redundant stack buffer copy in `write_bytes` UTF-8 decoding.
- **Editor Buffer Refinement Round 4 (`v0.5.85`, `src/editor/buffer.rs`):**
  - Replaced per-match O(N) `char_idx_to_render_byte` calls in `find_ranges_in_lines` with once-per-line anchor + local render offset tracking.
  - Optimized `char_idx_to_render_byte` (SIMD `contains('\r')` chunk skipping) and `display_text` (single-pass chunked `\r` strip with 1 allocation instead of 4 on CRLF).
  - Replaced `rope.to_string().split_whitespace().count()` in `stats()` with streaming `rope.chars()` word counting (zero heap allocation).
- **Render & Input Event Refinement Round 3 (`v0.5.84`, `src/main.rs`):**
  - Replaced two-pass un-preallocated `cached_line_starts`/`cached_line_indents` scans with single-pass preallocated `compute_line_starts_and_indents`.
  - Precomputed `chord_prefixes: HashSet<String>` for O(1) zero-allocation chord prefix checks on `KeyboardInput` and added early return on modifier-only keys (`Control`/`Shift`/`Alt`/`Super`) to avoid redundant work and unintended viewport snaps.
  - Eliminated per-frame `bookmarks.clone()`, `path.clone()`, and empty `ime_preedit` hashing in `RedrawRequested`.
- **Lua VM & Manifest Refinement Round 2 (`v0.5.83`, `src/lua_vm.rs`, `src/plugin_manifest.rs`):**
  - Replaced O(S^2) `bus_subs` double scan and per-subscriber `NetValue::to_lua` conversion in `dispatch_pnt_events` with a single-pass snapshot and once-per-event Lua value conversion.
  - Added `moonscript_table`, `prepare_plugin_env`, and `__pyro_moon_to_lua` caching to eliminate repeated MoonScript compiler chunk recompilations and propagate permission-gate errors instead of ignoring them.
- **PNT Refinement Round 1 (`v0.5.82`, `src/pnt/mod.rs`, `src/pnt/value.rs`):**
  - Fixed Lua registry key leak on natural TCP close / connect error by sharing `remove_conn_handler` across `release_all_for_plugin` and async task exit paths.
  - Cached `__pyro_apply_process_gate` and `moonscript_loadstring` lookups to avoid recompiling Lua helper chunks on every plugin/module load, and removed an unnecessary `Table::clone()` in `NetValue::from_lua`.
- **Plugin Packaging Phase 5: Remote Catalog, Ed25519/SHA-256 Integrity, `plugins.lock` & Package UX (`v0.5.81`, `src/package_mgr.rs`, `src/config.rs`, `src/lua_vm.rs`, `src/main.rs`):**
  - Added cached GitHub raw index (`cache/plugin_index.json`), zero-network startup, 24h TTL background refresh on Package palette open, ETag/`If-None-Match` (`304 Not Modified`), `Package: Refresh Index`, multi-channel `plugin_indexes`, and offline fallback notice (`Offline — cached ...`) reusing `curl` HTTPS without waking PNT.
  - Added compiled-in Ed25519 signature verification (`ed25519-compact`) for `index.json.minisig` (keeping verified cache on tamper) and `sha256` verification for tarballs.
  - Added `Package: Install Plugin...`, `Package: Install from Local Archive...` (`.tar.gz`/`.tgz`/`.zip`), `Package: Update Plugins` (including `installed > builtin` bundle hotfixes), `Package: Remove Plugin...`, `Package: List Installed Plugins`, `Package: Reload Plugins`, `plugins/installed/plugins.lock`, and `min_pyro`/`max_pyro` compatibility filtering.
- **PNT Isolation I-5: Bus Visibility (`public`/`restricted`/`private`), Publisher-Bound Grants & Review UI (`v0.5.80`, `src/plugin_manifest.rs`, `src/pnt/mod.rs`, `src/lua_vm.rs`, `src/main.rs`):**
  - Parsed `bus.publish`, `bus.exports` (`public` default, `restricted`, `private`), and `bus.subscribe` in `pyro-plugin.moon`.
  - Enforced visibility and reserved prefix guards (`pyro.*` core-only, `net.*` connection-owner-only, undeclared shared publish logs warning without strike; unapproved `restricted`/`private` subscribe blocks delivery and records a strike).
  - Persisted publisher-bound bus grants in `plugins/local/grants.moon` and added Command Palette `Package: Review Bus Grants` to inspect and revoke grants (immediately unsubscribing active handlers).
- **Plugin Packaging Phase 4: Runtime Permission Gate & High-Risk Approval Modal (`v0.5.79`, `src/plugin_manifest.rs`, `src/pnt/mod.rs`, `src/lua_vm.rs`, `src/main.rs`):**
  - Tracked plugin origin (`Builtin` / `Installed` / `Local`) and enforced runtime permission gates for `installed/` plugins in both Main and PNT VMs (blocking undeclared `require("ffi")` and `os.execute`/`io.popen`, while keeping `builtin/` and `local/` trusted).
  - Added first-activation confirmation modal (`Allow` / `Deny`) when an `installed/` plugin declares `ffi` or `process` permissions, persisting approvals in `plugins/local/permission_approvals.moon` so approved plugins do not re-prompt.
- **PNT Isolation I-4: Bus Topic Coalescing & Bounded Send Backpressure (`v0.5.78`, `src/pnt/mod.rs`, `src/lua_vm.rs`):**
  - Added `{ coalesce = true }` option to `pyro.bus.publish(topic, val, opts)` in both Main and PNT VMs so pending events for the same topic overwrite in-place instead of queuing duplicates.
  - Replaced `unbounded_channel` in per-connection `writers` with a bounded channel (`4,096` messages / `4 MiB` cap), returning `false` from `pyro.net.send` and recording a `Backpressure` strike when exceeded.
- **PNT Isolation I-3: Callback Budget, Strikes, `Active→Warned→Suspended` Fuse & Stats/Resume UI (`v0.5.77`, `src/config.rs`, `src/pnt/mod.rs`, `src/lua_vm.rs`, `src/main.rs`):**
  - Added `pnt.budget.{soft_ms, hard_ms}` and `pnt.strikes.{window_s, warn, suspend}` settings (`pyro_settings.moon`, defaults `5/250/10/20/100`).
  - Measured callback duration via injectable `PntClock` (`RealClock` / `MockClock`) in `invoke_pnt_callback`, recording `Error`/`Slow`/`Hard` strikes and transitioning `Active → Warned → Suspended` (auto-running `release_all`, skipping suspended callbacks, and emitting statusbar alerts).
  - Added Command Palette commands `PNT: Show Plugin Stats` (displays `PNT inactive (0 bytes)` without spawning PNT when inactive) and `PNT: Resume Plugin`.
- **Plugin Packaging Phase 3: Scoped `require`, Dual-VM `vm = "main"|"pnt"|"both"`, and `on_deactivate` Lifecycle (`v0.5.76`, `src/pnt/mod.rs`, `src/lua_vm.rs`):**
  - Isolated per-plugin `require` namespaces (`package.loaded["<plugin>::<mod>"]`, searching `<plugin_dir>` and `lib/` without polluting global `package.path`).
  - Implemented `vm = "main" | "pnt" | "both"` and lazy `pnt_entry` loading in PNT VM (`PntCommand::LoadPlugin`).
  - Added `on_deactivate` lifecycle hook invocation on both Main and PNT VMs followed by ledger-based `release_all` cleanup.
- **PNT Isolation I-2: Per-Plugin `_ENV` & Read-Only `shared_globals` Proxy (`v0.5.75`, `src/pnt/mod.rs`, `src/lua_vm.rs`):**
  - Executed plugin chunks in both Main and PNT LuaJIT VMs inside per-plugin `_ENV` tables (`setmetatable({}, { __index = shared_ro })`) so plugins cannot collide on global variable names.
  - Wrapped `pyro`, `string`, `table`, `math`, `bit`, `jit`, `coroutine`, `os`, `io`, `debug` in read-only proxies blocking overwrites.
  - Released `_ENV` registry entries in `release_plugin` / `release_all_for_plugin` and extended the 1,000-cycle zero-leak regression test to verify `main_plugin_envs_count == 0` and `pnt.plugin_envs_count == 0`.
- **Plugin Packaging Phase 2: Sandboxed `pyro-plugin.moon` Manifests & Lazy Activation (`v0.5.74`, `src/plugin_manifest.rs`, `src/lua_vm.rs`, `src/config.rs`, `plugins/*.pyro-plugin.moon`):**
  - Added unprivileged sandboxed `pyro-plugin.moon` manifest loader (`StdLib::NONE`, empty `_ENV`, instruction-count limit, 1 MiB memory limit) rejecting infinite loops, memory bombs, and forbidden APIs.
  - Registered manifest command stubs and default keybindings at startup while deferring `.moon` entry compilation until the first matching `on_command` / `on_key` / `on_filetype` / `on_event` trigger; single-file shorthand plugins remain unchanged.
  - Added `pyro-plugin.moon` manifests for all 3 bundled plugins (`term_file_selector`, `ssh_terminal`, `ftp_sftp`) so startup compiles 0 bundled `.moon` entry files.
- **PNT 1000-Cycle Zero-Leak Regression Test (`v0.5.73`, `src/pnt/mod.rs`, `src/lua_vm.rs`):**
  - Added `registry_int_keys` auditing to `PntAuditStats` and `count_lua_registry_int_keys` for both Main and PNT LuaJIT VMs.
  - Added `test_pnt_1000_cycle_activate_deactivate_zero_leak` repeating activate → connect + subscribe → `release_plugin` 1,000 times and asserting exact zero-leak counts across ledgers, `handlers`, `writers`, `bus_subs`, and Lua registry keys.
- **PNT Plugin Isolation I-1: Per-Plugin Ledger, `release_all`, and `invoke` Error Gateway (`v0.5.72`, `src/pnt/mod.rs`, `src/lua_vm.rs`):**
  - Tagged all PNT connections (`PntCommand::Connect`) and `pyro.bus` subscriptions with `plugin_id`, propagating `pyro._current_plugin` across `pyro.command` invocations.
  - Added per-plugin `Ledger` and `release_all_for_plugin` / `LuaVm::release_plugin` to abort tasks, close writers, drop handlers/subscriptions, and expire Lua registry keys on deactivation.
  - Unified PNT and Bus Lua callbacks through `invoke_pnt_callback` / `invoke_lua_callback` and removed error-swallowing `let _ = f.call` sites so errors log `plugin_id` and stacktrace.
- **Plugin Packaging Phase 1: 3-Tier Directories & Safe Migration (`v0.5.71`, `src/config.rs`, `src/lua_vm.rs`):**
  - Introduced `plugins/builtin`, `plugins/installed`, and `plugins/local` directories with `local > installed > builtin` load priority.
  - Migrated bundled `term_file_selector`, `ssh_terminal`, and `ftp_sftp` into `plugins/builtin/<name>/init.moon` while preserving user-modified or custom root `plugins/*.moon` files into `plugins/local/` without overwriting.
- **`Ctrl+X` (`MenuAction::Cut`) & `MenuAction::SaveAll` `RefCell` Double-Borrow Fix (`v0.5.70`, `src/main.rs`):**
  - Fixed `RefCell already borrowed` panic when pressing `Ctrl+X` (`MenuAction::Cut`) with an active selection by binding `cut_selected_text()` to a local `let` before calling `self.workspace.borrow_mut().promote_active_preview()`.
  - Fixed the same scrutinee `RefMut` lifetime hazard in `MenuAction::SaveAll` before calling `self.save_session()` in the `else` branch.
  - Added `test_all_menu_actions_and_palette_commands_no_double_borrow` to exercise every non-dialog `MenuAction` and Command Palette command with an active buffer selection.
- **Windows ConPTY `STARTF_USESTDHANDLES` Fix & Deterministic/Perf-Separated Test Suite (`v0.5.69`, `src/ssh.rs`, `src/editor/buffer.rs`, `src/syntax.rs`, `src/terminal.rs`, `src/main.rs`, `src/lua_vm.rs`, `src/sftp.rs`):**
  - Set `STARTF_USESTDHANDLES` with null standard handles in Windows `CreateProcessW` (`STARTUPINFOEXW`) so children spawned under redirected parent stdio (such as `cargo test` / CI runners) bind strictly to ConPTY instead of inheriting the parent's redirected stdout pipe.
  - Removed all wall-clock millisecond assertions from normal `cargo test` runs, separating 5 release-only `#[ignore]` performance/linearity benchmarks (`perf_*`).
  - Replaced `sleep`-based PTY polling in `test_ssh_pty_echo_and_resize` with event-driven `Condvar` wakeups, switched mock FTP test servers to deterministic `BufReader::read_line` framing, and raised safety-net timeouts on async IPC/TCP tests.
- **Windows ConPTY `ClosePseudoConsole`-Before-Drain Fix & macOS ARM64 Test Stability (`v0.5.68`, `src/ssh.rs`, `src/lua_vm.rs`, `src/main.rs`):**
  - Fixed Windows ConPTY `pty_read_loop` to call `ClosePseudoConsole(hpc)` when the child process exits and then drain `out_read` via `ReadFile` until EOF, ensuring `conhost.exe` flushes all buffered stdout before pipe closure.
  - Pointer-aligned `InitializeProcThreadAttributeList` buffer (`Vec<usize>`) and sized the `Shaping::Basic` smoke benchmark in `test_mouse_wheel_scroll_perf_and_tab_rename` cleanly for debug CI runners.
- **Windows ConPTY Drain & macOS/CI Debug Test Stability (`v0.5.67`, `src/ssh.rs`, `src/lua_vm.rs`, `src/main.rs`):**
  - Extended Windows `pty_read_loop` exit drain to poll `PeekNamedPipe` up to 150ms idle so short-lived ConPTY commands never drop trailing stdout.
  - Stabilized Windows ConPTY echo tests and relaxed debug-mode CI shaping timing thresholds for `macos-arm64` / `windows-x86_64` runners.
- **Terminal IME Hangul Input/Preedit & FTP/SFTP `Enter` Upload/Download Confirmation (`v0.5.66`, `src/main.rs`, `plugins/ftp_sftp.moon`, `docs/manual/built-in-plugins.md`):**
  - Routed `WindowEvent::Ime(Ime::Commit)` to active terminal tabs via `emit_term_input` and rendered `Ime::Preedit` composition inline at the terminal cursor so Korean/CJK IME input works directly inside SSH/terminal tabs.
  - Updated `Enter` on regular files in `plugins/ftp_sftp.moon` to prompt for Upload (Local pane) or Download (Remote pane) confirmation (`Enter`/`y` to transfer, `Esc`/`n` to cancel) alongside direct `u`/`d` shortcuts.
- **Final Release LTO & 103-Test Suite Verification (`v0.5.65`):**
  - Verified clean Release LTO build (`target/release/pyro`), `--all-targets` zero-warning check, and all 103 unit, performance, and E2E tests passing.
- **`http://` & `https://` Modal URL Hit-Testing (`v0.5.64`, `src/main.rs`):**
  - Extended `find_url_at_byte` to detect both `http://` and `https://` links in modal dialogs and About/Release popups.
- **Terminal Shortcuts Docs Sync & Release LTO Verification (`v0.5.63`, `docs/manual/shortcuts.md`):**
  - Documented terminal word-navigation (`Ctrl+Left`/`Right`/`Backspace`/`Delete`) in `docs/manual/shortcuts.md` and verified Release LTO build (`target/release/pyro`) + 103-test suite with 0 warnings.
- **Zero-Alloc UTF-8 Decoding in Terminal `write_bytes` (`v0.5.62`, `src/terminal.rs`):**
  - Replaced per-character `Vec<char>` heap allocation in `TerminalSession::write_bytes` with a 4-byte stack buffer for Korean/UTF-8 terminal streams.
- **Xterm Terminal Word-Jump & Modifier Key Encoding (`v0.5.61`, `src/main.rs`):**
  - Extracted `encode_terminal_key_bytes` and added xterm modifier encoding for `Ctrl`/`Alt`/`Shift` arrows (`\x1b[1;5D`/`C`), `Ctrl+Backspace` (`\x17`), `Alt+Backspace` (`\x1b\x7f`), `Ctrl+Delete` (`\x1b[3;5~`), and `Ctrl+Home`/`End`, verified in `test_encode_terminal_key_bytes_modifiers`.
- **Final Release LTO & Full 102-Test Verification (`v0.5.60`):**
  - Verified full 102-test suite (`cargo test --offline`), `--all-targets` check (0 warnings), and Release LTO binary (`target/release/pyro`, 15 MB).
- **`Find in Files` Match-Column Jump & Selection (`v0.5.59`, `src/main.rs`):**
  - Selecting a `Find in Files` (`Ctrl+Shift+F`) result now jumps directly to the matched column and selects the matched query on that line (matching Sublime Text).
- **Unified `Workspace::record_closed_tab` Helper (`v0.5.58`, `src/editor/workspace.rs`):**
  - Deduplicated closed-tab history tracking across `close_tab_at`, `close_other_tabs`, and `close_tabs_to_right` into `Workspace::record_closed_tab`.
- **Terminal Alt-Screen Resize Synchronization (`v0.5.57`, `src/terminal.rs`):**
  - Updated `TerminalSession::resize` to also resize the saved `alt_grid` and clear stale selection bounds, preventing grid dimension mismatch after exiting `vim`/`htop` following a window resize.
- **5k-Line Trim+Sort Benchmark & CRLF Edge-Case Verification (`v0.5.56`, `src/editor/buffer.rs`):**
  - Added CRLF trailing-whitespace preservation test and 5,000-line `trim_trailing_whitespace` + `sort_lines` performance verification in `test_join_lines_and_trim_trailing_whitespace`.
  - Verified full 101-test suite and Release LTO build (`cargo build --release --offline`) with 0 warnings.
- **Zero-Alloc `trim_trailing_whitespace` on Save (`v0.5.55`, `src/editor/buffer.rs`):**
  - Replaced per-line `get_line_text()` `String` allocations in `Buffer::trim_trailing_whitespace` with direct `RopeSlice` trailing-whitespace scanning.
- **Windows/DOS FTP `LIST` Parser (`parse_dos_dir_line`) (`v0.5.54`, `src/sftp.rs`):**
  - Added fallback `parse_dos_dir_line` in `parse_unix_ls_line` so Windows IIS / FileZilla Server DOS-format FTP directory listings (`<DIR>` and numeric sizes) parse cleanly alongside Unix `ls -la`.
- **Zero-Alloc `pyro.fs.list_dir` Sort & `file_type()` Optimization (`v0.5.53`, `src/lua_vm.rs`):**
  - Avoided `metadata()` syscalls for directories in `pyro.fs.list_dir` and replaced $O(N \log N)$ `to_lowercase()` allocations with zero-alloc ASCII case-insensitive sorting for `ftp_sftp.moon` and `term_file_selector.moon`.
- **Unified Theme Discovery Helper & Zero-Alloc Sort (`v0.5.52`, `src/theme.rs`):**
  - Consolidated `discover_color_schemes` and `discover_ui_themes` via shared `collect_and_sort_themes` with zero-alloc ASCII case-insensitive sorting.
- **Zero-Alloc Sidebar `collect_dir` Sort via Shared `cmp_str_ci` (`v0.5.51`, `src/editor/workspace.rs`):**
  - Extracted `cmp_str_ci` and applied it to `Workspace::collect_dir` and `collect_project_files`, eliminating $O(N \log N)$ `to_lowercase()` allocations on every sidebar refresh.
- **FTP/SFTP One-Key Reconnect (`r`/`F5`) & Release Verification (`v0.5.50`, `plugins/ftp_sftp.moon`):**
  - Added automatic reconnect via `r`/`F5`/`Ctrl+R` when an FTP/SFTP transfer tab is disconnected (`connect_remote`), matching SSH tab reconnect ergonomics.
  - Verified full 101-test suite and Release LTO build (`cargo build --release --offline`) with 0 warnings.
- **Zero-Alloc ASCII `sort_lines` & Status Bar `Shaping::Basic` (`v0.5.49`, `src/editor/buffer.rs`, `src/main.rs`):**
  - Eliminated $O(N \log N)$ `to_lowercase()` allocations in `Buffer::sort_lines` for ASCII lines (keeping Unicode fallback for non-ASCII).
  - Used `Shaping::Basic` for ASCII status bar text in `render_editor_to_frame`.
- **Zero-Alloc `handle_csi` & CSI `E`/`F` (CNL/CPL) (`v0.5.48`, `src/terminal.rs`):**
  - Replaced per-CSI-sequence `String::clone()` + `Vec<usize>` heap allocations in `TerminalSession::handle_csi` with a fixed stack buffer `[usize; 16]`, and added CSI `E` (Cursor Next Line) and `F` (Cursor Previous Line).
- **Gutter `Shaping::Basic` & FTP `OPTS UTF8 ON` (`v0.5.47`, `src/main.rs`, `src/sftp.rs`):**
  - Switched line-number `gutter_buffer` shaping to `Shaping::Basic` (pure ASCII digits) to reduce frame shaping work.
  - Added `OPTS UTF8 ON` negotiation after FTP login in `FtpClient::connect` (matching FileZilla) for proper UTF-8/Korean remote filename listings.
- **Editor `Shaping::Basic` ASCII Fast-Path (`v0.5.46`, `src/main.rs`):**
  - Selected `Shaping::Basic` for ASCII-only editor buffers in `GpuState::render_editor_to_frame` (preserving `Shaping::Advanced` for Unicode/CJK/Emoji files) to accelerate large source-file shaping.
- **Terminal Cursor Save/Restore (`ESC 7`/`8`, `CSI s`/`u`) (`v0.5.45`, `src/terminal.rs`):**
  - Added DECSC/DECRC (`ESC 7`/`ESC 8`) and SCOSC/SCORC (`CSI s`/`CSI u`) cursor save/restore sequences for full `vim`/`tmux`/`bash` compatibility, verified in `test_terminal_cursor_save_restore`.
- **Zero-Alloc Terminal Span Buffer & `Shaping::Basic` ASCII Fast-Path (`v0.5.44`, `src/main.rs`):**
  - Reused a hoisted `String::with_capacity(128)` span buffer across all terminal rows/spans in `render_terminal_to_frame` and selected `Shaping::Basic` for ASCII-only spans to reduce per-frame terminal rendering overhead.
- **Terminal CSI `S`/`T` (Scroll Up/Down) & `L`/`M` Region Guards (`v0.5.43`, `src/terminal.rs`):**
  - Added CSI `S` (`SU`) and CSI `T` (`SD`) scroll-region operations for `less`/`vim`/`tmux` compatibility, and guarded `CSI L`/`M` (`IL`/`DL`) inside `[scroll_top, scroll_bottom]`.
- **VitePress Docs Sync & Release Verification (`v0.5.42`, `docs/manual/shortcuts.md`, `docs/manual/built-in-plugins.md`):**
  - Updated `docs/manual/shortcuts.md` and `docs/manual/built-in-plugins.md` with terminal scrollback keys, double/triple-click auto-copy, and `Ctrl+K` Clone Host/Site.
- **PuTTY-Style `Shift+PageUp`/`PageDown`/`Home`/`End` Terminal Scrollback (`v0.5.41`, `src/main.rs`, `src/terminal.rs`):**
  - Added `Shift+PageUp`/`Shift+PageDown` (page scrollback) and `Shift+Home`/`Shift+End` (jump to top/bottom of scrollback) in active terminal tabs, matching PuTTY and Windows Terminal behavior.
- **FTP/SFTP Site Manager Clone (`Ctrl+K`) & `PageUp`/`PageDown`/`Home`/`End` (`v0.5.40`, `plugins/ftp_sftp.moon`, `src/lua_vm.rs`):**
  - Added `Ctrl+K` (Clone Site) and `PageUp`/`PageDown`/`Home`/`End` navigation in the FileZilla-style Site Manager for full parity with SSH Destinations, verified in `test_pyro_sftp_and_ftp_plugin_load`.
- **SSH Destinations Clone (`Ctrl+K`) & `PageUp`/`PageDown`/`Home`/`End` (`v0.5.39`, `plugins/ssh_terminal.moon`, `src/lua_vm.rs`):**
  - Added `Ctrl+K` (Clone Host) and `PageUp`/`PageDown`/`Home`/`End` navigation in the SSH Destinations Sub-GUI, verified in `test_pyro_ssh_and_moon_plugin_load`.
- **Zero-Alloc `collect_project_files` Sort & `file_type()` Optimization (`v0.5.38`, `src/editor/workspace.rs`):**
  - Replaced $O(N \log N)$ `to_lowercase()` heap allocations in `Workspace::collect_project_files` with zero-alloc ASCII case-insensitive byte comparison, and switched `p.is_dir()` to `entry.file_type()` to avoid redundant `stat()` syscalls during `Ctrl+P` / `Ctrl+Shift+F` indexing.
- **Strict OSC `0`/`2` Terminal Title Parsing & Manual-Rename Lock (`v0.5.37`, `src/terminal.rs`, `src/main.rs`):**
  - Restricted `TerminalSession::handle_osc` to OSC `0` and `2` so OSC `8` hyperlinks and color queries never overwrite terminal tab titles.
  - Added `title_locked` set on manual `Rename Tab` so remote shell `PROMPT_COMMAND` does not override user-renamed tabs (Windows Terminal parity).
- **Zero-Alloc `fuzzy_score` (`Ctrl+P`) & `Find in Files` (`Ctrl+Shift+F`) (`v0.5.36`, `src/main.rs`):**
  - Eliminated 4 heap allocations per item in `fuzzy_score` by streaming `chars()` with ASCII case folding, and eliminated per-line `to_ascii_lowercase()` allocations in `search_files_for_query` via `contains_ascii_ci`.
- **Zero-Alloc `extract_symbols` (`Ctrl+R`) & 10k-Line Perf Check (`v0.5.35`, `src/editor/buffer.rs`):**
  - Replaced per-line `line.to_string()` heap allocations in `Buffer::extract_symbols` with `Cow::from(line)` and added `pub mod`/`mod`/`pub type`/`type` symbol prefixes, verified on 10,000 lines.
- **PuTTY-Style Terminal Double-Click Word & Triple-Click Line Selection (`v0.5.34`, `src/terminal.rs`, `src/main.rs`):**
  - Added `TerminalSession::select_word_at` and `select_line_at` with automatic clipboard copy on double-click (word/URL/host) and triple-click (entire row) inside terminal tabs.
- **Built-in Plugin Docs Sync & Release LTO Verification (`v0.5.33`, `docs/manual/built-in-plugins.md`):**
  - Updated `docs/manual/built-in-plugins.md` to document `g` (go to local/remote path), `o` (open local file in editor), and `F5` refresh in `ftp_sftp.moon`.
  - Verified clean Release LTO build (`cargo build --release --offline`) with 0 warnings and all 96 unit/perf/E2E tests passing.
- **FTP/SFTP Go-to-Path (`g`) & Open Local File in Editor (`o`) (`v0.5.32`, `plugins/ftp_sftp.moon`):**
  - Added `g` inline path jump prompt for both Local (`load_local`) and Remote (`pyro.sftp.list_dir`) panes in FileZilla-style transfer tabs.
  - Added `o` shortcut in the Local pane to open the selected file directly in a `pyro` editor tab (`pyro.open_file`).
- **SSH Keepalive & ConnectTimeout Defaults (`v0.5.31`, `src/ssh.rs`):**
  - Added `ConnectTimeout=10`, `ServerAliveInterval=30`, and `ServerAliveCountMax=3` to `build_ssh_command` so unreachable hosts fail promptly and idle SSH tabs do not drop silently behind NAT/firewalls.
  - Added `test_build_ssh_command_options` verifying SSH CLI argument generation.
- **Syntax Cache Theme-Revision Invalidation & 2k-Line Perf Benchmark (`v0.5.30`, `src/syntax.rs`):**
  - Added `theme_rev` tracking to `SyntaxEngine` and `IncrementalHighlightCache` so switching color schemes (`set_color_scheme`) immediately invalidates cached span colors.
  - Added `test_syntax_incremental_highlight_perf_and_theme_invalidation` benchmarking 2,000-line Rust incremental highlighting and verifying automatic theme invalidation.
- **SFTP Error Propagation & `parse_unix_ls_line` Pointer-Offset Fix (`v0.5.29`, `src/sftp.rs`):**
  - Added `check_sftp_output_err` / `SftpPtyClient::run_cmd_checked` so SFTP `cd`, `get`, `put`, `mkdir`, `remove`, and `rename` failures (`Permission denied`, `No such file or directory`, `Couldn't ...`) propagate as `TransferEvent::Error` instead of silent success.
  - Fixed `parse_unix_ls_line` to compute the filename start index from the 8th token's exact pointer offset rather than `line.find(time_or_year)`, preventing false matches when owner or file size equals the year/time token.
- **$O(N)$ `find_ranges_in_lines` Optimization & `pyro.term.clear` API (`v0.5.28`, `src/editor/buffer.rs`, `src/lua_vm.rs`, `aidoc/PLUGIN_API.md`, `docs/plugins/api/term-ssh-sftp.md`):**
  - Eliminated $O(N^2)$ prefix `chars().count()` scan in `Buffer::find_ranges_in_lines` for viewport match highlighting.
  - Added `pyro.term.clear(term_id)` to clear a terminal screen and reset its cursor (`ESC[2J ESC[H`), documented and verified in `test_pyro_term_lua_api`.
- **$O(N)$ `select_all_matching_query` (`Alt+F3`) Optimization (`v0.5.27`, `src/editor/buffer.rs`):**
  - Eliminated $O(N^2)$ prefix `chars().count()` scan in `Buffer::select_all_matching_query` and verified 10,000-cursor selection in `test_large_buffer_edit_search_undo_perf`.
- **1st-Party Plugin Auto-Upgrade Test, $O(N)$ `replace_all` & Release LTO Verification (`v0.5.26`, `src/config.rs`, `src/editor/buffer.rs`):**
  - Eliminated $O(N^2)$ prefix `chars().count()` scan in `Buffer::replace_all_with_case` using incremental char-offset tracking.
  - Added `test_ensure_default_plugins_installs_all_three` verifying installation and automatic upgrade of `term_file_selector.moon`, `ssh_terminal.moon`, and `ftp_sftp.moon`.
- **Terminal Scrollback Indicator & SFTP/FTP API Docs (`v0.5.25`, `src/main.rs`, `docs/plugins/api/term-ssh-sftp.md`):**
  - Added a right-edge scrollback thumb indicator in `render_terminal_to_frame` when terminal scrollback history is present, and documented `protocol = "sftp" | "ftp"` and `remove(id, path, is_dir?)` in VitePress API docs.
- **10k-Line Editor Perf Benchmark & 1st-Plugin Sub-GUI E2E Navigation (`v0.5.24`, `src/editor/buffer.rs`, `src/lua_vm.rs`):**
  - Added `test_large_buffer_edit_search_undo_perf` (10,000-line viewport search, `replace_all`, `undo`, `redo`) and expanded E2E key-navigation tests across `ssh_terminal.moon` and `ftp_sftp.moon` Sub-GUI modes.
- **ASCII Terminal Fast-Path & Mixed-Tab Session Roundtrip (`v0.5.23`, `src/terminal.rs`, `src/editor/workspace.rs`):**
  - Added inline `put_ascii` fast-path for `0x20..=0x7E` in `TerminalSession::write_bytes` (skipping wide-char range checks for printable ASCII).
  - Added `test_workspace_session_roundtrip_with_terminal_tabs` verifying clean session save/restore when editor and terminal tabs coexist.
- **CSI `ICH`/`DCH`/`ECH` (`@`, `P`, `X`) & Selection Auto-Clear (`v0.5.22`, `src/terminal.rs`, `src/main.rs`):**
  - Added CSI `@` (Insert Characters), `P` (Delete Characters), and `X` (Erase Characters) for full `vim`/`nano`/`bash` inline editing support, plus clearing terminal selection on keyboard input.
- **PuTTY-Style Terminal Drag Selection & Auto-Copy (`v0.5.21`, `src/terminal.rs`, `src/main.rs`):**
  - Added mouse drag selection (`sel_anchor`/`sel_cursor`, `selection_bg` highlight) in terminal tabs with automatic clipboard copy on mouse release and `Ctrl+Shift+C`.
- **Terminal `F1`–`F12` / `Alt+<key>` Sequences & FileZilla `F5` Refresh (`v0.5.20`, `src/main.rs`, `plugins/ftp_sftp.moon`, `src/config.rs`):**
  - Added VT100/xterm `F1`–`F12` and `Alt+<char>` (`ESC <char>`) sequences in active terminal tabs for full `htop`/`vim`/`bash` readline compatibility.
  - Added `F5` (`\x1b[15~`) and `Ctrl+R` (`\x12`) refresh shortcuts in `plugins/ftp_sftp.moon`.
- **VitePress Docs Sync & Release Verification (`v0.5.19`, `docs/manual/built-in-plugins.md`, `docs/manual/shortcuts.md`):**
  - Updated GitHub Pages VitePress docs with `Ctrl+Shift+F` (Find in Files), `Ctrl+Alt+T` (SSH Terminals), `Ctrl+Alt+F` (FTP / SFTP), and 1st-plugin workflows; verified zero-warning `cargo test --offline` and `cargo build --release --offline`.
- **Find in Files (`Ctrl+Shift+F`, `v0.5.18`, `src/main.rs`, `src/config.rs`):**
  - Added Sublime Text-style `Find in Files` (`PaletteMode::FindInFiles` via `Ctrl+Shift+F` and Command Palette) scanning project files (skipping binaries and files > 1 MB) and jumping directly to `file:line` on `Enter`.
- **Interactive Status Bar Controls (`Spaces`, `LF↔CRLF`, `Wrap`) & CJK Terminal Tests (`v0.5.17`, `src/main.rs`, `src/editor/buffer.rs`, `src/terminal.rs`):**
  - Clicking `Spaces: N` in the status bar cycles `tab_size` (`2 -> 4 -> 8 -> 2`), clicking `LF` / `CRLF` toggles buffer line endings (`Buffer::toggle_line_ending`), and clicking `Wrap` / `NoWrap` toggles word wrap.
  - Added wide-CJK cell width and CSI erase tests (`test_terminal_wide_cjk_and_csi_erase`, `test_toggle_line_ending`).
- **PuTTY-Style Terminal Right-Click Paste & SSH Session Reconnect (`v0.5.16`, `src/main.rs`, `plugins/ssh_terminal.moon`, `src/config.rs`):**
  - Right-clicking inside an active terminal tab now pastes clipboard contents directly into the terminal (matching PuTTY).
  - Added `Press [r] or [Enter] to reconnect` session restart on disconnected SSH tabs in `plugins/ssh_terminal.moon`.
- **FTP/SFTP Inline `mkdir`/`rename`, Paging & Full E2E (`v0.5.15`, `plugins/ftp_sftp.moon`, `src/sftp.rs`, `src/config.rs`):**
  - Added inline `m` (New Remote Dir), `f` (Rename Remote Item), and `PageUp`/`PageDown`/`Home`/`End` navigation in the FileZilla-style Dual-Pane Tab (`plugins/ftp_sftp.moon`), with auto-upgrade in `ensure_default_plugins()`.
  - Added full end-to-end FTP lifecycle test (`test_ftp_full_e2e_mkdir_rename_transfer_remove`).
- **Terminal Renderer Optimization & Throughput Benchmark (`v0.5.14`, `src/main.rs`, `src/terminal.rs`):**
  - Hoisted `term_buffer.set_size` out of the per-span loop in `render_terminal_to_frame` and added a 5,000-line ANSI/TrueColor throughput & scrollback benchmark test (`test_terminal_throughput_and_scrollback_perf`).
- **Persistent PTY SFTP Session & Saved Password Auto-Auth (`v0.5.13`, `src/sftp.rs`, `plugins/ftp_sftp.moon`):**
  - Replaced per-command `sftp -b -` spawning with a persistent `SftpPtyClient` (`SshManager` PTY) that keeps a single authenticated SFTP session open across directory navigation and file transfers (eliminating repeated SSH handshakes) and automatically responds to `password:` prompts using saved Site Manager credentials.
  - Added `Del` remote file/folder removal and `op_ok` auto-refresh in `plugins/ftp_sftp.moon`.
- **FTP / SFTP Core Engine & FileZilla-Style `1st-plugin` (`v0.5.12`, `src/sftp.rs`, `src/lua_vm.rs`, `plugins/ftp_sftp.moon`, `src/config.rs`):**
  - Added zero-dependency `TransferManager` (`src/sftp.rs`) supporting SFTP (via OpenSSH `sftp` batch mode) and pure-Rust TCP PASV FTP (`USER`, `PASS`, `PWD`, `CWD`, `LIST`, `RETR`, `STOR`, `MKD`, `DELE`, `RMD`, `RNFR`/`RNTO`) with `UserEvent::PntWake` event delivery.
  - Exposed `pyro.sftp.{connect, list_dir, get, put, mkdir, remove, rename, close, list}`.
  - Added `plugins/ftp_sftp.moon` (`Ctrl+Alt+F`, `Tools -> FTP / SFTP...`) featuring Site Manager (`ftp_hosts.moon` with masked passwords) and a dedicated FileZilla-style Dual-Pane (Local/Remote) Transfer Tab.
- **SSH Password Storage, Edit Host & Auto-Auth (`v0.5.11`, `plugins/ssh_terminal.moon`, `src/config.rs`):**
  - Added masked `Password` field to `ssh_hosts.moon` and the New/Edit Host Sub-GUI (`Ctrl+N` / `Ctrl+E`), plus automatic `password:` prompt responder on SSH connect.
- **Mouse Wheel `RefCell` Crash Fix, `Tools` Pulldown Menu & Tab Rename (`v0.5.10`, `src/main.rs`, `src/menu.rs`):**
  - Fixed `RefCell already borrowed` panic in `WindowEvent::MouseWheel` caused by Rust 2021 `else if let` temporary `RefMut<Workspace>` lifetime across branches.
  - Added top `Tools` pulldown menu exposing 1st-party plugins (`Open File TUI`, `SSH Terminals`, `SSH Quick Conn...`, `FTP / SFTP...`).
  - Added Windows Terminal-style tab title editing via double-clicking terminal tabs or Tab FTM `Rename Tab...` (`PaletteMode::RenameTab`).
- **Windows ConPTY `ssh.exe` Attachment & Crash Dialog (`v0.5.9`, `src/ssh.rs`, `src/main.rs`):**
  - Removed `CREATE_NO_WINDOW` from ConPTY `CreateProcessW` (`EXTENDED_STARTUPINFO_PRESENT` only) so `ssh.exe` attaches cleanly to the pseudo-console and streams prompts/output, with automatic fallback to `C:\Windows\System32\OpenSSH\ssh.exe`.
  - Added a Windows `rfd::MessageDialog` crash report popup alongside `pyro_crash.log` in `std::panic::set_hook`.
- **Scrollbar Clamp Guard & Crash Log Hook (`v0.5.8`, `src/main.rs`):**
  - Guarded all vertical/horizontal/modal scrollbar `.clamp(min, max)` calls against small viewports (`min.min(max)`) so `clamp` cannot panic, and added a `std::panic::set_hook` writing `pyro_crash.log` next to the executable on unexpected panics.
- **SSH Terminal Plugin TUI API Fix (`v0.5.7`, `plugins/ssh_terminal.moon`, `src/config.rs`):**
  - Fixed `pyro.tui.box` (missing title argument), `pyro.tui.print`, `pyro.tui.hline`, and `pyro.tui.vline` calls in `plugins/ssh_terminal.moon` that caused a runtime error and blank gray TUI overlay on `ssh_terminal:open`.
  - Added automatic upgrade in `ensure_default_plugins()` when an older `plugins/ssh_terminal.moon` with the buggy calls is present, and added an integration test invoking `ssh_terminal:open` in `test_pyro_ssh_and_moon_plugin_load`.
- **Windows ConPTY Exit & Output Drain (`v0.5.6`, `src/ssh.rs`):**
  - Updated `win_pty::pty_read_loop` to use `PeekNamedPipe` + `WaitForSingleObject(h_process)` so ConPTY reader threads detect child process exit without blocking on `ReadFile` before `ClosePseudoConsole`.

---

## [2026-12-01] — v0.5.0 ~ v0.5.5 (Milestone 5: Extensible Themes, Updater & Tabbed SSH Terminal)

### Added & Changed
- **Cross-Platform PTY + OpenSSH Bridge & MoonScript SSH Plugin (`v0.5.5`, `src/ssh.rs`, `src/lua_vm.rs`, `plugins/ssh_terminal.moon`, `src/config.rs`):**
  - Added `SshManager` using zero-dependency OS pseudo-terminals (`posix_openpt` on Unix, ConPTY `CreatePseudoConsole` on Windows) attached to the system `ssh` client, with wake-coalesced `UserEvent::PntWake` UI delivery.
  - Exposed `pyro.ssh.{connect, send, resize, close, list}` and `pyro.fs.{config_dir, read_text, write_text}`.
  - Implemented all SSH destinations (`ssh_hosts.moon`), host filter/manager, inline New Destination form (`Ctrl+N`), Quick Connect (`Ctrl+Q`), Delete (`Ctrl+D`), and tabbed terminal session wiring in MoonScript (`Ctrl+Alt+T` / Command Palette `ssh_terminal:open`).
- **Tabbed VT100/ANSI Terminal Emulator Engine (`v0.5.4`, `src/terminal.rs`, `src/editor/workspace.rs`, `src/main.rs`, `src/lua_vm.rs`):**
  - Added a zero-dependency pure-Rust VT100/ANSI/xterm-256color/TrueColor terminal screen buffer (`TerminalSession`) with 2,000-line scrollback, alternate screen (`?1049h` / `?1049l`), OSC title updates, and resize reflow.
  - Extended `Workspace` tabs with `TabKind::Editor(buffer_id) | TabKind::Terminal(term_id)` and exposed `pyro.term.{create, write, set_title, close, list}` with `on_input`, `on_resize`, and `on_close` callbacks.
- **Clickable Status Bar Update Indicator (`v0.5.3`, `src/main.rs`):**
  - Clicking the bottom status bar when `Update: v0.9.1` is shown now directly opens the `[Update Now]` / `[Later]` self-update modal.
- **In-App Self-Updater with Progress Bar & Auto-Relaunch (`v0.5.2`, `src/main.rs`):**
  - Replaced the manual release-link prompt with an RPCS3-style `[Update Now]` / `[Later]` modal, live progress bar download, atomic binary replacement, and automatic relaunch.
- **Modern Dark TUI Palette (`v0.5.1`, `src/tui.rs`, `plugins/term_file_selector.moon`):**
  - Replaced the bright Turbo Pascal blue (`[0, 0, 170]`) TUI palette with a low-strain modern dark slate palette (`#0F141D` background, `#1E3A5F` selection/header highlight) for `Ctrl+Shift+O` (`Open File TUI`).
- **Sublime Text-Compatible Extensible Theme Architecture (`v0.5.0`, `src/theme.rs`):**
  - Two-layer theme model: `.tmTheme` Color Schemes (`syntect` XML) + `.pyro-theme.moon` UI Themes (MoonScript palette tables) with On-Demand Lazy loading, 7 bundled themes, and live-preview pickers (`Config -> Color Scheme...`, `Config -> UI Theme...`).

---

## [2026-12-01] — v0.4.0 ~ v0.4.23

### Added & Fixed
- **Multi-Cursor Empty-Pair Backspace & Zero-Warning Release Polish (`v0.4.23`):**
  - Added multi-cursor empty-pair `Backspace` support (`()`, `[]`, `{}`, `""`, `''`, `` `` ``) matching single-cursor behavior.
  - Gated `LuaVm::is_pnt_active` with `#[cfg(test)]` so `--release` builds compile with 0 warnings.
- **Multi-Cursor Vertical Line Move (`v0.4.22`):**
  - Added multi-cursor support to `move_lines_vertical` (`Ctrl+Shift+Up/Down` / `Alt+Up/Down`), shifting all active cursors and selections atomically across moved line blocks.
- **Wrap Lines (`Alt+Q`) & Multi-Cursor Number Increment/Decrement (`v0.4.21`):**
  - Added Sublime Text `Alt+Q` (`wrap_lines` at 80 columns, `pyro.buffer.wrap_lines(width?)`) preserving leading indentation.
  - Added multi-cursor `increment_number` / `decrement_number` (`adjust_number_at_cursors`) and `pyro.buffer.increment_number` / `decrement_number` APIs.
- **Reindent Lines & Goto Anything `@symbol` (`v0.4.20`):**
  - Added `Buffer::reindent_lines` (Command Palette `Edit: Reindent Lines`, `pyro.buffer.reindent_lines(tab_size?)`) to reindent code blocks by `{`/`}` brace depth with atomic undo.
  - Typing `@` inside `Ctrl+P` (Goto Anything) now switches seamlessly into `Goto Symbol in File` mode, matching Sublime Text.
- **Soft Undo / Soft Redo (`Ctrl+U` / `Ctrl+Shift+U`) (`v0.4.19`):**
  - Added Sublime Text-style cursor & selection history (`soft_undo` / `soft_redo`) across `Ctrl+D`, `Ctrl+Shift+L`, `Ctrl+L`, and `Ctrl+Shift+Space`, stepping back through multi-cursor/selection changes before falling back to regular `Undo`/`Redo`.
  - Exposed Command Palette entries and `pyro.buffer.soft_undo` / `pyro.buffer.soft_redo` APIs.
- **Paste & Indent (`Ctrl+Shift+V`) and Expanded Editor FTM (`v0.4.18`):**
  - Added Sublime Text `Ctrl+Shift+V` (`Buffer::paste_and_indent` + `pyro.buffer.paste_and_indent`) to automatically re-indent pasted multi-line blocks to match the target line's indentation.
  - Expanded Editor Floating Menu (FTM) with `Duplicate Line`, `Upper Case`, and `Lower Case`.
- **Smart Bracket-Pair Newline (`v0.4.17`):**
  - Pressing `Enter` between `{}`, `()`, or `[]` (or right after `{`) now expands the block with automatic `+4` indentation and places the closing bracket on the line below, for both single-cursor and multi-cursor editing.
- **`Selection` Pulldown Menu (`v0.4.16`):**
  - Added a top-level `Selection` pulldown menu (`File | Edit | Selection | Project | Config | Help`) with `Split into Lines`, `Add Previous Line`, `Add Next Line`, `Expand to Line`, `Expand to Word`, `Expand to Bracket`, and `Single Selection`.
- **Case Conversions & Case-Sensitive Sort (`v0.4.15`):**
  - Added `Ctrl+F9` (`sort_lines_case_sensitive`), plus multi-cursor-aware `swap_case`, `to_snake_case`, and `to_camel_case` via `transform_selections_with`.
  - Exposed Command Palette entries and `pyro.buffer.sort_lines_case_sensitive`, `swap_case`, `to_snake_case`, and `to_camel_case` APIs.
- **Multi-Cursor Auto-Pair & Surround (`v0.4.14`):**
  - Added multi-cursor/multi-selection support to `Buffer::insert_typing_str` so typing `(`, `[`, `{`, `"`, `'`, or `` ` `` surrounds every active selection or auto-pairs at every cursor atomically in one undo group.
- **Column / Box Selection & Copy File Path (`v0.4.13`):**
  - Added Sublime Text-style rectangular column/box selection (`Buffer::select_column_box`) via `MiddleMouse` drag or `Shift+Alt+LeftMouse` drag in the editor.
  - Added Command Palette `File: Copy File Path` (`copy_file_path`).
- **Multi-Cursor Vertical Navigation (`v0.4.12`):**
  - Made `move_up` and `move_down` multi-cursor aware via `move_cursors_multi`, and preserved multiple cursors on `ArrowUp`/`ArrowDown`/`PageUp`/`PageDown` in `PyroApp` instead of collapsing to a single cursor.
- **Multi-Cursor Comment & Case Transforms (`v0.4.11`):**
  - Unified `toggle_comment` (`Ctrl+/`) via `affected_lines_sorted` for full multi-cursor/multi-selection line deduplication and atomic undo.
  - Unified `transform_selection_case` (`Ctrl+K, Ctrl+U/L`) and `to_title_case` (`Ctrl+K, Ctrl+T`) via `transform_selections_with` so all active selections transform atomically in one undo step.
- **Multi-Cursor Line Insertion & Join (`v0.4.10`):**
  - Added multi-cursor support with atomic undo for `Ctrl+Enter` (`insert_line_below`), `Ctrl+Shift+Enter` (`insert_line_above`), and `Ctrl+J` (`join_lines`).
- **Multi-Cursor Indent / Unindent Lines (`v0.4.9`):**
  - Added Sublime Text `Ctrl+]` (`indent_lines`) and `Ctrl+[` (`unindent_lines` / `Shift+Tab`) with full multi-cursor/multi-selection line deduplication and atomic undo, plus Command Palette entries and `pyro.buffer.indent_lines` / `pyro.buffer.unindent_lines`.
- **Multi-Cursor Line Operations (`v0.4.8`):**
  - Added multi-cursor support with atomic undo for `Ctrl+L` (`select_line_extend`), `Ctrl+Shift+K` (`delete_line`, merging overlapping/adjacent line ranges cleanly), and `Ctrl+Shift+D` (`duplicate_line`).
- **Goto Anything `:line` & Multi-Cursor Line-Edge Deletion (`v0.4.7`):**
  - `Ctrl+P` (Goto Anything) now supports Sublime Text `:line` syntax (e.g., `main.rs:42` opens the file and jumps to line 42; `:42` jumps to line 42 in the current file).
  - Added multi-cursor support for `delete_to_line_start` (`Ctrl+Shift+Backspace` / `Ctrl+K, Ctrl+Backspace`) and `delete_to_line_end` (`Ctrl+Shift+Delete` / `Ctrl+K, Ctrl+K`).
- **Multi-Cursor Paste-Per-Cursor & Word Deletion (`v0.4.6`):**
  - Added Sublime Text-style per-cursor paste (`Buffer::paste_str`): when `N` cursors are active and clipboard text has `N` lines, each cursor receives its corresponding line atomically.
  - Added multi-cursor support for `Ctrl+Backspace` (`delete_word_left`) and `Ctrl+Delete` (`delete_word_right`) with atomic undo.
- **Tab Floating Menu (FTM) Expansion (`v0.4.5`):**
  - Expanded Tab right-click Floating Menu to include `New File`, `Reopen Closed Tab`, `Close`, `Close Other Tabs`, `Close Tabs to the Right` (with unsaved-changes modal confirmation), `Save`, `Save As ...`, and `Copy File Path`.
  - Added `Workspace::close_tabs_to_right`, Command Palette `Tab: Close Tabs to the Right`, and `pyro.workspace.close_tabs_to_right()`.
- **Editor Floating Menu (FTM) (`v0.4.4`):**
  - Right-clicking inside the editor opens a dark-themed Floating Menu (`Cut`, `Copy`, `Paste`, `Select All`, `Split into Lines`, `Toggle Comment`, `Find...`, `Command Palette...`), preserving existing single/multi selections when clicked inside a selection or moving the cursor when clicked outside.
  - Unified `floating_menu_layout` and `hit_floating_menu_item` helpers shared by both Tab FTM and Editor FTM.
- **Help Pulldown Menu (`v0.4.3`):**
  - Replaced the top-level `About` menu with a `Help` menu grouping utility and informational actions (`Command Palette...`, `Document Statistics`, `Toggle Menu Bar`, `Check for Updates...`, and `About pyro` at the bottom).
- **Check Update on Startup (`v0.4.2`):**
  - Silently checks GitHub Releases (`https://github.com/movablecode/pyro/releases/latest`) in a background thread on startup (`check_update_on_startup: true` in `pyro_settings.moon`), displaying `[Update: v0.9.1]` in the status bar and a clickable download modal when a newer release exists. Also available via `Help -> Check for Updates...` and the Command Palette (`Help: Check for Updates...`).
- **Unsaved Changes Confirmation Modal (`v0.4.1`):**
  - Closing a modified (`dirty`) tab (`Ctrl+W`, middle-click, Tab Floating Menu `Close`, `Close Other Tabs`) or quitting the application (`Quit` / window close button) with unsaved buffers now prompts with a dark-themed 3-button modal (`Save` / `Don't Save` / `Cancel`, shortcuts `Y/S/Enter`, `N/D`, `Esc/C`).
- **On-Demand Lazy PNT (Pyro Network Thread) & In-Process Pub/Sub (`v0.4.0`):**
  - Lazily spawns a dedicated OS thread running `tokio` (`current_thread` + `LocalSet`) and an independent PNT `LuaJIT` VM (with MoonScript + `__FFI`) **only** when a plugin first invokes `pyro.net.*` or `pyro.bus.*` (zero overhead during normal text editing).
  - Added `pyro.net.connect` (`raw`, `line`, `length_u16`, `length_u32` framing), `pyro.net.send`, `pyro.net.close`, and `pyro.net.is_active`.
  - Added `pyro.bus.publish`, `pyro.bus.subscribe` (with `*` and `prefix.*` wildcard matching), `pyro.bus.unsubscribe`, `NetValue` recursive Lua/Rust value bridge, and `AtomicBool` wake coalescing via `winit::EventLoopProxy`.

---

## [2026-12-01] — v0.3.31 ~ v0.3.58

### Added
- **Multi-Cursor & Multi-Selection:**
  - `Ctrl+D` (add next occurrence), `Ctrl+K, Ctrl+D` (skip & select next), `Alt+F3` (select all occurrences), `Ctrl+Shift+L` (split selection into lines), `Alt+Shift+Up/Down` / `Ctrl+Alt+Up/Down` (column cursors), `Ctrl+Click` (add cursor), `Esc` (collapse to primary cursor).
  - Simultaneous typing, `Backspace`, `Delete`, `Enter` (with per-line auto-indent), `Tab`, `←`/`→`, `Home`/`End`, `Ctrl+←`/`Ctrl+→`, multi-selection copy, and atomic Undo.
- **Sublime Text Navigation & Quick Pickers:**
  - `Ctrl+P`: Goto Anything fuzzy file picker across project folders (respecting exclude patterns).
  - `Ctrl+Shift+P`: Dedicated Command Palette with fuzzy subsequence ranking.
  - `Ctrl+R`: Goto Symbol in File (functions, structs, enums, traits, impls, classes, Markdown headings).
  - `Alt+Left` / `Alt+Right`: Cursor jump history across tabs and positions.
  - `Alt+1`..`Alt+9`: Quick tab switching.
  - `Ctrl+F2` / `F2` / `Shift+F2` / `Ctrl+Shift+F2`: Bookmarks with cyan gutter indicators.
- **Editing, Selection & Chord Shortcuts (`Ctrl+K` prefix):**
  - Auto-pairing & surround (`(`, `[`, `{`, `"`, `'`, `` ` ``), overtype skip, atomic empty-pair `Backspace`.
  - `Ctrl+K, Ctrl+B` (sidebar), `Ctrl+K, Ctrl+U/L/T` (Upper/Lower/Title case), `Ctrl+K, Ctrl+K/Backspace` (delete to line end/start), `Ctrl+K, Ctrl+C` (center cursor), `Ctrl+K, Ctrl+D` (skip next).
  - `Ctrl+Shift+Space` (progressive expand selection: word → line → indentation → all), `Ctrl+Shift+J` (expand to indentation), `Ctrl+T` (transpose characters / swap selections).
  - Line operations (`Ctrl+L`, `Ctrl+Shift+K`, `Ctrl+Shift+D`, `Ctrl+/`, `Alt+Up/Down`, `Ctrl+Shift+Up/Down`, `Ctrl+J`, `Ctrl+Enter`, `Ctrl+Shift+Enter`, `F9` sort, `Unique Lines`, `Reverse Lines`, `Title Case`, trim trailing whitespace).
  - Bracket matching highlight & `Ctrl+M` / `Ctrl+Shift+M` jump/select.
- **Find, Replace & View:**
  - `Ctrl+F`, `Ctrl+H`, `Ctrl+G`, `F3`/`Shift+F3` with `Alt+C` (`[Aa]`/`[aa]`) case-sensitivity toggle, `Alt+Enter` Find All (multi-cursor), and viewport match highlights.
  - `Alt+Z` Word Wrap toggle with horizontal scrolling (`scroll_x`), gutter-safe clipping, `Shift+MouseWheel` / touchpad horizontal scroll, and bottom horizontal scrollbar thumb.
  - Vertical 1px indent guides, current-line highlight, font zoom (`Ctrl+=`, `Ctrl+-`, `Ctrl+0`), `Ctrl+Shift+T` reopen closed tab, `File -> Save All`, `Close Other Tabs`.
  - Windows PowerShell helper script `sync_build.ps1`.
- **Undo / Redo:** Coalesced typing/backspace undo groups with clean-point `dirty` flag tracking.

### Performance
- Added `Buffer::edit_version` and cached `VisualRunInfo`, `line_starts`, `line_indents`, and `content_h` so cursor moves, scrolling, and hovers skip full-document text cloning and re-shaping.
- Cached tab bar (`cached_tab_titles`), sidebar (`cached_sidebar_key`, zero-clone `&ws.sidebar_items`), and status bar (`cached_status_key`) `TextBuffer` shaping.
- Switched `GpuState::render` viewport culling, `hit_test_editor`, and `find_visual_cursor` to `partition_point` O(log N) binary search.
- Added Plain-Text fast path in `SyntaxEngine::highlight` to bypass `set_rich_text()` span allocations on `.txt`/`.log` buffers.

### Changed & Fixed
- Updated About dialog (`Author: movablecode / BillyCrew Inc.`, `GitHub`, `https://www.billycrew.com/` clickable browser links, enlarged `560x280` modal with mouse-wheel scroll & scrollbar thumb) and `Cargo.toml` Apache-2.0 metadata.
- Fixed Windows `CRLF` (`\r\n`) rendering line-doubling in `cosmic-text` while preserving `\r\n` on save and atomic CRLF deletion.
- Fixed long-document tail text disappearing after window resize (`GpuState::resize` no longer overwrites `editor_buffer`/`gutter_buffer` with a bounded viewport height, invalidating `editor_cache_key` for a clean full-height re-shape instead).
- Fixed soft-wrap boundary vertical cursor navigation, `hit_test_editor` bottom clicks, scrollbar dragging, `Save` / `Save As` preview promotion and error handling, and eliminated all compiler warnings (50 passing tests).

---

## [2026-11-26] — v0.3.1 ~ v0.3.14

### Added
- Sublime Text-style layout (`Sidebar | Tab Bar + Editor`), sidebar tree (`Ctrl+B`), `.pyro-project.moon` project menus, Tab right-click Floating Menu, bottom Status Bar, mouse wheel & scrollbar dragging.
- Preview (`~`) vs promoted Open tab lifecycle and session persistence.
- Visual soft-wrap cursor navigation (`ArrowUp`/`ArrowDown` with `preferred_visual_x`, `Home`/`End` visual-first) and `--screenshot <path>` CLI export.
- **Virtual TUI Engine (`pyro.tui.*`, `pyro.fs.*`)** and `term_file_selector.moon` plugin (`Ctrl+Shift+O`), including independent OS window mode (`window = true`).
- Modal dialog drag-selection and clipboard copy button.

### Performance & Fixed
- Cached `editor_buffer` and `gutter_buffer` shaping across frames, added viewport Y-culling in `draw_text_buffer`, enabled `opt-level = 3` for `syntect`/`cosmic-text` in dev builds, and implemented incremental line-state syntax caching (`IncrementalHighlightCache`).
- Switched active build/launch to `--release` (`lto = true`).

---

## [2026-11-25] — v0.1.0 ~ v0.3.0

### Added & Changed
- Initial Rust + `winit` + `cosmic-text` + `ropey` + `mlua` (LuaJIT/FFI + MoonScript) editor core with tabs, workspaces, pulldown/collapsible menu bar (`Ctrl+Alt+M`), native file dialogs, and Korean IME support.
- Switched main renderer from `wgpu`+`glyphon` to `softbuffer`+`cosmic-text` CPU 2D blitting (~33MB footprint) with `pyro_settings.moon`, `pyro_keybindings.moon`, `pyro.*` plugin APIs, and `syntect` syntax highlighting.
