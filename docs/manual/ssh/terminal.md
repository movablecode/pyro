# SSH Terminal — Connect, Search, Paste & Reconnect

The bundled **SSH Terminal** plugin is a PuTTY-style SSH client: a destination
manager, quick connect, and one terminal tab per connection. The destination
manager is a **Popup TUI**; each connection opens a normal terminal tab titled
`ssh: <name>`.

Open the manager with `Ctrl+Alt+T` or the command `ssh_terminal:open`
(**Tools → SSH Terminals**). Quick connect is also a command of its own:
`ssh_terminal:quick`.

## Destination manager (list)

| Key | Action |
| --- | --- |
| Up / Down, PageUp / PageDown, Home / End | Move the destination cursor |
| Enter | Connect in a new terminal tab |
| Ctrl+Q | Quick connect (address input) |
| Ctrl+N | New destination (opens the form) |
| Ctrl+E | Edit the selected destination |
| Ctrl+K | Clone the selected destination (name gets `" (Copy)"`) |
| Ctrl+D | Delete the selected destination (immediate, no prompt) |
| Ctrl+F | Toggle this site's saved forwards on/off (see [Port forwarding](#port-forwarding--l-and--r)) |
| Any text / Backspace | Filter the list as you type |
| Esc | Close the manager |

Typing filters case-insensitively over `name`, `user`, and `host:port`.
The right-hand panel shows the selected destination: name, host, port, user
(`(default)` when empty), the auth summary (`key <path> + ssh-agent +
password (interactive)`, minus the parts a destination does not use), and the
key file path or `(default)`.

Destinations live in `ssh_hosts.moon` inside `pyro.fs.config_dir()` and are
written back on every save/delete. The bottom status line shows that file path,
or the result of the last action (`Saved 'work-box' to ssh_hosts.moon`,
`Removed 'old-box'`). File shape:

```lua
-- pyro SSH Destinations
{
  { name: "Localhost SSH", host: "127.0.0.1", port: 22, user: "", identity_file: "", use_agent: true }
}
```

There is **no `password` field** (ssh-05): pyro never stores passwords. A
legacy file that still contains one is migrated on load — the secret is
scrubbed, the file is rewritten without it, and the status line reports how
many passwords were scrubbed. `identity_file` is passed to `ssh` as `-i`;
`use_agent: false` adds `-o IdentitiesOnly=yes` so only the key file is tried.

## Quick connect

`Ctrl+Q` switches the popup to the address input:

```
user@host
user@host:port
host              (login with your local username)
```

`Enter` dials it; `Esc` goes back to the list. A rejected target just sets the
status line to `Invalid target. Use user@host[:port]` — nothing is dialed.
Quick-connect entries are not saved to `ssh_hosts.moon`; use `Ctrl+N` for that.

## Destination form

`Ctrl+N` / `Ctrl+E` (and `Ctrl+K` for a pre-filled clone) open the form.

| Key | Action |
| --- | --- |
| Tab / Down | Next field |
| Up | Previous field |
| Any text / Backspace | Edit the current field |
| Enter | Save the destination |
| Esc | Discard without saving |

Fields: Profile Name, Host / IP, Port (default `22`), Username, Key File Path,
Ssh-Agent (`yes` by default; any `n`/`no`/`off` answer sets `use_agent:
false`). There is deliberately no password field. Host is required — `Enter`
without it shows `Host is required.`. An empty name defaults to the host.

## Connecting & authentication

`Enter` on a destination opens the tab and dials the system `ssh` with
`-tt`, `ConnectTimeout=10`, and `ServerAliveInterval=30` /
`ServerAliveCountMax=3` (so a dead peer is noticed within ~90 s — see
[Disconnect & reconnect](#disconnect-reconnect) — plus `-p` and `-i` when
they are set). A gray banner appears first:

```
[pyro] Connecting to example.com:22...
```

Authentication is handled by `ssh` itself: the key file (`-i`), then any
identity offered by the inherited `ssh-agent` (unless the destination sets
Ssh-Agent off). If the server falls back to password auth, `ssh` prints its
own prompt into the tab and you type the password live — the PTY never echoes
it and pyro never stores or re-sends it. If the process cannot even start,
the tab shows a red
`[pyro] Failed to start SSH: <error>` line instead.

Resizing the tab window forwards to the SSH session (pty resize), so full-screen
apps reflow like they would in any terminal.

## Host key checking (known_hosts)

Before **every** dial — the first connect and every reconnect — pyro probes the
server's host key and checks it against `<config dir>/known_hosts` (an
OpenSSH-format file pyro owns; it does not read `~/.ssh/known_hosts`). A
**trusted** key connects with no extra prompt. Anything else opens a Popup TUI
first, and the dial only continues if you clear it:

