# Local Terminal — Profiles & Split Panes

pyro can host **local shell tabs** next to your files: a real PTY running
bash, zsh, PowerShell, or cmd, drawn in a terminal tab like the SSH ones. A
local terminal tab supports **split panes** (term-02): several shells side by
side in one tab, each with its own shell process.

There is no default keybinding to open one yet — register a command once in a
small plugin and bind it (or just use the Command Palette):

```moonscript
-- plugins/terminal.moon
pyro.command "terminal.local", (->
  pyro.term_profiles.open!          -- default profile
), "Terminal: New Local Shell"
pyro.command "terminal.zsh", (->
  pyro.term_profiles.open "zsh"     -- explicit profile
), "Terminal: New zsh Shell"
```

```moonscript
-- pyro_keybindings.moon
return
  "Ctrl+Alt+\\": "terminal.local"
```

`open()` without an argument uses the **default profile** (rules below). The
tab is titled `shell:<id>` (e.g. `shell:zsh`). Closing the tab closes every
shell it was running — panes included. When a shell exits by itself the tab
prints a gray `[pyro] shell exited.` line and stays open so you can read the
last output.

## Profiles (term-01)

Detection runs at launch and looks for fixed install locations first, then
`$PATH`. One row per shell; the first hit wins:

| id | Shell | Fixed locations (preference order) |
| --- | --- | --- |
| `bash` | Bash | `/bin/bash`, `/usr/local/bin/bash`, `/usr/bin/bash`, `C:\Program Files\Git\bin\bash.exe`, `C:\Program Files\Git\usr\bin\bash.exe` |
| `zsh` | Zsh | `/bin/zsh`, `/usr/bin/zsh`, `/usr/local/bin/zsh`, `/opt/homebrew/bin/zsh` |
| `pwsh` | PowerShell 7 | `/usr/bin/pwsh`, `/usr/local/bin/pwsh`, `/opt/homebrew/bin/pwsh`, `/snap/bin/pwsh`, `C:\Program Files\PowerShell\7\pwsh.exe` |
| `cmd` | Command Prompt | `%COMSPEC%` (Windows), else `C:\Windows\System32\cmd.exe` |

The **default profile** is picked as: your login shell (`$SHELL`, matched
exactly or by program name) → on Windows `pwsh`, then `cmd` → otherwise the
first detected profile (`bash` first). If nothing is detected, `open()`
returns `nil, "no such terminal profile: ..."`.

The Lua face (core API, no plugin needed):

| Call | Returns |
| --- | --- |
| `pyro.term_profiles.detect()` | array of `{ id, name, program, args }`, detection order |
| `pyro.term_profiles.default_profile()` | one profile table, or `nil` |
| `pyro.term_profiles.open([profile_id])` | `tab_id, conn_id` — or `nil, err` for an unknown id |

## Split panes (term-02)

| Key | Action |
| --- | --- |
| `Ctrl+Shift+D` | Split the focused pane **left/right** — the new pane starts its own shell, focused |
| `Ctrl+Shift+O` | Split the focused pane **top/bottom** |
| `Ctrl+Shift+W` | Close the focused pane; closing the **last** pane closes the tab |
| `Alt+Right` / `Alt+Left` | Focus the next / previous pane (visual order, wraps) |
| everything else | Goes to the focused pane's shell untouched — `Ctrl+D` included (EOF belongs to the shell) |

Notes:

- These chords belong to the **terminal tab**: `Ctrl+Shift+D` is
  `duplicate_line` in the editor and `Ctrl+Shift+O` opens the MDIR file
  selector there, but while a local terminal tab is focused they split panes
  instead. They only apply to tabs that support panes (local terminals do);
  elsewhere the keys behave as before.
- Panes are divided by a 1-cell gutter. Each split sizes the new pane as
  close to half as the grid allows; odd cells go to the first (left/top)
  pane. Closing a pane gives its space back to its neighbour.
- Every pane is a **separate shell in a separate working directory** —
  `cd` in one does not move the others. Each pane gets its own
  `LINES`/`COLUMNS` on resize.
- Scrollback, word-wise `Ctrl` navigation, and `Ctrl+Shift+C` /
  `Ctrl+Shift+V` copy/paste work in every pane exactly as described for SSH
  tabs ([Scrollback navigation](/manual/ssh/terminal#scrollback-navigation),
  [Copy & paste](/manual/ssh/terminal#copy-paste)).
- `F1` inside a local terminal tab lists these keys (context `workarea.term_profiles`).

## Cross-open

Local terminal tabs share the tab layer with SSH tabs — from the SFTP client,
`Ctrl+E` in the **remote** pane opens an SSH terminal (see
[Cross-open with SFTP](/manual/ssh/terminal#cross-open-with-sftp-ctrl-e-f4));
from an SSH tab, `F4` opens SFTP at the shell's current directory.
