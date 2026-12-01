# Keybindings (`pyro_keybindings.moon`)

Custom keybindings are defined in `pyro_keybindings.moon` (or legacy `pyro_keybindings.lua`) next to the `pyro` executable.

## Format

`pyro_keybindings.moon` evaluates to a MoonScript/Lua table mapping key chords to editor or plugin commands.

- Supports standard modifiers (`Ctrl`, `Alt`, `Shift`) and **2-key chords** (such as `Ctrl+K, Ctrl+B`).
- Can bind to built-in editor commands as well as custom commands registered by plugins via `pyro.command`.

::: tip Hot Reloading
Edit `pyro_keybindings.moon` directly in `pyro` and save with `Ctrl+S` to reload your bindings without restarting.
:::
