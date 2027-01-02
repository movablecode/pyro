# Plugin Resource & Dependency API (`pyro.plugin`)

`pyro.plugin` lets plugins read UTF-8 text files and list entries inside their own `PakStack` (`patch` > `code` > `assets`) using the exact same relative-path calls as an unpacked development folder.

## API Reference

| Function | Signature | Description |
| :--- | :--- | :--- |
| `read_text` | `pyro.plugin.read_text(rel) -> string \| nil, err` | Reads a UTF-8 text file relative to the current plugin's `PakStack` (or dev folder). Returns `nil, err` if missing, invalid, or outside the plugin root. |
| `exists` | `pyro.plugin.exists(rel) -> boolean` | Returns `true` if `rel` exists in the current plugin's `PakStack` (or dev folder), `false` otherwise. |
| `list` | `pyro.plugin.list([rel_dir]) -> { names } \| nil, err` | Returns a sorted, deduplicated array of relative file paths merged across all `PakStack` layers (or walked in the dev folder), optionally filtered by `rel_dir`. |

## Path Rules

- `rel` must be a **relative path** only.
- Backslashes (`\`) are normalized to `/`; leading `./` is stripped.
- Empty paths (except `list()` / `list("")`), NUL bytes, leading `/` or `\`, Windows drive prefixes (`C:...`), and `..` traversal components are strictly rejected.

## `manifest.dependencies` Load Order & Validation

- During `load_plugins_dir`, pyro discovers all plugins across tiers before running eager (`on_event: ["startup"]`) entry points.
- Dependencies declared in `manifest.dependencies` are topologically sorted so dependencies (e.g., `adm`) load **before** dependents.
- Missing or semver-incompatible dependencies are logged to `pyro.log` (`[pyro-plugin] DEP_WARN: ...`) and surfaced in the plugin load modal.

## `pyro.log` Error Logging

- Startup plugin load errors are logged to `pyro.log` as `[pyro-plugin] LOAD_ERROR <file>: <error>` in addition to the editor modal.
- Reload errors are logged as `[pyro-plugin] RELOAD_ERROR <file>: <error>`.
