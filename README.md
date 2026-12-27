<p align="center">
  <img src="assets/logo.png" alt="pyro logo" width="128" />
</p>

<h1 align="center">pyro</h1>

<p align="center">
  <strong>the EDITOR for kode entertainer</strong>
</p>

<p align="center">
  A lightweight, fast, hackable text editor written in Rust with first-class LuaJIT &amp; MoonScript scripting.
</p>

<p align="center">
  <a href="https://movablecode.github.io/pyro/">Website / Docs</a> ·
  <a href="https://github.com/movablecode/pyro/releases/latest">Download</a> ·
  <a href="docs/manual/shortcuts.md">Shortcuts</a> (<a href="https://movablecode.github.io/pyro/manual/shortcuts">Online</a>) ·
  <a href="CHANGELOG.md">Changelog</a>
</p>

<p align="center">
  <a href="https://github.com/movablecode/pyro/releases/latest"><img src="https://img.shields.io/github/v/release/movablecode/pyro?label=release" alt="Latest Release" /></a>
  <a href="https://github.com/movablecode/pyro/actions/workflows/release.yml"><img src="https://img.shields.io/github/actions/workflow/status/movablecode/pyro/release.yml?label=CI" alt="CI Status" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-blue.svg" alt="License: Apache-2.0" /></a>
  <a href="https://movablecode.github.io/pyro/"><img src="https://img.shields.io/badge/docs-movablecode.github.io%2Fpyro-brightgreen.svg" alt="Docs" /></a>
  <img src="https://img.shields.io/badge/rust-2021-orange.svg" alt="Rust 2021" />
  <img src="https://img.shields.io/badge/platform-Windows%20%7C%20Linux%20%7C%20macOS-lightgrey.svg" alt="Platform: Windows | Linux | macOS" />
</p>

<p align="center">
  <img src="assets/screenshots/edit-complex-code.png" alt="pyro screenshot" width="840" />
</p>

---

## Screenshots

| | |
| :---: | :---: |
| <img src="assets/screenshots/edit-complex-code.png" alt="Editing code with syntax highlighting and sidebar" width="400" /><br/><sub>Code Editing &amp; Sidebar</sub> | <img src="assets/screenshots/multi-cursor.gif" alt="Multi-cursor editing in action" width="400" /><br/><sub>Multi-Cursor Editing</sub> |
| <img src="assets/screenshots/ssh-terminal.png" alt="SSH terminal tab and destination manager" width="400" /><br/><sub>SSH Terminal Tabs</sub> | <img src="assets/screenshots/sftp-tui.png" alt="Dual-pane FTP/SFTP client TUI" width="400" /><br/><sub>FileZilla-Style FTP/SFTP TUI</sub> |
| <img src="assets/screenshots/themes.gif" alt="UI themes and tmTheme color schemes" width="400" /><br/><sub>UI Themes &amp; Color Schemes</sub> | <img src="assets/screenshots/plugins-palette.png" alt="Command Palette and plugin management" width="400" /><br/><sub>Command Palette &amp; Plugins</sub> |
| <img src="assets/screenshots/auto-update.gif" alt="In-app auto-updater flow" width="400" /><br/><sub>In-App Auto-Updater</sub> | |

<sub>Capture scenarios: <a href="assets/screenshots/SHOTLIST.md">assets/screenshots/SHOTLIST.md</a></sub>

---

## Highlights

- **Ultra-Lightweight Hybrid Rendering:** Built on `winit` + `softbuffer` + `cosmic-text` CPU 2D blitting and `ropey` ropes—designed for instant startup, low memory footprint, and crisp text without Electron or heavy GPU overhead. Since 0.6 the TUI pixel layer is rasterized on the CPU by `tiny-skia` (anti-aliased shapes, alpha, PNG) on top of a glyph-cache text path—still no GPU required.
- **Fast on Large Files:** `O(log N)` binary-search viewport culling and hit-testing, `edit_version`-based layout caching, incremental line-state `syntect` highlighting (`IncrementalHighlightCache`), and a zero-span fast path for plain-text files.
- **Sublime Text-Inspired Editing:**
  - **Multi-Cursor & Multi-Selection:** `Ctrl+D`, `Ctrl+K Ctrl+D`, `Alt+F3`, `Ctrl+Shift+L` (split into lines), `Alt+Shift+Up/Down`, `Ctrl+Click`, and simultaneous typing/deletion/navigation with atomic Undo.
  - **Quick Navigation & Search:** `Ctrl+P` (Goto Anything fuzzy file picker), `Ctrl+Shift+P` (Command Palette), `Ctrl+R` (Goto Symbol), `Ctrl+G` (Go to Line), `Ctrl+F` / `Ctrl+H` (Find / Replace), `Ctrl+Shift+F` (Find in Files across the workspace), `Alt+Left/Right` (jump history), and gutter bookmarks (`Ctrl+F2` / `F2`).
  - **Rich Ergonomics:** Auto-pairing & selection surround, `Ctrl+K` 2-key chords, progressive expand selection (`Ctrl+Shift+Space`), indent block selection (`Ctrl+Shift+J`), word wrap toggle (`Alt+Z`) with horizontal scrolling, indent guides, save confirmation on closing unsaved tabs, and CRLF-safe editing.
