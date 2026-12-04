# FTP / SFTP Client — Panes & File Operations

The transfer tab is a **Workarea TUI** with a LOCAL pane and a REMOTE pane.
`Tab` switches the active pane; most keys act on that pane only. Authoritative
key tables: [Keybindings by Context](/manual/keybindings), context
`workarea.ftp_sftp.transfer`.

## Moving around

| Key | Action |
| --- | --- |
| Up / Down, PageUp / PageDown, Home / End | Move the cursor |
| Enter | Enter a directory; upload/download a file |
| Backspace | Up one directory |
| G | Type a path to jump to (text prompt; Esc cancels) |
| R / F5 / Ctrl+R | Refresh both panes (reconnect if dropped) |
| O | Open the local file under the cursor in the editor |

The column header shows `name / size / modified / perms` and marks the sort
column; the pane footer shows the selection, e.g. ` 4 selected (34.5 MB)`.

## Selecting

| Key | Action |
| --- | --- |
| Space or Ctrl+T | Toggle the row under the cursor |
| Shift+Up / Shift+Down | Extend a contiguous range |
| Ctrl+A | Select all visible rows |
| Esc | Clear the pane filter, else clear the selection |

Upload/download (`U`/`D`) and the file operations below act on the selection,
or on the cursor row when nothing is selected. Changing directory (and
re-sorting) clears selections, since row indexes no longer match.

## Filtering & hidden files

- `/` starts a live filter on the active pane — matching is case-insensitive
  substring; Esc inside the prompt (or main Esc) clears it.
- `Ctrl+H` toggles dotfiles in **both** panes.
- Filtered/hidden state shows as a pane-title badge: `LOCAL: /srv {src}`,
  `{hidden}`, or `{src|hidden}`. `..` is never filtered or hidden.
- Cursors and transfers always act on the *visible* rows; overwrite/clash
  checks still see every real file, hidden or not.

## Sorting

`N` name · `S` size · `T` modified · `P` perms — press the same key again to
flip ascending/descending. Directories stay first. Status line:
`Sort: size desc (dirs first)`.

## Compare the two panes

`=` (or `+`) toggles a directory comparison against the opposite pane. Each
row gets a leading marker:

| Marker | Meaning |
| --- | --- |
| `!` | present only in this pane |
| `~` | same kind, different size (contents differ) |
| `>` | same size, this side is newer |
| `<` | same size, this side is older |
| `?` | directory on one side, file on the other |
| (space) | matches |

The status line summarizes both directions:
`Compare: same 3  size 2  newer 1  only local 1  only remote 0  !=only here ~=size >newer <older ?type`.
Servers that report no mtime fall back to size alone — a missing timestamp
never invents a newer/older difference.

## File operations

| Key | Action |
| --- | --- |
| M | Make a directory in the active pane (text prompt) |
| F / F2 | Rename the entry under the cursor |
| C | Chmod the selection — one octal prompt (e.g. `644`, `755`), then a counted confirmation (`chmod 644 3 items (12 KB) in /srv/app? [y/N]`); invalid octal is refused |
| Del | Delete the selection |

Deletion always confirms first, counted, with total size and target directory:

```
Delete 3 items (1.2 MB) in /var/www? [y/N]
```

Enter/y deletes, Esc/n cancels. On the local pane, delete is non-recursive:
directories must be empty (with a directory in a local selection the prompt
says so: `Delete 2 items (0 B) in /home/bc/tmp (empty dirs only)? [y/N]`).

## Edit a remote file (`E`)

`E` on a remote file downloads it to a scratch copy under
`<config>/remote-edit/<site>/<path>` and opens it in the editor. While the
file is open:

- Saving uploads it back automatically (a background poll notices the save).
- If the server copy changed since you opened it (mtime, falling back to size),
  you are asked first:

```
 Server copy of 'app.py' changed since you opened it. Upload your edit anyway? [y/N]
```

  `y` uploads over it; `n` keeps the server copy and marks your version handled
  (no repeat nag for the same state). If the file moved on the server, the
  upload asks where it belongs. Your own upload never triggers a false prompt.

## Next

- [Transfers, queue & log](/manual/sftp/transfers)
