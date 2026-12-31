# Quickstart: Your First Plugin

Create a new file `plugins/hello_pyro.moon` (or `.lua`) next to the `pyro` executable.

## MoonScript Example

```moonscript
-- plugins/hello_pyro.moon

pyro.command "hello_pyro.greet", (->
  pyro.buffer.insert "-- Hello from pyro plugin!\n"
), "Hello Pyro: Insert Greeting"
```

## Lua Example

```lua
-- plugins/hello_pyro.lua

pyro.command("hello_pyro.greet", function()
  pyro.buffer.insert("-- Hello from pyro plugin!\n")
end, "Hello Pyro: Insert Greeting")
```

## Testing Your Plugin

1. Restart `pyro` (or reload plugins).
2. Press `Ctrl+Shift+P` to open the **Command Palette**.
3. Type `Hello Pyro` and press `Enter`.
4. `-- Hello from pyro plugin!` is inserted at the active cursor(s).

## Adding a Virtual TUI Window

You can open an interactive character-grid overlay using `pyro.tui`
(a **Popup TUI** — see [TUI Kinds](/plugins/tui-kinds) for the two kinds):

```moonscript
pyro.command "hello_pyro.popup", (->
  render = ->
    pyro.tui.clear 7, 1
    pyro.tui.box 1, 1, 44, 10, 15, 1
    pyro.tui.print 4, 4, "Press Esc or Q to close", 14, 1
  pyro.tui.open { kind: "popup", title: " Hello Pyro ", cols: 44, rows: 10 }, (ev) ->
    if ev.key == "Escape" or ev.text == "q"
      pyro.tui.close!
    else
      render!
  render!
), "Hello Pyro: Show TUI Box"
```

There is no `on_render` callback: the cell API paints a persistent grid, and
pyro redraws after every key press — so draw once after `open` and again at
the end of each `on_key`.
