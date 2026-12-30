# GPU Robustness & Fail-Open Architecture

`pyro.game` treats hardware GPU acceleration (`wgpu`) as an **optional enhancement**, never a single point of failure. A driver quirk, HiDPI window size, texture limit mismatch, or out-of-memory error must **never panic or freeze** the process — it must degrade cleanly to the CPU (`softbuffer`) presenter and surface the exact reason in [Debug Output](DEBUG_OUTPUT.md) and `pyro.log`.

## Background (v0.9.14 Incident)
- On Windows 11 at 175% DPI, a `1280×960` logical game window produced a `2240×1680` physical surface.
- Requesting a device with `wgpu::Limits::downlevel_defaults()` (`max_texture_dimension_2d = 2048`) caused `Surface::configure` to emit a validation error that **panicked** and killed the app.
- `v0.9.14` fixed the immediate symptom; `v0.9.15` hardens the architecture so similar configuration/limit checks cannot kill `pyro`.

## Core Principles → Code Mapping

| Principle | Rule | Where Enforced |
|---|---|---|
| **1. GPU is optional (fail-open)** | No `wgpu` error (Validation, OutOfMemory, Internal, DeviceLost) may panic. Every failure returns `Err(reason)` and falls back to `softbuffer`. | `src/game/window.rs` — `GpuPresenter::try_new`, `GpuPresenter::present`, `GameWindow::present`, `device.on_uncaptured_error`, `device.set_device_lost_callback` |
| **2. Never hardcode hardware limits** | Query `adapter.limits()` and request `using_resolution(adapter.limits())`. Never assume `2048` or any fixed texture dimension. | `src/game/window.rs` — `negotiate_device_limits(adapter.limits())` |
| **3. Validate at one boundary** | Compute and clamp physical surface dimensions in a single pure capability-negotiation function before every `Surface::configure` (init & resize). | `src/game/window.rs` — `negotiate_surface_config(...) -> SurfaceNegotiation` |
| **4. Errors are data** | Preserve failure reasons in `GameBackendInfo.fallback_reason`, log via `crate::log_diag(...)` (mirrored to `pyro.log` + Debug Output tab), and reflect fallback in the window title (`cpu (GPU 실패)`). | `src/game/window.rs` (`GameWindow::new_with_backend`, `GameWindow::present`), `docs/DEBUG_OUTPUT.md` |

## Error Handling Strategy (Zero Hot-Path Stalls)
- **Cold paths (`try_configure_surface`, `ensure_fb_texture`):** Wrapped in `push_error_scope(Validation)` + `push_error_scope(OutOfMemory)` and popped immediately via `pollster::block_on`, turning synchronous configuration/allocation errors into `Err(String)`.
- **Hot 60 Hz frame path (`write_texture`, `encode_quad`, `output.present()`):** No per-frame `pop_error_scope()` stall. Instead, `device.on_uncaptured_error(...)` and `device.set_device_lost_callback(...)` record any error into a shared `GpuErrorLatch` (`AtomicBool` fast-path + `Mutex<Option<String>>`). `GpuPresenter::present()` checks the latch each frame and, if tripped, returns `Err(reason)` to trigger an immediate, seamless CPU fallback.
- **Panic hygiene:** Production paths in `src/game/window.rs` and `src/gpu_backend.rs` avoid `unwrap()` / `expect()` / `panic!` on runtime-fallible operations (only embedded compile-time asset `hangul.rs:65` uses `expect`).

## Verification
- Pure unit tests in `src/game/window.rs`:
  - `negotiate_surface_config` covers `2240×1680 @ 2048 → 2048×1536`, `7680×4320 @ 32768 → 7680×4320`, portrait `1000×4000 @ 2048 → 512×2048`, degenerate `0×0`, and `device_max_dim = 0` fallback.
  - `GpuErrorLatch` verifies zero-cost clean reads, single-trip capture, and clear-on-take.
- Build & test: `cargo test --no-default-features --features gpu --bin pyro`

## Remaining Risks
- Native OS driver crashes/segfaults inside third-party Vulkan/DX12/Metal ICDs cannot be caught in-process by Rust error scopes; users can always force software mode via `backend = "cpu"`.
- Switching from GPU to CPU mid-session recreates the `softbuffer` surface on the same window; if the OS window surface itself is completely invalid, `present()` still returns `Err(String)` to the caller without panicking.

## See Also
- [Debug Output Tabs (`DEBUG_OUTPUT.md`)](DEBUG_OUTPUT.md)
