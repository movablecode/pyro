# Pyro Audio Engine (Opus + Streaming + Sync API)

Pyro supports low-size **Ogg Opus** audio alongside **PCM16 WAV** (8–96 kHz mono/stereo).
Quality is controlled solely by encoding presets, never hardcoded in the player — mono/stereo, 24 kHz/48 kHz, and high-bitrate Opus files all play through the same decoder.

## Default Channel Conventions

| Channel | Default Dir | Auto-discovery Order | Default Stream | Max Voices |
| --- | --- | --- | --- | ---: |
| `sfx` | `assets/sfx/` | `.wav`, `.opus`, `.ogg` | `false` (cached) | 8 |
| `music` | `assets/music/` | `.opus`, `.ogg`, `.wav` | `true` (1 s ring buffer) | 1 |
| `ambient` | `assets/ambient/` | `.opus`, `.ogg`, `.wav` | `true` (1 s ring buffer) | 1 |
| `voice` | `assets/voice/` | `.opus`, `.ogg`, `.wav` | `false` (LRU 16 MiB) | 1 |

## Lua API (`pyro.sound.*`)

All existing functions remain 100% backward compatible:
- `available() -> boolean`
- `load(id, rel_path [, opts]) -> ok, err` (`opts = { stream = bool }`)
- `unload(id) -> boolean`
- `play(id [, opts]) -> ok, err`
- `music(id [, opts]) -> ok, err` (defaults: `channel="music"`, `loop=true`, `stream=true`)
- `ambient(id [, opts]) -> ok, err` (defaults: `channel="ambient"`, `loop=true`, `stream=true`)
- `voice(id [, opts]) -> ok, err` (defaults: `channel="voice"`, `loop=false`, `stream=false`)
- `stop(channel_or_id) -> nil`
- `volume(channel, 0..1) -> ok, err`
- `duration(id_or_channel) -> number | nil` (seconds)
- `position(channel_or_id) -> number | nil` (seconds)
- `is_playing(channel_or_id) -> boolean`
- `duck(opts) -> ok, err` (`{ enabled = bool, gain = 0..1, attack = sec, release = sec, channels = { "music" } }`; **default: `enabled = false`**)
- `cache_stats() -> { used_bytes, limit_bytes, entries }`

### Playback Options (`opts`)

- `volume`: `0.0..=1.0`
- `fade`: fade-in duration (seconds)
- `loop`: boolean
- `loop_start`, `loop_end`: optional seamless loop bounds in seconds (Opus `pre_skip` handled automatically)
- `stream`: override streaming vs in-memory decoding
- `channel`: `"sfx" | "music" | "ambient" | "voice"`
- `on_end`: callback `function(ev)` invoked on the main loop with `{ id, channel, reason, error? }` where `reason` is `"ended" | "stopped" | "replaced" | "error"`

## Cargo Features

- `default = ["audio", "audio-opus"]`
- `audio`: enables `cpal` output + built-in PCM16 WAV decoder (8–96 kHz)
- `audio-opus`: enables pure-Rust `ogg` + `rusty-opus` (no C toolchain or CMake required)
- `--no-default-features`: keeps `pyro.sound.*` table fail-open (`false, nil`)

## Encoding Tool (`tools/encode_audio.py`)

Requires Python `soundfile` + `numpy`. Presets live in JSON config or CLI flags so bitrate/quality can be upgraded with zero code changes:

- Default `voice`: Opus 24 kHz mono, `compression_level=0.95` (~17 kbps)
- Default `music` / `ambient`: Opus 24 kHz mono, `compression_level=0.93` (~24 kbps)
- Default `sfx`: WAV PCM16 mono
