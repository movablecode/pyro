# Quick Navigation

Move across files, symbols, lines, and edit history without touching the mouse.

## Goto Overlays

| Shortcut | Action |
| :--- | :--- |
| `Ctrl+P` | **Goto Anything** — fuzzy file picker across your workspace |
| `Ctrl+Shift+P` | **Command Palette** — search and run any editor or plugin command |
| `Ctrl+R` | **Goto Symbol** — jump to functions, structs, or headings in the current file |
| `Ctrl+G` | **Go to Line** — jump directly to a line number |

## Go to Line (`Ctrl+G`)

Type a line number in the bar (digits only) and press `Enter`. Out-of-range
numbers clamp to the first/last line; `Esc` closes without moving.

## Goto Symbol (`Ctrl+R`)

Opens a filtered outline of the current file — one entry per definition,
jumped to with `Enter`. The outline uses real per-language rules, not one
generic prefix scan:

| File type | What shows up |
| :--- | :--- |
| `.rs` | `fn` / `struct` / `enum` / `union` / `trait` / `mod` / `type` (with `pub(crate)`, `async`, `unsafe`, `extern` prefixes), `impl` blocks, `macro_rules!` |
| `.py` / `.pyi` | `def` / `class` / `async def`, including indented methods |
| `.js` / `.jsx` / `.mjs` / `.cjs` / `.ts` / `.tsx` … | `function` / `class`, arrow-function assignments (`const handler = () =>`) |
| `.lua` | `function` / `local function` / function assignments (`M:name`, `f = function`) |
| `.go` | `func` (with receivers), `type` structs & interfaces |
| `.md` | Headings `#` … `######` |

Commented-out code never matches (`// fn fake` stays out of the list).
Unknown or untitled files fall back to a generic indent-scan outline.
Tip: inside **Goto Anything** (`Ctrl+P`), typing `@` switches to the current
file's symbol list, and `file.ext:42` opens that file at the line.

## Jump History

| Shortcut | Action |
| :--- | :--- |
| `Alt+Left` | Jump **back** to previous cursor location |
| `Alt+Right` | Jump **forward** in navigation history |

## Gutter Bookmarks

Mark important lines in the gutter and cycle through them:

| Shortcut | Action |
| :--- | :--- |
| `Ctrl+F2` | Toggle bookmark on current line |
| `F2` | Jump to **next** bookmark |
| `Shift+F2` | Jump to **previous** bookmark |

## Tabs & Chrome

| Shortcut | Action |
| :--- | :--- |
| `Alt+1` .. `Alt+9` | Switch directly to tab 1..9 |
| `Ctrl+Shift+T` | Reopen the last closed tab |
| `Ctrl+K, Ctrl+B` / `Ctrl+B` | Toggle sidebar |
| `Ctrl+Alt+M` | Toggle top menu bar |
