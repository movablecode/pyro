# Audio Engine (`pyro.sound`)

`pyro.sound` is a lightweight, lazy-loaded audio engine for plugins built on `cpal` and a built-in PCM WAV decoder.

## Lazy Loading & Fail-Open Behavior

- **Zero startup cost:** At editor startup, `pyro.sound` only registers its Lua functions. No audio device is opened and no mixer thread is spawned.
- **On-demand initialization:** The single `cpal` output stream and mixer thread start lazily on the first `play`, `music`, or `ambient` call.
- **Fail-open:** If no audio output device is present or stream initialization fails (e.g. headless CI or containerized environments), `pyro.sound.play()` / `music()` / `ambient()` return `false` instead of throwing an error or panicking so plugins continue running smoothly.
- **Automatic cleanup:** When a plugin is deactivated (or its last Workarea TUI tab closes), all cached buffers and active voices owned by that plugin are released automatically.

## Channels

| Channel | Polyphony | Typical Use |
| :--- | :--- | :--- |
| `"music"` | 1 track | Background music (BGM) |
| `"ambient"` | 1 track | Looping environmental soundscape |
| `"sfx"` | 8 concurrent | Short sound effects |
| `"voice"` | 1 track | Voice lines / alerts |

## Supported WAV Format

- **Encoding:** Uncompressed PCM 16-bit signed integer (`mono` or `stereo`)
- **Sample rates:** `22050`, `44100`, or `48000` Hz
- Other formats or bit depths return an error (`false, err`).

## Path Sandboxing & Auto-Discovery

- Sound files passed to `pyro.sound.load(id, rel_path)` are resolved relative to the calling plugin's root directory and **sandboxed** to that directory (path traversal outside the plugin root is rejected).
- If an `id` is played without an explicit `load()` call, pyro automatically looks for `assets/sfx/<id>.wav` inside the plugin directory.

## API Reference

| Function | Signature | Description |
| :--- | :--- | :--- |
| `available` | `pyro.sound.available() -> bool` | Returns `true` if audio output is available on this build/system. |
| `load` | `pyro.sound.load(id, path) -> bool, err?` | Registers and decodes a WAV file relative to the plugin root. Returns `true` on success, or `false, err` on failure. |
| `unload` | `pyro.sound.unload(id) -> bool` | Removes a previously loaded sound buffer from the plugin's cache. Returns `true` if an entry was removed. |
| `play` | `pyro.sound.play(id, opts?) -> bool, err?` | Plays a sound effect. Defaults: `{ volume = 1.0, fade = 0.0, loop = false, channel = "sfx" }`. Returns `true` if started, `false` if unavailable (fail-open), or `false, err` on invalid arguments / decode error. |
| `music` | `pyro.sound.music(id, opts?) -> bool, err?` | Plays a single background music track on the `"music"` channel (replaces previous track). Defaults: `{ volume = 1.0, fade = 0.0, loop = true, channel = "music" }`. |
| `ambient` | `pyro.sound.ambient(id, opts?) -> bool, err?` | Plays a single ambient track on the `"ambient"` channel (replaces previous track). Defaults: `{ volume = 1.0, fade = 0.0, loop = true, channel = "ambient" }`. |
| `stop` | `pyro.sound.stop(which)` | Stops playback for a channel (`"sfx"`, `"music"`, `"ambient"`, `"voice"`) or a specific sound `id`. |
| `volume` | `pyro.sound.volume(which, v) -> bool, err?` | Sets the volume (`0.0..=1.0`) for a channel. Returns `false, err` if the channel name or value is invalid. |

### `opts` Table Fields

- `volume` (`number`, default `1.0`): Gain clamped to `0.0..=1.0`.
- `fade` (`number`, default `0.0`): Fade-in/out duration in seconds (`>= 0.0`).
- `loop` (`boolean`): Whether to loop playback (`false` for `play`, `true` for `music`/`ambient`).
- `channel` (`string`): Overrides the target channel (`"sfx"`, `"music"`, `"ambient"`, `"voice"`).

All Lua-side type validation errors are `pcall`-safe and never panic the host editor.

## Example

```lua
if pyro.sound.available() then
  local ok, err = pyro.sound.load("door_open", "assets/sfx/door_open.wav")
  if ok then
    pyro.sound.play("door_open", { volume = 0.8 })
  else
    print("sound load failed:", err)
  end

  pyro.sound.music("theme", { volume = 0.4, fade = 1.5, loop = true })
  pyro.sound.ambient("rain", { volume = 0.3, fade = 2.0 })

  -- Adjust channel volume
  pyro.sound.volume("music", 0.25)

  -- Stop a single sound or an entire channel
  pyro.sound.stop("door_open")
  pyro.sound.stop("music")
  pyro.sound.unload("door_open")
end
```
