# Debug Output Tabs (`Debug Output: <game title>` / `Debug: Output` / `pyro.debug_output.open()`)

When a game launches via `pyro.game.start(...)` (including `acm` / `adm` games), Pyro automatically opens a dedicated read-only **`Debug Output: <game title>`** tab in the editor window.

## Per-game behavior & ring buffer
- **Dedicated tab per game:** launching a new game title creates a new tab (`Debug Output: <title>`). Re-launching the same game title reuses its existing tab.
- **Per-tab `start_seq`:** each game tab records the log sequence number at launch and displays only entries emitted since that launch (including `wgpu` adapter/surface initialization logs).
- **Stays open after exit:** closing the game window does not close or clear its Debug Output tab.
- **Auto-tail:** when new log lines arrive, `sync_live_debug_output_tab()` marks `ensure_cursor_visible = true` so the viewport follows the newest line automatically like `tail -f`.
- **Closing a tab never drops logs:** `ConsoleLog` keeps collecting up to `MAX_CONSOLE_LINES = 2000` entries while no tabs are open. Reopening `Debug: Output` (`start_seq = 0`) displays all buffered logs collected in the meantime.
- **Windows GUI safe:** `log_diag` mirrors `pyro.log` and panic messages into `ConsoleLog` even under `#![windows_subsystem = "windows"]`.

## Manual Access
- **Command Palette:** `Debug: Output` (`debug_output:open`) — opens the full history tab (`start_seq = 0`).
- **Lua API:**
  - `pyro.debug_output.open(opts?)` → `true` (optional `{ title = "..." }`; defaults to `"Debug Output"`).
  - `pyro.debug_output.log(level, msg)` → `true` (`level`: `"info"` | `"warn"` | `"error"` | `"print"`; mirrored into `ConsoleLog` and immediately reflected in open Debug Output tabs).

## See Also
- [Pyro Robustness Principles (`PYRO_ROBUSTNESS.md`)](PYRO_ROBUSTNESS.md)
