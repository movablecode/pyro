# Files, Encodings & Session

What happens between the text on screen and the bytes on disk: encodings and
line endings, huge files, crash-safe session restore, and external edits.

## Encoding & line endings (status bar)

The status bar shows the buffer's **encoding** — `UTF-8`, `UTF-8 BOM`,
`UTF-16LE`, `UTF-16BE`, `EUC-KR` — and its **line ending**, `LF` or `CRLF`.

- **Detection on open:** a BOM wins outright (`UTF-8 BOM`, `UTF-16LE/BE`);
  otherwise strict UTF-8, then EUC-KR, then the file is treated as binary
  and refused rather than shown as mojibake.
- **EUC-KR is a real codec** (full KS X 1001 table): a Korean EUC-KR file
  round-trips **byte-identically**, including on edit + save. Characters
  the encoding cannot represent become `?` — pyro never silently writes
  UTF-8 into an EUC-KR file.
- **Saving never silently changes the encoding or line endings.** A UTF-16
  file stays UTF-16 until you convert it.

### Converting

| Click | Effect |
| :--- | :--- |
| Encoding label | Convert the **save-time** encoding, cycling `UTF-8 → UTF-8 BOM → UTF-16LE → UTF-16BE → EUC-KR → UTF-8` — the text itself is untouched and the buffer stays clean until you save |
| `LF` / `CRLF` label | Convert every newline (a lone stray `CR` is normalized into the choice) |

## Large files open instantly (read-only preview)

Files over **32 MB** do not block the UI: pyro reads a bounded preview of
the first **8 MB** (cut cleanly at a character boundary) and opens it
read-only.

- The tab title gets a ` [read-only]` suffix.
- The preview size is stated up front:

```
large file: showing first 8.0 MB of 100.0 MB (read-only)
```

- Editing refuses with `… — use Save As`; the original file is never
  touched. **Save As onto the same path is also refused** (a preview is not
  the whole file, and pyro won't truncate it) — `read-only preview would
  overwrite the full file — pick another name`.
- **Save As** to a new name gives you a normal, editable copy.

## Hot exit: nothing is lost

pyro saves your session continuously — no "save session?" prompt, ever.

- Roughly **2 seconds after you stop typing** (and on save, window
  focus-loss, and clean quit) the workspace snapshot is written to
  `pyro_session.lua` next to the pyro executable.
- Restarting restores **tabs, order, cursors, and unsaved content**. Dirty
  tabs come back exactly as you left them (still marked unsaved); files
  that vanished from disk come back as unsaved drafts.
- Tabs with **no unsaved edits reload from disk**, so a file you edited
  with another tool (or `git checkout`) while pyro was closed is not
  clobbered by a stale snapshot.

## If a file changes outside pyro

pyro re-checks open files when the window gains focus and periodically
while you type:

- **Buffer has no unsaved edits** → the new file content is reloaded
  silently (formatters, `git checkout`, a second editor).
- **Active buffer has unsaved edits** → nothing is ever discarded without
  asking. A **File Changed on Disk** dialog opens:

```
'notes.md' changed on disk while you have unsaved edits.

[Y / Enter] Reload from disk (discards your edits)   |   [N / Esc] Keep my version
```

- **Keep my version** pins the refusal to *that exact* disk state: the same
  external change never nags twice, but any newer edit re-prompts. If the
  file was deleted, the dialog says `was deleted from disk` and behaves the
  same way.
- Dirty tabs in the **background** are not interrupted — the prompt
  surfaces when you open the tab.

## See also

- [Editing essentials](/manual/editing/editing-essentials)
- [Search, Replace & Wrap](/manual/editing/search-and-wrap)
