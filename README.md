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
  <a href="https://github.com/movablecode/pyro/releases/latest"><img src="https://img.shields.io/github/v/release/movablecode/pyro?label=release" alt="Latest Release" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-blue.svg" alt="License: Apache-2.0" /></a>
  <img src="https://img.shields.io/badge/rust-2021-orange.svg" alt="Rust 2021" />
  <img src="https://img.shields.io/badge/platform-Windows%20%7C%20Linux%20%7C%20macOS-lightgrey.svg" alt="Platform: Windows | Linux | macOS" />
</p>

<p align="center">
  <img src="assets/screenshot.png" alt="pyro screenshot" width="840" />
</p>

---

## Highlights

- **Ultra-Lightweight Hybrid Rendering:** Built on `winit` + `softbuffer` + `cosmic-text` CPU 2D blitting and `ropey` ropes—designed for instant startup, low memory footprint, and crisp text without heavy GPU/Electron overhead.
- **Fast on Large Files:** `O(log N)` binary-search viewport culling and hit-testing, `edit_version`-based layout caching, incremental line-state `syntect` highlighting (`IncrementalHighlightCache`), and a zero-span fast path for plain-text files.
- **Sublime Text-Inspired Editing:**
  - **Multi-Cursor & Multi-Selection:** `Ctrl+D`, `Ctrl+K Ctrl+D`, `Alt+F3`, `Ctrl+Shift+L` (split into lines), `Alt+Shift+Up/Down`, `Ctrl+Click`, and simultaneous typing/deletion/navigation with atomic Undo.
  - **Quick Navigation:** `Ctrl+P` (Goto Anything fuzzy file picker), `Ctrl+Shift+P` (Command Palette), `Ctrl+R` (Goto Symbol), `Ctrl+G` (Go to Line), `Alt+Left/Right` (jump history), and gutter bookmarks (`Ctrl+F2` / `F2`).
  - **Rich Ergonomics:** Auto-pairing & selection surround, `Ctrl+K` 2-key chords, progressive expand selection (`Ctrl+Shift+Space`), indent block selection (`Ctrl+Shift+J`), word wrap toggle (`Alt+Z`) with horizontal scrolling, and CRLF-safe editing.
- **LuaJIT (FFI) + MoonScript Scripting:** Configure settings (`pyro_settings.moon`), key bindings (`pyro_keybindings.moon`), and plugins (`plugins/*.moon` / `*.lua`) with `pyro.*` APIs and built-in `__FFI`.
- **Virtual TUI Subsystem:** Build DOS / Turbo Pascal-inspired terminal overlays or independent OS tool windows directly from MoonScript/Lua via `pyro.tui.*` (see [`plugins/term_file_selector.moon`](plugins/term_file_selector.moon)).

---

## Download

Pre-built binaries for **Windows (`x86_64`)**, **Linux (`x86_64`)**, and **macOS (`arm64` / `x86_64`)** are available on the [GitHub Releases](https://github.com/movablecode/pyro/releases/latest) page.

---

## Build & Run

### Prerequisites
- [Rust toolchain](https://www.rust-lang.org/tools/install) (`cargo`, edition 2021)
- A C compiler toolchain (MSVC on Windows, `gcc`/`clang` on Linux) for the vendored `LuaJIT` and `lpeg` build

### Compile from Source
```bash
git clone https://github.com/movablecode/pyro.git
cd pyro
cargo build --release
```

### Run
- **Linux:**
  ```bash
  ./target/release/pyro [path]
  ```
- **Windows:**
  ```powershell
  .\target\release\pyro.exe [path]
  ```

*(Pass an optional file or directory path to open it directly on startup.)*

---

## Essential Shortcuts

| Shortcut | Action |
| :--- | :--- |
| `Ctrl+P` | Goto Anything (fuzzy file picker) |
| `Ctrl+Shift+P` | Command Palette |
| `Ctrl+R` | Goto Symbol in file |
| `Ctrl+G` | Go to Line |
| `Ctrl+F` / `Ctrl+H` | Find / Replace (`Alt+C` case toggle, `Alt+Enter` Find All) |
| `Ctrl+D` / `Alt+F3` | Add next occurrence / Select all occurrences |
| `Ctrl+Shift+L` | Split selection into lines |
| `Alt+Shift+Up/Down` | Add column cursor above / below |
| `Ctrl+Shift+Space` | Progressive expand selection |
| `Ctrl+Shift+J` | Expand selection to indentation |
| `Ctrl+K, Ctrl+B` / `Ctrl+B` | Toggle sidebar |
| `Ctrl+K, Ctrl+U/L/T` | Uppercase / Lowercase / Title Case |
| `Ctrl+F2` / `F2` / `Shift+F2` | Toggle / Next / Previous bookmark |
| `Alt+Z` | Toggle word wrap |
| `Alt+Left` / `Alt+Right` | Jump back / forward |
| `Alt+1` .. `Alt+9` | Switch to tab 1..9 |
| `Ctrl+Shift+T` | Reopen closed tab |
| `Ctrl+Alt+M` | Toggle top menu bar |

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

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
