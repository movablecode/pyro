# Plugin Architecture Overview

`pyro` embeds **LuaJIT** with **MoonScript** and **LPeg** compiled in, allowing you to write plugins in either `.moon` or `.lua`.

## Discovery & Loading

- **Plugin directory:** `plugins/` located alongside the `pyro` executable.
- **Supported extensions:** `.moon` (compiled to Lua via embedded MoonScript) and `.lua`.
- **Execution order:** All plugin files in `plugins/` are loaded on startup via `load_plugins_dir`.
- **Built-in defaults:** On first run, `pyro` writes `term_file_selector.moon`, `ssh_terminal.moon`, and `ftp_sftp.moon` into `plugins/` if they do not exist.

## API Namespaces

All editor capabilities are exposed under the global `pyro` table:

| Namespace | Purpose |
| :--- | :--- |
| `pyro.command` | Register commands for the Command Palette & keybindings |
| `pyro.buffer` | Read/write text, cursors, selections, bookmarks, line ops |
| `pyro.workspace` | Tabs, open files, workspace folders, project root |
| `pyro.view` | Sidebar, menu bar, line numbers, word wrap, zoom, syntax reload |
| `pyro.theme` | Query and switch UI themes & syntax color schemes |
| `pyro.fs` | Safe filesystem helpers (`config_dir`, `cwd`, `list_dir`, `read_text`, `write_text`) |
| `pyro.tui` | Virtual TUI subsystem (DOS/Turbo Pascal-style overlays & tool windows) |
| `pyro.term` | Integrated PTY terminal sessions |
| `pyro.ssh` / `pyro.sftp` | Async SSH and SFTP client sessions |
| `pyro.net` / `pyro.bus` | Raw networking and pub/sub event bus |
| `__FFI` | Built-in LuaJIT FFI for native C library interop |
