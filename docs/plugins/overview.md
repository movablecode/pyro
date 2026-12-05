# Plugin Architecture Overview

`pyro` embeds **LuaJIT** with **MoonScript** and **LPeg** compiled in, allowing you to write plugins in either `.moon` or `.lua`.

## Discovery & Lazy Loading

- **Plugin tiers (`local > installed > builtin`):** `plugins/local/`, `plugins/installed/`, and `plugins/builtin/` alongside the `pyro` executable.
- **Supported extensions:** `.moon` (compiled to Lua via embedded MoonScript) and `.lua`.
- **Lazy manifests (`pyro-plugin.moon`):** Directory plugins can declare `commands`, `activation` triggers (`on_command`, `on_event`, `on_filetype`, `on_key`), `vm` (`"main"`, `"pnt"`, or `"both"`), and `on_deactivate` cleanup hooks so plugins compile only when first invoked.
- **Built-in defaults:** On first run, `pyro` populates `plugins/builtin/` with `term_file_selector`, `ssh_terminal`, `ftp_sftp`, and the `tui_chart_demo` example (see [tui-chart-demo](/plugins/tui-chart-demo)).

## API Namespaces

All editor capabilities are exposed under the global `pyro` table:

| Namespace | Purpose |
| :--- | :--- |
| `pyro.command` | Register commands for the Command Palette & keybindings |
| `pyro.buffer` | Read/write text, cursors, selections, bookmarks, line ops |
| `pyro.workspace` | Tabs, open files, workspace folders, project root |
| `pyro.view` | Sidebar, menu bar, line numbers, word wrap, zoom, syntax reload |
| `pyro.theme` | Query and switch UI themes (`.pyro-theme.moon`) & syntax color schemes (`.tmTheme`) |
| `pyro.fs` | Safe filesystem helpers (`config_dir`, `cwd`, `list_dir`, `read_text`, `write_text`) |
| `pyro.tui` | Virtual TUI subsystem (DOS/Turbo Pascal-style overlays & tool windows) — truecolor cells and the `pyro.tui.px.*` pixel layer ([what's new in 0.6](/plugins/whats-new-0.6)) |
| `pyro.term` | Integrated PTY terminal sessions |
| `pyro.ssh` / `pyro.sftp` | Async SSH and FTP/SFTP client sessions |
| `pyro.net` / `pyro.bus` | On-demand async PNT networking (`tokio`) and wildcard pub/sub event bus |
| `__FFI` | Built-in LuaJIT FFI for native C library interop |