**First connection** (key unknown — a `[y/N]` question, Enter is No):

```
 SSH Host Key
First connection to example.com:22 - this key is new.

Host key for example.com is not in your known_hosts file.
  Type: ssh-ed25519   Fingerprint: SHA256:3N0t...
  Trust this key and connect? [y/N]

  [y] Trust and connect    [N] / [Esc] Cancel
```

`y` saves the key to `known_hosts` and connects; from then on the host is
silent. `N`/`Esc`/Enter cancels with `host key not accepted` — nothing was
dialed.

**Key changed or revoked** (red popup, refuses by default):

```
 !! HOST KEY MISMATCH !!
WARNING: host key MISMATCH - possible man-in-the-middle attack.
  known:    ssh-ed25519 SHA256:3N0t...
  received: ssh-ed25519 SHA256:Kp9w...
  If the server was NOT re-keyed, disconnect and check with its admin.
  Refusing to connect. Type YES to override this once:
 Type yes + Enter to connect ONCE | [Esc] refuse | typed: _
```

A revoked key (`@revoked` in the file) warns the same way with
`WARNING: host key REVOKED.` The default answer is **refuse**: `Esc` (or
Enter with anything else typed) cancels the connection. Typing the full word
`yes` + Enter — never a bare `y` — connects **once** and does **not** update
`known_hosts`, so the warning repeats next time. Use the override only when
you know why the key changed (reinstall, rekey), then accept the new key
deliberately by removing the stale line and reconnecting. `@cert-authority`
and `@revoked` markers, comma host lists, `[host]:port` entries, and `*`/`?`
wildcards in the file are honoured OpenSSH-style (one match accepts, revoked
beats everything); re-accepting a host replaces its previous entry for that
key type.

## Scrollback navigation

| Input | Action |
| --- | --- |
| Mouse wheel | Scroll through scrollback |
| Shift+PageUp / Shift+PageDown | Page up / down (one page = rows − 2) |
| Shift+Home | Jump to the oldest line |
| Shift+End | Back to the live prompt |

While scrolled up, the status bar shows `TERM | 100x30 | ssh: work-box | Scroll: -128`
and the scrollbar thumb marks the position. Typing any key returns to live and
clears any selection.

## Scrollback search

`Ctrl+Shift+F` opens a find bar over the terminal — it searches the whole
scrollback, not just the visible screen.

| Key | Action |
| --- | --- |
| Any text | Filter matches live and jump to the first one |
| Backspace | Edit the query |
| Enter / Ctrl+Shift+F | Next match (wraps around) |
| Shift+Enter | Previous match (wraps around) |
| Esc | Close the bar and clear the query |

Matching is case-insensitive plain-substring, non-overlapping, and wide-char
safe (a CJK match covers its second cell). The bar shows the live status:

```
Find: _   Type to find   [Enter] next   [Shift+Enter] prev   [Ctrl+Shift+F] next   [Esc] close
Find: err_   3/17   [Enter] next   [Shift+Enter] prev   [Esc] close
Find: zzz_   No results   [Enter] next   [Shift+Enter] prev   [Esc] close
```

All matches are highlighted translucent yellow, the current one stronger
orange, painted over the cell background but under the glyphs so colored
output stays readable. While the bar is open the keys go to search — never to
the remote shell. Example: `npm test` fails, `Ctrl+Shift+F`, type `error`,
`Enter` / `Enter` to walk the hits, `Shift+Enter` to step back, `Esc` when done.

## Copy & paste

Copy is automatic: releasing a mouse drag, double-click (word), or triple-click
(line) puts the selection on the clipboard; `Ctrl+Shift+C` copies as well.

Paste goes through one rule set (`PuTTY-style`):

| Input | Behaviour |
| --- | --- |
| Right-click | Paste clipboard |
| Ctrl+Shift+V | Paste clipboard |
| Single-line clip (even with a trailing newline) | Sent immediately |
| Multi-line clip | **Paste into Terminal** confirm modal first |

