# Terminal, SSH & SFTP APIs

`pyro` exposes integrated PTY terminal management as well as async SSH and SFTP clients.

## `pyro.term` (PTY Terminals)

- `pyro.term.create(opts)` — Creates a new terminal session/tab — the legacy entry point for a **Workarea TUI** (tab-filling, `on_input` / `on_resize` / `on_close`); an alias of `pyro.tui.open { kind = "workarea", ... }`, see [TUI Kinds](/plugins/tui-kinds).
- `pyro.term.write(id, data)` — Writes data/bytes to the terminal.
- `pyro.term.set_title(id, title)` — Updates the terminal tab title.
- `pyro.term.set_encoding(id, name)` — Sets the charset used to decode this tab's incoming bytes: `"utf-8"` (default) or `"euc-kr"` (KS X 1001; aliases `euc_kr`/`euckr`/`korean_euc`, case-insensitive). Applies to later writes; a half-received sequence is dropped; unknown names raise. Escape bytes are unaffected. See [SSH Terminal](/manual/ssh/terminal#character-set-per-session-utf-8-euc-kr).
- `pyro.term.list()` — Lists active terminal sessions (`{ id, title, cols, rows }`).
- `pyro.term.clear(id)` — Clears the terminal screen and resets the cursor to home (`ESC[2J ESC[H`); also drops the tab's pixel layer.
- `pyro.term.px(id)` — Returns the anti-aliased pixel-layer API (`fill_rect`, `polyline`, `round_rect`, `image`, ... — same functions as `pyro.tui.px`) bound to this Workarea TUI tab. See [Pixel Layer](/plugins/api/tui#pixel-layer) and the worked example [tui-chart-demo](/plugins/tui-chart-demo).
- `pyro.term.close(id)` — Closes a terminal session.

---

## `pyro.ssh` (SSH Client)

- `pyro.ssh.connect(opts)` — Starts an async SSH connection session.
  Accepts optional `local_forwards = { "8080:db:3306", "[::1]:18080:metrics:9090" }` and
  `remote_forwards = { "2080:api:80" }` — local/remote port forwards passed to
  `ssh -L` (grammar `[bind:]port:host:port`) and `ssh -R` (grammar
  `[bind:]port:host:port`). The two lists are validated before dialing; one
  invalid spec returns `(nil, err)` and dials nothing.
- `pyro.ssh.local_forwards(id)` — This session's forwards as
  `{ { kind = "L" | "R", spec = "8080:db:3306", active = true }, ... }`
  (`kind` added with `remote_forwards` support), or `(nil, err)`.
- `pyro.ssh.stop_local_forward(id, spec)` / `pyro.ssh.start_local_forward(id, spec)` —
  Marks a forward stopped/active for the session's **next** connect; returns
  `(ok, err)`. Takes a saved spec of either flag (a spec saved under both
  `-L` and `-R` resolves to the `-L` entry). The running `ssh` process keeps
  its current listener either way — see [Port forwarding](/manual/ssh/terminal#port-forwarding--l-and--r).
- `pyro.ssh.send(id, data)` — Sends input bytes to the remote shell.
- `pyro.ssh.resize(id, cols, rows)` — Notifies the remote PTY of terminal dimension changes.
- `pyro.ssh.list()` — Lists active SSH sessions.
- `pyro.ssh.close(id)` — Closes an SSH session.

---

## `pyro.sftp` (SFTP & FTP Client)

- `pyro.sftp.connect(opts)` — Connects to an SFTP or FTP server (`{ protocol = "sftp" | "ftp", host, port?, user?, password?, identity_file?, on_event? }`).
- `pyro.sftp.list_dir(id, path)` — Lists a remote directory (emits `dir_listed` with `{ name, is_dir, size, perms }` entries).
- `pyro.sftp.get(id, remote_path, local_path)` — Downloads a remote file.
- `pyro.sftp.put(id, local_path, remote_path)` — Uploads a local file.
- `pyro.sftp.mkdir(id, path)` — Creates a remote directory.
- `pyro.sftp.rename(id, old_path, new_path)` — Renames/moves a remote path.
- `pyro.sftp.remove(id, path, is_dir?)` — Removes a remote file or directory.
- `pyro.sftp.list()` — Lists active SFTP sessions.
- `pyro.sftp.close(id)` — Closes an SFTP session.
