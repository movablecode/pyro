# Search, Replace & Word Wrap

## Find & Replace

| Shortcut | Action |
| :--- | :--- |
| `Ctrl+F` | Open **Find** bar |
| `Ctrl+H` | Open **Replace** bar |
| `Ctrl+Shift+F` | Open **Find in Files** (project-wide search across workspace files) |
| `F3` / `Shift+F3` | Jump to next / previous match (work without focusing the bar) |
| `Alt+C` | Toggle **Case Sensitive** matching — shown as `[Aa]` / `[aa]` in the bar |
| `Alt+W` | Toggle **Whole Word** — shown as `[W]` |
| `Alt+R` | Toggle **Regex** — shown as `[*]` |
| `Alt+Enter` | In the find field: **Select All Matches** (a caret at every hit); in the replace field: **Replace All** |

Typing searches **live** and the bar tracks progress: `(3/9)` for the current
match out of all matches, `(0/0)` when nothing matches.

- `Enter` finds next, `Shift+Enter` finds previous. Search **wraps around**
  the end of the file and tells you with a `(wrapped)` note.
- Invalid patterns never break anything: the bar shows
  `(invalid regex: ...)` and highlights nothing until the pattern is fixed.

## Regex mode

With `Alt+R` the query is a full regular expression (the same engine the
`regex` crate provides) — `\bfoo\w*\b`, `(a|b)+`, named groups, Unicode
classes. Matches count in characters, so `.` matches one CJK glyph or emoji.

In the **replace** field, captures work: `$1` / `${name}` expand per match,
and a literal `$` stays literal when it isn't a capture reference.

## Replacing

- With the bar focused, `Tab` switches between the find and replace fields
  (`Ctrl+H` / `Ctrl+F` / `Ctrl+G` also switch mode in place).
- `Enter` replaces the current match (or jumps to the next one if the caret
  is not on a match) and advances exactly one step.
- `Alt+Enter` replaces every match and reports the count:
  `Replaced 7 occurrences`.
- The whole replace-all is **one undo step** (`Ctrl+Z` restores everything).

## Go to Line

`Ctrl+G` reuses the same bar: type a line number, `Enter` jumps — the field
only takes digits, and out-of-range numbers clamp to the first/last line.
For jumping by name instead, see `Ctrl+R` go-to-symbol in
[Quick Navigation](/manual/editing/navigation).

## Word Wrap & Line Endings

- **Word Wrap (`Alt+Z`):** Toggle soft word wrap on or off. When disabled, horizontal scrolling lets you inspect long lines without wrapping.
- **CRLF-Safe Editing:** `pyro` preserves CRLF (`\r\n`) and LF (`\n`) line endings cleanly without corrupting mixed or Windows-formatted files. Click the `LF`/`CRLF` status label to convert — see [Files, Encodings & Session](/manual/editing/files-encodings-session).
- **Large File Performance:** Plain-text files automatically use a zero-span fast path, while syntax-highlighted files use incremental line-state caching (`IncrementalHighlightCache`) and `O(log N)` binary-search viewport culling. Files over 32 MB open as instant read-only previews.
