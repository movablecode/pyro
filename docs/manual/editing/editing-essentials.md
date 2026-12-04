# Editing Essentials

Undo behaviour, line operations, and the typing aids (auto-indent,
auto-close, brackets) that decide whether an editor feels fast or feels
amateur.

## Undo & Redo that group the way you type

| Shortcut | Action |
| :--- | :--- |
| `Ctrl+Z` / `Ctrl+Shift+Z` (or `Ctrl+Y`) | Undo / redo one **group** |
| `Ctrl+U` / `Ctrl+Shift+U` | Soft undo / redo — walk recent caret positions without touching text |

Grouping rules (tested):

- **A typed word is one undo step**, not one step per character. The step
  breaks when you type the next word's first character after a space, move
  the caret (keyboard or mouse click), or paste.
- **A paste is always one step** — even a single-character paste never
  merges into the word you were typing.
- A run of `Backspace` deletes collapses into one step.
- **Undo restores the selection and caret** that the edit ended with, so
  re-typing replaces the same range again (including the replace-a-selection
  case). Redo lands the caret where the edit left it.
- Typing after an undo discards the redo branch, as expected.

## Line operations

Every operation below applies to **all lines the selection touches** (and to
every caret when multiple cursors are active), as one undo step.

| Shortcut | Action |
| :--- | :--- |
| `Ctrl+Shift+D` | Duplicate line (or selection) below |
| `Ctrl+Shift+Up` / `Ctrl+Shift+Down` | Move line(s) up / down — clamps at the file ends |
| `Ctrl+Shift+K` | Delete line — with a selection, every line it spans goes (a selection ending at a line start spares that line); no selection deletes just the caret's line |
| `Ctrl+J` | Join with the next line (whitespace collapsed) |
| `Ctrl+Enter` / `Ctrl+Shift+Enter` | Insert line below / above (caret jumps there) |
| `Ctrl+K, Ctrl+K` / `Ctrl+K, Ctrl+Backspace` | Delete to line end / line start |
| `Ctrl+]` / `Ctrl+[` | Indent / outdent — a multi-line selection indents every line (the column-0 end spares the last line) |
| `Ctrl+/` | Toggle comment |
| `F9` / `Ctrl+F9` | Sort lines / sort case-sensitively |
| `Ctrl+T` | Transpose characters around the caret |

### Toggle comment (`Ctrl+/`)

The comment token follows the file extension:

| Extensions | Token |
| :--- | :--- |
| `.py .sh .bash .zsh .toml .yaml .yml .rb .pl .r .conf` | `#` |
| `.lua .moon .sql .hs` | `--` |
| anything else (and no extension) | `//` |

- Pressing again **uncomments** (only the token pyro inserted is removed).
- A block comment lands at **each line's own first non-space character**
  (Sublime/VS Code style) — mixed indentation stays intact.
- Blank lines are skipped and the whole toggle is one undo step.

## Auto-indent, auto-close & brackets

- **Enter keeps the line's indentation.** After an opening `{` (or between
  an empty `()` / `[]` pair) it adds one level — four spaces, or one tab on
  tab-indented lines — and centres the caret, so `fn f() {|}` expands to a
  proper three-line block. `Ctrl+Enter` / `Ctrl+Shift+Enter` insert lines
  above/below with the same indent logic.
- Newlines **follow the buffer's own line ending** (CRLF files keep CRLF).
- **Auto-pair:** typing `(`, `[`, `{`, `"`, `'`, or `` ` `` inserts the pair
  with the caret between them. Quotes only pair at word boundaries, and a
  quote after a letter never pairs (typing `don't` stays `don't`).
- **Surround:** type a pair character with text selected and the selection
  is wrapped, staying selected inside the new pair.
- **Overtype:** typing a closing character when the caret already sits right
  before it just steps over it — no `foo))` accidents. At multiple carets,
  closing characters hop over where the pair is already there.
- **Backspace between an empty pair** deletes both halves.
- The **matching bracket is highlighted**; `Ctrl+M` jumps the caret to the
  matching bracket and `Ctrl+Shift+M` selects to it.

## See also

- [Caret & Selection](/manual/editing/caret-and-selection)
- [Multi-Cursor & Selection](/manual/editing/multi-cursor)
- [Search, Replace & Wrap](/manual/editing/search-and-wrap)
