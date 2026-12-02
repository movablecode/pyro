# Search, Replace & Word Wrap

## Find & Replace

| Shortcut | Action |
| :--- | :--- |
| `Ctrl+F` | Open **Find** bar |
| `Ctrl+H` | Open **Replace** bar |
| `Ctrl+Shift+F` | Open **Find in Files** (project-wide search across workspace files) |
| `F3` / `Shift+F3` | Jump to next / previous match |
| `Alt+C` | Toggle **Case Sensitive** matching |
| `Alt+Enter` | **Find All** (creates multi-cursors at every match) |

## Word Wrap & Line Endings

- **Word Wrap (`Alt+Z`):** Toggle soft word wrap on or off. When disabled, horizontal scrolling lets you inspect long lines without wrapping.
- **CRLF-Safe Editing:** `pyro` preserves CRLF (`\r\n`) and LF (`\n`) line endings cleanly without corrupting mixed or Windows-formatted files.
- **Large File Performance:** Plain-text files automatically use a zero-span fast path, while syntax-highlighted files use incremental line-state caching (`IncrementalHighlightCache`) and `O(log N)` binary-search viewport culling.
