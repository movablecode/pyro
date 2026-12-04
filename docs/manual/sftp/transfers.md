# FTP / SFTP Client — Transfers, Queue & Log

Every upload and download runs through one serial **transfer queue**: at most
one item is active, the rest wait their turn, and the queue keeps pumping
after a reconnect. Authoritative key tables:
[Keybindings by Context](/manual/keybindings), contexts
`workarea.ftp_sftp.transfer` / `.queue` / `.log` / `.overwrite` / `.confirm`.

## Starting transfers

- `Enter` on a file uploads it (local pane) or downloads it (remote pane).
- `U` / `D` transfer the **selection** (or the cursor row) into the other pane.
- `u`/`d` never transfer unconfirmed: anything with more than one item, and
  every directory, asks first (default **No**, Esc cancels):

```
Download 12 items (34.5 MB) to /home/bc/project? [y/N]
```

**Directories recurse.** Selecting a directory and pressing `u`/`d` walks the
tree first (skipping `.`/`..` and dotfiles), then asks **once** for the whole
plan:

```
Upload 5 files in 3 dirs (12.3 KB) to /srv/app/proj? [y/N]
```

Directories are created parent-before-child so the tree arrives intact.

## When the target exists

A clash opens the overwrite prompt:

```
Overwrite 'notes.txt' in /srv/app? exists 34.5 KB, src 12.3 KB. [O]ver [S]kip [I]f-newer [R]name
```

| Key | Decision |
| --- | --- |
| O | Overwrite |
| S | Skip this file |
| I | Overwrite only if the source is newer (mtime, size fallback) |
| R | Keep both — renames the incoming file to `file (1).ext` |
| N / Esc | Cancel the whole batch |

Pressing the **UPPERCASE** key applies that choice to all remaining files;
the pane header then shows e.g. `[OvrPolicy: Overwrite if newer for all]`
until you change directory or the batch ends.

## Resume

If the target already holds a *partial* copy (0 < size < source size), the
transfer pauses behind a resume prompt instead of clobbering it:

```
 Upload resume 'big.iso' at 1.2 MB of 5.0 MB (24%)? [y:Resume r:Restart Esc/n:Cancel]
```

`y` continues from the existing byte offset (FTP `REST`, SFTP reget/reput);
`r` restarts from zero; Esc/n cancels. A byte-complete target is not a partial
copy — it goes to the overwrite prompt above instead.

## Transfer queue view (`Q`)

`Q` opens a full-screen view of the queue with a total-progress header bar.

| Key | Action |
| --- | --- |
| Up / Down | Select an item |
| X | Cancel the selected item (drops the active one) |
| C | Cancel every queued/active item |
| T | Re-queue all failed items |
| Q / Esc | Back to the panes |

Each line shows its state (queued / active / done / failed / cancelled),
per-item bytes and progress. Cancelling the active item drops it from the
queue; a late completion for it is ignored.

## Transfer log (`L`)

`L` opens the timestamped log — one entry per queue transition (queued, done
with final size, failed **with the error reason**, cancelled, disconnected),
UTC `HH:MM:SS`, `^` upload / `v` download arrows. Failed lines are red and
always carry the reason.

| Key | Action |
| --- | --- |
| Up / Down | Scroll (the cursor follows new entries while open) |
| C | Clear the log |
| L / Q / Esc | Back to the panes |

The log is a 200-entry ring: the oldest lines drop, the header shows a
summary (done/failed counts).