Embedded newlines act like Enter keypresses, so a multi-line clip is a command
script as far as the shell is concerned — that is why it must be confirmed:

```
Paste 4 lines (91 chars) into the terminal?

cd /var/log
ls -la
sudo tail -f syslog
rm old*.log

Embedded newlines run like Enter.   [Y / Enter] Paste   [N / Esc] Cancel
```

The preview shows up to 6 lines capped at 72 columns (tabs expand to 4 spaces,
control characters are dropped, over-long lines end in `…`, a `… N more lines`
tail counts what is hidden). `[Y]`/`Enter` sends the whole clip exactly once;
`[N]`/`Esc` drops it unsent.

Pastes are wrapped the way a real terminal sends them: CR/LF/CRLF collapse to
single CRs, and while the remote application has enabled bracketed paste
(DEC mode 2004 — vim, modern readline, most TUI apps) the burst is framed in
`ESC [ 200~ ... ESC [ 201~`, so pasting text with newlines cannot trigger
keybindings or run half a command.

## Disconnect & reconnect

Because of the keepalive flags above, a dropped network, a rebooted server, or
a killed session surfaces as a yellow banner inside the tab:

```
[pyro] SSH session closed (exited (exit status: 255)). Press [r] or [Enter] to reconnect.
```

When the close event carries no reason it reads `closed (eof)`. While
disconnected, `r`, `R`, or `Enter` dials the same destination again (the whole
host-key check + connect sequence re-runs); every other key is a no-op, so you
cannot mistype into a dead tab. Each press starts a fresh attempt — if the
server is still down you get the red `Failed to start SSH: ...` line and can
press `Enter` again later. Closing the tab closes the underlying SSH process.

## Multiple sessions, renaming, and closing

Every destination opens in its **own tab**, and the same host (even the same
user@host twice) can be open as many times as you like. The tab carries a
per-session counter, so two sessions to `build-01` read like `ssh build-01
#1` and `ssh build-01 #2`.

| Key | Behaviour |
| --- | --- |
| `F2` (inside an SSH tab) | Rename the tab: type the new name, `Enter` to apply (`pyro.term.set_title`), `Esc` to keep the old one. |
| `Ctrl+W` | Close the tab. If a live SSH session is still running, a confirm popup appears first. |

``` SSH Close Confirm
[pyro] Close "ssh build-01"? The session is still live.

The ssh process is killed when the tab closes.
   [y / Enter] Close   [N / Esc] Keep open
```

Answering `y`/`Enter` closes the tab and kills the underlying `ssh` process;
`N`/`Esc` (or any other key) leaves the session running. The confirm only
appears while a session is **live**: a disconnected/reconnect-banner tab
closes without being asked, and a buffer tab's dirty-file confirm behaves
exactly as before. Renaming does not touch the destination file — it is a
tab label only.

## Session log (F3)

Press `F3` inside an SSH tab to **log the session to a file**. Every byte the
remote sends is appended verbatim to a timestamped file under your config
directory, e.g. `~/.config/pyro/ssh-logs/ssh-20261211-185704-web-01.log`
(one file per tab; the label comes from the tab name, so renamed tabs log to
their own names).

```
[pyro] Session log ON -> /home/you/.config/pyro/ssh-logs/ssh-20261211-185704-web-01.log (F3 pauses)
```

The path is echoed into the tab on **every** toggle — turning the log on,
pausing it, resuming it. `F3` again pauses logging (the file is kept and the
pause notice still names it); `F3` once more resumes appending to the same
file. A header (`# session / target / started`) heads each file, and pause /
resume markers are written inside it, so gaps are visible when you read it
back. If the session drops while logging is on, the disconnect banner is
appended too. The log records raw terminal output, colours and escape
sequences included — it is a faithful record, not a cleaned transcript.

## Character set per session (UTF-8 / EUC-KR)

Every tab decodes incoming bytes as **UTF-8** by default. Legacy Korean hosts
that still answer in EUC-KR can be switched per tab, without touching any
other session:

```lua
pyro.term.set_encoding(id, "euc-kr")   -- this tab only
pyro.term.set_encoding(id, "utf-8")    -- back to the default
```

