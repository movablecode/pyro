# `pyro.game` GPU Backend (`wgpu`, `gpu` feature)

Pyro `v0.9.8+` includes the optional **`wgpu 24`** GPU backend in **`default` features** (`default = ["audio", "audio-opus", "gpu"]`) and wires it directly into **`pyro.game`** (`GameWindow`) with **automatic fail-open CPU (`softbuffer`) fallback**.

## 1. Runtime Selection API (`pyro.game.*`)

```lua
-- Default is "gpu" (falls back to "cpu" if no adapter/driver is available)
pyro.game.start({ w = 1280, h = 720, title = "My Game" })

-- Explicit selection at open/start time
pyro.game.start({ w = 1280, h = 720, backend = "cpu" })
pyro.game.open({ w = 1280, h = 720, backend = "gpu" })

-- Query active backend and fallback reason
print(pyro.game.backend())            --> "gpu" | "cpu"
local info = pyro.game.backend_info()
-- info = { requested, active, gpu_compiled, fallback_reason }
```

**Precedence:** explicit Lua option (`backend = "gpu" | "cpu"`) > `PYRO_GAME_BACKEND` env var > default `"gpu"`.

## 2. Cargo Feature Flags & Build Commands

```bash
# Default build (includes audio, audio-opus, gpu)
cargo build --release

# Lightweight CPU-only build (no wgpu linked)
cargo build --release --no-default-features --features audio,audio-opus

# Linux headless build without ALSA audio, with GPU backend
cargo build --release --no-default-features --features gpu
```

## 3. Architecture & Design Invariants

- **Lazy initialization:** Editor/TUI startup creates **no** `wgpu` instance/device. Hardware probing happens only when `pyro.game` opens a window with `backend = "gpu"`.
- **Fail-open CPU fallback:** On headless CI runners, unit tests (`cfg!(test)`), missing adapters, or runtime surface errors, `GameWindow` transparently falls back to CPU `softbuffer` and exposes the exact reason via `pyro.game.backend_info().fallback_reason`.
- **WGSL lit-sprite presentation (`src/shaders/sprite_lit.wgsl`):** Presents the logical game framebuffer as an aspect-ratio-preserving letterboxed quad with `dst_rect`/`uv_rect` and lighting uniforms (`tint`, `gain`, `ambient`, `alpha`).

## 4. Added Optional Dependencies & Licenses

| Crate | Version | License | Purpose |
|---|---|---|---|
| `wgpu` | `24` | MIT OR Apache-2.0 | Cross-platform safe GPU API (`wgsl`, `vulkan-portability` [Vulkan], `metal`, `angle` [GLES], `webgpu`; `dx12` omitted in v24 due to upstream `gpu-allocator 0.27` / `windows 0.58` mismatch) |
| `pollster` | `1` | Apache-2.0 OR MIT | Tiny synchronous executor for `request_adapter`/`request_device` |

## Diagnostics

If a `pyro.game` window appears blank on a specific GPU/driver, pass `backend = "cpu"` to `pyro.game.start({ ..., backend = "cpu" })` to force the CPU `softbuffer` path and confirm whether the issue is `wgpu` / `GpuPresenter` related. Check `pyro.game.backend_info()` and stderr `[pyro.game]` logs for adapter/fallback details.

## 5. Binary Size Delta (Linux release, LTO + strip, v0.9.8)

| Build | Bytes | MiB | Delta |
|---|---:|---:|---:|
| `--no-default-features` (`gpu` OFF) | `18,316,600` | `17.47` | baseline |
| `--no-default-features --features gpu` (`gpu` ON) | `21,987,400` | `20.97` | **`+3.50 MiB`** (`+3,670,800 B`) |

*(CPU `1280×720` software blit reference from v0.9.7: `10.07 ms/frame` / `99.3 fps` over 120 frames, bg + 4× `256×512` alpha.)*
