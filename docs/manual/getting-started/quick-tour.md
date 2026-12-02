# Quick Tour

When you launch `pyro`, you get an instant-startup workspace designed for keyboard-first editing.

![Code editing with syntax highlighting and sidebar](/screenshots/edit-complex-code.png)

## Workspace Layout

- **Top Menu Bar:** Toggleable at any time with `Ctrl+Alt+M` for distraction-free editing.
- **Sidebar:** Project folder tree, toggleable with `Ctrl+K, Ctrl+B` or `Ctrl+B`.
- **Tab Bar:** Switch tabs directly with `Alt+1` .. `Alt+9`, and reopen closed tabs with `Ctrl+Shift+T`.
- **Editor Canvas:** CPU-rendered crisp text via `cosmic-text` + `softbuffer` with incremental `syntect` syntax highlighting.
- **Command Palette & Overlays:**
  - `Ctrl+Shift+P` opens the **Command Palette** (includes built-in commands and plugin commands).
  - `Ctrl+P` opens **Goto Anything** (fuzzy file picker).

## Opening Files & Folders

You can pass a file or directory on the command line:

```bash
pyro .
pyro src/main.rs
```

Or use the built-in **MDIR-style File & Folder Selector** (`plugins/term_file_selector.moon`) from the Command Palette to browse directories, filter entries by typing, and open files or add workspace folders.
