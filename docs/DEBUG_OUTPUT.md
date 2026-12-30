# Debug Output Tab (`Debug: Output` / `pyro.debug_output.open()`)

When a game launches via `pyro.game.start(...)` (including `acm` / `adm` games), Pyro automatically opens or refreshes a read-only **`Debug Output`** tab in the editor window.

## What appears in the tab
- Lua `print(...)` (`[STDOUT]`), plugin/Lua errors (`[STDERR]`), and startup info (`[INFO]`).
- All diagnostic messages written to `pyro.log` (`log_diag`, including `pyro.game` adapter selection, surface capabilities, `present()` errors, `SurfaceError::Lost`/`Outdated`, and CPU fallback reasons).
- Rust panic messages (default panic hook preserved).

Because logs are mirrored to the in-app ring buffer (`MAX_CONSOLE_LINES = 2000`), this works even on **Windows GUI builds** (`windows_subsystem = "windows"`) where no process console is attached.

## Lifecycle & Manual Access
- **Auto-open:** triggered when `pyro.game.start(...)` opens a game window. The tab stays open with its contents preserved after the game window closes until manually closed.
- **Command Palette:** `Debug: Output` (`debug_output:open`).
- **Lua API:** `pyro.debug_output.open()` → `true`.
- **Copy/Scroll:** reuses Pyro's standard read-only editor buffer (supports scroll, mouse selection, and `Ctrl+C`).
- **Performance:** `latest_seq()` uses a lock-free `AtomicU64` fast path, returning immediately when no new log entry exists or when the tab is closed.
