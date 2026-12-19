# Clipboard (`pyro.clipboard`)

Plugins can read and write plain text on the system clipboard without manifest permissions. `pyro.clipboard` shares the same `AppClipboard` instance as the editor and terminal copy/paste actions (including native Wayland / X11 / OS clipboard ownership), so text written by a plugin stays available to the editor, terminal, and external applications.

## `pyro.clipboard.set_text(text)`

Writes a UTF-8 string (including `""`) to the system clipboard.

- `text` (`string`): Text to place on the clipboard.
- Returns `(ok, err)`: `true, nil` on success, or `false, err_string` if the clipboard backend is unavailable or fails. Does not throw.

## `pyro.clipboard.get_text()`

Reads plain text from the system clipboard.

- Returns `(text, err)`: `string, nil` on success, or `nil, err_string` when the clipboard is empty, unreadable, or has no available backend. Does not throw.

## Example

```lua
local ok, err = pyro.clipboard.set_text("copied from plugin")
if not ok then
  pyro.log("clipboard write failed: " .. tostring(err))
end

local text, gerr = pyro.clipboard.get_text()
if text then
  pyro.buffer.insert(text)
end
```
