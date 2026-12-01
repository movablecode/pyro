# Quickstart: Your First Plugin

Create a new file `plugins/hello_pyro.moon` (or `.lua`) next to the `pyro` executable.

## MoonScript Example

```moonscript
-- plugins/hello_pyro.moon

pyro.command "hello_pyro.greet", "Hello Pyro: Insert Greeting", ->
  pyro.buffer.insert "-- Hello from pyro plugin!\n"
```

## Lua Example

```lua
-- plugins/hello_pyro.lua

pyro.command("hello_pyro.greet", "Hello Pyro: Insert Greeting", function()
  pyro.buffer.insert("-- Hello from pyro plugin!\n")
end)
```

## Testing Your Plugin

1. Restart `pyro` (or reload plugins).
2. Press `Ctrl+Shift+P` to open the **Command Palette**.
3. Type `Hello Pyro` and press `Enter`.
4. `-- Hello from pyro plugin!` is inserted at the active cursor(s).

## Adding a Virtual TUI Window

You can open an interactive character-grid overlay using `pyro.tui`:

```moonscript
pyro.command "hello_pyro.popup", "Hello Pyro: Show TUI Box", ->
  pyro.tui.open
    title: " Hello Pyro "
    cols: 44
    rows: 10
    on_render: ->
      pyro.tui.clear 7, 1
      pyro.tui.box 1, 1, 44, 10, 15, 1
      pyro.tui.print 4, 4, "Press Esc or Q to close", 14, 1
    on_key: (ev) ->
      if ev.key == "Escape" or ev.char == "q"
        pyro.tui.close!
```
