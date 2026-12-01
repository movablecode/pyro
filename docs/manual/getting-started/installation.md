# Installation & Build

**pyro** runs natively on **Windows (`x86_64`)**, **Linux (`x86_64`)**, and **macOS (`arm64` / `x86_64`)** with zero Electron or runtime dependencies.

## Download Pre-built Binaries

Pre-built release archives for all supported platforms are published on the [GitHub Releases](https://github.com/movablecode/pyro/releases/latest) page.

1. Download the archive for your OS (`Windows`, `Linux`, or `macOS`).
2. Extract it to a directory of your choice.
3. Run the `pyro` (or `pyro.exe`) binary.

::: tip Portable by Default
`pyro` looks for `pyro_settings.moon` (or `.lua`), `pyro_keybindings.moon` (or `.lua`), and the `plugins/` directory next to the executable, making portable setups straightforward. On first launch, default built-in plugins are automatically populated in `plugins/` if missing.
:::

## Build from Source

### Prerequisites

- [Rust toolchain](https://www.rust-lang.org/tools/install) (`cargo`, Rust 2021 edition)
- A C compiler toolchain for building vendored **LuaJIT** and **lpeg**:
  - **Windows:** MSVC Build Tools (Visual Studio)
  - **Linux:** `gcc` or `clang`
  - **macOS:** Xcode Command Line Tools (`xcode-select --install`)

### Compile

```bash
git clone https://github.com/movablecode/pyro.git
cd pyro
cargo build --release
```

### Run

::: code-group
```bash [Linux / macOS]
./target/release/pyro [path]
```
```powershell [Windows]
.\target\release\pyro.exe [path]
```
:::

Pass an optional file or directory path to open it directly on startup.
