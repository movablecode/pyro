# Built-in Plugins

`pyro` ships with three first-party MoonScript plugins in `plugins/`, showcasing the Virtual TUI subsystem (`pyro.tui.*`), PTY terminals, SSH, and SFTP.

## 1. MDIR File & Folder Selector (`term_file_selector.moon`)

A DOS / Turbo Pascal-inspired file and folder picker rendered inside `pyro.tui`:
- Browse directories, switch drives (Windows), and filter entries in real time by typing.
- Open files in tabs or add folders directly to your workspace.

## 2. SSH Terminal (`ssh_terminal.moon`)

An interactive SSH client and connection manager built on `pyro.ssh.*`, `pyro.term.*`, and `pyro.tui.*`:
- Save and manage SSH host profiles in `pyro.fs.config_dir()`.
- Open interactive remote shell sessions inside `pyro` terminal tabs with automatic PTY resize handling.

## 3. FTP / SFTP Client (`ftp_sftp.moon`)

A dual-pane / TUI-driven remote file transfer client using `pyro.sftp.*` and `pyro.tui.*`:
- Connect to SFTP servers, browse remote directories, upload (`put`), download (`get`), and delete remote files.
