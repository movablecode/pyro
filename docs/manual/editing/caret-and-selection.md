# Caret & Selection

Caret movement and selection semantics — including the edge cases (tabs, CJK,
emoji, wrapped lines, empty files) that most editors only handle "mostly".

## Caret movement

| Shortcut | Action |
| :--- | :--- |
| `Left` / `Right` | Move one **character** (a CJK glyph or emoji counts as one — a multi-byte character is never split) |
| `Up` / `Down` | Move a visual row, **keeping the column** across short and wrapped lines |
| `Home` / `End` | Start / end of the logical line (on a wrapped line, visual `Home` first jumps to the start of the current screen row) |
| `Ctrl+Home` / `Ctrl+End` | Document start / end |
| `Ctrl+Left` / `Ctrl+Right` | Word by word |

Movement details that are pinned by tests:

- **Tabs count as one column** when stepping with `Left`/`Right`, and word
  moves skip a run of tabs as one word.
- **Unicode-aware steps:** `Shift+Right` over `한글` or an emoji selects one
  full character; deleting can never leave half a character behind.
- **Preferred column:** pressing `Down` from column 40 onto a 5-character
  line and back up returns to column 40 (clamped only at the file ends).
- On `Ctrl+Left`/`Ctrl+Right` while a **whole word is selected**, the
  selection collapses to its far edge and moves there (Sublime behaviour)
  instead of re-selecting the word.
- Blank lines, an empty buffer, and a last line without a trailing newline
  are all safe: `Home`/`End` no-op where they should and columns clamp.

## Selecting

| Shortcut / gesture | Action |
| :--- | :--- |
| `Shift+Left/Right/Up/Down` | Extend the selection |
| `Shift+Home` / `Shift+End` | To the line start / end |
| `Shift+PageUp` / `Shift+PageDown` | One screen of rows |
| `Ctrl+Shift+Left/Right` | Extend by word |
| `Ctrl+Shift+Home/End` | To the document start / end |
| `Ctrl+A` | Select all |
| `Ctrl+L` | Expand the selection to the whole line |
| Double-click | Select the word under the cursor |
| Triple-click | Select the line |

The selection is anchored where it started; reversing direction (`Shift+Left`
on a forward selection) shrinks it back through the anchor before extending
the other way. Fast clicks reuse one click counter, so double → triple keeps
upgrading the same selection.

## Column (box) selection

| Shortcut / gesture | Action |
| :--- | :--- |
| Alt+Shift+drag / middle-mouse drag | Draw a rectangular block |
| `Alt+Shift+Left` / `Alt+Shift+Right` | Extend / shrink the box columns |
| `Alt+Shift+Up` / `Alt+Shift+Down` | Extend the box a row (adds a caret above / below when no box is active) |
| `Esc` | Leave column selection, back to one caret |

- Typing, pasting, and deleting apply to **every row of the box at once**.
- A short line never shrinks the box: a 2-character-wide box stays 2 wide
  even across single-character lines.
- Shrinking back through the anchor flips the box to the other side instead
  of disappearing.

## See also

- [Multi-Cursor & Selection](/manual/editing/multi-cursor) — `Ctrl+D`
  next-occurrence and multiple carets
- [Editing essentials](/manual/editing/editing-essentials) — line operations
  that act on whole lines
