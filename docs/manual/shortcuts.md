# Shortcuts Cheat Sheet

Full default keybindings for `pyro` (customizable in `pyro_keybindings.moon`).

## Navigation & Overlays

| Shortcut | Action |
| :--- | :--- |
| `Ctrl+P` | Goto Anything (fuzzy file picker) |
| `Ctrl+Shift+P` | Command Palette (built-in, plugin & package commands) |
| `Ctrl+R` | Goto Symbol in file |
| `Ctrl+G` | Go to Line |
| `Ctrl+B` / `Ctrl+K, Ctrl+B` | Toggle sidebar |
| `Ctrl+Alt+M` | Toggle top menu bar |
| `Alt+Left` / `Alt+Right` | Jump back / forward in cursor history |
| `Ctrl+K, Ctrl+C` | Center cursor in viewport |
| `Ctrl+Home` / `Ctrl+End` | Move to start / end of document (`+Shift` to select) |
| `Ctrl+M` / `Ctrl+Shift+M` | Jump to / select to matching bracket |

## File & Tab Management

| Shortcut | Action |
| :--- | :--- |
| `Ctrl+N` | New tab |
| `Ctrl+O` | Open file dialog |
| `Ctrl+S` / `Ctrl+Shift+S` | Save / Save As |
| `Ctrl+W` | Close tab (prompts if unsaved) |
| `Ctrl+Shift+T` | Reopen closed tab |
| `Ctrl+PageDown` / `Ctrl+Tab` | Next tab |
| `Ctrl+PageUp` | Previous tab |
| `Ctrl+Shift+PageDown` / `PageUp` | Move tab right / left |
| `Alt+1` .. `Alt+9` | Switch to tab 1..9 |

## Find & Replace

| Shortcut | Action |
| :--- | :--- |
| `Ctrl+F` | Find in current file |
| `Ctrl+H` | Replace in current file |
| `Ctrl+Shift+F` | Find in Files (project-wide search) |
| `F3` / `Shift+F3` | Find next / previous |
| `Alt+C` | Toggle case sensitivity (in Find/Replace bar) |
| `Alt+Enter` | Find All into multi-cursors (in Find bar) |

## Multi-Cursor & Selection

| Shortcut | Action |
| :--- | :--- |
| `Ctrl+D` | Select word / add next occurrence |
| `Ctrl+K, Ctrl+D` | Skip current occurrence and select next |
| `Alt+F3` | Select all occurrences |
| `Ctrl+Shift+L` | Split selection into lines |
| `Alt+Shift+Up` / `Down` | Add column cursor above / below |
| `Ctrl+Alt+Up` / `Down` | Add column cursor above / below |
| `Ctrl+L` | Select current line (repeat to extend) |
| `Ctrl+Shift+Space` | Progressive expand selection |
| `Ctrl+Shift+J` | Expand selection to indentation |
| `Ctrl+A` | Select all |

## Editing, Lines & Undo

| Shortcut | Action |
| :--- | :--- |
| `Ctrl+Z` / `Ctrl+Y` (`Ctrl+Shift+Z`) | Undo / Redo |
| `Ctrl+U` / `Ctrl+Shift+U` | Soft Undo / Soft Redo |
| `Ctrl+X` / `Ctrl+C` / `Ctrl+V` | Cut / Copy / Paste |
| `Ctrl+Shift+V` | Paste and indent |
| `Ctrl+/` | Toggle line comment |
| `Ctrl+Enter` / `Ctrl+Shift+Enter` | Insert line below / above |
| `Ctrl+Shift+K` | Delete line |
| `Ctrl+Shift+D` | Duplicate line |
| `Ctrl+J` | Join lines |
| `Ctrl+Shift+Up` / `Down` | Move line(s) up / down |
| `Ctrl+]` / `Ctrl+[` | Indent / unindent lines |
| `Ctrl+T` | Transpose characters |
| `Ctrl+K, Ctrl+K` | Delete to line end |
| `Ctrl+K, Ctrl+Backspace` | Delete to line start |
| `Ctrl+K, Ctrl+U` / `L` / `T` | Uppercase / Lowercase / Title Case |
| `F9` / `Ctrl+F9` | Sort lines / Case-sensitive sort lines |
| `Alt+Q` | Wrap lines |

## Bookmarks & View

| Shortcut | Action |
| :--- | :--- |
| `Ctrl+F2` | Toggle bookmark on current line |
| `F2` / `Shift+F2` | Next / Previous bookmark |
| `Ctrl+Shift+F2` | Clear all bookmarks |
| `Alt+Z` | Toggle word wrap |
| `Ctrl+=` / `Ctrl+-` / `Ctrl+0` | Zoom in / Zoom out / Reset zoom |

## Built-in Plugins & Terminal Tabs

| Shortcut | Action |
| :--- | :--- |
| `Ctrl+Shift+O` | Open MDIR File & Folder Selector |
| `Ctrl+Alt+T` | Open SSH Terminals & Destinations |
| `Ctrl+Alt+F` | Open FTP / SFTP Site Manager & Dual-Pane Client |
| `Shift+PageUp` / `PageDown` / `Home` / `End` | Scroll terminal scrollback history (in terminal tabs) |
| `Ctrl+Left` / `Right` / `Backspace` / `Delete` | Word navigation & deletion in terminal tabs |
| `Ctrl+Shift+C` / `Ctrl+Shift+V` | Copy selection / Paste into terminal tab (outside terminal tabs, `Ctrl+Shift+C` opens the Console tab; also available via `Tools > Console`) |
| `Ctrl+Shift+D` / `Ctrl+Shift+O` / `Ctrl+Shift+W` | In a local terminal tab: split pane right / down / close pane |
| `Alt+Left` / `Alt+Right` | In a local terminal tab: focus previous / next split pane |
| `Ctrl+E` (SFTP remote pane) / `F4` (SSH tab) | Cross-open: SSH terminal ⇄ SFTP at the current directory |