The name is case-insensitive and accepts `euc_kr` / `euckr` / `korean_euc`
aliases; an unsupported name raises, so a plugin can show it in the status
bar. The switch applies to bytes from that moment on — a half-received
character is dropped, never shown as mojibake. ANSI/escape control bytes stay
byte-level in either charset, and two-byte KS X 1001 pairs that straddle a
read boundary are reassembled. An invalid byte shows as U+FFFD (never two).
The log file (F3) always keeps the **raw bytes**, so a logged EUC-KR session
re-opens correctly in any EUC-KR-aware viewer.

## Port forwarding (-L and -R)

A saved site (or the connect options) can carry plain lists of local (`-L`)
and remote (`-R`) forwards:

```lua
local_forwards = {
  "8080:db.internal:3306",   -- local :8080  ->  db.internal:3306
  "[::1]:18080:metrics:9090", -- IPv6 bind needs brackets
}
remote_forwards = {
  "2080:api.internal:80",    -- server :2080 ->  api.internal:80 (ssh -R)
  "9000:0.0.0.0:3000",       -- bind all interfaces on the server
}
```

The grammars are OpenSSH's `-L [bind:]port:host:port` and
`-R [bind:]port:host:port`. Every spec of both lists is validated before
dialing — one broken spec refuses the whole connect with a status message, so
a session never comes up half-ported.

### Saved forwards with an on/off switch

The form's `Loc Fwds -L` / `Rem Fwds -R` fields take semicolon-separated
specs, and the site file can carry both lists plus a `forwards_off` set of
`"L 8080:db.internal:3306"`-style keys. **Ctrl+F** on a site opens the
forward manager: ↑/↓ moves, **Enter/Space** flips one forward, and the flip
saves immediately — a switched-off forward stays in the file and the next
connect simply stops carrying it (nothing is deleted). The list rows and the
details pane show the tally (`[fw 2 on, 1 off]`).

For quick connect, **Ctrl+P** / **Ctrl+R** turn on scanning the typed input
for `-L` / `-R` options, so
`bc@db:2222 -L 8080:localhost:80 -R 9000:0.0.0.0:3000`
dials with exactly those forwards (off by default — plain targets behave
exactly as before).

Forwards are listed per live session with `pyro.ssh.local_forwards(id)`
(each row carries `kind = "L" | "R"`) and can be started and stopped with
`pyro.ssh.start_local_forward` / `pyro.ssh.stop_local_forward` — either takes
a saved spec of either flag (same text under `-L` and `-R` resolves to the
`-L` entry). The listener belongs to the running `ssh`
process, so **stop takes effect at the session's next connect** — it marks
the forward inactive instead of killing the live process. Reconnecting the
tab applies the current on/off set.

## Cross-open with SFTP (Ctrl+E / F4)

The SSH Terminal and the FTP/SFTP client hand directories to each other
(ssh-10), so you can hop from a shell to the file pane at the same spot:

| From | Key | What happens |
| --- | --- | --- |
| SFTP Dual-Pane tab, **remote** pane active | `Ctrl+E` | Opens an SSH terminal tab, logged in with that site, `cd`'d into the remote pane's current folder. |
| SSH terminal tab | `F4` | Probes the live shell's current directory (a `pwd` round-trip through the raw stream — your prompt may flicker for a moment) and opens an SFTP Dual-Pane tab connected to the same site at that directory. |

Both directions ride the destination saved for the site, so the host key
check, authentication, and port settings are the ones you already trust for
that host. F4 answers come from a probe marker the plugin writes into the
shell, not from scrollback; if the probe cannot settle (a full-screen app
holding the terminal), the tab shows a notice and no SFTP tab is opened.

## Wide characters in the grid

CJK and Hangul ideographs, fullwidth forms, and the emoji/pictographic
blocks (flags, misc symbols, emoticons, transport, supplemental symbols)
occupy **two cells**: the glyph in the left cell, a continuation cell after
it. The terminal keeps the grid aligned with what is actually drawn:

- a wide character that would straddle the right margin wraps to the next
  row **whole** — it is never split in half or clipped;
- overwriting the second cell of a wide character blanks its left half
  first, so a stale half-glyph can never linger next to the new text
  (xterm's rule);
- combining marks and ZWJ sequences take one cell each, so the grid stays
  byte-for-byte addressable.

Scrollback search spans a wide character by its pair, so `Find:` matches CJK
and shows the match across both cells.
