# Plugin PAK Format (`*.pak`)

Pyro supports loading plugins directly from **ZIP-based `.pak` archives** without extracting them to disk.
`.pak` is a packaging and distribution format for large plugins/games (not DRM or encryption).

## 1. Layout

A single plugin package (`plugins/installed/<name>.pak`) contains:

```text
<name>.pak (standard ZIP)
├── pyro-plugin.moon      # required manifest at archive root
├── init.lua (or .moon)   # plugin entry point
├── code/*.lua / *.moon   # optional Lua/Moon modules resolved by require()
└── assets/               # images (.png, .webp) and sounds (.wav)
```

- Already-compressed media (`.webp`, `.png`, `.jpg`, `.ogg`, `.opus`, `.mp3`) are stored uncompressed (`ZIP_STORED`).
- Source/text files (`.lua`, `.moon`, `.json`, etc.) use `ZIP_DEFLATED`.
- **Save files and user settings MUST stay outside `.pak`** (e.g., Pyro's saves/config directories).

## 2. Directory Precedence (Development Workflow)

When Pyro scans a plugin tier directory (`builtin/`, `installed/`, `local/`), **unpacked directories are always processed before `.pak` files**.
If both `plugins/installed/my_game/` and `plugins/installed/my_game.pak` exist, the directory wins immediately so developers can edit files live without repacking.

## 3. Virtual In-Memory Loading

1. **Manifest discovery** (`src/lua_vm.rs`): reads `pyro-plugin.moon` directly from the archive index in memory and registers the `PakArchive` in `crate::pak`. Corrupt archives or missing manifests emit a warning and are skipped (fail-open).
2. **Lua / MoonScript `require()`**: pak-backed plugins get a scoped `require` that resolves `modname` against `<mod>.lua`, `<mod>/init.lua`, `code/<mod>.lua`, `code/<mod>/init.lua`, and `.moon` equivalents directly in memory.
3. **Images** (`src/pixel_layer.rs`): `pixel_layer::load_image` recognizes virtual paths of the form `<pak_path>/<inner_rel>` (`.png` / `.webp`), enforces `allowed_roots` on the `.pak` file, and decodes directly from memory.
4. **Audio** (`src/audio.rs`): `audio::load` detects when `plugin_dir` is a registered `.pak` archive and decodes `.wav` bytes directly from memory.
5. **Security**: `pak::normalize_entry_path` rejects NUL bytes, absolute paths, drive prefixes (`C:`), and `..` traversal both when indexing and on every read. Individual entries are capped at `64 MiB`.

## 4. Split-Pack Design (Future Phase 2: `code.pak` / `art.pak` / `audio.pak`)

To support incremental downloads of large games, files are classified into three deterministic SHA-256 hash buckets:

- `code`: `.lua`, `.moon`, `pyro-plugin.moon`, data/config text
- `art`: `.png`, `.webp`, `.jpg`, `.jpeg`, `.svg`, `.ttf`, `.otf`
- `audio`: `.wav`, `.ogg`, `.opus`, `.mp3`, `.flac`

In Phase 1, Pyro loads a single `<name>.pak`. Both `pak::compute_pack_hashes()` (Rust) and `tools/pyro_pak.py hash <dir>` already compute these three bucket digests so the package manager can later download only changed packs.

## 5. CLI Tool (`tools/pyro_pak.py`)

```bash
python3 tools/pyro_pak.py pack <plugin_dir> <out.pak>
python3 tools/pyro_pak.py verify <plugin.pak>
python3 tools/pyro_pak.py list <plugin.pak>
python3 tools/pyro_pak.py hash <plugin_dir>
```

## 6. Index Distribution & Installation (`pak_url` / `pak_sha256`)

In `index.json`, a package can advertise a `.pak` release alongside or instead of `tarball_url`:

```json
{
  "name": "bequest",
  "version": "1.0.17",
  "description": "The Colonel's Bequest",
  "pak_url": "https://example.com/releases/bequest-v1.0.17.pak",
  "pak_sha256": "<64-hex-sha256>"
}
```

- **Backward compatibility:** Existing `tarball_url` entries continue to extract normally. If `tarball_url` itself ends in `.pak`, Pyro also installs it directly as a `.pak`.
- **Direct install (no extraction):** `package_mgr::install_from_index_package` verifies SHA-256 first, validates `pyro-plugin.moon` inside the staging `.pak`, and writes `plugins/installed/<name>.pak`. Mismatched hashes or invalid manifests leave `plugins/installed/` untouched.
- **Atomic update & rollback:** Updating replaces `<name>.pak` atomically and keeps **one** rollback copy at `plugins/installed/<name>.pak.bak`.
- **Uninstall:** `remove_installed_plugin` deletes `<name>/` (if any), `<name>.pak`, `<name>.pak.bak`, and updates `plugins.lock.moon`.
- **Packing a game directory (e.g., Bequest):**
  ```bash
  python3 tools/pyro_pak.py pack /path/to/bequest dist/bequest-v1.0.17.pak
  python3 tools/pyro_pak.py verify dist/bequest-v1.0.17.pak
  sha256sum dist/bequest-v1.0.17.pak
  ```

## Multi-PAK Overlay & Delta Updates (`v0.9.31+`)

Games and large plugins can split distribution into multiple ordered `.pak` layers (for example `assets.pak` + `code.pak` + optional `patch.pak`):

- **Overlay order (`PakStack`):** layers are read in order, with **later layers overriding earlier layers**. Companion filenames follow `<plugin>.<layer>.pak` with deterministic priority order: `assets` (0) < `audio` (1) < `data` (2) < `code` (3) < other (4) < `patch` (5). The live plugin loader (`load_plugins_dir`), `read_plugin_source`, and `install_pak_scoped_require` all resolve through `PakStack`. Single-pak plugins behave identically as a 1-layer stack, and development directories still take precedence over `.pak` files.
- **Per-pak index schema (backward compatible):** each package entry in the plugin index may declare an optional `paks` array alongside (or instead of) legacy `tarball_url` / `pak_url`:
  ```json
  {
    "name": "mygame",
    "version": "2.0.0",
    "paks": [
      { "name": "assets", "version": "1.2.0", "url": "...", "sha256": "...", "size": 30000000 },
      { "name": "code",   "version": "2.0.0", "url": "...", "sha256": "...", "size": 120000, "min_assets_version": "1.2.0" }
    ]
  }
  ```
- **Minimum version enforcement (`requires` / `min_assets_version`):** checked before updating (`check_pak_layer_requirements`), returning an explicit mismatch error (e.g. `pak 'code' requires 'assets' >= 2.0.0, but installed 'assets' is 1.0.0`).
- **Delta updates & atomic swap (`plan_pak_updates`, `apply_pak_updates`):** only layers whose `sha256` changed (or whose file is missing) are downloaded. Each changed layer is written to a `.tmp` file, SHA-256 verified, and validated via `PakArchive::open` before swapping via atomic rename (with `.bak` rollback on failure). Any download/hash/zip failure leaves all existing `.pak` files untouched.
- **Save preservation:** `saves/`, `save/`, and `settings.lua` live outside `.pak` archives and are never touched by updates.

