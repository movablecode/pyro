# FTP / SFTP Client — Setup & Sites

The bundled **FTP / SFTP** plugin is a FileZilla-style dual-pane transfer client.
The Site Manager is a **Popup TUI**; the dual-pane transfer tab is a
**Workarea TUI**. All key tables below are mirrors — the authoritative, always
regenerated version lives in [Keybindings by Context](/manual/keybindings)
(contexts `popup.ftp_sftp.*` and `workarea.ftp_sftp.*`).

Open it with `Ctrl+Alt+F` or the command `ftp_sftp:open`
(**Tools → FTP / SFTP...**).

## Site Manager (list)

| Key | Action |
| --- | --- |
| Up / Down, PageUp / PageDown, Home / End | Move the site cursor |
| Enter | Connect to the selected site |
| Ctrl+N | New site (opens the form) |
| Ctrl+E | Edit the selected site |
| Ctrl+K | Duplicate the selected site (clash-free `name (2)` clones) |
| Ctrl+D | Delete the selected site |
| Ctrl+O | Quick connect (address bar) |
| Any text / Backspace | Filter the site list as you type |
| Esc | Close the site manager |

Sites live in `ftp_hosts.moon` inside `pyro.fs.config_dir()` and are saved
immediately on every edit. Each site stores name, protocol (`sftp` or `ftp`),
host, port, user, password or key path, and a starting folder.

**Remembered folder:** once a saved site has listed a directory, that folder is
persisted with the site (`last_dir`) and re-opened on the next connect. If the
folder was deleted on the server, the connect falls back to the server default
*once* and self-heals to the folder you actually browse into.

## Quick connect

`Ctrl+O` opens the address bar, which accepts:

```
[proto://][user@]host[:port][/dir]
```

Examples:

```
example.com                    → sftp://example.com:22
bob@example.com:2222           → sftp, user bob, port 2222
ftp://files.example.org/pub    → FTP, land in /pub
sftp://bob@[2001:db8::1]:2222/deploy   → IPv6 host with folder
```

If the host (and user, when given) matches a saved site, that site is reused —
the typed path just overrides its starting folder. Quick-connect entries are
ephemeral: they never write to `ftp_hosts.moon` and persist no folder.
Malformed addresses are refused with a `Quick connect: …` status naming the
problem (e.g. `unknown protocol 'scp' (use sftp or ftp)`, `no whitespace
allowed`); nothing is saved or dialed.

## Site form

`Ctrl+N` / `Ctrl+E` opens the edit form.

| Key | Action |
| --- | --- |
| Tab / Down | Next field |
| Up | Previous field |
| Any text / Backspace | Edit the current field |
| Enter | Save the site (host is required) |
| Esc | Discard without saving |

## Keepalive & auto-reconnect

Once a transfer tab is connected:

- Every **45 s of idle time** the client silently re-lists the current
  directory. This keeps the control channel busy so idle-timeout servers do not
  drop it. It never runs during a transfer or directory scan, and it never
  moves your cursor or selection.
- If the connection drops anyway, the status line shows
  `Reconnecting (1/3)...` then retries with exponential backoff (1 s base,
  ×2 per attempt, capped at 30 s). A successful attempt clears the banner and
  resumes queued transfers.
- After 3 failed attempts it stops and reports giving up; `R` / `F5` retries
  manually. No automatic retry happens after you close the tab yourself or
  when the very first connect never succeeded.

## Next

- [Panes, selection & file operations](/manual/sftp/panes)
- [Transfers, queue & log](/manual/sftp/transfers)
