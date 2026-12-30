# Tab Interfaces — Pyro Tabs as General-Purpose Surfaces

Pyro editor tabs are **interface surfaces**, not only text buffers. Rather than introducing a new widget framework for every tool, every built-in and plugin interface reuses one of **three existing tab primitives**:

| Surface Kind | Backing Primitive | Best For | Examples |
| --- | --- | --- | --- |
| **1. Read-Only Log View** | `Buffer` (`read_only = true`, `dirty = false`, `title_override`) | Live append-only logs, diagnostics, inspection dumps | `Debug Output: <game title>`, `Debug: Output` |
| **2. Interactive Console / REPL** | `TerminalSession` (`Workspace::open_terminal_tab` + `write_bytes` + raw byte input) | Line-editing REPLs, ANSI-colored output, scrollback, SSH/local shells | `Console REPL` (`console:repl`, `pyro.console.open()`), `ssh_terminal`, local terminal |
| **3. Workarea TUI / Pixel Authoring Tool** | `TerminalSession` + `pyro.tui.open { kind = "workarea" }` + `pyro.term.px(id)` | Full-canvas interactive editors, inspectors, timelines, scene/sprite tools | Future `ADMEX` authoring tools, visual debuggers |

---

## Common Contracts

### Opening & Reusing Tabs
- **Single-instance tools** (`Console REPL`, per-game `Debug Output: <title>`) look up an existing tab before opening a new one and switch focus to it instead of spawning duplicates.
- **Multi-instance tools** (SSH sessions, local terminals, plugin workarea documents) allocate a new `term_id` per session.

### Lifecycle
1. **Open:**
   - Built-in Buffer tab: `ws.new_tab()` → set `title_override`, `read_only = true`, `dirty = false`.
   - Built-in Terminal REPL tab: `ws.open_terminal_tab(title, cols, rows)` → write banner/prompt → register session state keyed by `term_id`.
   - Plugin Workarea tab: `pyro.tui.open { kind = "workarea", title = ..., on_input = ..., on_resize = ..., on_close = ... }`.
2. **Input / Update:**
   - Buffer tabs are pulled/synced on frame ticks (e.g. `sync_live_debug_output_tab()` checks an `AtomicU64` sequence counter so idle frames are O(1)).
   - Terminal/REPL tabs receive raw UTF-8/ANSI byte streams via `emit_term_input_focused` / `paste_into_terminal`.
   - Workarea TUI plugins receive `on_input(id, bytes)`, `on_resize(id, cols, rows)`, and opt-in `on_mouse(id, ev, { hover = true })`.
3. **Close:**
   - Closing a Terminal/REPL tab calls `emit_term_close_tab(tid)` which removes REPL state (or calls plugin `on_close(tid)` and cleans up pane PTYs).
   - Closing a `Debug Output` tab does **not** stop log collection: the `ConsoleLog` ring buffer keeps recording, and re-opening the tab restores all lines since `start_seq`.

### Error Isolation & Security
- **Console REPL** executes **only user-typed lines** (never auto-executes strings from plugins or logs).
- Lua chunks run via `pcall`-equivalent `mlua::Function::call` inside the main VM; runtime/syntax errors print in bright red ANSI without crashing Pyro.
- `_G.print` capture during REPL evaluation always restores the original `print` before returning (even on error).
- Plugin callbacks (`on_input`, `on_resize`, `on_close`) log errors to stderr/console and never panic the host.

---

## Built-in Console REPL (`console:repl`)

Open via:
- Command Palette: **`Console: REPL`** (`"console:repl"`)
- Lua API: **`pyro.console.open()`**

Capabilities:
- **Line editor:** insert (UTF-8), Backspace, Delete, Left/Right, Home/End, Ctrl+A/E/U/L/C.
- **History:** Up/Down arrows, consecutive dedup, capped at 200 entries.
- **Meta commands:**
  - `:help` / `:h` — show help
  - `:clear` — clear scrollback
  - `:history` — print numbered history
  - `:cmd <id>` (or `:<id>`) — execute any Pyro palette/plugin command (e.g. `:cmd debug_output:open`)
- **Lua evaluation:** tries `return <line>` first (expression), falls back to statement chunk, echoes captured `print(...)` output inline, colors return values green and errors bright red.

---

## Extending with Plugin Interfaces (e.g. ADMEX)

Plugins attach their own authoring or diagnostic interface tabs using the existing Workarea TUI API — no core widget changes required:

```lua
local id = pyro.tui.open({
  kind = "workarea",
  title = "ADMEX Scene Inspector",
  on_input = function(tid, bytes)
    -- Handle keyboard / ANSI sequences (same contract as ssh_terminal.moon)
  end,
  on_resize = function(tid, cols, rows)
    -- Reflow layout / px overlay bounds
  end,
  on_close = function(tid)
    -- Release plugin-side session state
  end,
})

-- Optional: opt-in hover/px coordinates for canvas tools
pyro.term.on_mouse(id, function(ev)
  -- ev.kind: "move" | "leave" | "press" | "release" | "drag" | "wheel"
end, { hover = true })

-- Optional: render RGBA / WebP / PNG images on the px layer over the tab
-- pyro.term.px(id)
```

For read-only diagnostics or runtime logs from games/middleware (`acm`, `adm`), prefer delegating to the core `<Debug Output>` tab instead of spawning custom log tabs:

```lua
if pyro.debug_output then
  pyro.debug_output.open({ title = "Debug Output: My Game" })
  pyro.debug_output.log("info", "started")
end
```

---

## See Also
- [tui-kinds.md](plugins/tui-kinds.md) — Popup vs Workarea TUI capabilities
- [api/tui.md](plugins/api/tui.md) — `pyro.tui.*` and `pyro.term.*` API reference
- [local-terminal.md](manual/terminal/local-terminal.md) — Built-in local terminal surface
