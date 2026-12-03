# Built-in Plugins & Package Management

`pyro` ships with three first-party MoonScript plugins under `plugins/builtin/`, showcasing the Virtual TUI subsystem (`pyro.tui.*`), PTY terminals, SSH, and FTP/SFTP. Each uses a `pyro-plugin.moon` manifest for on-demand lazy loading so startup stays fast.

## 1. MDIR File & Folder Selector (`plugins/builtin/term_file_selector/`)

A DOS / Turbo Pascal-inspired file and folder picker rendered inside `pyro.tui` (`Ctrl+Shift+O` or **Tools → Open File TUI**):
- Browse directories, switch drives (Windows), and filter entries in real time by typing.
- Open files in tabs or add folders directly to your workspace.

## 2. SSH Terminal (`plugins/builtin/ssh_terminal/`)

![SSH terminal tab](/screenshots/ssh-terminal.png)

An interactive PuTTY-style SSH client and connection manager built on `pyro.ssh.*`, `pyro.term.*`, and `pyro.tui.*` (`Ctrl+Alt+T` or **Tools → SSH Terminals**):
- Save, edit, and clone (`Ctrl+K`) SSH destinations (`ssh_hosts.moon`, including masked passwords and key paths) in `pyro.fs.config_dir()`.
- Automatic `password:` prompt responder, PuTTY-style right-click paste, drag / double-click word / triple-click line auto-copy, `Shift+PageUp`/`PageDown`/`Home`/`End` scrollback, double-click tab rename, and `r`/`Enter` session reconnect.

## 3. FTP / SFTP Client (`plugins/builtin/ftp_sftp/`)

![Dual-pane FTP/SFTP client](/screenshots/sftp-tui.png)

A FileZilla-inspired dual-pane remote file transfer client using `pyro.sftp.*`, `pyro.term.*`, and `pyro.tui.*` (`Ctrl+Alt+F` or **Tools → FTP / SFTP...**):
- Site Manager (`ftp_hosts.moon`, with `Ctrl+N`/`E`/`K`/`D` new/edit/clone/delete) supporting both **SFTP** (persistent PTY session with password auto-auth) and **FTP** (pure-Rust TCP PASV).
- Dual-pane Local/Remote tab with `Tab` pane switch, `Enter` open dir / confirm upload-download on file, `u` upload, `d` download, `g` go to local/remote path, `o` open local file in editor, `m` mkdir, `f` rename, `Del` remove, `r`/`F5` refresh, and `PageUp`/`PageDown`/`Home`/`End`.

## Plugin Tiers & Package Commands

`pyro` discovers plugins across three tiers with priority `local > installed > builtin`:
- `plugins/local/` — local development or user-authored plugins
- `plugins/installed/` — packages installed via the Package Manager
- `plugins/builtin/` — bundled first-party plugins

Available Command Palette (`Ctrl+Shift+P`) package commands:
- `Package: Install` / `Package: Update` / `Package: Remove`
- `Package: Install from Local Archive` (`.tar.gz` / `.zip`)
- `Package: Refresh Index` / `Package: List` / `Package: Reload Plugins`

## Index Channels

Pyro ships with two compiled-in plugin index channels. Both are HTTPS-only and always signature-verified against a pinned Ed25519 key (`allow_unsigned: false`); unsigned or forged index revisions are rejected and the last verified cache is kept:

| Channel | Index | Pinned key |
| --- | --- | --- |
| `official` | `https://raw.githubusercontent.com/pyro-plugins/index/main/index.json` | compiled-in release key |
| `movablecode` | `https://raw.githubusercontent.com/movablecode/pyro-plugin-index/main/index.json` | `41414666…04a2` |

No `pyro_settings.moon` configuration is required to browse or install from either channel (for example `Package: Install` → `tetris`).

You can still add custom channels via `plugin_indexes` in `pyro_settings.moon`. Merge semantics:

- User-configured channels take precedence over the compiled-in defaults (first entry wins on package-name collisions), and unrelated user channels are always preserved.
- If you previously added the `movablecode` channel (or any channel with the same name or URL) by hand, the built-in entry is skipped — no duplicate fetches, and your entry (including its pubkey) wins. The same dedup applies to `official`.
- To point `movablecode` at a mirror or fork instead, define a channel named `movablecode` (or with the built-in URL) with your own `url`/`pubkey`; the built-in fallback is then not used.
