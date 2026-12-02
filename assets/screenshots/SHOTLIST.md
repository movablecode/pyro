# Screenshot & GIF Shotlist

Capture checklist for the gallery in `README.md`. Store all files under `assets/screenshots/`.

## 1. `edit-complex-code.png`
- **What to open:** Open the `pyro` repository (`pyro .`) and open `src/editor/buffer.rs` or `src/main.rs` around a dense Rust block.
- **State:** Sidebar visible (`Ctrl+B`), top menu bar visible, gutter line numbers + indent guides visible, cursor on a matching bracket pair so bracket highlighting is shown, status bar showing line/col, encoding, and syntax.

## 2. `ssh-terminal.png`
- **What to open:** Launch `pyro` and open the SSH Terminal plugin (`Ctrl+Alt+T`).
- **State:** Show either a live SSH session tab (`top` / `htop` / colorized `ls -la` output) alongside an editor tab, or the PuTTY-style destination list overlay (`ssh_terminal.moon`) with a saved host selected.

## 3. `sftp-tui.png`
- **What to open:** Open the FTP / SFTP client (`Ctrl+Alt+F`).
- **State:** Connect to a local or test FTP/SFTP server so the FileZilla-style dual-pane Local/Remote TUI is visible with directory listings on both sides and the bottom key hint bar (`Tab`, `u` upload, `d` download, `m` mkdir, `f` rename).

## 4. `auto-update.gif`
- **Duration:** ~4–6 seconds (looped).
- **Action:** Trigger `About -> Check for Updates...` on a slightly older build tag (or mock release prompt), show the update prompt modal (`Download & Update`), briefly show the download progress bar modal, and finish on the relaunch/up-to-date confirmation.

## 5. `plugins-palette.png`
- **What to open:** Open any workspace file and press `Ctrl+Shift+P` (Command Palette).
- **State:** Type `Package:` in the Command Palette so `Package: Install`, `Package: Update`, `Package: Remove`, `Package: Refresh Index`, `Package: List`, and `Package: Reload Plugins` are visible in the filtered list.

## 6. `themes.png`
- **What to open:** Open a syntax-rich file (e.g., `plugins/builtin/ssh_terminal/init.moon` or `src/main.rs`).
- **State:** Open the theme/color-scheme switcher in the Command Palette (`UI Theme` or `Color Scheme`) or show a split/comparison of a `.pyro-theme.moon` dark theme with `.tmTheme` syntax highlighting active.

## 7. `multi-cursor.gif`
- **Duration:** ~4–5 seconds (looped).
- **Action:** Open a file with repeated identifiers (e.g., a struct or config table), press `Ctrl+D` 3–4 times to select multiple occurrences, type a replacement prefix/suffix simultaneously across all cursors, and press `Ctrl+Z` once to show atomic undo.
