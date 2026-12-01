# Filesystem API (`pyro.fs`)

`pyro.fs` provides cross-platform filesystem utilities for plugins (used heavily by `term_file_selector.moon`, `ssh_terminal.moon`, and `ftp_sftp.moon`).

## Methods

- `pyro.fs.config_dir()` — Returns the directory for storing plugin configuration/profile files.
- `pyro.fs.cwd()` — Returns the current working directory.
- `pyro.fs.drives()` — Returns available drive letters/roots (useful on Windows).
- `pyro.fs.join(base, child)` — Joins path segments safely for the current OS.
- `pyro.fs.parent(path)` — Returns the parent directory path (or `nil` at root).
- `pyro.fs.list_dir(path)` — Lists directory contents. Returns `{ ok = true, path = "...", entries = { { name, is_dir, size }, ... } }` or `{ ok = false, ... }`.
- `pyro.fs.read_text(path)` — Reads a UTF-8 text file.
- `pyro.fs.write_text(path, content)` — Writes a UTF-8 text file.

## Example

```moonscript
res = pyro.fs.list_dir pyro.fs.cwd!
if res and res.ok
  for entry in *res.entries
    kind = if entry.is_dir then "[DIR]" else "[FILE]"
    -- process entry.name, entry.size
```