- **Themes & Color Schemes:** Supports `.tmTheme` syntax color schemes and `.pyro-theme.moon` UI themes across built-in, installed, and local tiers, switchable via settings, the Command Palette, or `pyro.theme.*`.
- **Built-in Terminal, SSH & FileZilla-Style FTP/SFTP:** Integrated PTY terminal tabs, a PuTTY-style SSH connection manager (`Ctrl+Alt+T`), a dual-pane FileZilla-inspired FTP/SFTP client (`Ctrl+Alt+F`), and an MDIR-style file/folder selector (`Ctrl+Shift+O`).
- **Virtual TUI Subsystem:** Build DOS / Turbo Pascal-inspired terminal overlays or independent OS tool windows directly from MoonScript/Lua via `pyro.tui.*`.
- **TUI Graphics Engine (new in 0.6):** The TUI renderer now handles quote boards and charts in immediate mode — **truecolor cells** (`"#rrggbb"` / `pyro.tui.rgb`, palette 0-15 stays themeable), **glyph-cache text rendering** (every glyph rasterized once, ~4x faster warm repaints, CJK-safe), and a **pixel layer** (`pyro.tui.px.*` for Popup TUIs, `pyro.term.px(id)` for Workarea TUIs) rasterized with [tiny-skia](https://github.com/linebender/tiny-skia): anti-aliased lines/polylines/polygons, rounded rects, alpha and sandboxed PNG images. The bundled `tui-chart-demo` plugin is the worked example. See [What's new in 0.6](docs/plugins/whats-new-0.6.md) and the [TUI API](docs/plugins/api/tui.md).
- **LuaJIT (FFI) + MoonScript Plugins & Lazy Loading:** Configure settings (`pyro_settings.moon`), key bindings (`pyro_keybindings.moon`), and plugins (`plugins/builtin`, `plugins/installed`, `plugins/local`) with `pyro-plugin.moon` manifests for on-demand lazy loading (`on_command`, `on_event`, `on_filetype`, `on_key`), package management (`Package: Install / Update / Remove / Refresh Index / Install from Local Archive`), and built-in `__FFI`.
- **PNT Network Thread & Pub/Sub Bus:** Dedicated on-demand async network thread (`tokio` + isolated LuaJIT VM) for non-blocking TCP/TLS networking (`pyro.net.*`) and wildcard pub/sub messaging (`pyro.bus.*`) between plugins and the editor UI.
- **In-App Auto-Updater:** Checks GitHub Releases on startup or manually (`About -> Check for Updates...`) with in-app download progress and self-relaunch.

---

## Download

Pre-built binaries for **Windows (`x86_64`)**, **Linux (`x86_64`)**, and **macOS (`arm64` / `x86_64`)** are available on the [GitHub Releases](https://github.com/movablecode/pyro/releases/latest) page.

---

## Build & Run

### Prerequisites
- [Rust toolchain](https://www.rust-lang.org/tools/install) (`cargo`, edition 2021)
- A C compiler toolchain (MSVC on Windows, `gcc`/`clang` on Linux, Xcode CLT on macOS) for the vendored `LuaJIT` and `lpeg` build
- **Linux audio development headers** (for the default `audio` Cargo feature):
  - Debian / Ubuntu: `sudo apt install libasound2-dev`
  - Fedora / RHEL / CentOS: `sudo dnf install alsa-lib-devel` (or `yum install -y alsa-lib-devel` on manylinux2014)
  - Arch Linux: `sudo pacman -S alsa-lib`

### Compile from Source
```bash
git clone https://github.com/movablecode/pyro.git
cd pyro
cargo build --release
```

### Audio Feature (`audio`)
- Enabled by default via the `audio` Cargo feature (`cpal` + built-in PCM 16-bit WAV decoder for mono/stereo at 22050/44100/48000 Hz).
- **Lazy & fail-open:** the output stream and mixer thread start only on the first `pyro.sound.play()` call; if no audio device is available or initialization fails, calls return `false` without panicking.
- To build without audio support (and skip the `libasound2-dev` dependency on Linux):
  ```bash
  cargo build --release --no-default-features
  ```

### Run
- **Linux / macOS:**
  ```bash
  ./target/release/pyro [path]
  ```
- **Windows:**
  ```powershell
  .\target\release\pyro.exe [path]
  ```

*(Pass an optional file or directory path to open it directly on startup.)*

---

## Sponsors

<p align="center">
  <a href="https://www.billycrew.com/" target="_blank" rel="noopener noreferrer">
    <img src="assets/billycrew-logo.png" alt="BillyCrew Inc." width="72" />
  </a>
</p>
<p align="center">
  <strong><a href="https://www.billycrew.com/">BillyCrew Inc.</a></strong><br />
  <sub>Supported by BillyCrew Inc.</sub>
</p>

---

## How pyro is built

`pyro` is designed, directed, and reviewed by humans, while 100% of its source code is written by AI coding agents.

To keep changes reliable without relying on trust alone, every change is verified against:
- **Automated Test Suite:** `542` passing unit & integration tests (`551` total including `9` `#[ignore]` tests) run via `cargo test --offline`.
- **4-Target OS CI Builds:** Automated release builds across `Windows x86_64`, `Linux x86_64`, `macOS arm64`, and `macOS x86_64`.
- **Resource-Leak Regression Tests:** Deterministic checks including 1,000-cycle plugin activate/deactivate zero-leak assertions and TCP connection/close Lua registry key leak verification.
- **Zero Compiler Warnings:** Clean builds with `0` compiler warnings.

---

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
