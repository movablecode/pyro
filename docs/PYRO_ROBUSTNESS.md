# Pyro Robustness Principles (`PYRO_ROBUSTNESS.md`)

> **Core rule:** A hardcoded limit, a validation check, or an environment difference (DPI, driver, missing file, sandboxed OS, malformed data) must **never crash or freeze** the application.

This document defines the shared reliability standard across **Pyro core**, **ACM (`pyro-acm`)**, and **ADM (`pyro-adventure`)**. Hardware quirks, missing optional features, and imperfect data are normal operating conditions — treat them as **data**, not panics.

---

## The Six Principles

| # | Principle | Rule | Example |
|---|---|---|---|
| **1** | **Fail-open optional subsystems** | Any optional subsystem (GPU, audio, TUI/Debug Output, plugins, `pyro.log` tail) degrades gracefully instead of killing the process or game loop. | `wgpu` failure → `softbuffer` CPU fallback; `pyro.tui.open` failure → game keeps running. |
| **2** | **Capability negotiation (no hardcoded limits)** | Query the runtime/hardware for real limits instead of assuming constants like `2048`, `1280×720`, or a fixed OS path. | `Limits::downlevel_defaults().using_resolution(adapter.limits())`; probe OS log paths dynamically. |
| **3** | **Validate & clamp at one boundary** | Normalize external inputs (window size, file path, save data, `dt`, palette/color) once at the boundary via a pure, unit-tested helper. | `negotiate_surface_config(...) -> SurfaceNegotiation` called before every `Surface::configure`. |
| **4** | **Errors are data** | Return `Result`/`(nil, err)` and preserve structured failure reasons (`fallback_reason`, log level, source). Mirror diagnostics to `pyro.log` and [Debug Output](DEBUG_OUTPUT.md). | `GameBackendInfo.fallback_reason`; window title `cpu (GPU 실패)`. |
| **5** | **No runtime `unwrap` / `expect` / `panic!`** | On fallible paths in Rust use `?`/matching; in Lua avoid `assert`/`error` during live gameplay/rendering and guard callbacks with `pcall`. | Cold paths use `push_error_scope`; hot 60 Hz paths use `GpuErrorLatch` (`on_uncaptured_error` + `set_device_lost_callback`). |
| **6** | **Bounded loops & fixed-size buffers** | Every loop must have an explicit exit cap (step limit, max iterations, visited set). Every log/particle/entity store must cap memory. | Fixed-timestep `max_steps = 4`, ring buffers (`MAX_CONSOLE_LINES = 2000`, ACM `500` log lines), pool overflow policies (`drop_new` / `overwrite_oldest`). |

---

## Application in Pyro Core (`v0.9.14` / `v0.9.15`)

### v0.9.14 Incident (Why This Standard Exists)
On Windows 11 at 175% DPI, a `1280×960` logical game window produced a `2240×1680` physical surface. Requesting a `wgpu::Device` with `Limits::downlevel_defaults()` (`max_texture_dimension_2d = 2048`) caused `Surface::configure` to emit a validation error that **panicked** and killed the process.

### Where Pyro Enforces These Principles
- **GPU Fail-Open & Error Latch (`src/game/window.rs`):**
  - `GpuErrorLatch` (`AtomicBool` fast-path + non-panicking `Mutex<Option<String>>`) wired to `device.on_uncaptured_error(Box::new(...))` and `device.set_device_lost_callback(...)`.
  - Cold paths (`try_configure_surface`, `ensure_fb_texture`) wrap both `wgpu::ErrorFilter::Validation` and `wgpu::ErrorFilter::OutOfMemory` via `pop_scopes()`.
  - Any error returns `Err(reason)` → `GameWindow::present()` tears down GPU, records `fallback_reason`, updates title to `cpu (GPU 실패)`, logs via `crate::log_diag(...)`, and continues on `softbuffer`.
- **Zero Hardcoded Limits (`src/game/window.rs`):**
  - `negotiate_device_limits(adapter.limits())` uses `using_resolution(adapter.limits())`.
- **Single-Boundary Negotiation (`src/game/window.rs`):**
  - `negotiate_surface_config(req_w, req_h, adapter_max_dim, device_max_dim) -> SurfaceNegotiation` handles all init/resize/texture clamping.
  - Unit-tested for `2240×1680 @ 2048 → 2048×1536`, `7680×4320 @ 32768 → 7680×4320`, `device_max_dim = 0` fallback, and `0×0 → 1×1`.
- **Panic Hygiene Audit (`src/game`, `src/gpu_backend.rs`):**
  - Zero production `unwrap()` / `expect()` / `panic!` in `src/game/window.rs` and `src/gpu_backend.rs` (only compile-time embedded `src/game/hangul.rs:65` uses `expect`).
- **Fail-Open Instance IPC (`src/instance_ipc.rs`):**
  - Localhost TCP forwarding (`instances.tsv`) uses short connect/IO timeouts (`300 ms` / `500 ms`), prunes unreachable PIDs automatically, and falls back silently to launching a new instance on any error.
- **Filetype Dispatch (`src/lua_vm.rs`, `src/main.rs`):**
  - `on_filetype(ext, full_path)` activates lazy plugins before attempting UTF-8 text open so handled binary/image files never trigger spurious errors; unhandled extensions preserve existing behavior.
- **Remaining Risks:**
  - Third-party Vulkan/DX12/Metal ICD crashes/segfaults cannot be caught in-process by Rust error scopes; users can explicitly force `backend = "cpu"`.
  - If the OS window handle itself becomes invalid during fallback, `softbuffer` returns `Err(String)` without panicking.

---

## Companion Checklists in Plugins
- **ACM (`pyro-acm`):** See the *Robust Code Checklist & Audit* section in `MANUAL.md` (and `README.md`).
- **ADM (`pyro-adventure`):** See the *Robust Code Checklist & Audit* section in `MANUAL.md` (and `README.md`).

## See Also
- [Debug Output Tabs (`DEBUG_OUTPUT.md`)](DEBUG_OUTPUT.md)
