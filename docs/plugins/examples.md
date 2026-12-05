# Built-in Plugin Walkthrough

The built-in plugins in `plugins/` are the best reference for real-world `pyro` plugin
patterns. The three client plugins below get the short treatment here; the fourth, a
small chart demo, has a full walkthrough of its own.

## 1. `plugins/term_file_selector.moon`

Demonstrates:
- Defining a reusable module (`M.open(opts)`) with configurable modes (`"file"`, `"folder"`, `"both"`).
- Reading local directories with `pyro.fs.list_dir`, `pyro.fs.parent`, `pyro.fs.join`, and `pyro.fs.drives`.
- Rendering a scrollable, live-filtered TUI list with `pyro.tui.clear`, `pyro.tui.box`, `pyro.tui.hline`, and `pyro.tui.print`.
- Opening selected files with `pyro.workspace.open` or adding folders with `pyro.workspace.add_folder`.

## 2. `plugins/ssh_terminal.moon`

Demonstrates:
- Persisting saved host profiles in `pyro.fs.config_dir()` using `pyro.fs.read_text` and `pyro.fs.write_text`.
- Connecting an interactive `pyro.term.create` tab to an async `pyro.ssh.connect` session.
- Forwarding terminal keystrokes (`pyro.ssh.send`) and resize events (`pyro.ssh.resize`).

## 3. `plugins/ftp_sftp.moon`

Demonstrates:
- Combining a `pyro.tui` dual-pane interface with local (`pyro.fs.*`) and remote (`pyro.sftp.*`) directory listings.
- Handling async SFTP events (`connected`, `dir_listed`, `transfer_done`, `op_ok`, `error`, `closed`) for `get`, `put`, and `remove` operations.

## 4. `plugins/tui_chart_demo.moon`

The bundled fake-quote board — Workarea TUI cell table + pixel-layer chart — gets a
dedicated step-by-step walkthrough (pure data layer, coalesced redraws, truecolor
rows, `pyro.term.px(id)` painting, and how each layer is tested headlessly):
[Example Plugin: tui-chart-demo](/plugins/tui-chart-demo).
