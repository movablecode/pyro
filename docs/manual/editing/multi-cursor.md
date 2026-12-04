# Multi-Cursor & Selection

`pyro` features Sublime Text-inspired multi-cursor and multi-selection editing with atomic Undo/Redo across all cursors.

![Multi-cursor editing in action](/screenshots/multi-cursor.gif)

## Adding & Managing Cursors

| Shortcut | Action |
| :--- | :--- |
| `Ctrl+D` | Select word at cursor, or add **next occurrence** of current selection |
| `Ctrl+K, Ctrl+D` | Skip current occurrence and select next |
| `Alt+F3` | Select **all occurrences** of current word / selection |
| `Ctrl+Shift+L` | **Split selection into lines** (places a cursor on every selected line) |
| `Alt+Shift+Up` / `Alt+Shift+Down` | Add column cursor above / below |
| `Ctrl+Click` | Add or remove a cursor at the clicked position |
| `Esc` | Drop all extra cursors — back to a single caret (also leaves column-selection mode) |

Once multiple cursors are active, typing, deletion, word navigation, and clipboard actions apply simultaneously to all cursors. Every multi-caret edit is **one atomic undo step**.

For rectangular edits see [Caret & Selection — Column (box) selection](/manual/editing/caret-and-selection#column-box-selection).

## Smart Selection Expansion

| Shortcut | Action |
| :--- | :--- |
| `Ctrl+Shift+Space` | **Progressive expand selection** (word → expression/line → block) |
| `Ctrl+Shift+J` | **Expand selection to indentation** |

## Line & Case Manipulation

| Shortcut | Action |
| :--- | :--- |
| `Ctrl+K, Ctrl+U` | Transform selection to **UPPERCASE** |
| `Ctrl+K, Ctrl+L` | Transform selection to **lowercase** |
| `Ctrl+K, Ctrl+T` | Transform selection to **Title Case** |

Auto-pairing and selection surround are also enabled so typing quotes or brackets around a selection wraps it cleanly.
