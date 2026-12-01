# Commands & Events (`pyro.command`)

## `pyro.command(id, title, callback)`

Registers a command in `pyro`'s Command Palette (`Ctrl+Shift+P`) and makes it bindable in `pyro_keybindings.moon`.

- `id` (`string`): Unique command identifier (e.g. `"my_plugin.do_thing"`).
- `title` (`string`): Human-readable label displayed in the Command Palette.
- `callback` (`function`): Function invoked when the command is executed.

```moonscript
pyro.command "notes.timestamp", "Notes: Insert Timestamp", ->
  ts = os.date "%Y-%m-%d %H:%M:%S"
  pyro.buffer.insert ts
```

## Internal Plugin Metadata

`pyro._current_plugin` and `pyro._pending_alerts` are used internally by the host VM during plugin loading and alert dispatch.
