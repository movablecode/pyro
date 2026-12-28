# TUI Kinds: Popup TUI vs Workarea TUI

`pyro` draws plugin interfaces in two distinct kinds of TUI. They share one entry
point — `pyro.tui.open(opts)` — and the `kind` option selects which one you get:

```lua
pyro.tui.open({ kind = "popup",    ... })  -- fixed grid, own OS window / overlay
pyro.tui.open({ kind = "workarea", ... })  -- fills a tab, follows it via on_resize
pyro.tui.open({ ... })                     -- no kind = Popup TUI (pre-m2-07 calls)
```

The two spellings are case- and whitespace-insensitive. **Anything else is a Lua
error** (`unknown TUI kind ...`) — a typo like `kind = "work_area"` fails loudly
instead of silently opening a popup. `pyro.term.create` (the original
Workarea entry point) is kept and is an alias for the `kind = "workarea"` path.

## At a glance

| | **Popup TUI** | **Workarea TUI** |
| :--- | :--- | :--- |
| Shape | Fixed `cols` x `rows` grid | Variable — fills a tab's content area |
| Where | Own OS window (`window: true`) or centered overlay on the main window (default) | A tab, like the SSH terminal tabs |
| Drawing | Cell API: `pyro.tui.clear` / `print` / `fill` / `box` / `hline` / `vline` | ANSI bytes: `pyro.term.write(id, text)`, `pyro.term.clear(id)` |
| Pixel layer (charts, images) | `pyro.tui.px.*` | `pyro.term.px(id).*` (same calls) — see [Pixel Layer](/plugins/api/tui#pixel-layer) |
| Input | `on_key(ev)` with decoded keys (`{ key, text, ctrl, shift, alt }`) | `on_input(id, bytes)` — raw terminal input bytes |
| Mouse (0.7) | opt-in `on_mouse(ev)` option | opt-in `pyro.term.on_mouse(id, fn)` |
| Resize | None — the grid never changes size | `on_resize(id, cols, rows)` on every content-area change |
| Returns | `nil` | The new tab id (number) |
| Typical use | Pickers, dialogs, small tools, games (Tetris) | Long-lived full-tab views: SFTP transfer tab, SSH terminal |

## Popup TUI

A **Popup TUI** is a fixed-size character grid painted with the `pyro.tui.*` cell
API. Use it when the interface has a known shape: a site manager, a file picker,
a little game. Despite the name it is **not modal** — the editor keeps running
behind it; the popup simply owns the keyboard while it is active.

**Sizing.** `cols` defaults to `88` and is clamped to `20..200`; `rows` defaults
to `26` and is clamped to `10..80`. With `window: true` the grid gets its **own
OS window** (sized from `cols` x `rows`, always opened centered over the main
window, never position-remembered — so it always lands on the monitor you are
working on). The default `window: false` paints the same grid as a centered
overlay on the main window instead.

**Keys.** The `on_key(ev)` callback (second positional argument, or the
`on_key` option) receives a table `{ key, text, ctrl, shift, alt }`. Named keys
arrive as `ev.key` strings (`"Escape"`, `"Enter"`, `"Up"`, `"Down"`, `"Left"`,
`"Right"`, `"Backspace"`, `"Tab"`, `"Space"`, `"PageUp"`, `"PageDown"`,
`"Home"`, `"End"`); typed characters arrive as `ev.key == "Char"` with the
character in `ev.text` (with `ev.ctrl` / `ev.alt` set for chorded presses).

**Rendering.** There is no render callback. Your `pyro.tui.print` / `fill` /
`box` calls paint a persistent grid, and pyro redraws the window automatically
after every key press and after every `pyro.tui.set_interval` tick — so the
pattern is: draw once after `pyro.tui.open`, then redraw at the end of each
`on_key`.

**Timers & lifetime.** `pyro.tui.set_interval(ms, cb)` is *TUI-scoped*: the
timer is released when the popup closes, and every `pyro.tui.open` clears
leftover TUI-scoped timers first. Only one Popup TUI exists at a time — a new
`pyro.tui.open` replaces the old one. `pyro.tui.close()` closes it, and
`pyro.tui.size()` returns its current `{ cols, rows }`.

**F1 help.** Pass `context = "popup.my_thing"` to register the popup's keys in
the keybinding audit table; F1 then shows exactly those rows while it is open.

Minimal example (a counter):

```moonscript
n = 0
render = ->
  pyro.tui.clear 7, 1
  pyro.tui.box 1, 1, 40, 8, 11, 1
  pyro.tui.print 4, 3, "n = #{n}   press + / - , Esc quits", 14, 1

on_key = (ev) ->
  if ev.key == "Escape"
    pyro.tui.close!
    return
  if ev.text == "+"
    n += 1
  elseif ev.text == "-"
    n -= 1
  render!

pyro.tui.open { kind: "popup", title: " counter ", cols: 40, rows: 8 }, on_key
render!
```

## Workarea TUI

A **Workarea TUI** fills a tab's content area, like the built-in SSH terminal
tabs, and follows the tab's real size through `on_resize(cols, rows)`. Use it
for long-lived, resizable views — the SFTP transfer tab is one.

It is a real terminal tab: you draw by writing bytes (text plus ANSI escape
codes) with `pyro.term.write(id, text)`, and `pyro.term.clear(id)` resets it.
`pyro.tui.print` and friends do **not** draw into it — they paint the Popup
TUI's grid. `pyro.tui.open({ kind = "workarea", ... })` returns the tab id;
keep it to write to the tab.

**Options** (identical table behind `pyro.term.create`, the legacy alias —
which rejects a `kind` other than `"workarea"`):

- `title` — tab title (default `"Terminal"`).
- `cols` / `rows` — the *initial* size (defaults `80` x `24`, minimums `10` x `4`).
  The tab is immediately resized to fit the window, so treat these as a seed:
  the truth arrives via `on_resize`.
- `on_input(id, bytes)` — raw input bytes typed while the tab is focused,
  including escape sequences and bracketed paste. Parse them yourself (this is
  what makes a real terminal work); filter and act, or forward to `pyro.ssh.send`.
- `on_resize(id, cols, rows)` — fires whenever the active tab's content area
  changes (window resize, sidebar toggle...). `cols` bottoms out at 10,
  `rows` at 2.
- `on_close(id)` — fires when the tab is closed from the app side (user closes
  the tab). Closing with `pyro.term.close(id)` detaches your callbacks first
  and does **not** call `on_close` — release your resources before closing it.
- `context` — F1 help context id (e.g. `"workarea.ssh_terminal"`).

**Focus & timers.** Keys reach `on_input` only while that tab is the active
tab. For periodic redraws use the app-scoped `pyro.timer.every(ms, cb)` /
`pyro.timer.after(ms, cb)` / `pyro.timer.cancel(id)` — they fire regardless of
Popup TUI state, unlike `pyro.tui.set_interval`.

Minimal example (an echo tab that reports its size):

```moonscript
tab = pyro.tui.open
  kind: "workarea"
  title: "echo"
  on_input: (id, bytes) ->
    pyro.term.write id, bytes            -- echo raw input back
  on_resize: (id, cols, rows) ->
    pyro.term.write id, "\x1b[2Jcontent area: #{cols} x #{rows}\r\n"
  on_close: (id) ->
    print "echo tab #{id} closed by the app"

pyro.term.write tab, "type to echo\r\n"  -- the id is returned by the open call
```

## Mouse input

Both kinds can opt in to mouse events (new in 0.7): a Popup TUI with the
`on_mouse = fn` option of `pyro.tui.open`, a Workarea TUI with
`pyro.term.on_mouse(id, fn[, { hover = true }])`. The callback gets one table
`{ type = "press"|"release"|"drag"|"wheel"|"move"|"leave", col, row, button, px_x, px_y, dx, dy, shift, ctrl, alt }`
with 1-based cell coordinates of that TUI's grid (`"move"`/`"leave"` are opt-in
on Workarea TUIs via `{ hover = true }`; feature-test `pyro.term.has_hover`). TUIs
without a subscriber are untouched. Full reference and examples:
[Mouse Input](/plugins/api/tui#mouse-input).

## Choosing a kind

- Fixed-size tool you open, use, and dismiss → **Popup TUI**.
- A view that should sit in a tab, resize with the window, and survive across
  tab switches → **Workarea TUI**.
- Already have `pyro.tui.open` calls without `kind`? They keep working as
  Popup TUIs — but passing `kind: "popup"` / `kind: "workarea"` explicitly
  (as all bundled plugins do) states the intent in the code.

Both kinds render text through the 0.6 glyph cache and accept truecolor
(`"#rrggbb"`) colors; both have a pixel layer (`pyro.tui.px.*` for a Popup TUI,
`pyro.term.px(id)` for a Workarea TUI) clipped to the TUI's grid. See
[What's new in 0.6](/plugins/whats-new-0.6) and the worked example
[tui-chart-demo](/plugins/tui-chart-demo) (a Workarea TUI with a cell table and
a pixel chart).

See also: [Virtual TUI API (`pyro.tui`)](/plugins/api/tui) and
[Terminal, SSH & SFTP (`pyro.term`)](/plugins/api/term-ssh-sftp).
