# Commands & Events (`pyro.command`)

## `pyro.command(name, fn, desc)`

Registers a command in `pyro`'s Command Palette (`Ctrl+Shift+P`) and makes it bindable in `pyro_keybindings.moon`.

- `name` (`string`): Unique command identifier (e.g. `"my_plugin.do_thing"`).
- `fn` (`function`): Function invoked when the command is executed.
- `desc` (`string?`): Optional human-readable label displayed in the Command Palette (defaults to `""`).

Passing invalid argument types (non-string `name`, non-function `fn`, or non-string/non-nil `desc`) raises a Lua runtime error.

```moonscript
pyro.command "notes.timestamp", (->
  ts = os.date "%Y-%m-%d %H:%M:%S"
  pyro.buffer.insert ts
), "Notes: Insert Timestamp"
```

## Internal Plugin Metadata

`pyro._current_plugin` and `pyro._pending_alerts` are used internally by the host VM during plugin loading and alert dispatch. Command metadata entries in `pyro._command_meta` also record `plugin_id` (or legacy `plugin`) so the Command Palette and `Package: Open Plugin...` can group commands by owning plugin.
