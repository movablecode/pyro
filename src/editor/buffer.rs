use ropey::Rope;
use std::path::PathBuf;

use super::encoding::{self, Encoding, LineEnding};
use super::search;

/// One extra-cursor paint record handed to the renderer:
/// `(cursor_char_index, cursor_render_byte, Option<(selection_start, selection_end)>)`.
pub type ExtraRenderInfo = (usize, usize, Option<(usize, usize)>);

#[derive(Clone, Debug)]
pub struct UndoEntry {
    pub start: usize,
    pub removed: String,
    pub inserted: String,
    pub before_cursor: (usize, usize),
    pub before_anchor: Option<usize>,
    pub after_cursor: (usize, usize),
    pub after_anchor: Option<usize>,
    pub group_id: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LastEditKind {
    None,
    InsertWordChar,
    Backspace,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CharClass {
    Whitespace,
    Word,
    Punctuation,
}

// ---------------------------------------------------------------- ed-09
// Large files: opening a huge file must not freeze the UI thread, so past
// the threshold we read only a bounded preview and mark the buffer
// read-only (nothing is ever written back to the original file).

/// Files larger than this open as a bounded read-only preview, not in full.
pub const LARGE_FILE_THRESHOLD_BYTES: u64 = 32 * 1024 * 1024;
/// How many leading bytes a large-file preview reads.
pub const LARGE_FILE_PREVIEW_BYTES: u64 = 8 * 1024 * 1024;

/// ed-09: how `from_file` should read a file of `total_bytes`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LargeFilePlan {
    /// Read the whole file (the classic path).
    Full,
    /// Read only the first `preview_bytes` of a `total_bytes`-byte file.
    Preview { preview_bytes: usize, total_bytes: u64 },
}

/// Pure decision: at/below the threshold read fully; above it, a preview
/// (never larger than the file itself).
pub fn large_file_plan(total_bytes: u64, threshold: u64, preview_bytes: u64) -> LargeFilePlan {
    if total_bytes <= threshold {
        LargeFilePlan::Full
    } else {
        LargeFilePlan::Preview {
            preview_bytes: (preview_bytes.min(total_bytes)) as usize,
            total_bytes,
        }
    }
}

fn fmt_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

/// Human-readable notice for a truncated preview (tab tooltip / save error).
pub fn preview_notice_text(total_bytes: u64, preview_bytes: usize) -> String {
    format!(
        "large file: showing first {} of {} (read-only)",
        fmt_size(preview_bytes as u64),
        fmt_size(total_bytes)
    )
}

/// Drop a code point split by the preview cut: a partial UTF-8 sequence at
/// the tail (max 3 continuation bytes back), or a lone half of a UTF-16
/// code unit when the file carries a UTF-16 BOM. Pure and byte-exact so the
/// preview always starts from clean bytes and decoding never invents a
/// replacement character at the cut.
pub fn trim_partial_char_tail(bytes: &mut Vec<u8>) {
    let n = bytes.len();
    if n == 0 {
        return;
    }
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        if n % 2 == 1 {
            bytes.pop();
        }
        return;
    }
    let mut i = n - 1;
    let mut scanned = 0usize;
    while scanned < 3 && i > 0 && (bytes[i] & 0xC0) == 0x80 {
        i -= 1;
        scanned += 1;
    }
    let lead = bytes[i];
    let need = if lead & 0x80 == 0 {
        1
    } else if lead & 0xE0 == 0xC0 {
        2
    } else if lead & 0xF0 == 0xE0 {
        3
    } else if lead & 0xF8 == 0xF0 {
        4
    } else {
        1 // invalid byte: lossy decode handles it; never trim further
    };
    if scanned + 1 < need {
        bytes.truncate(i);
    }
}

fn classify_char(ch: char) -> CharClass {
    if ch.is_whitespace() {
        CharClass::Whitespace
    } else if ch.is_alphanumeric() || ch == '_' {
        CharClass::Word
    } else {
        CharClass::Punctuation
    }
}

#[derive(Clone)]
struct CursorSnapshot {
    cursor_line: usize,
    cursor_col: usize,
    selection_anchor: Option<usize>,
    extra_cursors: Vec<(usize, Option<usize>)>,
    edit_version: u64,
}

/// ed-12: Cheap identity of the on-disk file at the moment a buffer last
/// synced with it (load or save). A different current stamp = external change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiskStamp {
    pub mtime: std::time::SystemTime,
    pub len: u64,
}

impl DiskStamp {
    /// ed-12: Pinned state recorded when the user declines a reload of a
    /// DELETED file: no real file can ever carry this stamp (u64::MAX bytes),
    /// so it suppresses the prompt for exactly "still gone".
    pub const DELETED: DiskStamp = DiskStamp {
        mtime: std::time::SystemTime::UNIX_EPOCH,
        len: u64::MAX,
    };
}

/// ed-12: What happened to a buffer's file on disk since it last synced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalChange {
    None,
    Changed,
    Gone,
}

/// ed-12: Policy for a detected change. Acceptance: unmodified buffers
/// auto-reload with no prompt; dirty buffers are only ever prompted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReloadChoice {
    Ignore,
    AutoReload,
    Prompt,
}

/// ed-12: stat a path into a [`DiskStamp`]; None when the file is gone or
/// carries no mtime (then external-change detection for it stays inert).
pub fn stat_stamp(path: &std::path::Path) -> Option<DiskStamp> {
    let md = std::fs::metadata(path).ok()?;
    Some(DiskStamp { mtime: md.modified().ok()?, len: md.len() })
}

/// ed-12: Pure comparison of the saved stamp against the current disk state.
/// A buffer that never synced (saved=None, e.g. untitled or session-restored
/// dirty content) reports `None`: nothing was observed to contradict.
pub fn classify_external_change(saved: Option<DiskStamp>, current: Option<DiskStamp>) -> ExternalChange {
    match (saved, current) {
        (Some(_), None) => ExternalChange::Gone,
        (Some(prev), Some(now)) if prev != now => ExternalChange::Changed,
        _ => ExternalChange::None,
    }
}

/// ed-12: Pure decision table. Clean + changed -> reload silently. Dirty +
/// changed/gone -> prompt, except while the user's last "Keep my version"
/// answer covers exactly the current disk state (no repeat nagging; a NEW
/// external edit changes the stamp and the prompt may fire again).
pub fn reload_choice(
    dirty: bool,
    change: ExternalChange,
    declined: Option<DiskStamp>,
    current: Option<DiskStamp>,
) -> ReloadChoice {
    match change {
        ExternalChange::None => ReloadChoice::Ignore,
        // Clean buffer onto a deleted file: there is nothing to load; keep
        // showing what it has (closing it discards, no data was invented).
        ExternalChange::Gone if !dirty => ReloadChoice::Ignore,
        ExternalChange::Changed if !dirty => ReloadChoice::AutoReload,
        _ => {
            let current_key = current.or(Some(DiskStamp::DELETED));
            if declined.is_some() && declined == current_key {
                ReloadChoice::Ignore
            } else {
                ReloadChoice::Prompt
            }
        }
    }
}

/// Represents a single open document buffer.
pub struct Buffer {
    pub id: usize,
    pub path: Option<PathBuf>,
    pub rope: Rope,
    pub dirty: bool,
    pub cursor_line: usize,
    pub cursor_col: usize,
    pub selection_anchor: Option<usize>,
    pub extra_cursors: Vec<(usize, Option<usize>)>,
    /// Active keyboard/drag column box (ed-07): ((anchor_row, anchor_col),
    /// (end_row, end_col)) in *virtual* (unclamped) line/char coords; each
    /// line's selection is still clamped to its own length. Cleared by any
    /// plain caret op (`prepare_move`) and by `clear_extra_cursors` (Esc).
    column_sel: Option<((usize, usize), (usize, usize))>,
    /// st-07a: open/close state of indentation blocks (pure model in
    /// `crate::editor::fold`). Painting integration is st-07b.
    pub folds: crate::editor::fold::FoldModel,
    /// ed-08: encoding the buffer was read as and must be written back as
    /// (save never silently transcodes). The rope holds decoded text without
    /// a BOM; the BOM/UTF-16 framing lives here and is restored on save.
    pub encoding: Encoding,
    /// ed-09: true while the buffer is a truncated preview of a file too
    /// large to load fully. The original file is never written back.
    pub read_only: bool,
    /// Full size on disk when `read_only` (the preview shows less).
    pub preview_total_bytes: Option<u64>,
    /// ed-12: mtime+size of the file when this buffer last loaded or saved it.
    /// None for untitled buffers and session-restored dirty content (never
    /// observed a sync point, so external-change detection stays silent).
    pub disk_stamp: Option<DiskStamp>,
    /// ed-12: The disk state whose reload prompt the user declined ("Keep my
    /// version"); the same state never prompts again (ed-12).
    pub reload_declined_stamp: Option<DiskStamp>,
    pub bookmarks: std::collections::BTreeSet<usize>,
    pub scroll_y: f32,
    pub scroll_x: f32,
    pub edit_version: u64,
    undo_stack: Vec<UndoEntry>,
    redo_stack: Vec<UndoEntry>,
    soft_undo_stack: Vec<CursorSnapshot>,
    soft_redo_stack: Vec<CursorSnapshot>,
    next_group_id: u64,
    last_edit_kind: LastEditKind,
    clean_undo_len: Option<usize>,
}

impl Buffer {
    pub fn new(id: usize) -> Self {
        Self {
            id,
            path: None,
            rope: Rope::new(),
            dirty: false,
            cursor_line: 0,
            cursor_col: 0,
            selection_anchor: None,
            extra_cursors: Vec::new(),
            column_sel: None,
            folds: Default::default(),
            encoding: Encoding::Utf8,
            bookmarks: std::collections::BTreeSet::new(),
            scroll_y: 0.0,
            scroll_x: 0.0,
            edit_version: 1,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            soft_undo_stack: Vec::new(),
            soft_redo_stack: Vec::new(),
            next_group_id: 1,
            last_edit_kind: LastEditKind::None,
            clean_undo_len: Some(0),
            read_only: false,
            preview_total_bytes: None,
            disk_stamp: None,
            reload_declined_stamp: None,
        }
    }

    pub fn from_file(id: usize, path: PathBuf) -> std::io::Result<Self> {
        Self::from_file_with_policy(id, path, LARGE_FILE_THRESHOLD_BYTES, LARGE_FILE_PREVIEW_BYTES)
    }

    /// ed-09: policy-parameterized `from_file` (thresholds injectable so
    /// tests exercise the preview path with tiny files).
    pub fn from_file_with_policy(
        id: usize,
        path: PathBuf,
        threshold: u64,
        preview_bytes: u64,
    ) -> std::io::Result<Self> {
        // ed-08: read raw bytes and detect the encoding (UTF-8 / UTF-8-BOM /
        // UTF-16LE/BE / EUC-KR / binary) instead of requiring valid UTF-8.
        // ed-09: past `threshold` bytes only the preview is read, so opening
        // a 100 MB file stays bounded (no UI freeze).
        let total = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let (bytes, read_only, preview_total) = match large_file_plan(total, threshold, preview_bytes) {
            LargeFilePlan::Full => (std::fs::read(&path)?, false, None),
            LargeFilePlan::Preview { preview_bytes: cap, total_bytes } => {
                use std::io::Read;
                let mut buf: Vec<u8> = Vec::new();
                std::fs::File::open(&path)?
                    .take(cap as u64)
                    .read_to_end(&mut buf)?;
                trim_partial_char_tail(&mut buf);
                (buf, true, Some(total_bytes))
            }
        };
        let enc = encoding::detect(&bytes);
        if enc == Encoding::Unknown {
            // Keep the pre-ed-08 contract for undecodable binary files:
            // refuse instead of opening a buffer whose save would corrupt it.
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("binary or undecodable file: {}", path.display()),
            ));
        }
        let content = encoding::decode(&bytes, enc);
        // ed-12: remember the exact disk state this content came from.
        let disk_stamp = stat_stamp(&path);
        Ok(Self {
            id,
            path: Some(path),
            disk_stamp,
            reload_declined_stamp: None,
            rope: Rope::from_str(&content),
            dirty: false,
            cursor_line: 0,
            cursor_col: 0,
            selection_anchor: None,
            extra_cursors: Vec::new(),
            column_sel: None,
            folds: Default::default(),
            encoding: enc,
            bookmarks: std::collections::BTreeSet::new(),
            scroll_y: 0.0,
            scroll_x: 0.0,
            edit_version: 1,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            soft_undo_stack: Vec::new(),
            soft_redo_stack: Vec::new(),
            next_group_id: 1,
            last_edit_kind: LastEditKind::None,
            clean_undo_len: Some(0),
            read_only,
            preview_total_bytes: preview_total,
        })
    }

    /// ed-09: read-only buffers (large-file previews) refuse every write
    /// back to the original file.
    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    fn snapshot_cursor_state(&self) -> CursorSnapshot {
        CursorSnapshot {
            cursor_line: self.cursor_line,
            cursor_col: self.cursor_col,
            selection_anchor: self.selection_anchor,
            extra_cursors: self.extra_cursors.clone(),
            edit_version: self.edit_version,
        }
    }

    fn restore_cursor_state(&mut self, snap: CursorSnapshot) {
        self.cursor_line = snap.cursor_line.min(self.rope.len_lines().saturating_sub(1));
        self.cursor_col = snap.cursor_col.min(self.line_len_chars(self.cursor_line));
        let max_c = self.rope.len_chars();
        self.selection_anchor = snap.selection_anchor.map(|a| a.min(max_c));
        self.extra_cursors = snap
            .extra_cursors
            .into_iter()
            .map(|(c, a)| (c.min(max_c), a.map(|x| x.min(max_c))))
            .collect();
    }

    pub fn push_soft_undo(&mut self) {
        let snap = self.snapshot_cursor_state();
        self.soft_undo_stack.push(snap);
        if self.soft_undo_stack.len() > 64 {
            self.soft_undo_stack.remove(0);
        }
        self.soft_redo_stack.clear();
    }

    /// Sublime Text `Ctrl+U` (`soft_undo`): steps back through cursor/selection history before falling back to `undo`.
    pub fn soft_undo(&mut self) -> bool {
        let ev = self.edit_version;
        if let Some(snap) = self.soft_undo_stack.pop_if(|top| top.edit_version == ev) {
            let cur = self.snapshot_cursor_state();
            self.soft_redo_stack.push(cur);
            self.restore_cursor_state(snap);
            return true;
        }
        self.undo()
    }

    /// Sublime Text `Ctrl+Shift+U` (`soft_redo`): steps forward through cursor/selection history before falling back to `redo`.
    pub fn soft_redo(&mut self) -> bool {
        let ev = self.edit_version;
        if let Some(snap) = self.soft_redo_stack.pop_if(|top| top.edit_version == ev) {
            let cur = self.snapshot_cursor_state();
            self.soft_undo_stack.push(cur);
            self.restore_cursor_state(snap);
            return true;
        }
        self.redo()
    }

    pub fn mark_session_dirty(&mut self, dirty: bool) {
        self.dirty = dirty;
        self.clean_undo_len = if dirty { None } else { Some(self.undo_stack.len()) };
        self.edit_version += 1;
    }

    pub fn title(&self) -> String {
        let name = self
            .path
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("untitled");
        if self.read_only {
            // ed-09: visible notice that this tab is a truncated preview.
            format!("{name} [read-only]")
        } else if self.dirty {
            format!("{name} *")
        } else {
            name.to_string()
        }
    }

    pub fn cursor_char_idx(&self) -> usize {
        let line_idx = self.cursor_line.min(self.rope.len_lines().saturating_sub(1));
        let line_start = self.rope.line_to_char(line_idx);
        let line_len = self.line_len_chars(line_idx);
        line_start + self.cursor_col.min(line_len)
    }

    fn set_cursor_from_char_idx(&mut self, idx: usize) {
        self.column_sel = None; // caret reposition leaves column mode (ed-07)
        let clamped = idx.min(self.rope.len_chars());
        self.cursor_line = self.rope.char_to_line(clamped);
        let line_start = self.rope.line_to_char(self.cursor_line);
        self.cursor_col = (clamped - line_start).min(self.line_len_chars(self.cursor_line));
    }

    fn line_len_chars(&self, line_idx: usize) -> usize {
        if line_idx >= self.rope.len_lines() {
            return 0;
        }
        let line = self.rope.line(line_idx);
        let mut len = line.len_chars();
        if len > 0 && line.char(len - 1) == '\n' {
            len -= 1;
            if len > 0 && line.char(len - 1) == '\r' {
                len -= 1;
            }
        }
        len
    }

    pub fn selected_range(&self) -> Option<(usize, usize)> {
        let anchor = self.selection_anchor?;
        let cursor = self.cursor_char_idx();
        if anchor == cursor {
            None
        } else if anchor < cursor {
            Some((anchor, cursor))
        } else {
            Some((cursor, anchor))
        }
    }

    fn prepare_move(&mut self, extend: bool) {
        self.last_edit_kind = LastEditKind::None;
        // Any plain caret operation ends column-box keyboard state (ed-07);
        // box ops go through select_column_box and re-arm it themselves.
        self.column_sel = None;
        if extend {
            if self.selection_anchor.is_none() {
                self.selection_anchor = Some(self.cursor_char_idx());
            }
        } else {
            self.selection_anchor = None;
        }
    }

    pub fn clear_extra_cursors(&mut self) -> bool {
        self.column_sel = None; // Esc leaves column mode too (ed-07)
        if self.extra_cursors.is_empty() {
            false
        } else {
            self.extra_cursors.clear();
            true
        }
    }

    pub fn cursor_count(&self) -> usize {
        1 + self.extra_cursors.len()
    }

    fn all_cursors_sorted(&self) -> Vec<(usize, Option<usize>, bool)> {
        let mut all = Vec::with_capacity(1 + self.extra_cursors.len());
        all.push((self.cursor_char_idx(), self.selection_anchor, true));
        for &(c, a) in &self.extra_cursors {
            all.push((c, a, false));
        }
        all.sort_by_key(|&(c, a, _)| a.map_or(c, |anc| anc.min(c)));
        all
    }

    fn apply_cursors_list(&mut self, list: Vec<(usize, Option<usize>, bool)>) {
        let len = self.rope.len_chars();
        let mut deduped: Vec<(usize, Option<usize>, bool)> = Vec::with_capacity(list.len());
        for (c, a, is_prim) in list {
            let c = c.min(len);
            let a = a.map(|v| v.min(len)).filter(|&v| v != c);
            if let Some(last) = deduped.last_mut() {
                let (lc, la, lprim) = *last;
                let (ls, le) = la.map_or((lc, lc), |x| (x.min(lc), x.max(lc)));
                let (cs, ce) = a.map_or((c, c), |x| (x.min(c), x.max(c)));
                let overlaps = if ls == le && cs == ce {
                    ls == cs
                } else {
                    cs < le && ce > ls
                };
                if overlaps {
                    last.2 = lprim || is_prim;
                    continue;
                }
            }
            deduped.push((c, a, is_prim));
        }
        let prim_idx = deduped.iter().position(|x| x.2).unwrap_or(0);
        let (pc, pa, _) = deduped[prim_idx];
        self.selection_anchor = pa;
        self.set_cursor_from_char_idx(pc);
        self.extra_cursors = deduped
            .into_iter()
            .enumerate()
            .filter(|&(i, _)| i != prim_idx)
            .map(|(_, (c, a, _))| (c, a))
            .collect();
        // Any caret operation other than (re)building a box leaves column mode
        // (ed-07); select_column_box re-arms the state right after this call.
        self.column_sel = None;
    }

    pub fn add_cursor_at_line_byte(&mut self, line: usize, byte_in_line: usize) {
        self.last_edit_kind = LastEditKind::None;
        let max_line = self.rope.len_lines().saturating_sub(1);
        let target_line = line.min(max_line);
        let line_str = self.rope.line(target_line).to_string();
        let trimmed_len = line_str.trim_end_matches(['\r', '\n']).len();
        let mut clamped_byte = byte_in_line.min(trimmed_len);
        while clamped_byte > 0 && !line_str.is_char_boundary(clamped_byte) {
            clamped_byte -= 1;
        }
        let col_chars = line_str[..clamped_byte].chars().count();
        let new_idx = self.rope.line_to_char(target_line) + col_chars;
        let mut list = self.all_cursors_sorted();
        // ed-06: Ctrl+Click on a spot that already holds a bare cursor removes it
        // (Sublime toggle, and what the manual documents). The last remaining
        // cursor can never be clicked away; removing the primary one hands primary
        // status to the topmost survivor.
        if let Some(pos) = list
            .iter()
            .position(|&(c, a, _)| !a.is_some_and(|anc| anc != c) && c == new_idx)
        {
            if list.len() == 1 {
                return;
            }
            list.remove(pos);
            self.apply_cursors_list(list);
            return;
        }
        list.push((new_idx, None, false));
        list.sort_by_key(|&(c, a, _)| a.map_or(c, |anc| anc.min(c)));
        self.apply_cursors_list(list);
    }

    pub fn select_next_occurrence(&mut self) -> bool {
        self.push_soft_undo();
        let primary_sel = self
            .selected_range()
            .map(|(s, e)| self.rope.slice(s..e).to_string());
        let Some(query) = primary_sel.filter(|s| !s.is_empty() && !s.contains('\n')) else {
            self.select_word_at_cursor();
            return self.selected_range().is_some();
        };
        let last_end = self
            .all_cursors_sorted()
            .iter()
            .map(|&(c, a, _)| a.map_or(c, |anc| anc.max(c)))
            .max()
            .unwrap_or(0);
        self.add_occurrence_after(&query, last_end)
    }

    /// First occurrence of `query` at/after `from_byte`, wrapping to the document
    /// head when there is none left (st-02: the wrap Ctrl+D already promises).
    fn find_occurrence_wrapped(hay: &str, query: &str, from_byte: usize) -> Option<usize> {
        hay[from_byte..]
            .find(query)
            .map(|off| from_byte + off)
            .or_else(|| hay[..from_byte].find(query))
    }

    /// Adds the next occurrence of `query` at/after char `from_char` as a new
    /// selection (primary status untouched).
    fn add_occurrence_after(&mut self, query: &str, from_char: usize) -> bool {
        let mut list = self.all_cursors_sorted();
        let hay = self.rope.to_string();
        let start_byte = self.rope.char_to_byte(from_char.min(self.rope.len_chars()));
        if let Some(abs_b) = Self::find_occurrence_wrapped(&hay, query, start_byte) {
            let cs = self.rope.byte_to_char(abs_b);
            let ce = cs + query.chars().count();
            list.push((ce, Some(cs), false));
            list.sort_by_key(|&(c, a, _)| a.map_or(c, |anc| anc.min(c)));
            self.apply_cursors_list(list);
            true
        } else {
            false
        }
    }

    /// Sublime Text `find_under_expand_skip` (Ctrl+K Ctrl+D, st-02): keeps every
    /// existing selection and adds the occurrence *after* the next one - the
    /// closest match past the last selection is skipped. A bare caret with no
    /// usable selection behaves like the first Ctrl+D press (select the word).
    /// Soft-undo (Ctrl+U) snapshots before the jump, like Ctrl+D does.
    pub fn skip_next_occurrence(&mut self) -> bool {
        self.push_soft_undo();
        let primary_sel = self
            .selected_range()
            .map(|(s, e)| self.rope.slice(s..e).to_string());
        let Some(query) = primary_sel.filter(|s| !s.is_empty() && !s.contains('\n')) else {
            self.select_word_at_cursor();
            return self.selected_range().is_some();
        };
        let last_end = self
            .all_cursors_sorted()
            .iter()
            .map(|&(c, a, _)| a.map_or(c, |anc| anc.max(c)))
            .max()
            .unwrap_or(0);
        let hay = self.rope.to_string();
        let start_byte = self.rope.char_to_byte(last_end.min(self.rope.len_chars()));
        // The match Ctrl+D would have added is the one we skip over; take the
        // one after it. query is non-empty so the scan always advances.
        let Some(skipped) = Self::find_occurrence_wrapped(&hay, &query, start_byte) else {
            return false;
        };
        let after_skipped = self.rope.byte_to_char((skipped + query.len()).min(hay.len()));
        self.add_occurrence_after(&query, after_skipped)
    }

    pub fn select_all_occurrences(&mut self) -> usize {
        if self.selected_range().is_none() {
            self.select_word_at_cursor();
        }
        let primary_sel = self
            .selected_range()
            .map(|(s, e)| self.rope.slice(s..e).to_string());
        let Some(query) = primary_sel else {
            return 0;
        };
        self.select_all_matching_query(&query)
    }

    /// Selects every occurrence of `query` in the buffer as multi-cursors/selections.
    pub fn select_all_matching_query(&mut self, query: &str) -> usize {
        self.select_all_matching_opts(query, &search::SearchOptions::literal(true))
    }

    /// Like `select_all_matching_query`, honoring full search options.
    pub fn select_all_matching_opts(&mut self, query: &str, opts: &search::SearchOptions) -> usize {
        let matches = match search::find_all(&self.rope.to_string(), query, opts) {
            Ok(m) => m,
            Err(_) => return 0,
        };
        let list: Vec<(usize, Option<usize>, bool)> = matches
            .iter()
            .enumerate()
            .map(|(i, m)| (m.end, Some(m.start), i == 0))
            .collect();
        let count = list.len();
        if count > 0 {
            self.apply_cursors_list(list);
        }
        count
    }

    /// Returns render-byte ranges `(start, end)` of `query` within `[start_line..=end_line]`.
    // h-02b: exercised in cfg(test) only (ssh-01 scrollback-search core proof).
    #[cfg(test)]
    pub fn find_ranges_in_lines(
        &self,
        query: &str,
        start_line: usize,
        end_line: usize,
        limit: usize,
        case_sensitive: bool,
    ) -> Vec<(usize, usize)> {
        self.find_ranges_in_lines_opts(
            query,
            start_line,
            end_line,
            limit,
            &search::SearchOptions::literal(case_sensitive),
        )
    }

    /// Like `find_ranges_in_lines`, honoring full search options (regex,
    /// whole word). An invalid regex pattern highlights nothing.
    pub fn find_ranges_in_lines_opts(
        &self,
        query: &str,
        start_line: usize,
        end_line: usize,
        limit: usize,
        opts: &search::SearchOptions,
    ) -> Vec<(usize, usize)> {
        if query.is_empty() || self.rope.len_chars() == 0 {
            return Vec::new();
        }
        let lc = self.rope.len_lines();
        if start_line >= lc {
            return Vec::new();
        }
        let end_l = end_line.min(lc - 1);
        let mut out = Vec::new();
        for l in start_line..=end_l {
            let line_char_start = self.rope.line_to_char(l);
            let raw_s = self.rope.line(l).to_string();
            let line_matches = match search::find_all(&raw_s, query, opts) {
                Ok(m) => m,
                Err(_) => return out,
            };
            if line_matches.is_empty() {
                continue;
            }
            let base_rb = self.char_idx_to_render_byte(line_char_start);
            let mut raw_char_it = raw_s.chars();
            let mut raw_char_pos = 0_usize;
            let mut raw_render_off = 0_usize;
            let mut advance_render_off = |target_c: usize| -> usize {
                while raw_char_pos < target_c {
                    if let Some(ch) = raw_char_it.next() {
                        if ch != '\r' {
                            raw_render_off += ch.len_utf8();
                        }
                        raw_char_pos += 1;
                    } else {
                        break;
                    }
                }
                raw_render_off
            };
            for m in line_matches {
                let rs = base_rb + advance_render_off(m.start);
                let re = base_rb + advance_render_off(m.end);
                out.push((rs, re));
                if out.len() >= limit {
                    return out;
                }
            }
        }
        out
    }

    /// Splits the current selection into one cursor at the end of each selected line (Ctrl+Shift+L).
    pub fn split_selection_into_lines(&mut self) -> usize {
        self.push_soft_undo();
        let Some((s, e)) = self.selected_range() else {
            return self.cursor_count();
        };
        let start_line = self.rope.char_to_line(s);
        let mut end_line = self.rope.char_to_line(e);
        if end_line > start_line && e == self.rope.line_to_char(end_line) {
            end_line -= 1;
        }
        let mut list = Vec::with_capacity(end_line - start_line + 1);
        for line in start_line..=end_line {
            let line_end = self.rope.line_to_char(line) + self.line_len_chars(line);
            let is_primary = line == end_line;
            list.push((line_end, None, is_primary));
        }
        let count = list.len();
        self.apply_cursors_list(list);
        count
    }

    fn move_cursors_multi<F>(&mut self, extend: bool, mut target_fn: F)
    where
        F: FnMut(&Self, usize) -> usize,
    {
        let mut list = self.all_cursors_sorted();
        for item in &mut list {
            if extend {
                if item.1.is_none() {
                    item.1 = Some(item.0);
                }
            } else {
                item.1 = None;
            }
            item.0 = target_fn(self, item.0);
        }
        self.apply_cursors_list(list);
    }

    pub fn extra_render_info(&self, preedit_len: usize, raw_render_cbyte: usize) -> Vec<ExtraRenderInfo> {
        if self.extra_cursors.is_empty() {
            return Vec::new();
        }
        let max_c = self.rope.len_chars();
        let has_cr = self.rope.chunks().any(|c| c.contains('\r'));
        let to_rbyte = |char_idx: usize| -> usize {
            if has_cr {
                self.char_idx_to_render_byte(char_idx)
            } else {
                self.rope.char_to_byte(char_idx.min(max_c))
            }
        };
        self.extra_cursors
            .iter()
            .map(|&(c, a)| {
                let c = c.min(max_c);
                let line = self.rope.char_to_line(c);
                let line_start_b = to_rbyte(self.rope.line_to_char(line));
                let mut cb = to_rbyte(c);
                if preedit_len > 0 && cb >= raw_render_cbyte {
                    cb += preedit_len;
                }
                let byte_in_line = cb.saturating_sub(line_start_b);
                let sel = a.and_then(|anc| {
                    let anc = anc.min(max_c);
                    if anc == c {
                        None
                    } else {
                        let (sc, ec) = if anc < c { (anc, c) } else { (c, anc) };
                        let mut sb = to_rbyte(sc);
                        let mut eb = to_rbyte(ec);
                        if preedit_len > 0 {
                            if sb >= raw_render_cbyte {
                                sb += preedit_len;
                            }
                            if eb >= raw_render_cbyte {
                                eb += preedit_len;
                            }
                        }
                        Some((sb, eb))
                    }
                });
                (line, byte_in_line, sel)
            })
            .collect()
    }

    fn alloc_group_id(&mut self, kind: LastEditKind) -> u64 {
        if kind != LastEditKind::None && kind == self.last_edit_kind {
            if let Some(last) = self.undo_stack.last() {
                return last.group_id;
            }
        }
        let id = self.next_group_id;
        self.next_group_id += 1;
        self.last_edit_kind = kind;
        id
    }

    fn update_dirty_from_undo(&mut self) {
        self.dirty = self.clean_undo_len != Some(self.undo_stack.len());
    }

    fn push_undo_entry(
        &mut self,
        start: usize,
        removed: String,
        inserted: String,
        before_cursor: (usize, usize),
        before_anchor: Option<usize>,
        group_id: u64,
    ) {
        if self.clean_undo_len.is_some_and(|cl| cl > self.undo_stack.len()) {
            self.clean_undo_len = None;
        }
        self.redo_stack.clear();
        self.undo_stack.push(UndoEntry {
            start,
            removed,
            inserted,
            before_cursor,
            before_anchor,
            after_cursor: (self.cursor_line, self.cursor_col),
            after_anchor: self.selection_anchor,
            group_id,
        });
        self.edit_version += 1;
        self.update_dirty_from_undo();
    }

    fn delete_selection_with_group(&mut self, group_id: Option<u64>) -> bool {
        if let Some((start, end)) = self.selected_range() {
            let before_cursor = (self.cursor_line, self.cursor_col);
            let before_anchor = self.selection_anchor;
            let removed = self.rope.slice(start..end).to_string();
            self.rope.remove(start..end);
            self.selection_anchor = None;
            self.set_cursor_from_char_idx(start);
            self.dirty = true;
            let gid = group_id.unwrap_or_else(|| self.alloc_group_id(LastEditKind::None));
            self.push_undo_entry(start, removed, String::new(), before_cursor, before_anchor, gid);
            true
        } else {
            self.selection_anchor = None;
            false
        }
    }

    fn delete_selection(&mut self) -> bool {
        self.delete_selection_with_group(None)
    }

    pub fn undo(&mut self) -> bool {
        self.last_edit_kind = LastEditKind::None;
        self.extra_cursors.clear();
        let Some(top_gid) = self.undo_stack.last().map(|e| e.group_id) else {
            return false;
        };
        let mut last_cursor = None;
        let mut last_anchor = None;
        while self.undo_stack.last().is_some_and(|e| e.group_id == top_gid) {
            let entry = self.undo_stack.pop().unwrap();
            let ins_chars = entry.inserted.chars().count();
            if ins_chars > 0 {
                self.rope.remove(entry.start..(entry.start + ins_chars));
            }
            if !entry.removed.is_empty() {
                self.rope.insert(entry.start, &entry.removed);
            }
            last_cursor = Some(entry.before_cursor);
            last_anchor = entry.before_anchor;
            self.redo_stack.push(entry);
        }
        if let Some((line, col)) = last_cursor {
            self.cursor_line = line.min(self.rope.len_lines().saturating_sub(1));
            self.cursor_col = col.min(self.line_len_chars(self.cursor_line));
            self.selection_anchor = last_anchor.map(|a| a.min(self.rope.len_chars()));
        }
        self.edit_version += 1;
        self.update_dirty_from_undo();
        true
    }

    pub fn redo(&mut self) -> bool {
        self.last_edit_kind = LastEditKind::None;
        self.extra_cursors.clear();
        let Some(top_gid) = self.redo_stack.last().map(|e| e.group_id) else {
            return false;
        };
        let mut last_cursor = None;
        let mut last_anchor = None;
        while self.redo_stack.last().is_some_and(|e| e.group_id == top_gid) {
            let entry = self.redo_stack.pop().unwrap();
            let rem_chars = entry.removed.chars().count();
            if rem_chars > 0 {
                self.rope.remove(entry.start..(entry.start + rem_chars));
            }
            if !entry.inserted.is_empty() {
                self.rope.insert(entry.start, &entry.inserted);
            }
            last_cursor = Some(entry.after_cursor);
            last_anchor = entry.after_anchor;
            self.undo_stack.push(entry);
        }
        if let Some((line, col)) = last_cursor {
            self.cursor_line = line.min(self.rope.len_lines().saturating_sub(1));
            self.cursor_col = col.min(self.line_len_chars(self.cursor_line));
            self.selection_anchor = last_anchor.map(|a| a.min(self.rope.len_chars()));
        }
        self.edit_version += 1;
        self.update_dirty_from_undo();
        true
    }

    pub fn select_all(&mut self) {
        self.last_edit_kind = LastEditKind::None;
        self.extra_cursors.clear();
        self.selection_anchor = Some(0);
        self.set_cursor_from_char_idx(self.rope.len_chars());
    }

    pub fn selected_text(&self) -> Option<String> {
        if self.extra_cursors.is_empty() {
            let (start, end) = self.selected_range()?;
            return Some(self.rope.slice(start..end).to_string());
        }
        let mut parts = Vec::new();
        for (c, a, _) in self.all_cursors_sorted() {
            if let Some(anc) = a {
                if anc != c {
                    let (s, e) = if anc < c { (anc, c) } else { (c, anc) };
                    parts.push(self.rope.slice(s..e).to_string());
                }
            }
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join("\n"))
        }
    }

    pub fn cut_selected_text(&mut self) -> Option<String> {
        let text = self.selected_text()?;
        self.delete_selection();
        Some(text)
    }

    /// True when any caret (primary or extra) currently holds a selection.
    fn any_selection(&self) -> bool {
        self.all_cursors_sorted()
            .iter()
            .any(|&(c, a, _)| a.is_some_and(|anc| anc != c))
    }

    fn insert_multi_cursor_with<F>(&mut self, kind: LastEditKind, mut text_for_cursor: F)
    where
        F: FnMut(usize) -> String,
    {
        let gid = self.alloc_group_id(kind);
        let before_cursor = (self.cursor_line, self.cursor_col);
        let before_anchor = self.selection_anchor;
        let mut list = self.all_cursors_sorted();
        let texts: Vec<String> = (0..list.len()).map(&mut text_for_cursor).collect();
        for i in (0..list.len()).rev() {
            let (c, a, _) = list[i];
            let (ds, de) = a.map_or((c, c), |anc| (anc.min(c), anc.max(c)));
            let removed = if ds < de {
                let r = self.rope.slice(ds..de).to_string();
                self.rope.remove(ds..de);
                r
            } else {
                String::new()
            };
            let ins = &texts[i];
            let ins_chars = ins.chars().count();
            if !ins.is_empty() {
                self.rope.insert(ds, ins);
            }
            self.push_undo_entry(ds, removed, ins.clone(), before_cursor, before_anchor, gid);
            let delta = ins_chars as isize - (de - ds) as isize;
            list[i].0 = ds + ins_chars;
            list[i].1 = None;
            for item in list.iter_mut().skip(i + 1) {
                item.0 = (item.0 as isize + delta).max(0) as usize;
                if let Some(anc) = item.1 {
                    item.1 = Some((anc as isize + delta).max(0) as usize);
                }
            }
        }
        self.apply_cursors_list(list);
        if let Some(last) = self.undo_stack.last_mut() {
            last.after_cursor = (self.cursor_line, self.cursor_col);
            last.after_anchor = self.selection_anchor;
        }
    }

    pub fn paste_str(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        // ed-03: every paste is one undo step; even a single-character paste
        // must never merge into the group of just-typed characters.
        self.last_edit_kind = LastEditKind::None;
        if !self.extra_cursors.is_empty() {
            let mut lines: Vec<&str> = s
                .split('\n')
                .map(|l| l.strip_suffix('\r').unwrap_or(l))
                .collect();
            let cursor_count = 1 + self.extra_cursors.len();
            // st-03: full-line copies put a trailing '\n' on the clipboard
            // (Ctrl+C with no selection does); that trailing newline is a line
            // terminator, not a spare line - dropping it keeps "N lines, N
            // cursors" honest and one line still lands per cursor (Sublime).
            if matches!(lines.last(), Some(&"")) && lines.len() == cursor_count + 1 {
                lines.pop();
            }
            if lines.len() == cursor_count {
                // one undo step per paste (ed-03): never group a paste with typing
                self.insert_multi_cursor_with(LastEditKind::None, |i| lines[i].to_string());
                return;
            }
        }
        self.insert_str(s);
    }

    /// Sublime Text `Ctrl+Shift+V` (`paste_and_indent`): aligns pasted lines to the cursor line's indentation.
    pub fn paste_and_indent(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        // ed-03: paste = one undo step (see paste_str).
        self.last_edit_kind = LastEditKind::None;
        if !self.extra_cursors.is_empty() {
            self.paste_str(s);
            return;
        }
        let line_idx = self.cursor_line.min(self.rope.len_lines().saturating_sub(1));
        let line_text = self.get_line_text(line_idx).unwrap_or_default();
        let target_indent: String = line_text
            .chars()
            .take_while(|&c| c == ' ' || c == '\t')
            .collect();
        let lines: Vec<&str> = s
            .split('\n')
            .map(|l| l.strip_suffix('\r').unwrap_or(l))
            .collect();
        if lines.len() <= 1 {
            self.insert_str(s);
            return;
        }
        let min_indent = lines
            .iter()
            .filter(|l| !l.trim().is_empty())
            .map(|l| l.chars().take_while(|&c| c == ' ' || c == '\t').count())
            .min()
            .unwrap_or(0);
        let at_line_indent_only = line_text
            .chars()
            .take(self.cursor_col)
            .all(|c| c == ' ' || c == '\t');
        let mut adjusted = String::with_capacity(s.len() + lines.len() * target_indent.len());
        for (i, raw_line) in lines.iter().enumerate() {
            if i > 0 {
                adjusted.push('\n');
            }
            if raw_line.trim().is_empty() {
                continue;
            }
            let stripped: String = raw_line.chars().skip(min_indent).collect();
            if i > 0 || !at_line_indent_only {
                if i > 0 {
                    adjusted.push_str(&target_indent);
                }
            } else {
                // First line when cursor is only preceded by whitespace already has target_indent
            }
            adjusted.push_str(&stripped);
        }
        self.insert_str(&adjusted);
    }

    pub fn insert_str(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        if !self.extra_cursors.is_empty() {
            // ed-06: typing at all carets groups exactly like single-caret typing
            // (a typed word is one undo step); replacements and pastes stay alone.
            let is_single_word_char = s.chars().count() == 1
                && s.chars().next().is_some_and(|c| !c.is_whitespace());
            let kind = if is_single_word_char && !self.any_selection() {
                LastEditKind::InsertWordChar
            } else {
                LastEditKind::None
            };
            self.insert_multi_cursor_with(kind, |_| s.to_string());
            return;
        }
        let is_single_word_char = s.chars().count() == 1
            && s.chars().next().is_some_and(|c| !c.is_whitespace());
        let kind = if is_single_word_char && self.selected_range().is_none() {
            LastEditKind::InsertWordChar
        } else {
            LastEditKind::None
        };
        let gid = self.alloc_group_id(kind);
        self.delete_selection_with_group(Some(gid));
        let before_cursor = (self.cursor_line, self.cursor_col);
        let before_anchor = self.selection_anchor;
        let idx = self.cursor_char_idx();
        self.rope.insert(idx, s);
        let added_chars = s.chars().count();
        self.set_cursor_from_char_idx(idx + added_chars);
        self.dirty = true;
        self.push_undo_entry(idx, String::new(), s.to_string(), before_cursor, before_anchor, gid);
    }

    pub fn insert_typing_str(&mut self, s: &str) {
        let mut chars = s.chars();
        let Some(ch) = chars.next() else {
            return;
        };
        if chars.next().is_some() {
            self.insert_str(s);
            return;
        }
        let pair = match ch {
            '(' => Some(('(', ')')),
            '[' => Some(('[', ']')),
            '{' => Some(('{', '}')),
            '"' => Some(('"', '"')),
            '\'' => Some(('\'', '\'')),
            '`' => Some(('`', '`')),
            _ => None,
        };
        if !self.extra_cursors.is_empty() {
            // ed-11: overtype at ALL carets. Typing a closing bracket/quote
            // used to fall through to a plain insert whenever extra cursors
            // existed, so `)` typed at `f(x|)` x N produced `f(x))` everywhere
            // instead of hopping over the existing closer like the single-
            // caret path does. Same rule per caret: a bare caret with the
            // typed closer right after it hops; every other caret gets the
            // character plain (replacing any selection), like insert_str.
            if matches!(ch, ')' | ']' | '}' | '"' | '\'' | '`') {
                let len = self.rope.len_chars();
                let mut list = self.all_cursors_sorted();
                let any_hop = list.iter().any(|(c, a, _)| {
                    a.is_none_or(|anc| anc == *c) && *c < len && self.rope.char(*c) == ch
                });
                if any_hop {
                    let gid = self.alloc_group_id(LastEditKind::None);
                    let before_cursor = (self.cursor_line, self.cursor_col);
                    let before_anchor = self.selection_anchor;
                    let ch_s = ch.to_string();
                    for i in (0..list.len()).rev() {
                        let (c, a, _) = list[i];
                        let has_sel = a.is_some_and(|anc| anc != c);
                        if !has_sel && c < len && self.rope.char(c) == ch {
                            list[i].0 = c + 1;
                            list[i].1 = None;
                        } else {
                            let (ds, de) = a.map_or((c, c), |anc| (anc.min(c), anc.max(c)));
                            let removed = if ds < de {
                                let s = self.rope.slice(ds..de).to_string();
                                self.rope.remove(ds..de);
                                s
                            } else {
                                String::new()
                            };
                            self.rope.insert(ds, &ch_s);
                            self.push_undo_entry(ds, removed, ch_s.clone(), before_cursor, before_anchor, gid);
                            list[i].0 = ds + 1;
                            list[i].1 = None;
                            let delta = 1isize - (de - ds) as isize;
                            for item in list.iter_mut().skip(i + 1) {
                                item.0 = (item.0 as isize + delta).max(0) as usize;
                                if let Some(ap) = item.1 {
                                    item.1 = Some((ap as isize + delta).max(0) as usize);
                                }
                            }
                        }
                    }
                    self.apply_cursors_list(list);
                    if let Some(last) = self.undo_stack.last_mut() {
                        last.after_cursor = (self.cursor_line, self.cursor_col);
                        last.after_anchor = self.selection_anchor;
                    }
                    return;
                }
            }
            if let Some((open_c, close_c)) = pair {
                // ed-06: typing at all carets runs the SAME auto-close rule at
                // every caret, judged in that caret's own context: a selection is
                // surrounded, a bare caret in a pair-friendly spot gets `()`, and
                // anywhere else the typed character lands plain. (Was: the context
                // was judged only at the primary caret and applied everywhere, and
                // bare carets got nothing at all whenever another caret held a
                // selection - the typed character silently vanished there.)
                let gid = self.alloc_group_id(LastEditKind::None);
                let before_cursor = (self.cursor_line, self.cursor_col);
                let before_anchor = self.selection_anchor;
                let open_s = open_c.to_string();
                let close_s = close_c.to_string();
                let pair_s = format!("{open_c}{close_c}");
                let mut list = self.all_cursors_sorted();
                for i in (0..list.len()).rev() {
                    let (c, a, _) = list[i];
                    let delta = if let Some(anc) = a.filter(|&anc| anc != c) {
                        let (start, end) = (anc.min(c), anc.max(c));
                        self.rope.insert(end, &close_s);
                        self.rope.insert(start, &open_s);
                        self.push_undo_entry(end, String::new(), close_s.clone(), before_cursor, before_anchor, gid);
                        self.push_undo_entry(start, String::new(), open_s.clone(), before_cursor, before_anchor, gid);
                        if anc <= c {
                            list[i].1 = Some(start + 1);
                            list[i].0 = end + 1;
                        } else {
                            list[i].1 = Some(end + 1);
                            list[i].0 = start + 1;
                        }
                        2
                    } else if self.pair_allowed_at(c, open_c) {
                        self.rope.insert(c, &pair_s);
                        self.push_undo_entry(c, String::new(), pair_s.clone(), before_cursor, before_anchor, gid);
                        list[i].0 = c + 1;
                        list[i].1 = None;
                        2
                    } else {
                        self.rope.insert(c, &open_s);
                        self.push_undo_entry(c, String::new(), open_s.clone(), before_cursor, before_anchor, gid);
                        list[i].0 = c + 1;
                        list[i].1 = None;
                        1
                    };
                    for item in list.iter_mut().skip(i + 1) {
                        item.0 += delta;
                        if let Some(ap) = item.1 {
                            item.1 = Some(ap + delta);
                        }
                    }
                }
                self.apply_cursors_list(list);
                if let Some(last) = self.undo_stack.last_mut() {
                    last.after_cursor = (self.cursor_line, self.cursor_col);
                    last.after_anchor = self.selection_anchor;
                }
                return;
            }
            self.insert_str(s);
            return;
        }
        // 1. Surround selection with pair
        if let (Some((open_c, close_c)), Some((start, end))) = (pair, self.selected_range()) {
            let gid = self.alloc_group_id(LastEditKind::None);
            let before_cursor = (self.cursor_line, self.cursor_col);
            let before_anchor = self.selection_anchor;
            let was_forward = before_anchor.is_none_or(|a| a <= self.cursor_char_idx());
            let open_s = open_c.to_string();
            let close_s = close_c.to_string();
            self.rope.insert(end, &close_s);
            self.rope.insert(start, &open_s);
            self.push_undo_entry(end, String::new(), close_s, before_cursor, before_anchor, gid);
            if was_forward {
                self.selection_anchor = Some(start + 1);
                self.set_cursor_from_char_idx(end + 1);
            } else {
                self.selection_anchor = Some(end + 1);
                self.set_cursor_from_char_idx(start + 1);
            }
            self.push_undo_entry(start, String::new(), open_s, before_cursor, before_anchor, gid);
            return;
        }
        // 2. Overtype closing bracket/quote if already right after cursor
        if self.selected_range().is_none() && matches!(ch, ')' | ']' | '}' | '"' | '\'' | '`') {
            let idx = self.cursor_char_idx();
            if idx < self.rope.len_chars() && self.rope.char(idx) == ch {
                self.last_edit_kind = LastEditKind::None;
                self.set_cursor_from_char_idx(idx + 1);
                return;
            }
        }
        // 3. Auto-pair opening bracket/quote
        if self.selected_range().is_none() {
            if let Some((open_c, close_c)) = pair {
                let idx = self.cursor_char_idx();
                if self.pair_allowed_at(idx, open_c) {
                    let gid = self.alloc_group_id(LastEditKind::None);
                    let before_cursor = (self.cursor_line, self.cursor_col);
                    let before_anchor = self.selection_anchor;
                    let inserted = format!("{open_c}{close_c}");
                    self.rope.insert(idx, &inserted);
                    self.set_cursor_from_char_idx(idx + 1);
                    self.push_undo_entry(idx, String::new(), inserted, before_cursor, before_anchor, gid);
                    return;
                }
            }
        }
        self.insert_str(s);
    }

    /// Auto-pair context rule (shared by the single- and multi-caret typing
    /// paths): quotes only pair out at a word boundary, and an opening token
    /// only pairs when nothing glues to its right.
    fn pair_allowed_at(&self, pos: usize, open_c: char) -> bool {
        let len = self.rope.len_chars();
        let prev_ok = if matches!(open_c, '\'' | '"' | '`') {
            pos == 0 || {
                let p = self.rope.char(pos - 1);
                !p.is_alphanumeric() && p != '_' && p != open_c
            }
        } else {
            true
        };
        let next_ok = pos >= len || {
            let n = self.rope.char(pos);
            n.is_whitespace() || matches!(n, ')' | ']' | '}' | ',' | ';' | ':')
        };
        prev_ok && next_ok
    }

    /// ed-11: line ending for a newline inserted around `line`. A new line
    /// inherits its line's own terminator; a line without one (last line,
    /// no trailing newline) falls back to the ending of the buffer's first
    /// newline (the same detect-by-first-newline rule ed-08 uses), else LF.
    /// Keeps CRLF files CRLF when Enter/Ctrl+Enter splits them.
    fn eol_after_line(&self, line: usize) -> &'static str {
        let slice = self.rope.lines_at(line).next();
        if let Some(l) = slice {
            let n = l.len_chars();
            if n > 0 && l.char(n - 1) == '\n' {
                return if n > 1 && l.char(n - 2) == '\r' { "\r\n" } else { "\n" };
            }
        }
        self.first_newline_eol()
    }

    fn first_newline_eol(&self) -> &'static str {
        for (i, c) in self.rope.chars().enumerate() {
            if c == '\n' {
                return if i > 0 && self.rope.char(i - 1) == '\r' { "\r\n" } else { "\n" };
            }
        }
        "\n"
    }

    fn smart_newline_payload(&self, pos: usize, indent: &str, eol: &str) -> (String, usize) {
        let prev = pos.checked_sub(1).map(|i| self.rope.char(i));
        let next = (pos < self.rope.len_chars()).then(|| self.rope.char(pos));
        let indent_chars = indent.chars().count();
        // ed-11: the extra indent level after an opening `{` uses one tab on
        // tab-indented lines (was: always four spaces after tabs too).
        let bump = if indent.contains('\t') { "\t" } else { "    " };
        let eol_chars = eol.chars().count();
        let bump_chars = bump.chars().count();
        match (prev, next) {
            (Some('{'), Some('}')) | (Some('('), Some(')')) | (Some('['), Some(']')) => {
                (format!("{eol}{indent}{bump}{eol}{indent}"), eol_chars + indent_chars + bump_chars)
            }
            (Some('{'), _) => {
                let ins = format!("{eol}{indent}{bump}");
                let c_off = ins.chars().count();
                (ins, c_off)
            }
            _ => {
                let ins = format!("{eol}{indent}");
                let c_off = ins.chars().count();
                (ins, c_off)
            }
        }
    }

    pub fn insert_newline(&mut self) {
        if !self.extra_cursors.is_empty() {
            let gid = self.alloc_group_id(LastEditKind::None);
            let before_cursor = (self.cursor_line, self.cursor_col);
            let before_anchor = self.selection_anchor;
            let mut list = self.all_cursors_sorted();
            for i in (0..list.len()).rev() {
                let (c, a, _) = list[i];
                let (ds, de) = a.map_or((c, c), |anc| (anc.min(c), anc.max(c)));
                let line_i = self.rope.char_to_line(ds);
                let col_i = ds - self.rope.line_to_char(line_i);
                let indent: String = self
                    .rope
                    .line(line_i)
                    .chars()
                    .take(col_i)
                    .take_while(|&ch| ch == ' ' || ch == '\t')
                    .collect();
                let removed = if ds < de {
                    let s = self.rope.slice(ds..de).to_string();
                    self.rope.remove(ds..de);
                    s
                } else {
                    String::new()
                };
                let eol = self.eol_after_line(line_i);
                let (inserted, cur_off) = self.smart_newline_payload(ds, &indent, eol);
                self.rope.insert(ds, &inserted);
                self.dirty = true;
                self.push_undo_entry(ds, removed, inserted.clone(), before_cursor, before_anchor, gid);
                let delta = inserted.chars().count() as isize - (de - ds) as isize;
                list[i].0 = ds + cur_off;
                list[i].1 = None;
                for e in list[(i + 1)..].iter_mut() {
                    e.0 = (e.0 as isize + delta).max(0) as usize;
                    if let Some(ref mut aj) = e.1 {
                        *aj = (*aj as isize + delta).max(0) as usize;
                    }
                }
            }
            self.apply_cursors_list(list);
            return;
        }
        let gid = self.alloc_group_id(LastEditKind::None);
        self.delete_selection_with_group(Some(gid));
        let before_cursor = (self.cursor_line, self.cursor_col);
        let before_anchor = self.selection_anchor;
        let line_slice = self.rope.line(self.cursor_line);
        let indent: String = line_slice
            .chars()
            .take(self.cursor_col)
            .take_while(|&c| c == ' ' || c == '\t')
            .collect();
        let idx = self.cursor_char_idx();
        let eol = self.eol_after_line(self.cursor_line);
        let (inserted, cur_off) = self.smart_newline_payload(idx, &indent, eol);
        self.rope.insert(idx, &inserted);
        self.set_cursor_from_char_idx(idx + cur_off);
        self.dirty = true;
        self.push_undo_entry(idx, String::new(), inserted, before_cursor, before_anchor, gid);
    }

    pub fn backspace(&mut self) {
        if !self.extra_cursors.is_empty() {
            let gid = self.alloc_group_id(LastEditKind::None);
            let before_cursor = (self.cursor_line, self.cursor_col);
            let before_anchor = self.selection_anchor;
            let mut list = self.all_cursors_sorted();
            for i in (0..list.len()).rev() {
                let (c, a, _) = list[i];
                let (ds, de) = a.map_or_else(
                    || {
                        if c == 0 {
                            (0, 0)
                        } else if c < self.rope.len_chars()
                            && matches!(
                                (self.rope.char(c - 1), self.rope.char(c)),
                                ('(', ')') | ('[', ']') | ('{', '}') | ('"', '"') | ('\'', '\'') | ('`', '`')
                            )
                        {
                            (c - 1, c + 1)
                        } else if c >= 2 && self.rope.char(c - 1) == '\n' && self.rope.char(c - 2) == '\r' {
                            (c - 2, c)
                        } else {
                            (c - 1, c)
                        }
                    },
                    |anc| (anc.min(c), anc.max(c)),
                );
                if ds < de {
                    let removed = self.rope.slice(ds..de).to_string();
                    self.rope.remove(ds..de);
                    self.push_undo_entry(ds, removed, String::new(), before_cursor, before_anchor, gid);
                    let del = de - ds;
                    list[i].0 = ds;
                    list[i].1 = None;
                    for item in list.iter_mut().skip(i + 1) {
                        item.0 = item.0.saturating_sub(del);
                        if let Some(anc) = item.1 {
                            item.1 = Some(anc.saturating_sub(del));
                        }
                    }
                } else {
                    list[i].1 = None;
                }
            }
            self.apply_cursors_list(list);
            if let Some(last) = self.undo_stack.last_mut() {
                last.after_cursor = (self.cursor_line, self.cursor_col);
                last.after_anchor = self.selection_anchor;
            }
            return;
        }
        if self.selected_range().is_some() {
            self.delete_selection();
            return;
        }
        let idx = self.cursor_char_idx();
        if idx == 0 {
            return;
        }
        let len = self.rope.len_chars();
        if idx < len {
            let prev = self.rope.char(idx - 1);
            let next = self.rope.char(idx);
            let is_empty_pair = matches!(
                (prev, next),
                ('(', ')') | ('[', ']') | ('{', '}') | ('"', '"') | ('\'', '\'') | ('`', '`')
            );
            if is_empty_pair {
                let gid = self.alloc_group_id(LastEditKind::None);
                let before_cursor = (self.cursor_line, self.cursor_col);
                let before_anchor = self.selection_anchor;
                let removed = self.rope.slice((idx - 1)..(idx + 1)).to_string();
                self.rope.remove((idx - 1)..(idx + 1));
                self.set_cursor_from_char_idx(idx - 1);
                // ed-12 (property-test find): a degenerate selection_anchor
                // (anchor == caret, e.g. left over from shift+right at EOT)
                // pointed at a deleted character here and survived as an
                // anchor past the new rope end, making selected_range()
                // report a range that ropes over the buffer. Collapse it
                // onto the caret like any normal cursor movement does.
                self.selection_anchor = self.selection_anchor.map(|_| idx - 1);
                self.push_undo_entry(idx - 1, removed, String::new(), before_cursor, before_anchor, gid);
                return;
            }
        }
        let gid = self.alloc_group_id(LastEditKind::Backspace);
        let before_cursor = (self.cursor_line, self.cursor_col);
        let before_anchor = self.selection_anchor;
        let del_count = if idx >= 2 && self.rope.char(idx - 1) == '\n' && self.rope.char(idx - 2) == '\r' {
            2
        } else {
            1
        };
        let start = idx - del_count;
        let removed = self.rope.slice(start..idx).to_string();
        self.rope.remove(start..idx);
        self.set_cursor_from_char_idx(start);
        // ed-12 (property-test find): degenerate anchor == caret at the
        // deleted char would otherwise dangle past the new rope end.
        self.selection_anchor = self.selection_anchor.map(|_| start);
        self.dirty = true;
        self.push_undo_entry(start, removed, String::new(), before_cursor, before_anchor, gid);
    }

    pub fn delete_forward(&mut self) {
        if !self.extra_cursors.is_empty() {
            let gid = self.alloc_group_id(LastEditKind::None);
            let before_cursor = (self.cursor_line, self.cursor_col);
            let before_anchor = self.selection_anchor;
            let mut list = self.all_cursors_sorted();
            for i in (0..list.len()).rev() {
                let (c, a, _) = list[i];
                let len = self.rope.len_chars();
                let (ds, de) = a.map_or_else(
                    || {
                        if c >= len {
                            (len, len)
                        } else if c + 1 < len && self.rope.char(c) == '\r' && self.rope.char(c + 1) == '\n' {
                            (c, c + 2)
                        } else {
                            (c, c + 1)
                        }
                    },
                    |anc| (anc.min(c), anc.max(c)),
                );
                if ds < de {
                    let removed = self.rope.slice(ds..de).to_string();
                    self.rope.remove(ds..de);
                    self.dirty = true;
                    self.push_undo_entry(ds, removed, String::new(), before_cursor, before_anchor, gid);
                    let delta = de - ds;
                    list[i].0 = ds;
                    list[i].1 = None;
                    for e in list[(i + 1)..].iter_mut() {
                        e.0 = e.0.saturating_sub(delta);
                        if let Some(ref mut aj) = e.1 {
                            *aj = aj.saturating_sub(delta);
                        }
                    }
                } else {
                    list[i].1 = None;
                }
            }
            self.apply_cursors_list(list);
            return;
        }
        if self.selected_range().is_some() {
            self.delete_selection();
            return;
        }
        let idx = self.cursor_char_idx();
        let len = self.rope.len_chars();
        if idx >= len {
            return;
        }
        let gid = self.alloc_group_id(LastEditKind::None);
        let before_cursor = (self.cursor_line, self.cursor_col);
        let before_anchor = self.selection_anchor;
        let del_count = if idx + 1 < len && self.rope.char(idx) == '\r' && self.rope.char(idx + 1) == '\n' {
            2
        } else {
            1
        };
        let end = idx + del_count;
        let removed = self.rope.slice(idx..end).to_string();
        self.rope.remove(idx..end);
        self.dirty = true;
        self.push_undo_entry(idx, removed, String::new(), before_cursor, before_anchor, gid);
    }

    fn word_left_idx(&self, mut idx: usize) -> usize {
        if idx == 0 {
            return 0;
        }
        while idx > 0 && self.rope.char(idx - 1).is_whitespace() {
            idx -= 1;
        }
        if idx == 0 {
            return 0;
        }
        let cls = classify_char(self.rope.char(idx - 1));
        while idx > 0 && classify_char(self.rope.char(idx - 1)) == cls {
            idx -= 1;
        }
        idx
    }

    fn word_right_idx(&self, mut idx: usize) -> usize {
        let len = self.rope.len_chars();
        if idx >= len {
            return len;
        }
        let first_cls = classify_char(self.rope.char(idx));
        if first_cls == CharClass::Whitespace {
            while idx < len && self.rope.char(idx).is_whitespace() {
                idx += 1;
            }
            if idx < len {
                let cls = classify_char(self.rope.char(idx));
                while idx < len && classify_char(self.rope.char(idx)) == cls {
                    idx += 1;
                }
            }
        } else {
            while idx < len && classify_char(self.rope.char(idx)) == first_cls {
                idx += 1;
            }
        }
        idx
    }

    /// Collapse every selection to its left edge (ed-02): an unshifted word-left
    /// finishes the selection instead of jumping back into the word from its right
    /// edge. Same contract as `move_left`.
    fn collapse_selections_left(&self, list: &mut [(usize, Option<usize>, bool)]) -> bool {
        let mut hit = false;
        for item in list.iter_mut() {
            if let Some(anc) = item.1 {
                if anc != item.0 {
                    item.0 = anc.min(item.0);
                    item.1 = None;
                    hit = true;
                }
            }
        }
        hit
    }

    fn collapse_selections_right(&self, list: &mut [(usize, Option<usize>, bool)]) -> bool {
        let mut hit = false;
        for item in list.iter_mut() {
            if let Some(anc) = item.1 {
                if anc != item.0 {
                    item.0 = anc.max(item.0);
                    item.1 = None;
                    hit = true;
                }
            }
        }
        hit
    }

    pub fn move_word_left(&mut self, extend: bool) {
        if !self.extra_cursors.is_empty() {
            let mut list = self.all_cursors_sorted();
            if !extend && self.collapse_selections_left(&mut list) {
                self.last_edit_kind = LastEditKind::None;
                self.apply_cursors_list(list);
                return;
            }
            self.move_cursors_multi(extend, |b, idx| b.word_left_idx(idx));
            return;
        }
        if !extend {
            if let Some((start, _)) = self.selected_range() {
                self.last_edit_kind = LastEditKind::None;
                self.selection_anchor = None;
                self.set_cursor_from_char_idx(start);
                return;
            }
        }
        self.prepare_move(extend);
        let target = self.word_left_idx(self.cursor_char_idx());
        self.set_cursor_from_char_idx(target);
    }

    pub fn move_word_right(&mut self, extend: bool) {
        if !self.extra_cursors.is_empty() {
            let mut list = self.all_cursors_sorted();
            if !extend && self.collapse_selections_right(&mut list) {
                self.last_edit_kind = LastEditKind::None;
                self.apply_cursors_list(list);
                return;
            }
            self.move_cursors_multi(extend, |b, idx| b.word_right_idx(idx));
            return;
        }
        if !extend {
            if let Some((_, end)) = self.selected_range() {
                self.last_edit_kind = LastEditKind::None;
                self.selection_anchor = None;
                self.set_cursor_from_char_idx(end);
                return;
            }
        }
        self.prepare_move(extend);
        let target = self.word_right_idx(self.cursor_char_idx());
        self.set_cursor_from_char_idx(target);
    }

    fn delete_multi_cursor_with<F>(&mut self, mut range_for_cursor: F)
    where
        F: FnMut(&Self, usize, Option<usize>) -> (usize, usize),
    {
        let gid = self.alloc_group_id(LastEditKind::None);
        let before_cursor = (self.cursor_line, self.cursor_col);
        let before_anchor = self.selection_anchor;
        let mut list = self.all_cursors_sorted();
        let ranges: Vec<(usize, usize)> = list
            .iter()
            .map(|&(c, a, _)| range_for_cursor(self, c, a))
            .collect();
        for i in (0..list.len()).rev() {
            let (ds, de) = ranges[i];
            if ds < de {
                let removed = self.rope.slice(ds..de).to_string();
                self.rope.remove(ds..de);
                self.push_undo_entry(ds, removed, String::new(), before_cursor, before_anchor, gid);
                let delta = -((de - ds) as isize);
                list[i].0 = ds;
                list[i].1 = None;
                for item in list.iter_mut().skip(i + 1) {
                    item.0 = (item.0 as isize + delta).max(0) as usize;
                    if let Some(anc) = item.1 {
                        item.1 = Some((anc as isize + delta).max(0) as usize);
                    }
                }
            }
        }
        self.apply_cursors_list(list);
        if let Some(last) = self.undo_stack.last_mut() {
            last.after_cursor = (self.cursor_line, self.cursor_col);
            last.after_anchor = self.selection_anchor;
        }
    }

    pub fn delete_word_left(&mut self) {
        if !self.extra_cursors.is_empty() {
            self.delete_multi_cursor_with(|buf, c, a| {
                if let Some(anc) = a.filter(|&anc| anc != c) {
                    (anc.min(c), anc.max(c))
                } else {
                    (buf.word_left_idx(c), c)
                }
            });
            return;
        }
        if self.selected_range().is_some() {
            self.delete_selection();
            return;
        }
        let idx = self.cursor_char_idx();
        let target = self.word_left_idx(idx);
        if target < idx {
            let gid = self.alloc_group_id(LastEditKind::None);
            let before_cursor = (self.cursor_line, self.cursor_col);
            let before_anchor = self.selection_anchor;
            let removed = self.rope.slice(target..idx).to_string();
            self.rope.remove(target..idx);
            self.set_cursor_from_char_idx(target);
            self.dirty = true;
            self.push_undo_entry(target, removed, String::new(), before_cursor, before_anchor, gid);
        }
    }

    pub fn delete_word_right(&mut self) {
        if !self.extra_cursors.is_empty() {
            self.delete_multi_cursor_with(|buf, c, a| {
                if let Some(anc) = a.filter(|&anc| anc != c) {
                    (anc.min(c), anc.max(c))
                } else {
                    (c, buf.word_right_idx(c))
                }
            });
            return;
        }
        if self.selected_range().is_some() {
            self.delete_selection();
            return;
        }
        let idx = self.cursor_char_idx();
        let target = self.word_right_idx(idx);
        if target > idx {
            let gid = self.alloc_group_id(LastEditKind::None);
            let before_cursor = (self.cursor_line, self.cursor_col);
            let before_anchor = self.selection_anchor;
            let removed = self.rope.slice(idx..target).to_string();
            self.rope.remove(idx..target);
            self.dirty = true;
            self.push_undo_entry(idx, removed, String::new(), before_cursor, before_anchor, gid);
        }
    }

    pub fn select_word_at_cursor(&mut self) {
        self.last_edit_kind = LastEditKind::None;
        let len = self.rope.len_chars();
        if len == 0 {
            return;
        }
        let idx = self.cursor_char_idx().min(len.saturating_sub(1));
        let cls = classify_char(self.rope.char(idx));
        let mut start = idx;
        while start > 0 && classify_char(self.rope.char(start - 1)) == cls {
            start -= 1;
        }
        let mut end = idx + 1;
        while end < len && classify_char(self.rope.char(end)) == cls {
            end += 1;
        }
        self.selection_anchor = Some(start);
        self.set_cursor_from_char_idx(end);
    }

    pub fn select_line_at_cursor(&mut self) {
        self.last_edit_kind = LastEditKind::None;
        let line_idx = self.cursor_line.min(self.rope.len_lines().saturating_sub(1));
        let start = self.rope.line_to_char(line_idx);
        let end = if line_idx + 1 < self.rope.len_lines() {
            self.rope.line_to_char(line_idx + 1)
        } else {
            self.rope.len_chars()
        };
        self.selection_anchor = Some(start);
        self.set_cursor_from_char_idx(end);
    }

    fn affected_lines_sorted(&self) -> Vec<usize> {
        let total_chars = self.rope.len_chars();
        let mut lines = Vec::new();
        for (c, a, _) in self.all_cursors_sorted() {
            if let Some(anc) = a.filter(|&anc| anc != c) {
                let (s, e) = (anc.min(c), anc.max(c));
                let sl = self.rope.char_to_line(s.min(total_chars));
                let mut el = self.rope.char_to_line(e.min(total_chars));
                if e > s && e == self.rope.line_to_char(el) && el > sl {
                    el -= 1;
                }
                for l in sl..=el {
                    lines.push(l);
                }
            } else {
                lines.push(self.rope.char_to_line(c.min(total_chars)));
            }
        }
        lines.sort_unstable();
        lines.dedup();
        lines
    }

    /// Indents all lines touched by any cursor or selection (`Ctrl+]`).
    pub fn indent_lines(&mut self, tab_size: usize) {
        let lines = self.affected_lines_sorted();
        if lines.is_empty() || tab_size == 0 {
            return;
        }
        let spaces = " ".repeat(tab_size);
        let gid = self.alloc_group_id(LastEditKind::None);
        let before_cursor = (self.cursor_line, self.cursor_col);
        let before_anchor = self.selection_anchor;
        let mut list = self.all_cursors_sorted();

        for &line_idx in lines.iter().rev() {
            let line_start = self.rope.line_to_char(line_idx);
            self.rope.insert(line_start, &spaces);
            self.push_undo_entry(
                line_start,
                String::new(),
                spaces.clone(),
                before_cursor,
                before_anchor,
                gid,
            );
            for item in &mut list {
                if item.0 >= line_start {
                    item.0 += tab_size;
                }
                if let Some(anc) = item.1 {
                    if anc >= line_start {
                        item.1 = Some(anc + tab_size);
                    }
                }
            }
        }
        self.apply_cursors_list(list);
        if let Some(last) = self.undo_stack.last_mut() {
            last.after_cursor = (self.cursor_line, self.cursor_col);
            last.after_anchor = self.selection_anchor;
        }
    }

    pub fn indent_or_insert_tab(&mut self, tab_size: usize) {
        let spaces = " ".repeat(tab_size);
        if !self.extra_cursors.is_empty() {
            self.insert_str(&spaces);
            return;
        }
        if let Some((start, end)) = self.selected_range() {
            let start_line = self.rope.char_to_line(start);
            let mut end_line = self.rope.char_to_line(end);
            if end > start && end == self.rope.line_to_char(end_line) && end_line > start_line {
                end_line -= 1;
            }
            if start_line == end_line {
                self.insert_str(&spaces);
                return;
            }
            let gid = self.alloc_group_id(LastEditKind::None);
            let before_cursor = (self.cursor_line, self.cursor_col);
            let before_anchor = self.selection_anchor;
            let mut anchor_pos = start;
            let mut cursor_pos = end;
            for line_idx in (start_line..=end_line).rev() {
                let line_start = self.rope.line_to_char(line_idx);
                self.rope.insert(line_start, &spaces);
                if line_start <= anchor_pos {
                    anchor_pos += tab_size;
                }
                if line_start <= cursor_pos {
                    cursor_pos += tab_size;
                }
                self.push_undo_entry(
                    line_start,
                    String::new(),
                    spaces.clone(),
                    before_cursor,
                    before_anchor,
                    gid,
                );
            }
            let was_forward = self.selection_anchor.is_none_or(|a| a <= self.cursor_char_idx());
            if was_forward {
                self.selection_anchor = Some(anchor_pos);
                self.set_cursor_from_char_idx(cursor_pos);
            } else {
                self.selection_anchor = Some(cursor_pos);
                self.set_cursor_from_char_idx(anchor_pos);
            }
            if let Some(last) = self.undo_stack.last_mut() {
                last.after_cursor = (self.cursor_line, self.cursor_col);
                last.after_anchor = self.selection_anchor;
            }
            self.dirty = true;
        } else {
            self.insert_str(&spaces);
        }
    }

    /// Unindents all lines touched by any cursor or selection (`Ctrl+[` / `Shift+Tab`).
    pub fn unindent(&mut self, tab_size: usize) {
        let lines = self.affected_lines_sorted();
        if lines.is_empty() || tab_size == 0 {
            return;
        }
        let gid = self.alloc_group_id(LastEditKind::None);
        let before_cursor = (self.cursor_line, self.cursor_col);
        let before_anchor = self.selection_anchor;
        let mut list = self.all_cursors_sorted();
        let mut changed = false;

        for &line_idx in lines.iter().rev() {
            let line = self.rope.line(line_idx);
            let mut remove_count = 0_usize;
            if line.len_chars() > 0 && line.char(0) == '\t' {
                remove_count = 1;
            } else {
                for ch in line.chars().take(tab_size) {
                    if ch == ' ' {
                        remove_count += 1;
                    } else {
                        break;
                    }
                }
            }
            if remove_count > 0 {
                changed = true;
                let line_start = self.rope.line_to_char(line_idx);
                let removed = self.rope.slice(line_start..(line_start + remove_count)).to_string();
                self.rope.remove(line_start..(line_start + remove_count));
                self.push_undo_entry(
                    line_start,
                    removed,
                    String::new(),
                    before_cursor,
                    before_anchor,
                    gid,
                );
                for item in &mut list {
                    if item.0 > line_start {
                        item.0 = item.0.saturating_sub(remove_count.min(item.0 - line_start));
                    }
                    if let Some(anc) = item.1 {
                        if anc > line_start {
                            item.1 = Some(anc.saturating_sub(remove_count.min(anc - line_start)));
                        }
                    }
                }
            }
        }
        if changed {
            self.apply_cursors_list(list);
            if let Some(last) = self.undo_stack.last_mut() {
                last.after_cursor = (self.cursor_line, self.cursor_col);
                last.after_anchor = self.selection_anchor;
            }
            self.update_dirty_from_undo();
        }
    }

    pub fn select_line_extend(&mut self) {
        self.push_soft_undo();
        self.last_edit_kind = LastEditKind::None;
        if !self.extra_cursors.is_empty() {
            let total_lines = self.rope.len_lines();
            let total_chars = self.rope.len_chars();
            let mut list = self.all_cursors_sorted();
            for item in &mut list {
                let (s, e) = item.1.map_or((item.0, item.0), |a| (a.min(item.0), a.max(item.0)));
                let start_line = self.rope.char_to_line(s.min(total_chars));
                let line_start = self.rope.line_to_char(start_line);
                let end_line = self.rope.char_to_line(e.min(total_chars));
                let next_end = if s != e {
                    if end_line + 1 < total_lines {
                        self.rope.line_to_char(end_line + 1)
                    } else {
                        total_chars
                    }
                } else if start_line + 1 < total_lines {
                    self.rope.line_to_char(start_line + 1)
                } else {
                    total_chars
                };
                item.1 = Some(line_start);
                item.0 = next_end;
            }
            self.apply_cursors_list(list);
            return;
        }
        if let Some((start, end)) = self.selected_range() {
            let start_line = self.rope.char_to_line(start);
            let line_start = self.rope.line_to_char(start_line);
            let cur_end_line = self.rope.char_to_line(end);
            let next_end = if cur_end_line + 1 < self.rope.len_lines() {
                self.rope.line_to_char(cur_end_line + 1)
            } else {
                self.rope.len_chars()
            };
            self.selection_anchor = Some(line_start);
            self.set_cursor_from_char_idx(next_end);
        } else {
            self.select_line_at_cursor();
        }
    }

    pub fn delete_line(&mut self) {
        if !self.extra_cursors.is_empty() {
            let total_chars = self.rope.len_chars();
            let list = self.all_cursors_sorted();
            let mut line_ranges: Vec<(usize, usize)> = list
                .iter()
                .map(|&(c, a, _)| {
                    if let Some(anc) = a.filter(|&anc| anc != c) {
                        let (s, e) = (anc.min(c), anc.max(c));
                        let sl = self.rope.char_to_line(s.min(total_chars));
                        let mut el = self.rope.char_to_line(e.min(total_chars));
                        if e > s && e == self.rope.line_to_char(el) && el > sl {
                            el -= 1;
                        }
                        (sl, el)
                    } else {
                        let l = self.rope.char_to_line(c.min(total_chars));
                        (l, l)
                    }
                })
                .collect();
            line_ranges.sort_unstable();
            let mut merged: Vec<(usize, usize)> = Vec::new();
            for (sl, el) in line_ranges {
                if let Some(last) = merged.last_mut() {
                    if sl <= last.1 + 1 {
                        last.1 = last.1.max(el);
                        continue;
                    }
                }
                merged.push((sl, el));
            }
            let gid = self.alloc_group_id(LastEditKind::None);
            let before_cursor = (self.cursor_line, self.cursor_col);
            let before_anchor = self.selection_anchor;
            let mut new_cursors: Vec<(usize, Option<usize>, bool)> = Vec::new();
            for (idx, (sl, el)) in merged.iter().rev().enumerate() {
                let cur_total_lines = self.rope.len_lines();
                let mut del_start = self.rope.line_to_char(*sl);
                let del_end = if el + 1 < cur_total_lines {
                    self.rope.line_to_char(el + 1)
                } else {
                    self.rope.len_chars()
                };
                if el + 1 == cur_total_lines && *sl > 0 {
                    del_start = del_start.saturating_sub(1);
                    if del_start > 0
                        && self.rope.char(del_start - 1) == '\r'
                        && self.rope.char(del_start) == '\n'
                    {
                        del_start -= 1;
                    }
                }
                if del_start < del_end {
                    let removed = self.rope.slice(del_start..del_end).to_string();
                    self.rope.remove(del_start..del_end);
                    self.push_undo_entry(del_start, removed, String::new(), before_cursor, before_anchor, gid);
                    let delta = -((del_end - del_start) as isize);
                    for c in &mut new_cursors {
                        c.0 = (c.0 as isize + delta).max(0) as usize;
                    }
                    new_cursors.push((del_start, None, idx == merged.len() - 1));
                }
            }
            if !new_cursors.is_empty() {
                new_cursors.reverse();
                self.apply_cursors_list(new_cursors);
                if let Some(last) = self.undo_stack.last_mut() {
                    last.after_cursor = (self.cursor_line, self.cursor_col);
                    last.after_anchor = self.selection_anchor;
                }
            }
            return;
        }
        let (start_line, end_line) = if let Some((start, end)) = self.selected_range() {
            let sl = self.rope.char_to_line(start);
            let mut el = self.rope.char_to_line(end);
            if end > start && end == self.rope.line_to_char(el) && el > sl {
                el -= 1;
            }
            (sl, el)
        } else {
            let l = self.cursor_line.min(self.rope.len_lines().saturating_sub(1));
            (l, l)
        };
        let total_lines = self.rope.len_lines();
        let mut del_start = self.rope.line_to_char(start_line);
        let del_end = if end_line + 1 < total_lines {
            self.rope.line_to_char(end_line + 1)
        } else {
            self.rope.len_chars()
        };
        if end_line + 1 == total_lines && start_line > 0 {
            del_start = del_start.saturating_sub(1);
            if del_start > 0 && self.rope.char(del_start - 1) == '\r' && self.rope.char(del_start) == '\n' {
                del_start -= 1;
            }
        }
        if del_start >= del_end {
            return;
        }
        let gid = self.alloc_group_id(LastEditKind::None);
        let before_cursor = (self.cursor_line, self.cursor_col);
        let before_anchor = self.selection_anchor;
        let removed = self.rope.slice(del_start..del_end).to_string();
        self.rope.remove(del_start..del_end);
        self.selection_anchor = None;
        self.set_cursor_from_char_idx(del_start);
        self.push_undo_entry(del_start, removed, String::new(), before_cursor, before_anchor, gid);
    }

    pub fn duplicate_line(&mut self) {
        if !self.extra_cursors.is_empty() {
            let gid = self.alloc_group_id(LastEditKind::None);
            let before_cursor = (self.cursor_line, self.cursor_col);
            let before_anchor = self.selection_anchor;
            let total_chars = self.rope.len_chars();
            let mut list = self.all_cursors_sorted();
            let ops: Vec<(usize, String, bool)> = list
                .iter()
                .map(|&(c, a, _)| {
                    if let Some(anc) = a.filter(|&anc| anc != c) {
                        let (s, e) = (anc.min(c), anc.max(c));
                        (e, self.rope.slice(s..e).to_string(), true)
                    } else {
                        let line_idx = self.rope.char_to_line(c.min(total_chars));
                        let line_text = self.get_line_text(line_idx).unwrap_or_default();
                        let line_start = self.rope.line_to_char(line_idx);
                        let line_len = self.line_len_chars(line_idx);
                        (line_start + line_len, format!("\n{line_text}"), false)
                    }
                })
                .collect();
            for i in (0..list.len()).rev() {
                let (ins_pos, ref dup, is_sel) = ops[i];
                let ins_chars = dup.chars().count();
                self.rope.insert(ins_pos, dup);
                self.push_undo_entry(ins_pos, String::new(), dup.clone(), before_cursor, before_anchor, gid);
                if is_sel {
                    list[i].1 = Some(ins_pos);
                    list[i].0 = ins_pos + ins_chars;
                } else {
                    let line_idx = self.rope.char_to_line(list[i].0.min(self.rope.len_chars()));
                    let col = list[i].0.saturating_sub(self.rope.line_to_char(line_idx));
                    let next_line_start = self.rope.line_to_char((line_idx + 1).min(self.rope.len_lines().saturating_sub(1)));
                    let next_line_len = self.line_len_chars(line_idx + 1);
                    list[i].0 = next_line_start + col.min(next_line_len);
                    list[i].1 = None;
                }
                for item in list.iter_mut().skip(i + 1) {
                    item.0 += ins_chars;
                    if let Some(anc) = item.1 {
                        item.1 = Some(anc + ins_chars);
                    }
                }
            }
            self.apply_cursors_list(list);
            if let Some(last) = self.undo_stack.last_mut() {
                last.after_cursor = (self.cursor_line, self.cursor_col);
                last.after_anchor = self.selection_anchor;
            }
            return;
        }
        let gid = self.alloc_group_id(LastEditKind::None);
        let before_cursor = (self.cursor_line, self.cursor_col);
        let before_anchor = self.selection_anchor;
        if let Some((start, end)) = self.selected_range() {
            let dup = self.rope.slice(start..end).to_string();
            let dup_len = dup.chars().count();
            self.rope.insert(end, &dup);
            self.selection_anchor = Some(end);
            self.set_cursor_from_char_idx(end + dup_len);
            self.push_undo_entry(end, String::new(), dup, before_cursor, before_anchor, gid);
        } else {
            let line_idx = self.cursor_line.min(self.rope.len_lines().saturating_sub(1));
            let line_text = self.get_line_text(line_idx).unwrap_or_default();
            let line_start = self.rope.line_to_char(line_idx);
            let line_len = self.line_len_chars(line_idx);
            let insert_pos = line_start + line_len;
            let inserted = format!("\n{line_text}");
            self.rope.insert(insert_pos, &inserted);
            self.cursor_line = line_idx + 1;
            self.cursor_col = self.cursor_col.min(line_len);
            self.push_undo_entry(insert_pos, String::new(), inserted, before_cursor, before_anchor, gid);
        }
    }

    pub fn comment_prefix(&self) -> &'static str {
        let ext = self
            .path
            .as_ref()
            .and_then(|p| p.extension())
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        match ext.as_str() {
            "lua" | "moon" | "sql" | "hs" => "--",
            "py" | "sh" | "bash" | "zsh" | "toml" | "yaml" | "yml" | "rb" | "pl" | "r" | "conf" => "#",
            _ => "//",
        }
    }

    pub fn toggle_comment(&mut self) {
        let prefix = self.comment_prefix();
        let prefix_len = prefix.chars().count();
        let lines = self.affected_lines_sorted();
        if lines.is_empty() {
            return;
        }

        let mut all_commented = true;
        let mut any_non_empty = false;
        for &line_idx in &lines {
            let line_str = self.get_line_text(line_idx).unwrap_or_default();
            if line_str.trim().is_empty() {
                continue;
            }
            any_non_empty = true;
            let indent_chars = line_str.chars().take_while(|c| *c == ' ' || *c == '\t').count();
            let trimmed: String = line_str.chars().skip(indent_chars).collect();
            if !trimmed.starts_with(prefix) {
                all_commented = false;
            }
        }
        if !any_non_empty {
            all_commented = false;
        }

        let gid = self.alloc_group_id(LastEditKind::None);
        let before_cursor = (self.cursor_line, self.cursor_col);
        let before_anchor = self.selection_anchor;
        let mut list = self.all_cursors_sorted();

        for &line_idx in lines.iter().rev() {
            let line_str = self.get_line_text(line_idx).unwrap_or_default();
            if any_non_empty && line_str.trim().is_empty() {
                continue;
            }
            let line_start = self.rope.line_to_char(line_idx);
            if all_commented {
                let indent_chars = line_str.chars().take_while(|c| *c == ' ' || *c == '\t').count();
                let after_prefix: String = line_str.chars().skip(indent_chars + prefix_len).collect();
                let del_chars = prefix_len + if after_prefix.starts_with(' ') { 1 } else { 0 };
                let pos = line_start + indent_chars;
                let removed = self.rope.slice(pos..(pos + del_chars)).to_string();
                self.rope.remove(pos..(pos + del_chars));
                for item in &mut list {
                    if item.0 > pos {
                        item.0 = item.0.saturating_sub(del_chars.min(item.0 - pos));
                    }
                    if let Some(anc) = item.1 {
                        if anc > pos {
                            item.1 = Some(anc.saturating_sub(del_chars.min(anc - pos)));
                        }
                    }
                }
                self.push_undo_entry(pos, removed, String::new(), before_cursor, before_anchor, gid);
            } else {
                // Comment at each line's own first non-space, matching Sublime/VS Code:
                // deeper lines keep their marker under their own content instead of
                // getting one dropped mid-indent at the block's minimum indent.
                let indent_chars = line_str.chars().take_while(|c| *c == ' ' || *c == '\t').count();
                let pos = line_start + indent_chars.min(self.line_len_chars(line_idx));
                let ins = format!("{prefix} ");
                let ins_chars = ins.chars().count();
                self.rope.insert(pos, &ins);
                for item in &mut list {
                    if item.0 >= pos {
                        item.0 += ins_chars;
                    }
                    if let Some(anc) = item.1 {
                        if anc >= pos {
                            item.1 = Some(anc + ins_chars);
                        }
                    }
                }
                self.push_undo_entry(pos, String::new(), ins, before_cursor, before_anchor, gid);
            }
        }

        self.apply_cursors_list(list);
        if let Some(last) = self.undo_stack.last_mut() {
            last.after_cursor = (self.cursor_line, self.cursor_col);
            last.after_anchor = self.selection_anchor;
        }
        self.update_dirty_from_undo();
    }

    pub fn find_match(&mut self, query: &str, forward: bool, from_start_of_sel: bool) -> (usize, usize) {
        self.find_match_with_case(query, forward, from_start_of_sel, false)
    }

    /// Search + move the selection, with full options (regex, whole word,
    /// case) and a wrap notice. Back-compat wrapper returning (index, total).
    pub fn find_match_with_case(
        &mut self,
        query: &str,
        forward: bool,
        from_start_of_sel: bool,
        case_sensitive: bool,
    ) -> (usize, usize) {
        self.find_match_result(query, forward, from_start_of_sel, &search::SearchOptions::literal(case_sensitive))
            .match_pos()
    }

    /// Search + move the selection; returns the outcome including whether the
    /// search wrapped around the buffer edges (ed-04).
    pub fn find_match_result(
        &mut self,
        query: &str,
        forward: bool,
        from_start_of_sel: bool,
        opts: &search::SearchOptions,
    ) -> search::FindOutcome {
        let matches = match search::find_all(&self.rope.to_string(), query, opts) {
            Ok(m) => m,
            Err(msg) => return search::FindOutcome::InvalidRegex(msg),
        };
        let picked = if forward {
            let anchor = if from_start_of_sel {
                self.selected_range().map_or(self.cursor_char_idx(), |(s, _)| s)
            } else {
                self.selected_range().map_or(self.cursor_char_idx(), |(_, e)| e)
            };
            search::pick_forward(&matches, anchor)
        } else {
            let anchor = self.selected_range().map_or(self.cursor_char_idx(), |(s, _)| s);
            search::pick_backward(&matches, anchor)
        };
        let Some((idx, wrapped)) = picked else {
            return search::FindOutcome::NotFound;
        };
        let m = matches[idx];
        self.last_edit_kind = LastEditKind::None;
        self.selection_anchor = Some(m.start);
        self.set_cursor_from_char_idx(m.end);
        search::FindOutcome::Found { index: idx + 1, total: matches.len(), wrapped }
    }

    #[cfg(test)]
    pub fn replace_current(&mut self, query: &str, replacement: &str) -> bool {
        self.replace_current_with_case(query, replacement, false)
    }

    #[allow(dead_code)] // used by tests; main.rs drives the opts API with full options
    pub fn replace_current_with_case(&mut self, query: &str, replacement: &str, case_sensitive: bool) -> bool {
        self.replace_current_opts(query, replacement, &search::SearchOptions::literal(case_sensitive))
            .is_some()
    }

    /// Replace the match under the current selection (if any), else jump to
    /// the first match; after replacing, advance onto the next match so
    /// repeated Enter walks the file (one step per press). Returns the find
    /// outcome after the operation, or `None` when nothing could match.
    pub fn replace_current_opts(
        &mut self,
        query: &str,
        replacement: &str,
        opts: &search::SearchOptions,
    ) -> Option<search::FindOutcome> {
        if query.is_empty() {
            return None;
        }
        let plan = search::replacement_plan(&self.rope.to_string(), query, replacement, opts).ok()?;
        if plan.is_empty() {
            return None;
        }
        let sel = self.selected_range();
        let at_sel = plan.iter().position(|(m, _)| sel == Some((m.start, m.end)));
        match at_sel {
            Some(i) => {
                let m = plan[i].0;
                let rep = plan[i].1.clone();
                self.selection_anchor = Some(m.start);
                self.set_cursor_from_char_idx(m.end);
                self.delete_selection();
                if !rep.is_empty() {
                    self.insert_str(&rep);
                }
                Some(self.find_match_result(query, true, false, opts))
            }
            None => {
                let found = self.find_match_result(query, true, true, opts);
                matches!(found, search::FindOutcome::Found { .. }).then_some(found)
            }
        }
    }

    #[cfg(test)]
    pub fn replace_all(&mut self, query: &str, replacement: &str) -> usize {
        self.replace_all_with_case(query, replacement, false)
    }

    #[allow(dead_code)] // used by tests; main.rs drives the opts API with full options
    pub fn replace_all_with_case(&mut self, query: &str, replacement: &str, case_sensitive: bool) -> usize {
        self.replace_all_opts(query, replacement, &search::SearchOptions::literal(case_sensitive))
            .unwrap_or(0)
    }

    /// Replace every match; returns the number replaced (ed-04: the UI shows
    /// the count) or an error message for an invalid regex.
    pub fn replace_all_opts(&mut self, query: &str, replacement: &str, opts: &search::SearchOptions) -> Result<usize, String> {
        let plan = search::replacement_plan(&self.rope.to_string(), query, replacement, opts)?;
        if plan.is_empty() {
            return Ok(0);
        }
        let count = plan.len();
        let gid = self.alloc_group_id(LastEditKind::None);
        let before_cursor = (self.cursor_line, self.cursor_col);
        let before_anchor = self.selection_anchor;
        self.selection_anchor = None;
        for (m, rep) in plan.iter().rev() {
            let removed = self.rope.slice(m.start..m.end).to_string();
            self.rope.remove(m.start..m.end);
            if !rep.is_empty() {
                self.rope.insert(m.start, rep);
            }
            self.push_undo_entry(
                m.start,
                removed,
                rep.clone(),
                before_cursor,
                before_anchor,
                gid,
            );
        }
        let first_end = plan[0].0.start + plan[0].1.chars().count();
        self.set_cursor_from_char_idx(first_end);
        if let Some(last) = self.undo_stack.last_mut() {
            last.after_cursor = (self.cursor_line, self.cursor_col);
            last.after_anchor = self.selection_anchor;
        }
        self.update_dirty_from_undo();
        Ok(count)
    }

    pub fn move_lines_vertical(&mut self, up: bool) {
        if !self.extra_cursors.is_empty() {
            let lines = self.affected_lines_sorted();
            if lines.is_empty() {
                return;
            }
            let start_line = lines[0];
            let end_line = *lines.last().unwrap();
            let total_lines = self.rope.len_lines();
            if (up && start_line == 0) || (!up && end_line + 1 >= total_lines) {
                return;
            }
            let gid = self.alloc_group_id(LastEditKind::None);
            let before_cursor = (self.cursor_line, self.cursor_col);
            let before_anchor = self.selection_anchor;
            let mut list = self.all_cursors_sorted();
            if up {
                let swap_line = start_line - 1;
                let swap_text = self.get_line_text(swap_line).unwrap_or_default();
                let swap_shift = swap_text.chars().count() + 1;
                let block_start = self.rope.line_to_char(swap_line);
                let block_end = self.rope.line_to_char(end_line) + self.line_len_chars(end_line);
                let moving_start = self.rope.line_to_char(start_line);
                let moving_text = self.rope.slice(moving_start..block_end).to_string();
                let removed = self.rope.slice(block_start..block_end).to_string();
                let inserted = format!("{moving_text}\n{swap_text}");
                self.rope.remove(block_start..block_end);
                self.rope.insert(block_start, &inserted);
                for item in &mut list {
                    item.0 = item.0.saturating_sub(swap_shift);
                    if let Some(anc) = item.1 {
                        item.1 = Some(anc.saturating_sub(swap_shift));
                    }
                }
                self.push_undo_entry(block_start, removed, inserted, before_cursor, before_anchor, gid);
            } else {
                let swap_line = end_line + 1;
                let swap_text = self.get_line_text(swap_line).unwrap_or_default();
                let swap_shift = swap_text.chars().count() + 1;
                let block_start = self.rope.line_to_char(start_line);
                let moving_end = self.rope.line_to_char(end_line) + self.line_len_chars(end_line);
                let block_end = self.rope.line_to_char(swap_line) + self.line_len_chars(swap_line);
                let moving_text = self.rope.slice(block_start..moving_end).to_string();
                let removed = self.rope.slice(block_start..block_end).to_string();
                let inserted = format!("{swap_text}\n{moving_text}");
                self.rope.remove(block_start..block_end);
                self.rope.insert(block_start, &inserted);
                for item in &mut list {
                    item.0 += swap_shift;
                    if let Some(anc) = item.1 {
                        item.1 = Some(anc + swap_shift);
                    }
                }
                self.push_undo_entry(block_start, removed, inserted, before_cursor, before_anchor, gid);
            }
            self.apply_cursors_list(list);
            if let Some(last) = self.undo_stack.last_mut() {
                last.after_cursor = (self.cursor_line, self.cursor_col);
                last.after_anchor = self.selection_anchor;
            }
            return;
        }
        let (start_line, end_line, had_sel, sel_start, sel_end) =
            if let Some((start, end)) = self.selected_range() {
                let sl = self.rope.char_to_line(start);
                let mut el = self.rope.char_to_line(end);
                if end > start && end == self.rope.line_to_char(el) && el > sl {
                    el -= 1;
                }
                (sl, el, true, start, end)
            } else {
                let l = self.cursor_line.min(self.rope.len_lines().saturating_sub(1));
                (l, l, false, self.cursor_char_idx(), self.cursor_char_idx())
            };
        let total_lines = self.rope.len_lines();
        if up && start_line == 0 {
            return;
        }
        if !up && end_line + 1 >= total_lines {
            return;
        }
        let gid = self.alloc_group_id(LastEditKind::None);
        let before_cursor = (self.cursor_line, self.cursor_col);
        let before_anchor = self.selection_anchor;

        if up {
            let swap_line = start_line - 1;
            let swap_text = self.get_line_text(swap_line).unwrap_or_default();
            let swap_shift = swap_text.chars().count() + 1;
            let block_start = self.rope.line_to_char(swap_line);
            let block_end = self.rope.line_to_char(end_line) + self.line_len_chars(end_line);
            let moving_start = self.rope.line_to_char(start_line);
            let moving_text = self.rope.slice(moving_start..block_end).to_string();
            let removed = self.rope.slice(block_start..block_end).to_string();
            let inserted = format!("{moving_text}\n{swap_text}");
            self.rope.remove(block_start..block_end);
            self.rope.insert(block_start, &inserted);
            if had_sel {
                let was_forward = before_anchor.is_none_or(|a| a <= self.cursor_char_idx());
                let ns = sel_start.saturating_sub(swap_shift);
                let ne = sel_end.saturating_sub(swap_shift);
                if was_forward {
                    self.selection_anchor = Some(ns);
                    self.set_cursor_from_char_idx(ne);
                } else {
                    self.selection_anchor = Some(ne);
                    self.set_cursor_from_char_idx(ns);
                }
            } else {
                self.cursor_line = self.cursor_line.saturating_sub(1);
                self.cursor_col = self.cursor_col.min(self.line_len_chars(self.cursor_line));
            }
            self.push_undo_entry(block_start, removed, inserted, before_cursor, before_anchor, gid);
        } else {
            let swap_line = end_line + 1;
            let swap_text = self.get_line_text(swap_line).unwrap_or_default();
            let swap_shift = swap_text.chars().count() + 1;
            let block_start = self.rope.line_to_char(start_line);
            let moving_end = self.rope.line_to_char(end_line) + self.line_len_chars(end_line);
            let block_end = self.rope.line_to_char(swap_line) + self.line_len_chars(swap_line);
            let moving_text = self.rope.slice(block_start..moving_end).to_string();
            let removed = self.rope.slice(block_start..block_end).to_string();
            let inserted = format!("{swap_text}\n{moving_text}");
            self.rope.remove(block_start..block_end);
            self.rope.insert(block_start, &inserted);
            if had_sel {
                let was_forward = before_anchor.is_none_or(|a| a <= self.cursor_char_idx());
                let ns = sel_start + swap_shift;
                let ne = sel_end + swap_shift;
                if was_forward {
                    self.selection_anchor = Some(ns);
                    self.set_cursor_from_char_idx(ne);
                } else {
                    self.selection_anchor = Some(ne);
                    self.set_cursor_from_char_idx(ns);
                }
            } else {
                self.cursor_line += 1;
                self.cursor_col = self.cursor_col.min(self.line_len_chars(self.cursor_line));
            }
            self.push_undo_entry(block_start, removed, inserted, before_cursor, before_anchor, gid);
        }
    }

    pub fn join_lines(&mut self) {
        let total_lines = self.rope.len_lines();
        if total_lines <= 1 {
            return;
        }
        if !self.extra_cursors.is_empty() {
            let total_chars = self.rope.len_chars();
            let list = self.all_cursors_sorted();
            let mut ranges: Vec<(usize, usize)> = list
                .iter()
                .filter_map(|&(c, a, _)| {
                    let (sl, el) = if let Some(anc) = a.filter(|&anc| anc != c) {
                        let (s, e) = (anc.min(c), anc.max(c));
                        let sl = self.rope.char_to_line(s.min(total_chars));
                        let mut el = self.rope.char_to_line(e.min(total_chars));
                        if e > s && e == self.rope.line_to_char(el) && el > sl {
                            el -= 1;
                        }
                        if sl == el {
                            (sl, (sl + 1).min(total_lines.saturating_sub(1)))
                        } else {
                            (sl, el)
                        }
                    } else {
                        let l = self.rope.char_to_line(c.min(total_chars));
                        (l, (l + 1).min(total_lines.saturating_sub(1)))
                    };
                    (sl < el).then_some((sl, el))
                })
                .collect();
            if ranges.is_empty() {
                return;
            }
            ranges.sort_unstable();
            let mut merged: Vec<(usize, usize)> = Vec::new();
            for (sl, el) in ranges {
                if let Some(last) = merged.last_mut() {
                    if sl <= last.1 {
                        last.1 = last.1.max(el);
                        continue;
                    }
                }
                merged.push((sl, el));
            }
            let gid = self.alloc_group_id(LastEditKind::None);
            let before_cursor = (self.cursor_line, self.cursor_col);
            let before_anchor = self.selection_anchor;
            let mut new_cursors: Vec<(usize, Option<usize>, bool)> = Vec::new();
            for (idx, (sl, el)) in merged.iter().rev().enumerate() {
                let block_start = self.rope.line_to_char(*sl);
                let block_end = self.rope.line_to_char(*el) + self.line_len_chars(*el);
                let removed = self.rope.slice(block_start..block_end).to_string();
                let removed_chars = removed.chars().count();
                let mut joined = self.get_line_text(*sl).unwrap_or_default();
                let mut join_cursor_col = joined.chars().count();
                for l in (*sl + 1)..=*el {
                    let next_txt = self.get_line_text(l).unwrap_or_default();
                    let trimmed = next_txt.trim_start();
                    if !joined.is_empty() && !trimmed.is_empty() && !joined.ends_with(' ') {
                        joined.push(' ');
                    }
                    if l == *sl + 1 {
                        join_cursor_col = joined.chars().count();
                    }
                    joined.push_str(trimmed);
                }
                let joined_chars = joined.chars().count();
                self.rope.remove(block_start..block_end);
                self.rope.insert(block_start, &joined);
                self.push_undo_entry(block_start, removed, joined, before_cursor, before_anchor, gid);
                let delta = joined_chars as isize - removed_chars as isize;
                for c in &mut new_cursors {
                    c.0 = (c.0 as isize + delta).max(0) as usize;
                }
                new_cursors.push((block_start + join_cursor_col, None, idx == merged.len() - 1));
            }
            new_cursors.reverse();
            self.apply_cursors_list(new_cursors);
            if let Some(last) = self.undo_stack.last_mut() {
                last.after_cursor = (self.cursor_line, self.cursor_col);
                last.after_anchor = self.selection_anchor;
            }
            return;
        }
        let (start_line, end_line) = if let Some((start, end)) = self.selected_range() {
            let sl = self.rope.char_to_line(start);
            let mut el = self.rope.char_to_line(end);
            if end > start && end == self.rope.line_to_char(el) && el > sl {
                el -= 1;
            }
            if sl == el {
                (sl, (sl + 1).min(total_lines.saturating_sub(1)))
            } else {
                (sl, el)
            }
        } else {
            let l = self.cursor_line.min(total_lines.saturating_sub(1));
            (l, (l + 1).min(total_lines.saturating_sub(1)))
        };
        if start_line >= end_line {
            return;
        }
        let gid = self.alloc_group_id(LastEditKind::None);
        let before_cursor = (self.cursor_line, self.cursor_col);
        let before_anchor = self.selection_anchor;
        let block_start = self.rope.line_to_char(start_line);
        let block_end = self.rope.line_to_char(end_line) + self.line_len_chars(end_line);
        let removed = self.rope.slice(block_start..block_end).to_string();
        let mut joined = self.get_line_text(start_line).unwrap_or_default();
        let mut join_cursor_col = joined.chars().count();
        for l in (start_line + 1)..=end_line {
            let next_txt = self.get_line_text(l).unwrap_or_default();
            let trimmed = next_txt.trim_start();
            if !joined.is_empty() && !trimmed.is_empty() && !joined.ends_with(' ') {
                joined.push(' ');
            }
            if l == start_line + 1 {
                join_cursor_col = joined.chars().count();
            }
            joined.push_str(trimmed);
        }
        self.rope.remove(block_start..block_end);
        self.rope.insert(block_start, &joined);
        self.selection_anchor = None;
        self.cursor_line = start_line;
        self.cursor_col = join_cursor_col;
        self.push_undo_entry(block_start, removed, joined, before_cursor, before_anchor, gid);
    }

    pub fn trim_trailing_whitespace(&mut self) -> usize {
        let total = self.rope.len_lines();
        let gid = self.alloc_group_id(LastEditKind::None);
        let before_cursor = (self.cursor_line, self.cursor_col);
        let before_anchor = self.selection_anchor;
        let mut trimmed_lines = 0_usize;
        for line_idx in (0..total).rev() {
            let line = self.rope.line(line_idx);
            let mut end_no_nl = line.len_chars();
            if end_no_nl > 0 && line.char(end_no_nl - 1) == '\n' {
                end_no_nl -= 1;
                if end_no_nl > 0 && line.char(end_no_nl - 1) == '\r' {
                    end_no_nl -= 1;
                }
            }
            let mut new_chars = end_no_nl;
            while new_chars > 0 && matches!(line.char(new_chars - 1), ' ' | '\t') {
                new_chars -= 1;
            }
            if new_chars < end_no_nl {
                trimmed_lines += 1;
                let line_start = self.rope.line_to_char(line_idx);
                let del_start = line_start + new_chars;
                let del_end = line_start + end_no_nl;
                let removed = self.rope.slice(del_start..del_end).to_string();
                self.rope.remove(del_start..del_end);
                if self.cursor_line == line_idx && self.cursor_col > new_chars {
                    self.cursor_col = new_chars;
                }
                self.push_undo_entry(del_start, removed, String::new(), before_cursor, before_anchor, gid);
            }
        }
        if trimmed_lines > 0 {
            self.selection_anchor = None;
            if let Some(last) = self.undo_stack.last_mut() {
                last.after_cursor = (self.cursor_line, self.cursor_col);
                last.after_anchor = self.selection_anchor;
            }
            self.update_dirty_from_undo();
        }
        trimmed_lines
    }

    pub fn matching_bracket_pair(&self) -> Option<(usize, usize)> {
        fn bracket_info(ch: char) -> Option<(char, bool)> {
            match ch {
                '(' => Some((')', true)),
                ')' => Some(('(', false)),
                '[' => Some((']', true)),
                ']' => Some(('[', false)),
                '{' => Some(('}', true)),
                '}' => Some(('{', false)),
                _ => None,
            }
        }
        let len = self.rope.len_chars();
        let idx = self.cursor_char_idx();
        let (pos, ch, partner, is_open) = if idx < len {
            let c = self.rope.char(idx);
            if let Some((p, open)) = bracket_info(c) {
                (idx, c, p, open)
            } else if idx > 0 {
                let c_prev = self.rope.char(idx - 1);
                let (p, open) = bracket_info(c_prev)?;
                (idx - 1, c_prev, p, open)
            } else {
                return None;
            }
        } else if idx > 0 {
            let c = self.rope.char(idx - 1);
            let (p, open) = bracket_info(c)?;
            (idx - 1, c, p, open)
        } else {
            return None;
        };

        let mut depth = 1_usize;
        let max_scan = 100_000_usize;
        if is_open {
            let end = (pos + 1 + max_scan).min(len);
            for (offset, c) in self.rope.slice((pos + 1)..end).chars().enumerate() {
                if c == ch {
                    depth += 1;
                } else if c == partner {
                    depth -= 1;
                    if depth == 0 {
                        return Some((pos, pos + 1 + offset));
                    }
                }
            }
        } else {
            let start = pos.saturating_sub(max_scan);
            let mut it = self.rope.chars_at(pos);
            for offset in 0..(pos - start) {
                let Some(c) = it.prev() else { break };
                if c == ch {
                    depth += 1;
                } else if c == partner {
                    depth -= 1;
                    if depth == 0 {
                        return Some((pos, pos - 1 - offset));
                    }
                }
            }
        }
        None
    }

    pub fn jump_to_matching_bracket(&mut self, extend: bool) -> bool {
        let Some((pos, partner)) = self.matching_bracket_pair() else {
            return false;
        };
        let target = if self.cursor_char_idx() == pos {
            partner
        } else {
            partner + 1
        };
        self.prepare_move(extend);
        self.set_cursor_from_char_idx(target.min(self.rope.len_chars()));
        true
    }

    fn transform_selections_with<F>(&mut self, mut f: F) -> bool
    where
        F: FnMut(&str) -> String,
    {
        let mut list = self.all_cursors_sorted();
        let gid = self.alloc_group_id(LastEditKind::None);
        let before_cursor = (self.cursor_line, self.cursor_col);
        let before_anchor = self.selection_anchor;
        let mut changed = false;

        for i in (0..list.len()).rev() {
            let (c, a, _) = list[i];
            let Some(anc) = a.filter(|&anc| anc != c) else {
                continue;
            };
            let (start, end) = (anc.min(c), anc.max(c));
            let orig = self.rope.slice(start..end).to_string();
            let transformed = f(&orig);
            if transformed == orig {
                continue;
            }
            changed = true;
            let old_len = end - start;
            let new_len = transformed.chars().count();
            self.rope.remove(start..end);
            self.rope.insert(start, &transformed);
            self.push_undo_entry(start, orig, transformed, before_cursor, before_anchor, gid);
            let delta = new_len as isize - old_len as isize;
            if anc <= c {
                list[i].1 = Some(start);
                list[i].0 = start + new_len;
            } else {
                list[i].1 = Some(start + new_len);
                list[i].0 = start;
            }
            if delta != 0 {
                for item in list.iter_mut().skip(i + 1) {
                    item.0 = (item.0 as isize + delta).max(0) as usize;
                    if let Some(a_pos) = item.1 {
                        item.1 = Some((a_pos as isize + delta).max(0) as usize);
                    }
                }
            }
        }
        if changed {
            self.apply_cursors_list(list);
            if let Some(last) = self.undo_stack.last_mut() {
                last.after_cursor = (self.cursor_line, self.cursor_col);
                last.after_anchor = self.selection_anchor;
            }
        }
        changed
    }

    pub fn transform_selection_case(&mut self, upper: bool) -> bool {
        self.transform_selections_with(|orig| {
            if upper {
                orig.to_uppercase()
            } else {
                orig.to_lowercase()
            }
        })
    }

    fn transform_line_block<F>(&mut self, mut transform: F) -> bool
    where
        F: FnMut(&mut Vec<String>),
    {
        let (start_line, end_line, had_sel) = if let Some((start, end)) = self.selected_range() {
            let sl = self.rope.char_to_line(start);
            let mut el = self.rope.char_to_line(end);
            if end > start && end == self.rope.line_to_char(el) && el > sl {
                el -= 1;
            }
            (sl, el, true)
        } else {
            (0, self.rope.len_lines().saturating_sub(1), false)
        };
        if start_line >= end_line {
            return false;
        }
        let block_start = self.rope.line_to_char(start_line);
        let block_end = self.rope.line_to_char(end_line) + self.line_len_chars(end_line);
        let removed = self.rope.slice(block_start..block_end).to_string();
        let mut lines: Vec<String> = (start_line..=end_line)
            .map(|l| self.get_line_text(l).unwrap_or_default())
            .collect();
        transform(&mut lines);
        let inserted = lines.join("\n");
        if inserted == removed {
            return false;
        }
        let gid = self.alloc_group_id(LastEditKind::None);
        let before_cursor = (self.cursor_line, self.cursor_col);
        let before_anchor = self.selection_anchor;
        self.rope.remove(block_start..block_end);
        self.rope.insert(block_start, &inserted);
        if had_sel {
            self.selection_anchor = Some(block_start);
            self.set_cursor_from_char_idx(block_start + inserted.chars().count());
        } else {
            self.selection_anchor = None;
            self.set_cursor_from_char_idx(block_start);
        }
        self.push_undo_entry(block_start, removed, inserted, before_cursor, before_anchor, gid);
        true
    }

    pub fn sort_lines(&mut self) -> bool {
        self.transform_line_block(|lines| {
            lines.sort_by(|a, b| {
                if a.is_ascii() && b.is_ascii() {
                    a.bytes()
                        .map(|c| c.to_ascii_lowercase())
                        .cmp(b.bytes().map(|c| c.to_ascii_lowercase()))
                        .then_with(|| a.cmp(b))
                } else {
                    a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| a.cmp(b))
                }
            });
        })
    }

    pub fn sort_lines_case_sensitive(&mut self) -> bool {
        self.transform_line_block(|lines| lines.sort())
    }

    /// Reindents selected lines (or the whole buffer if no selection) by `{` / `}` block nesting.
    pub fn reindent_lines(&mut self, tab_size: usize) -> bool {
        let mut depth: isize = 0;
        let mut init_from_line = 0usize;
        if let Some((s, _)) = self.selected_range() {
            init_from_line = self.rope.char_to_line(s);
        }
        for l in 0..init_from_line {
            let txt = self.get_line_text(l).unwrap_or_default();
            for ch in txt.chars() {
                if ch == '{' {
                    depth += 1;
                } else if ch == '}' {
                    depth = (depth - 1).max(0);
                }
            }
        }
        self.transform_line_block(|lines| {
            for line in lines.iter_mut() {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    line.clear();
                    continue;
                }
                let leading_close = trimmed.chars().take_while(|&c| c == '}').count() as isize;
                let line_depth = (depth - leading_close).max(0) as usize;
                for ch in trimmed.chars() {
                    if ch == '{' {
                        depth += 1;
                    } else if ch == '}' {
                        depth = (depth - 1).max(0);
                    }
                }
                *line = format!("{}{}", " ".repeat(line_depth * tab_size), trimmed);
            }
        })
    }

    /// Sublime Text `Alt+Q` (`wrap_lines`): wraps selected lines (or current line) at `max_width` columns while preserving indentation.
    pub fn wrap_lines(&mut self, max_width: usize) -> bool {
        let width = max_width.max(20);
        let (start_line, end_line) = if let Some((s, e)) = self.selected_range() {
            let sl = self.rope.char_to_line(s);
            let mut el = self.rope.char_to_line(e);
            if e > s && e == self.rope.line_to_char(el) && el > sl {
                el -= 1;
            }
            (sl, el)
        } else {
            let l = self.cursor_line.min(self.rope.len_lines().saturating_sub(1));
            (l, l)
        };
        let block_start = self.rope.line_to_char(start_line);
        let block_end = self.rope.line_to_char(end_line) + self.line_len_chars(end_line);
        let orig = self.rope.slice(block_start..block_end).to_string();
        let first_line = self.get_line_text(start_line).unwrap_or_default();
        let indent: String = first_line.chars().take_while(|&c| c == ' ' || c == '\t').collect();
        let indent_len = indent.chars().count();
        let mut out_lines: Vec<String> = Vec::new();
        let mut cur = indent.clone();
        let mut cur_len = indent_len;
        let words: Vec<&str> = orig.split_whitespace().collect();
        if words.is_empty() {
            return false;
        }
        for w in words {
            let w_len = w.chars().count();
            if cur_len > indent_len && cur_len + 1 + w_len > width {
                out_lines.push(cur);
                cur = format!("{indent}{w}");
                cur_len = indent_len + w_len;
            } else {
                if cur_len > indent_len {
                    cur.push(' ');
                    cur_len += 1;
                }
                cur.push_str(w);
                cur_len += w_len;
            }
        }
        out_lines.push(cur);
        let joined = out_lines.join("\n");
        if joined == orig {
            return false;
        }
        let gid = self.alloc_group_id(LastEditKind::None);
        let before_cursor = (self.cursor_line, self.cursor_col);
        let before_anchor = self.selection_anchor;
        self.rope.remove(block_start..block_end);
        self.rope.insert(block_start, &joined);
        self.selection_anchor = None;
        self.set_cursor_from_char_idx(block_start + joined.chars().count());
        self.push_undo_entry(block_start, orig, joined, before_cursor, before_anchor, gid);
        true
    }

    /// Increments or decrements the integer under each active cursor.
    pub fn adjust_number_at_cursors(&mut self, delta: i64) -> bool {
        let total = self.rope.len_chars();
        let mut list = self.all_cursors_sorted();
        let mut ops: Vec<(usize, usize, String, String)> = Vec::new();
        for &(c, _, _) in &list {
            let pos = c.min(total);
            let mut s = pos;
            while s > 0 && self.rope.char(s - 1).is_ascii_digit() {
                s -= 1;
            }
            if s > 0 && self.rope.char(s - 1) == '-' && s < total && self.rope.char(s).is_ascii_digit() {
                s -= 1;
            }
            let mut e = pos;
            if e < total && self.rope.char(e) == '-' && e + 1 < total && self.rope.char(e + 1).is_ascii_digit() {
                e += 1;
            }
            while e < total && self.rope.char(e).is_ascii_digit() {
                e += 1;
            }
            if s < e {
                let raw = self.rope.slice(s..e).to_string();
                if let Ok(val) = raw.parse::<i64>() {
                    let next_val = val.saturating_add(delta).to_string();
                    ops.push((s, e, raw, next_val));
                    continue;
                }
            }
            ops.push((pos, pos, String::new(), String::new()));
        }
        if ops.iter().all(|(_, _, r, n)| r == n) {
            return false;
        }
        let gid = self.alloc_group_id(LastEditKind::None);
        let before_cursor = (self.cursor_line, self.cursor_col);
        let before_anchor = self.selection_anchor;
        for i in (0..list.len()).rev() {
            let (s, e, ref orig, ref next_val) = ops[i];
            if orig == next_val {
                continue;
            }
            let old_len = e - s;
            let new_len = next_val.chars().count();
            self.rope.remove(s..e);
            self.rope.insert(s, next_val);
            self.push_undo_entry(s, orig.clone(), next_val.clone(), before_cursor, before_anchor, gid);
            list[i].0 = s + new_len;
            list[i].1 = None;
            let shift = new_len as isize - old_len as isize;
            if shift != 0 {
                for item in list.iter_mut().skip(i + 1) {
                    item.0 = (item.0 as isize + shift).max(0) as usize;
                    if let Some(anc) = item.1 {
                        item.1 = Some((anc as isize + shift).max(0) as usize);
                    }
                }
            }
        }
        self.apply_cursors_list(list);
        true
    }

    pub fn reverse_lines(&mut self) -> bool {
        self.transform_line_block(|lines| lines.reverse())
    }

    pub fn unique_lines(&mut self) -> usize {
        let mut removed_count = 0_usize;
        self.transform_line_block(|lines| {
            let before = lines.len();
            let mut seen = std::collections::HashSet::new();
            lines.retain(|l| seen.insert(l.clone()));
            removed_count = before.saturating_sub(lines.len());
        });
        removed_count
    }

    // h-02c2: `to_title_case` is the user-facing command id (keymap value,
    // palette id and pyro.buffer.to_title_case); it transforms in place, so the
    // lint's by-reference `to_*` convention does not describe it.
    #[allow(clippy::wrong_self_convention)] // reason: user-facing command name
    pub fn to_title_case(&mut self) -> bool {
        self.transform_selections_with(|orig| {
            let mut transformed = String::with_capacity(orig.len());
            let mut new_word = true;
            for ch in orig.chars() {
                if ch.is_alphanumeric() {
                    if new_word {
                        for uc in ch.to_uppercase() {
                            transformed.push(uc);
                        }
                        new_word = false;
                    } else {
                        for lc in ch.to_lowercase() {
                            transformed.push(lc);
                        }
                    }
                } else {
                    transformed.push(ch);
                    new_word = true;
                }
            }
            transformed
        })
    }

    pub fn swap_case(&mut self) -> bool {
        self.transform_selections_with(|orig| {
            let mut out = String::with_capacity(orig.len());
            for ch in orig.chars() {
                if ch.is_lowercase() {
                    for uc in ch.to_uppercase() {
                        out.push(uc);
                    }
                } else if ch.is_uppercase() {
                    for lc in ch.to_lowercase() {
                        out.push(lc);
                    }
                } else {
                    out.push(ch);
                }
            }
            out
        })
    }

    // h-02c2: see to_title_case - command id shared with keymaps/palette/Lua.
    #[allow(clippy::wrong_self_convention)] // reason: user-facing command name
    pub fn to_snake_case(&mut self) -> bool {
        self.transform_selections_with(|orig| {
            let mut out = String::with_capacity(orig.len() + 4);
            let mut prev_sep = true;
            for ch in orig.chars() {
                if ch == '-' || ch == ' ' || ch == '_' {
                    if !prev_sep && !out.is_empty() {
                        out.push('_');
                    }
                    prev_sep = true;
                } else if ch.is_uppercase() {
                    if !prev_sep && !out.is_empty() {
                        out.push('_');
                    }
                    for lc in ch.to_lowercase() {
                        out.push(lc);
                    }
                    prev_sep = false;
                } else {
                    out.push(ch);
                    prev_sep = false;
                }
            }
            out
        })
    }

    // h-02c2: see to_title_case - command id shared with keymaps/palette/Lua.
    #[allow(clippy::wrong_self_convention)] // reason: user-facing command name
    pub fn to_camel_case(&mut self) -> bool {
        self.transform_selections_with(|orig| {
            let mut out = String::with_capacity(orig.len());
            let mut cap_next = false;
            for ch in orig.chars() {
                if ch == '_' || ch == '-' || ch == ' ' {
                    if !out.is_empty() {
                        cap_next = true;
                    }
                } else if cap_next {
                    for uc in ch.to_uppercase() {
                        out.push(uc);
                    }
                    cap_next = false;
                } else if out.is_empty() {
                    for lc in ch.to_lowercase() {
                        out.push(lc);
                    }
                } else {
                    out.push(ch);
                }
            }
            out
        })
    }

    pub fn insert_line_below(&mut self) {
        if !self.extra_cursors.is_empty() {
            let total_chars = self.rope.len_chars();
            let mut per_line: Vec<(usize, bool)> = Vec::new();
            for (c, _, is_p) in self.all_cursors_sorted() {
                let l = self.rope.char_to_line(c.min(total_chars));
                if let Some(last) = per_line.last_mut() {
                    if last.0 == l {
                        last.1 |= is_p;
                        continue;
                    }
                }
                per_line.push((l, is_p));
            }
            let gid = self.alloc_group_id(LastEditKind::None);
            let before_cursor = (self.cursor_line, self.cursor_col);
            let before_anchor = self.selection_anchor;
            let mut new_cursors: Vec<(usize, Option<usize>, bool)> = Vec::new();
            for (l, is_p) in per_line.iter().rev() {
                let line_text = self.get_line_text(*l).unwrap_or_default();
                let indent: String = line_text.chars().take_while(|&c| c == ' ' || c == '\t').collect();
                let indent_len = indent.chars().count();
                let insert_pos = self.rope.line_to_char(*l) + self.line_len_chars(*l);
                // ed-11: keep the line's own ending (CRLF files stay CRLF).
                let eol = self.eol_after_line(*l);
                let inserted = format!("{eol}{indent}");
                let ins_chars = inserted.chars().count();
                self.rope.insert(insert_pos, &inserted);
                self.push_undo_entry(insert_pos, String::new(), inserted, before_cursor, before_anchor, gid);
                for c in &mut new_cursors {
                    c.0 += ins_chars;
                }
                new_cursors.push((insert_pos + eol.chars().count() + indent_len, None, *is_p));
            }
            new_cursors.reverse();
            self.apply_cursors_list(new_cursors);
            if let Some(last) = self.undo_stack.last_mut() {
                last.after_cursor = (self.cursor_line, self.cursor_col);
                last.after_anchor = self.selection_anchor;
            }
            return;
        }
        let gid = self.alloc_group_id(LastEditKind::None);
        let before_cursor = (self.cursor_line, self.cursor_col);
        let before_anchor = self.selection_anchor;
        let line_idx = self.cursor_line.min(self.rope.len_lines().saturating_sub(1));
        let line_text = self.get_line_text(line_idx).unwrap_or_default();
        let indent: String = line_text.chars().take_while(|&c| c == ' ' || c == '\t').collect();
        let insert_pos = self.rope.line_to_char(line_idx) + self.line_len_chars(line_idx);
        let eol = self.eol_after_line(line_idx);
        let inserted = format!("{eol}{indent}");
        self.rope.insert(insert_pos, &inserted);
        self.selection_anchor = None;
        self.cursor_line = line_idx + 1;
        self.cursor_col = indent.chars().count();
        self.push_undo_entry(insert_pos, String::new(), inserted, before_cursor, before_anchor, gid);
    }

    pub fn insert_line_above(&mut self) {
        if !self.extra_cursors.is_empty() {
            let total_chars = self.rope.len_chars();
            let mut per_line: Vec<(usize, bool)> = Vec::new();
            for (c, _, is_p) in self.all_cursors_sorted() {
                let l = self.rope.char_to_line(c.min(total_chars));
                if let Some(last) = per_line.last_mut() {
                    if last.0 == l {
                        last.1 |= is_p;
                        continue;
                    }
                }
                per_line.push((l, is_p));
            }
            let gid = self.alloc_group_id(LastEditKind::None);
            let before_cursor = (self.cursor_line, self.cursor_col);
            let before_anchor = self.selection_anchor;
            let mut new_cursors: Vec<(usize, Option<usize>, bool)> = Vec::new();
            for (l, is_p) in per_line.iter().rev() {
                let line_text = self.get_line_text(*l).unwrap_or_default();
                let indent: String = line_text.chars().take_while(|&c| c == ' ' || c == '\t').collect();
                let indent_len = indent.chars().count();
                let insert_pos = self.rope.line_to_char(*l);
                let eol = self.eol_after_line(*l);
                let inserted = format!("{indent}{eol}");
                let ins_chars = inserted.chars().count();
                self.rope.insert(insert_pos, &inserted);
                self.push_undo_entry(insert_pos, String::new(), inserted, before_cursor, before_anchor, gid);
                for c in &mut new_cursors {
                    c.0 += ins_chars;
                }
                new_cursors.push((insert_pos + indent_len, None, *is_p));
            }
            new_cursors.reverse();
            self.apply_cursors_list(new_cursors);
            if let Some(last) = self.undo_stack.last_mut() {
                last.after_cursor = (self.cursor_line, self.cursor_col);
                last.after_anchor = self.selection_anchor;
            }
            return;
        }
        let gid = self.alloc_group_id(LastEditKind::None);
        let before_cursor = (self.cursor_line, self.cursor_col);
        let before_anchor = self.selection_anchor;
        let line_idx = self.cursor_line.min(self.rope.len_lines().saturating_sub(1));
        let line_text = self.get_line_text(line_idx).unwrap_or_default();
        let indent: String = line_text.chars().take_while(|&c| c == ' ' || c == '\t').collect();
        let insert_pos = self.rope.line_to_char(line_idx);
        let eol = self.eol_after_line(line_idx);
        let inserted = format!("{indent}{eol}");
        self.rope.insert(insert_pos, &inserted);
        self.selection_anchor = None;
        self.cursor_line = line_idx;
        self.cursor_col = indent.chars().count();
        self.push_undo_entry(insert_pos, String::new(), inserted, before_cursor, before_anchor, gid);
    }

    pub fn delete_to_line_start(&mut self) {
        if !self.extra_cursors.is_empty() {
            self.delete_multi_cursor_with(|buf, c, a| {
                if let Some(anc) = a.filter(|&anc| anc != c) {
                    (anc.min(c), anc.max(c))
                } else {
                    let line_idx = buf.rope.char_to_line(c.min(buf.rope.len_chars()));
                    (buf.rope.line_to_char(line_idx), c)
                }
            });
            return;
        }
        if self.selected_range().is_some() {
            self.delete_selection();
            return;
        }
        let idx = self.cursor_char_idx();
        let line_start = self.rope.line_to_char(self.cursor_line.min(self.rope.len_lines().saturating_sub(1)));
        if idx > line_start {
            let gid = self.alloc_group_id(LastEditKind::None);
            let before_cursor = (self.cursor_line, self.cursor_col);
            let before_anchor = self.selection_anchor;
            let removed = self.rope.slice(line_start..idx).to_string();
            self.rope.remove(line_start..idx);
            self.set_cursor_from_char_idx(line_start);
            self.push_undo_entry(line_start, removed, String::new(), before_cursor, before_anchor, gid);
        }
    }

    pub fn delete_to_line_end(&mut self) {
        if !self.extra_cursors.is_empty() {
            self.delete_multi_cursor_with(|buf, c, a| {
                if let Some(anc) = a.filter(|&anc| anc != c) {
                    (anc.min(c), anc.max(c))
                } else {
                    let line_idx = buf.rope.char_to_line(c.min(buf.rope.len_chars()));
                    let line_end = buf.rope.line_to_char(line_idx) + buf.line_len_chars(line_idx);
                    (c, line_end)
                }
            });
            return;
        }
        if self.selected_range().is_some() {
            self.delete_selection();
            return;
        }
        let idx = self.cursor_char_idx();
        let line_idx = self.cursor_line.min(self.rope.len_lines().saturating_sub(1));
        let line_end = self.rope.line_to_char(line_idx) + self.line_len_chars(line_idx);
        if line_end > idx {
            let gid = self.alloc_group_id(LastEditKind::None);
            let before_cursor = (self.cursor_line, self.cursor_col);
            let before_anchor = self.selection_anchor;
            let removed = self.rope.slice(idx..line_end).to_string();
            self.rope.remove(idx..line_end);
            self.push_undo_entry(idx, removed, String::new(), before_cursor, before_anchor, gid);
        }
    }

    pub fn stats(&self) -> (usize, usize, usize, usize) {
        let lines = self.rope.len_lines();
        let chars = self.rope.len_chars();
        let bytes = self.rope.len_bytes();
        let mut words = 0_usize;
        let mut in_word = false;
        for ch in self.rope.chars() {
            if ch.is_whitespace() {
                in_word = false;
            } else if !in_word {
                in_word = true;
                words += 1;
            }
        }
        (lines, words, chars, bytes)
    }

    pub fn move_left(&mut self, extend: bool) {
        if !self.extra_cursors.is_empty() {
            let mut list = self.all_cursors_sorted();
            for item in &mut list {
                if !extend {
                    if let Some(anc) = item.1 {
                        item.0 = anc.min(item.0);
                        item.1 = None;
                        continue;
                    }
                } else if item.1.is_none() {
                    item.1 = Some(item.0);
                }
                item.0 = item.0.saturating_sub(1);
            }
            self.apply_cursors_list(list);
            return;
        }
        if !extend {
            if let Some((start, _)) = self.selected_range() {
                self.last_edit_kind = LastEditKind::None;
                self.selection_anchor = None;
                self.set_cursor_from_char_idx(start);
                return;
            }
        }
        self.prepare_move(extend);
        if self.cursor_col > 0 {
            self.cursor_col -= 1;
        } else if self.cursor_line > 0 {
            self.cursor_line -= 1;
            self.cursor_col = self.line_len_chars(self.cursor_line);
        }
    }

    pub fn move_right(&mut self, extend: bool) {
        if !self.extra_cursors.is_empty() {
            let max_c = self.rope.len_chars();
            let mut list = self.all_cursors_sorted();
            for item in &mut list {
                if !extend {
                    if let Some(anc) = item.1 {
                        item.0 = anc.max(item.0);
                        item.1 = None;
                        continue;
                    }
                } else if item.1.is_none() {
                    item.1 = Some(item.0);
                }
                item.0 = (item.0 + 1).min(max_c);
            }
            self.apply_cursors_list(list);
            return;
        }
        if !extend {
            if let Some((_, end)) = self.selected_range() {
                self.last_edit_kind = LastEditKind::None;
                self.selection_anchor = None;
                self.set_cursor_from_char_idx(end);
                return;
            }
        }
        self.prepare_move(extend);
        let line_len = self.line_len_chars(self.cursor_line);
        if self.cursor_col < line_len {
            self.cursor_col += 1;
        } else if self.cursor_line + 1 < self.rope.len_lines() {
            self.cursor_line += 1;
            self.cursor_col = 0;
        }
    }

    pub fn move_up(&mut self, extend: bool) {
        if !self.extra_cursors.is_empty() {
            self.move_cursors_multi(extend, |b, idx| {
                let l = b.rope.char_to_line(idx.min(b.rope.len_chars()));
                if l > 0 {
                    let col = idx.saturating_sub(b.rope.line_to_char(l));
                    let target_col = col.min(b.line_len_chars(l - 1));
                    b.rope.line_to_char(l - 1) + target_col
                } else {
                    idx
                }
            });
            return;
        }
        self.prepare_move(extend);
        if self.cursor_line > 0 {
            self.cursor_line -= 1;
            let len = self.line_len_chars(self.cursor_line);
            self.cursor_col = self.cursor_col.min(len);
        }
    }

    pub fn move_down(&mut self, extend: bool) {
        if !self.extra_cursors.is_empty() {
            self.move_cursors_multi(extend, |b, idx| {
                let l = b.rope.char_to_line(idx.min(b.rope.len_chars()));
                if l + 1 < b.rope.len_lines() {
                    let col = idx.saturating_sub(b.rope.line_to_char(l));
                    let target_col = col.min(b.line_len_chars(l + 1));
                    b.rope.line_to_char(l + 1) + target_col
                } else {
                    idx
                }
            });
            return;
        }
        self.prepare_move(extend);
        if self.cursor_line + 1 < self.rope.len_lines() {
            self.cursor_line += 1;
            let len = self.line_len_chars(self.cursor_line);
            self.cursor_col = self.cursor_col.min(len);
        }
    }

    pub fn move_home(&mut self, extend: bool) {
        if !self.extra_cursors.is_empty() {
            self.move_cursors_multi(extend, |b, idx| {
                let l = b.rope.char_to_line(idx.min(b.rope.len_chars()));
                b.rope.line_to_char(l)
            });
            return;
        }
        self.prepare_move(extend);
        self.cursor_col = 0;
    }

    pub fn move_end(&mut self, extend: bool) {
        if !self.extra_cursors.is_empty() {
            self.move_cursors_multi(extend, |b, idx| {
                let l = b.rope.char_to_line(idx.min(b.rope.len_chars()));
                b.rope.line_to_char(l) + b.line_len_chars(l)
            });
            return;
        }
        self.prepare_move(extend);
        self.cursor_col = self.line_len_chars(self.cursor_line);
    }

    pub fn move_page_up(&mut self, extend: bool, lines: usize) {
        self.prepare_move(extend);
        self.cursor_line = self.cursor_line.saturating_sub(lines);
        let len = self.line_len_chars(self.cursor_line);
        self.cursor_col = self.cursor_col.min(len);
    }

    pub fn move_page_down(&mut self, extend: bool, lines: usize) {
        self.prepare_move(extend);
        let max_line = self.rope.len_lines().saturating_sub(1);
        self.cursor_line = (self.cursor_line + lines).min(max_line);
        let len = self.line_len_chars(self.cursor_line);
        self.cursor_col = self.cursor_col.min(len);
    }

    pub fn move_doc_start(&mut self, extend: bool) {
        self.prepare_move(extend);
        self.cursor_line = 0;
        self.cursor_col = 0;
    }

    pub fn move_doc_end(&mut self, extend: bool) {
        self.prepare_move(extend);
        let max_line = self.rope.len_lines().saturating_sub(1);
        self.cursor_line = max_line;
        self.cursor_col = self.line_len_chars(max_line);
    }

    pub fn line_byte_to_line_col(&self, line: usize, byte_in_line: usize) -> (usize, usize) {
        let max_line = self.rope.len_lines().saturating_sub(1);
        let target_line = line.min(max_line);
        let line_slice = self.rope.line(target_line);
        let mut clamped_byte = byte_in_line.min(line_slice.len_bytes());
        // Avoid landing inside a multi-byte UTF-8 character or trailing newline
        let line_str = line_slice.to_string();
        let trimmed_len = line_str.trim_end_matches(['\r', '\n']).len();
        clamped_byte = clamped_byte.min(trimmed_len);
        while clamped_byte > 0 && !line_str.is_char_boundary(clamped_byte) {
            clamped_byte -= 1;
        }
        let col_chars = line_str[..clamped_byte].chars().count();
        (target_line, col_chars)
    }

    pub fn is_line_byte_selected(&self, line: usize, byte_in_line: usize) -> bool {
        let (target_line, col_chars) = self.line_byte_to_line_col(line, byte_in_line);
        let pos = self.rope.line_to_char(target_line) + col_chars;
        if let Some((s, e)) = self.selected_range() {
            if pos >= s && pos <= e {
                return true;
            }
        }
        for &(ec, anchor) in &self.extra_cursors {
            if let Some(a) = anchor {
                let (s, e) = if a <= ec { (a, ec) } else { (ec, a) };
                if s != e && pos >= s && pos <= e {
                    return true;
                }
            }
        }
        false
    }

    /// Selects a rectangular column box across lines `start_line..=end_line` between `start_col` and `end_col`.
    pub fn select_column_box(
        &mut self,
        start_line: usize,
        start_col: usize,
        end_line: usize,
        end_col: usize,
    ) {
        let max_line = self.rope.len_lines().saturating_sub(1);
        let sl = start_line.min(max_line);
        let el = end_line.min(max_line);
        let (lo, hi) = if sl <= el { (sl, el) } else { (el, sl) };
        let mut list = Vec::with_capacity(hi - lo + 1);
        for l in lo..=hi {
            let line_start = self.rope.line_to_char(l);
            let line_len = self.line_len_chars(l);
            let c1 = start_col.min(line_len);
            let c2 = end_col.min(line_len);
            let p1 = line_start + c1;
            let p2 = line_start + c2;
            let anchor = (p1 != p2).then_some(p1);
            list.push((p2, anchor, l == el));
        }
        self.apply_cursors_list(list);
        // Remember the box (caller orientation) so Alt+Shift+arrows can keep
        // extending from it, mouse-drag-built included (ed-07). Set after
        // apply_cursors_list, which clears column state for every other caller.
        self.column_sel = Some(((sl, start_col), (el, end_col)));
    }

    /// True while a column box is active (keyboard or drag), i.e. the next
    /// Alt+Shift+arrow extends the box instead of starting a fresh one.
    pub fn has_column_selection(&self) -> bool {
        self.column_sel.is_some()
    }

    /// Keyboard column selection (ed-07, Alt+Shift+arrows): extend the active
    /// box's end corner by one row (`dline`) and/or column (`dcol`) and
    /// re-select. With no active box, a fresh one starts at the current caret,
    /// which behaves like `add_cursor_vertical` for vertical-only presses
    /// (equal anchor/end columns select nothing). Rows clamp to the buffer,
    /// columns clamp at 0; returns false when the press hit an edge, letting
    /// callers fall back. The end corner keeps its virtual (unclamped) column,
    /// so short lines never shrink the box.
    pub fn column_select_arrow(&mut self, dline: isize, dcol: isize) -> bool {
        let max_line = self.rope.len_lines().saturating_sub(1);
        let ((al, ac), (el, ec)) = match self.column_sel {
            Some(b) => b,
            None => {
                let pos = (self.cursor_line.min(max_line), self.cursor_col);
                (pos, pos)
            }
        };
        let nl = (el as isize + dline).clamp(0, max_line as isize) as usize;
        let nc = (ec as isize + dcol).max(0) as usize;
        if nl == el && nc == ec {
            return false;
        }
        self.select_column_box(al, ac, nl, nc);
        true
    }

    pub fn move_to_line_byte(&mut self, line: usize, byte_in_line: usize, extend: bool) {
        self.extra_cursors.clear();
        self.prepare_move(extend);
        let (target_line, col_chars) = self.line_byte_to_line_col(line, byte_in_line);
        self.cursor_line = target_line;
        self.cursor_col = col_chars;
    }

    pub fn save(&mut self) -> std::io::Result<()> {
        if self.read_only {
            // ed-09: never write a truncated preview back over the original.
            let total = self.preview_total_bytes.unwrap_or(0);
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!(
                    "{} — use Save As",
                    preview_notice_text(total, self.rope.len_bytes())
                ),
            ));
        }
        if let Some(path) = &self.path {
            // ed-08: re-encode to the buffer's encoding; a UTF-16/EUC-KR/BOM
            // file stays that way across saves unless converted explicitly.
            let bytes = encoding::encode(&self.rope.to_string(), self.encoding);
            std::fs::write(path, bytes)?;
            self.dirty = false;
            self.clean_undo_len = Some(self.undo_stack.len());
            // ed-12: our own write is not an external change; re-stamp and
            // forget any declined prompt for this file.
            self.disk_stamp = stat_stamp(path);
            self.reload_declined_stamp = None;
        }
        Ok(())
    }

    pub fn save_as(&mut self, path: PathBuf) -> std::io::Result<()> {
        if self.read_only && self.path.as_deref() == Some(path.as_path()) {
            // ed-09: Save As onto the original file would replace the full
            // file with the preview; refuse like plain save does.
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "read-only preview would overwrite the full file — pick another name",
            ));
        }
        let bytes = encoding::encode(&self.rope.to_string(), self.encoding);
        std::fs::write(&path, bytes)?;
        self.disk_stamp = stat_stamp(&path);
        self.reload_declined_stamp = None;
        self.path = Some(path);
        self.dirty = false;
        self.clean_undo_len = Some(self.undo_stack.len());
        // ed-09: after Save As the buffer is a full (own) document again.
        self.read_only = false;
        self.preview_total_bytes = None;
        Ok(())
    }

    /// ed-12: Current on-disk stamp of this buffer's file (None if untitled
    /// or the file/stat is gone).
    pub fn current_disk_stamp(&self) -> Option<DiskStamp> {
        self.path.as_deref().and_then(stat_stamp)
    }

    /// ed-12: How the file on disk differs from what this buffer last synced.
    pub fn external_change(&self) -> ExternalChange {
        classify_external_change(self.disk_stamp, self.current_disk_stamp())
    }

    /// ed-12: What the editor should do about it (see [`reload_choice`]).
    pub fn reload_choice(&self) -> ReloadChoice {
        reload_choice(
            self.dirty,
            self.external_change(),
            self.reload_declined_stamp,
            self.current_disk_stamp(),
        )
    }

    /// ed-12: Replace the buffer content with the current file on disk.
    /// The result is clean, carries the fresh disk stamp (so a successful
    /// reload never re-prompts), and keeps the cursor/clamped scroll where
    /// the new document allows. Undo history is dropped: this is a revert.
    pub fn reload_from_disk(&mut self) -> std::io::Result<()> {
        let path = self.path.clone().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::NotFound, "buffer has no file to reload")
        })?;
        let fresh = Self::from_file_with_policy(self.id, path, LARGE_FILE_THRESHOLD_BYTES, LARGE_FILE_PREVIEW_BYTES)?;
        let max_line = fresh.rope.len_lines().saturating_sub(1);
        let line = self.cursor_line.min(max_line);
        let col = self.cursor_col.min(fresh.line_len_chars(line));
        let (sy, sx) = (self.scroll_y, self.scroll_x);
        *self = fresh;
        self.cursor_line = line;
        self.cursor_col = col;
        self.scroll_y = sy;
        self.scroll_x = sx;
        Ok(())
    }

    pub fn set_text(&mut self, text: &str) {
        let gid = self.alloc_group_id(LastEditKind::None);
        let before_cursor = (self.cursor_line, self.cursor_col);
        let before_anchor = self.selection_anchor;
        let removed = self.rope.to_string();
        self.rope = Rope::from_str(text);
        self.selection_anchor = None;
        let max_line = self.rope.len_lines().saturating_sub(1);
        self.cursor_line = self.cursor_line.min(max_line);
        let len = self.line_len_chars(self.cursor_line);
        self.cursor_col = self.cursor_col.min(len);
        self.dirty = true;
        self.push_undo_entry(0, removed, text.to_string(), before_cursor, before_anchor, gid);
    }

    pub fn get_line_text(&self, line_idx: usize) -> Option<String> {
        if line_idx >= self.rope.len_lines() {
            return None;
        }
        let s = self.rope.line(line_idx).to_string();
        Some(s.trim_end_matches(['\r', '\n']).to_string())
    }

    pub fn set_line_text(&mut self, line_idx: usize, new_text: &str) -> bool {
        if line_idx >= self.rope.len_lines() {
            return false;
        }
        let gid = self.alloc_group_id(LastEditKind::None);
        let before_cursor = (self.cursor_line, self.cursor_col);
        let before_anchor = self.selection_anchor;
        let line_start = self.rope.line_to_char(line_idx);
        let line_len = self.line_len_chars(line_idx);
        let removed = self.rope.slice(line_start..(line_start + line_len)).to_string();
        self.rope.remove(line_start..(line_start + line_len));
        self.rope.insert(line_start, new_text);
        self.dirty = true;
        if self.cursor_line == line_idx {
            let max_col = self.line_len_chars(line_idx);
            self.cursor_col = self.cursor_col.min(max_col);
        }
        self.push_undo_entry(line_start, removed, new_text.to_string(), before_cursor, before_anchor, gid);
        true
    }

    pub fn set_cursor_clamped(&mut self, line_idx: usize, col: usize) {
        // ed-03: repositioning the caret (mouse click, goto, search jump) ends
        // the current typing undo-group, exactly like a keyboard move does.
        self.last_edit_kind = LastEditKind::None;
        self.extra_cursors.clear();
        self.selection_anchor = None;
        let max_line = self.rope.len_lines().saturating_sub(1);
        self.cursor_line = line_idx.min(max_line);
        let max_col = self.line_len_chars(self.cursor_line);
        self.cursor_col = col.min(max_col);
    }

    pub fn toggle_line_ending(&mut self) -> bool {
        let cur = if self.has_crlf() { LineEnding::CrLf } else { LineEnding::Lf };
        let next = if cur == LineEnding::CrLf { LineEnding::Lf } else { LineEnding::CrLf };
        // Contract kept from pre-ed-08: returns the *new* ending (true = CRLF).
        self.convert_line_ending(next);
        next == LineEnding::CrLf
    }

    /// ed-08 conversion command: rewrite every newline to `target`.
    /// Returns true when the text changed.
    pub fn convert_line_ending(&mut self, target: LineEnding) -> bool {
        let text = self.rope.to_string();
        let next = target.convert(&text);
        if next == text {
            return false;
        }
        self.rope = Rope::from_str(&next);
        self.dirty = true;
        self.edit_version += 1;
        self.set_cursor_clamped(self.cursor_line, self.cursor_col);
        true
    }

    /// ed-08 conversion command: change the *save-time* encoding target.
    /// The text itself is untouched (already decoded); the difference appears
    /// on the next save. Returns false when nothing changed.
    // h-02b: ed-08 conversion command not wired to UI yet; used in cfg(test) only.
    #[cfg(test)]
    pub fn set_encoding(&mut self, target: Encoding) -> bool {
        if self.encoding == target {
            return false;
        }
        self.encoding = target;
        true
    }

    /// Status-bar click handler target: cycle the save encoding.
    pub fn cycle_encoding(&mut self) -> Encoding {
        self.encoding = self.encoding.next_in_cycle();
        self.encoding
    }

    pub fn has_crlf(&self) -> bool {
        self.rope.chunks().any(|c| c.contains("\r\n"))
    }

    pub fn char_idx_to_render_byte(&self, char_idx: usize) -> usize {
        let clamped = char_idx.min(self.rope.len_chars());
        let raw_b = self.rope.char_to_byte(clamped);
        let cr_before: usize = self
            .rope
            .slice(..clamped)
            .chunks()
            .map(|c| {
                if c.contains('\r') {
                    c.bytes().filter(|&b| b == b'\r').count()
                } else {
                    0
                }
            })
            .sum();
        raw_b.saturating_sub(cr_before)
    }

    pub fn display_text(&self, preedit: &str) -> (String, usize) {
        let idx = self.cursor_char_idx();
        let byte_idx = self.rope.char_to_byte(idx);
        if !self.rope.chunks().any(|c| c.contains('\r')) {
            let mut s = String::with_capacity(self.rope.len_bytes() + preedit.len());
            for c in self.rope.chunks() {
                s.push_str(c);
            }
            if !preedit.is_empty() {
                s.insert_str(byte_idx, preedit);
                (s, byte_idx + preedit.len())
            } else {
                (s, byte_idx)
            }
        } else {
            let mut out = String::with_capacity(self.rope.len_bytes() + preedit.len());
            let mut seen = 0_usize;
            let mut preedit_inserted = false;
            let mut cbyte = 0_usize;
            for chunk in self.rope.chunks() {
                let end = seen + chunk.len();
                if !preedit_inserted && byte_idx <= end {
                    let split = byte_idx - seen;
                    for b in chunk[..split].split('\r') {
                        out.push_str(b);
                    }
                    out.push_str(preedit);
                    cbyte = out.len();
                    for b in chunk[split..].split('\r') {
                        out.push_str(b);
                    }
                    preedit_inserted = true;
                } else {
                    for b in chunk.split('\r') {
                        out.push_str(b);
                    }
                }
                seen = end;
            }
            if !preedit_inserted {
                out.push_str(preedit);
                cbyte = out.len();
            }
            (out, cbyte)
        }
    }

    pub fn selected_byte_range(&self, preedit_len: usize, cursor_byte: usize) -> Option<(usize, usize)> {
        let (start_c, end_c) = self.selected_range()?;
        let mut start_b = self.char_idx_to_render_byte(start_c);
        let mut end_b = self.char_idx_to_render_byte(end_c);
        if preedit_len > 0 {
            if start_b >= cursor_byte {
                start_b += preedit_len;
            }
            if end_b >= cursor_byte {
                end_b += preedit_len;
            }
        }
        Some((start_b, end_b))
    }

    /// Toggles a bookmark on the current cursor line. Returns true if added, false if removed.
    pub fn toggle_bookmark(&mut self) -> bool {
        let line = self.cursor_line;
        if self.bookmarks.contains(&line) {
            self.bookmarks.remove(&line);
            false
        } else {
            self.bookmarks.insert(line);
            true
        }
    }

    /// Jumps to the next bookmarked line (wrapping around to the first bookmark).
    pub fn next_bookmark(&mut self) -> bool {
        let lc = self.rope.len_lines();
        self.bookmarks.retain(|&l| l < lc);
        if self.bookmarks.is_empty() {
            return false;
        }
        let target = self
            .bookmarks
            .range((self.cursor_line + 1)..)
            .next()
            .copied()
            .or_else(|| self.bookmarks.iter().next().copied());
        if let Some(line) = target {
            self.extra_cursors.clear();
            self.selection_anchor = None;
            self.set_cursor_clamped(line, 0);
            true
        } else {
            false
        }
    }

    /// Jumps to the previous bookmarked line (wrapping around to the last bookmark).
    pub fn prev_bookmark(&mut self) -> bool {
        let lc = self.rope.len_lines();
        self.bookmarks.retain(|&l| l < lc);
        if self.bookmarks.is_empty() {
            return false;
        }
        let target = self
            .bookmarks
            .range(..self.cursor_line)
            .next_back()
            .copied()
            .or_else(|| self.bookmarks.iter().next_back().copied());
        if let Some(line) = target {
            self.extra_cursors.clear();
            self.selection_anchor = None;
            self.set_cursor_clamped(line, 0);
            true
        } else {
            false
        }
    }

    /// Clears all bookmarks in this buffer. Returns the number of bookmarks removed.
    pub fn clear_bookmarks(&mut self) -> usize {
        let count = self.bookmarks.len();
        self.bookmarks.clear();
        count
    }

    /// Expands selection to cover the current indentation block (Ctrl+Shift+J).
    pub fn expand_selection_to_indentation(&mut self) -> bool {
        let lc = self.rope.len_lines();
        if lc == 0 {
            return false;
        }
        let line_indent = |l: usize| -> Option<usize> {
            let line = self.rope.line(l);
            let mut indent = 0_usize;
            for ch in line.chars() {
                if ch == ' ' {
                    indent += 1;
                } else if ch == '\t' {
                    indent += 4;
                } else if ch == '\n' || ch == '\r' {
                    return None; // blank line
                } else {
                    return Some(indent);
                }
            }
            None
        };

        let (cur_start, cur_end) = self
            .selected_range()
            .map(|(s, e)| {
                let sl = self.rope.char_to_line(s);
                let mut el = self.rope.char_to_line(e);
                if el > sl && e == self.rope.line_to_char(el) {
                    el -= 1;
                }
                (sl, el)
            })
            .unwrap_or((self.cursor_line, self.cursor_line));

        let mut base_indent: Option<usize> = None;
        for l in cur_start..=cur_end {
            if let Some(ind) = line_indent(l) {
                base_indent = Some(base_indent.map_or(ind, |m| m.min(ind)));
            }
        }
        let Some(base) = base_indent else {
            return false;
        };

        let mut start_line = cur_start;
        while start_line > 0 {
            match line_indent(start_line - 1) {
                Some(ind) if ind >= base => start_line -= 1,
                None => start_line -= 1,
                _ => break,
            }
        }
        let mut end_line = cur_end;
        while end_line + 1 < lc {
            match line_indent(end_line + 1) {
                Some(ind) if ind >= base => end_line += 1,
                None => end_line += 1,
                _ => break,
            }
        }
        while start_line < cur_start && line_indent(start_line).is_none() {
            start_line += 1;
        }
        while end_line > cur_end && line_indent(end_line).is_none() {
            end_line -= 1;
        }

        let start_idx = self.rope.line_to_char(start_line);
        let end_idx = self.rope.line_to_char(end_line) + self.line_len_chars(end_line);
        self.extra_cursors.clear();
        self.selection_anchor = Some(start_idx);
        self.set_cursor_from_char_idx(end_idx);
        true
    }

    /// st-07a: every line as owned strings for the pure fold model (folds
    /// are a rare interaction; the rope copy is deliberately simple).
    fn fold_lines(&self) -> Vec<String> {
        (0..self.rope.len_lines())
            .map(|l| self.rope.line(l).to_string())
            .collect()
    }

    /// Ctrl+Shift+[: fold the block at the caret (own block, else the
    /// innermost enclosing one). True when state changed.
    pub fn fold_block(&mut self) -> bool {
        let owned = self.fold_lines();
        let lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        crate::editor::fold::block_at(&lines, self.cursor_line)
            .is_some_and(|(s, _)| self.folds.fold(s))
    }

    /// Ctrl+Shift+]: unfold the block the caret sits in (or opens).
    pub fn unfold_block(&mut self) -> bool {
        let owned = self.fold_lines();
        let lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        crate::editor::fold::block_at(&lines, self.cursor_line)
            .is_some_and(|(s, _)| self.folds.unfold(s))
    }

    /// Ctrl+K Ctrl+<n>: fold every block at nesting level `level` (1-based);
    /// returns how many folds were ADDED.
    pub fn fold_all_at_level(&mut self, level: usize) -> usize {
        let owned = self.fold_lines();
        let lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let mut added = 0;
        for s in crate::editor::fold::blocks_at_level(&lines, level) {
            added += self.folds.fold(s) as usize;
        }
        added
    }

    /// Unfold everything; returns how many folds were cleared.
    pub fn unfold_all(&mut self) -> usize {
        self.folds.unfold_all()
    }

    /// Reconcile fold starts after an edit or reload (dead starts drop; the
    /// rest stay folded). Public for st-07b's wiring.
    #[allow(dead_code)] // st-07a: model stage; st-07b edit hook calls it on text change
    pub fn prune_folds(&mut self) {
        let owned = self.fold_lines();
        let lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        self.folds.prune(&lines);
    }

    /// Adds an extra cursor on the line above (`delta < 0`) or below (`delta > 0`) the extreme cursor.
    pub fn add_cursor_vertical(&mut self, delta: isize) -> bool {
        let lc = self.rope.len_lines();
        if lc == 0 || delta == 0 {
            return false;
        }
        let all = self.all_cursors_sorted();
        let (extreme_idx, _) = if delta < 0 {
            (all.first().map_or(0, |x| x.0), true)
        } else {
            (all.last().map_or(0, |x| x.0), false)
        };
        let cur_line = self.rope.char_to_line(extreme_idx.min(self.rope.len_chars()));
        let col = extreme_idx.saturating_sub(self.rope.line_to_char(cur_line));
        let target_line_i = cur_line as isize + delta;
        if target_line_i < 0 || target_line_i >= lc as isize {
            return false;
        }
        let target_line = target_line_i as usize;
        let target_col = col.min(self.line_len_chars(target_line));
        let target_idx = self.rope.line_to_char(target_line) + target_col;
        let primary_idx = self.cursor_char_idx();
        if target_idx == primary_idx || self.extra_cursors.iter().any(|&(c, _)| c == target_idx) {
            return false;
        }
        self.extra_cursors.push((target_idx, None));
        true
    }

    /// Extracts structural symbols (functions, structs, classes, headings) with 0-based line numbers for Goto Symbol (Ctrl+R).
    pub fn extract_symbols(&self) -> Vec<(usize, String)> {
        const PREFIXES: &[&str] = &[
            "pub async fn ",
            "pub(crate) fn ",
            "pub fn ",
            "async fn ",
            "fn ",
            "pub struct ",
            "struct ",
            "pub enum ",
            "enum ",
            "pub trait ",
            "trait ",
            "pub mod ",
            "mod ",
            "pub type ",
            "type ",
            "impl ",
            "async def ",
            "def ",
            "class ",
            "export async function ",
            "export function ",
            "local function ",
            "function ",
            "func ",
            "### ",
            "## ",
            "# ",
        ];
        let mut out = Vec::new();
        for (line_i, line) in self.rope.lines().enumerate() {
            let cow = std::borrow::Cow::from(line);
            let trimmed = cow.trim();
            if trimmed.is_empty() {
                continue;
            }
            if PREFIXES.iter().any(|p| trimmed.starts_with(p)) {
                let summary: String = trimmed
                    .split('{')
                    .next()
                    .unwrap_or(trimmed)
                    .trim()
                    .chars()
                    .take(64)
                    .collect();
                out.push((line_i, summary));
            }
        }
        out
    }

    /// ed-13: language-aware symbol outline for Goto Symbol. When the file's
    /// extension maps to a known language, per-language regex rules decide the
    /// symbols (comments stay out, `# heading` lines are not Python symbols);
    /// otherwise falls back to the generic prefix scan above, so untitled and
    /// unknown buffers keep the legacy behavior byte-for-byte.
    pub fn extract_symbols_lang(&self, filename: Option<&str>) -> Vec<(usize, String)> {
        match super::outline::lang_for_filename(filename) {
            Some(lang) => super::outline::extract_outline(&self.rope.to_string(), lang),
            None => self.extract_symbols(),
        }
    }

    /// Goto Symbol against the buffer's own path (generic fallback when the
    /// buffer is untitled or has an unknown extension).
    pub fn extract_symbols_auto(&self) -> Vec<(usize, String)> {
        self.extract_symbols_lang(
            self.path
                .as_ref()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str()),
        )
    }

    /// Number of rope lines; an empty buffer still has one line.
    pub fn line_count(&self) -> usize {
        self.rope.len_lines().max(1)
    }

    /// Transposes the two characters around the cursor (Ctrl+T), or swaps two active selections.
    pub fn transpose(&mut self) -> bool {
        if self.extra_cursors.len() == 1 {
            let list = self.all_cursors_sorted();
            if let (Some(a0), Some(a1)) = (list[0].1, list[1].1) {
                let (s0, e0) = (a0.min(list[0].0), a0.max(list[0].0));
                let (s1, e1) = (a1.min(list[1].0), a1.max(list[1].0));
                if s0 < e0 && s1 < e1 && e0 <= s1 {
                    let t0 = self.rope.slice(s0..e0).to_string();
                    let t1 = self.rope.slice(s1..e1).to_string();
                    let gid = self.alloc_group_id(LastEditKind::None);
                    let before_cursor = (self.cursor_line, self.cursor_col);
                    let before_anchor = self.selection_anchor;
                    self.rope.remove(s1..e1);
                    self.rope.insert(s1, &t0);
                    self.push_undo_entry(s1, t1.clone(), t0.clone(), before_cursor, before_anchor, gid);
                    self.rope.remove(s0..e0);
                    self.rope.insert(s0, &t1);
                    self.push_undo_entry(s0, t0, t1, before_cursor, before_anchor, gid);
                    self.dirty = true;
                    return true;
                }
            }
        }
        self.extra_cursors.clear();
        self.selection_anchor = None;
        let line_start = self.rope.line_to_char(self.cursor_line);
        let line_len = self.line_len_chars(self.cursor_line);
        if line_len < 2 {
            return false;
        }
        let col = self.cursor_col.min(line_len);
        let swap_col = if col == 0 {
            0
        } else if col == line_len {
            line_len - 2
        } else {
            col - 1
        };
        let idx = line_start + swap_col;
        let c1 = self.rope.char(idx);
        let c2 = self.rope.char(idx + 1);
        let old_s: String = [c1, c2].into_iter().collect();
        let new_s: String = [c2, c1].into_iter().collect();
        let gid = self.alloc_group_id(LastEditKind::None);
        let before_cursor = (self.cursor_line, self.cursor_col);
        let before_anchor = self.selection_anchor;
        self.rope.remove(idx..idx + 2);
        self.rope.insert(idx, &new_s);
        self.cursor_col = (swap_col + 2).min(line_len);
        self.dirty = true;
        self.push_undo_entry(idx, old_s, new_s, before_cursor, before_anchor, gid);
        true
    }

    /// Progressively expands selection: word -> line -> indentation block -> all (Ctrl+Shift+Space).
    pub fn expand_selection(&mut self) -> bool {
        self.push_soft_undo();
        let total = self.rope.len_chars();
        if total == 0 {
            return false;
        }
        let Some((s, e)) = self.selected_range() else {
            self.extra_cursors.clear();
            self.select_word_at_cursor();
            if self.selected_range().is_none() {
                self.select_line_at_cursor();
            }
            return true;
        };
        if s == 0 && e == total {
            return false;
        }
        let start_line = self.rope.char_to_line(s);
        let end_line = self.rope.char_to_line(e);
        if start_line == end_line {
            let line_start = self.rope.line_to_char(start_line);
            let line_end = line_start + self.line_len_chars(start_line);
            if s > line_start || e < line_end {
                self.extra_cursors.clear();
                self.selection_anchor = Some(line_start);
                self.set_cursor_from_char_idx(line_end);
                return true;
            }
        }
        let prev = (s, e);
        if self.expand_selection_to_indentation()
            && self.selected_range() != Some(prev) {
                return true;
            }
        self.select_all();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_basic_insert_newline_auto_indent_and_backspace() {
        let mut buf = Buffer::new(1);
        buf.insert_str("    fn foo()");
        buf.insert_newline();
        assert_eq!(buf.cursor_line, 1);
        assert_eq!(buf.cursor_col, 4);
        assert_eq!(buf.rope.to_string(), "    fn foo()\n    ");
        buf.insert_str("x");
        assert_eq!(buf.rope.to_string(), "    fn foo()\n    x");
        buf.backspace();
        assert_eq!(buf.rope.to_string(), "    fn foo()\n    ");
    }

    #[test]
    fn test_selection_collapse_on_left_right() {
        let mut buf = Buffer::new(1);
        buf.set_text("hello world");
        buf.set_cursor_clamped(0, 2);
        for _ in 0..4 {
            buf.move_right(true);
        }
        assert_eq!(buf.selected_text().as_deref(), Some("llo "));
        // Left without shift collapses to selection start (col 2)
        buf.move_left(false);
        assert_eq!(buf.selected_range(), None);
        assert_eq!(buf.cursor_col, 2);

        // Select again, then Right without shift collapses to selection end (col 6)
        for _ in 0..4 {
            buf.move_right(true);
        }
        buf.move_right(false);
        assert_eq!(buf.selected_range(), None);
        assert_eq!(buf.cursor_col, 6);
    }

    #[test]
    fn test_word_navigation_and_deletion() {
        let mut buf = Buffer::new(1);
        buf.set_text("alpha beta_123 gamma");
        buf.set_cursor_clamped(0, 0);
        buf.move_word_right(false);
        assert_eq!(buf.cursor_col, 5); // end of "alpha"
        buf.move_word_right(false);
        assert_eq!(buf.cursor_col, 14); // end of "beta_123"
        buf.move_word_left(false);
        assert_eq!(buf.cursor_col, 6); // start of "beta_123"
        buf.delete_word_right();
        assert_eq!(buf.rope.to_string(), "alpha  gamma");
        buf.move_doc_end(false);
        buf.delete_word_left();
        assert_eq!(buf.rope.to_string(), "alpha  ");
    }

    #[test]
    fn test_undo_redo_coalescing_and_groups() {
        let mut buf = Buffer::new(1);
        for ch in ["a", "b", "c"] {
            buf.insert_str(ch);
        }
        buf.insert_str(" ");
        for ch in ["d", "e"] {
            buf.insert_str(ch);
        }
        assert_eq!(buf.rope.to_string(), "abc de");
        assert!(buf.undo()); // undoes "de"
        assert_eq!(buf.rope.to_string(), "abc ");
        assert!(buf.undo()); // undoes " "
        assert_eq!(buf.rope.to_string(), "abc");
        assert!(buf.undo()); // undoes "abc"
        assert_eq!(buf.rope.to_string(), "");
        assert!(!buf.undo());
        assert!(buf.redo());
        assert_eq!(buf.rope.to_string(), "abc");
        assert!(buf.redo());
        assert_eq!(buf.rope.to_string(), "abc ");
        // New edit clears redo stack
        buf.insert_str("x");
        assert!(!buf.redo());
    }

    #[test]
    fn test_indent_and_unindent_multiline() {
        let mut buf = Buffer::new(1);
        buf.set_text("one\ntwo\nthree");
        buf.select_all();
        buf.indent_or_insert_tab(4);
        assert_eq!(buf.rope.to_string(), "    one\n    two\n    three");
        buf.unindent(4);
        assert_eq!(buf.rope.to_string(), "one\ntwo\nthree");
        assert!(buf.undo());
        assert_eq!(buf.rope.to_string(), "    one\n    two\n    three");
    }

    #[test]
    fn test_double_triple_click_and_utf8_hit_test() {
        let mut buf = Buffer::new(1);
        buf.set_text("안녕 hello world\n둘째줄");
        buf.move_to_line_byte(0, 8, false); // inside "hello"
        buf.select_word_at_cursor();
        assert_eq!(buf.selected_text().as_deref(), Some("hello"));
        buf.select_line_at_cursor();
        assert_eq!(buf.selected_text().as_deref(), Some("안녕 hello world\n"));
        // Multi-byte UTF-8 boundary clamping
        buf.move_to_line_byte(0, 1, false);
        assert_eq!(buf.cursor_col, 0);
    }

    #[test]
    fn test_crlf_backspace_and_delete_forward() {
        let mut buf = Buffer::new(1);
        buf.set_text("abc\r\ndef");
        buf.set_cursor_clamped(1, 0);
        buf.backspace();
        assert_eq!(buf.rope.to_string(), "abcdef");
        assert_eq!(buf.cursor_line, 0);
        assert_eq!(buf.cursor_col, 3);
        assert!(buf.undo());
        assert_eq!(buf.rope.to_string(), "abc\r\ndef");

        buf.set_cursor_clamped(0, 3);
        buf.delete_forward();
        assert_eq!(buf.rope.to_string(), "abcdef");
    }

    #[test]
    fn test_dirty_flag_tracks_clean_undo_point() {
        let mut buf = Buffer::new(1);
        assert!(!buf.dirty);
        buf.insert_str("abc");
        assert!(buf.dirty);
        assert!(buf.undo());
        assert!(!buf.dirty);
        assert!(buf.redo());
        assert!(buf.dirty);
        assert!(buf.undo());
        assert!(!buf.dirty);
        assert_eq!(buf.title(), "untitled");

        let fname = format!("pyro_test_save_as_{}.txt", std::process::id());
        let tmp = std::env::temp_dir().join(&fname);
        buf.insert_str("hello");
        assert!(buf.dirty);
        assert_eq!(buf.title(), "untitled *");
        buf.save_as(tmp.clone()).unwrap();
        assert!(!buf.dirty);
        assert_eq!(buf.title(), fname);
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn test_line_ops_delete_dup_select_comment() {
        let mut buf = Buffer::new(1);
        buf.path = Some(PathBuf::from("test.rs"));
        buf.set_text("let a = 1;\nlet b = 2;\nlet c = 3;");
        buf.set_cursor_clamped(1, 2);
        buf.duplicate_line();
        assert_eq!(buf.rope.to_string(), "let a = 1;\nlet b = 2;\nlet b = 2;\nlet c = 3;");
        assert_eq!(buf.cursor_line, 2);

        buf.delete_line();
        assert_eq!(buf.rope.to_string(), "let a = 1;\nlet b = 2;\nlet c = 3;");

        buf.set_cursor_clamped(0, 0);
        buf.select_line_extend();
        buf.select_line_extend();
        buf.toggle_comment();
        assert_eq!(buf.rope.to_string(), "// let a = 1;\n// let b = 2;\nlet c = 3;");
        buf.toggle_comment();
        assert_eq!(buf.rope.to_string(), "let a = 1;\nlet b = 2;\nlet c = 3;");
    }

    #[test]
    fn test_find_match_forward_backward_wrap() {
        let mut buf = Buffer::new(1);
        buf.set_text("Alpha beta alpha GAMMA alpha");
        buf.set_cursor_clamped(0, 0);
        assert_eq!(buf.find_match("alpha", true, true), (1, 3));
        assert_eq!(buf.selected_text().as_deref(), Some("Alpha"));
        assert_eq!(buf.find_match("alpha", true, false), (2, 3));
        assert_eq!(buf.selected_text().as_deref(), Some("alpha"));
        assert_eq!(buf.find_match("alpha", true, false), (3, 3));
        // Wrap around forward
        assert_eq!(buf.find_match("alpha", true, false), (1, 3));
        // Wrap around backward
        assert_eq!(buf.find_match("alpha", false, false), (3, 3));
        assert_eq!(buf.find_match("missing", true, true), (0, 0));
    }

    #[test]
    fn test_move_lines_vertical_single_and_selection_with_undo() {
        let mut buf = Buffer::new(1);
        buf.set_text("one\ntwo\nthree\nfour");
        buf.set_cursor_clamped(2, 2); // "th|ree"
        buf.move_lines_vertical(true);
        assert_eq!(buf.rope.to_string(), "one\nthree\ntwo\nfour");
        assert_eq!((buf.cursor_line, buf.cursor_col), (1, 2));
        buf.move_lines_vertical(false);
        assert_eq!(buf.rope.to_string(), "one\ntwo\nthree\nfour");
        assert_eq!((buf.cursor_line, buf.cursor_col), (2, 2));
        assert!(buf.undo());
        assert_eq!(buf.rope.to_string(), "one\nthree\ntwo\nfour");

        // Multi-line selection move down
        buf.set_text("a\nb\nc\nd");
        buf.set_cursor_clamped(0, 0);
        buf.select_line_extend();
        buf.select_line_extend(); // selects "a\nb\n"
        buf.move_lines_vertical(false);
        assert_eq!(buf.rope.to_string(), "c\na\nb\nd");
    }

    #[test]
    fn test_replace_current_and_replace_all_with_undo() {
        let mut buf = Buffer::new(1);
        buf.set_text("foo bar FOO baz foo");
        buf.set_cursor_clamped(0, 0);
        assert!(buf.replace_current("foo", "qux")); // selects first "foo"
        assert!(buf.replace_current("foo", "qux")); // replaces first, jumps to second "FOO"
        assert_eq!(buf.rope.to_string(), "qux bar FOO baz foo");
        let count = buf.replace_all("foo", "xyz");
        assert_eq!(count, 2);
        assert_eq!(buf.rope.to_string(), "qux bar xyz baz xyz");
        // Single undo reverts both replace_all occurrences
        assert!(buf.undo());
        assert_eq!(buf.rope.to_string(), "qux bar FOO baz foo");
    }

    #[test]
    fn test_join_lines_and_trim_trailing_whitespace() {
        let mut buf = Buffer::new(1);
        buf.set_text("hello   \n   world  \n  ! ");
        assert_eq!(buf.trim_trailing_whitespace(), 3);
        assert_eq!(buf.rope.to_string(), "hello\n   world\n  !");
        assert!(buf.undo());
        assert_eq!(buf.rope.to_string(), "hello   \n   world  \n  ! ");

        buf.set_text("alpha\n    beta\n  gamma");
        buf.set_cursor_clamped(0, 0);
        buf.join_lines();
        assert_eq!(buf.rope.to_string(), "alpha beta\n  gamma");
        buf.select_all();
        buf.join_lines();
        assert_eq!(buf.rope.to_string(), "alpha beta gamma");
        assert!(buf.undo());
        assert_eq!(buf.rope.to_string(), "alpha beta\n  gamma");

        // CRLF trailing whitespace + 5k-line functional check
        buf.set_text("a  \t\r\nb\t \r\nc");
        assert_eq!(buf.trim_trailing_whitespace(), 2);
        assert_eq!(buf.rope.to_string(), "a\r\nb\r\nc");

        let mut big = String::new();
        for i in 0..5000 {
            big.push_str(&format!("line_{:04}   \n", 5000 - i));
        }
        buf.set_text(&big);
        assert_eq!(buf.trim_trailing_whitespace(), 5000);
        assert!(buf.sort_lines());
    }

    #[test]
    fn test_matching_bracket_and_jump() {
        let mut buf = Buffer::new(1);
        buf.set_text("fn f() { let a = [1, (2 + 3)]; }");
        buf.set_cursor_clamped(0, 7); // on '{'
        assert_eq!(buf.matching_bracket_pair(), Some((7, 31)));
        assert!(buf.jump_to_matching_bracket(false));
        assert_eq!(buf.cursor_col, 31); // on '}'
        assert!(buf.jump_to_matching_bracket(false));
        assert_eq!(buf.cursor_col, 7); // back on '{'

        // Cursor just after ']' (col 29)
        buf.set_cursor_clamped(0, 29);
        assert_eq!(buf.matching_bracket_pair(), Some((28, 17)));
        assert!(buf.jump_to_matching_bracket(false));
        assert_eq!(buf.cursor_col, 18); // right after '['

        // Select to matching bracket
        buf.set_cursor_clamped(0, 7); // on '{'
        assert!(buf.jump_to_matching_bracket(true));
        assert_eq!(buf.selected_text().as_deref(), Some("{ let a = [1, (2 + 3)]; "));
    }

    #[test]
    fn test_case_transform_and_sort_lines_with_undo() {
        let mut buf = Buffer::new(1);
        buf.set_text("hello World");
        buf.select_all();
        assert!(buf.transform_selection_case(true));
        assert_eq!(buf.rope.to_string(), "HELLO WORLD");
        assert!(buf.transform_selection_case(false));
        assert_eq!(buf.rope.to_string(), "hello world");
        assert!(buf.undo());
        assert_eq!(buf.rope.to_string(), "HELLO WORLD");

        buf.set_text("cherry\nApple\nbanana");
        assert!(buf.sort_lines());
        assert_eq!(buf.rope.to_string(), "Apple\nbanana\ncherry");
        assert!(buf.undo());
        assert_eq!(buf.rope.to_string(), "cherry\nApple\nbanana");
    }

    #[test]
    fn test_insert_line_below_and_above_with_indent_and_undo() {
        let mut buf = Buffer::new(1);
        buf.set_text("    hello world");
        buf.set_cursor_clamped(0, 6); // middle of "hello"
        buf.insert_line_below();
        assert_eq!(buf.rope.to_string(), "    hello world\n    ");
        assert_eq!((buf.cursor_line, buf.cursor_col), (1, 4));
        buf.insert_str("next");
        buf.insert_line_above();
        assert_eq!(buf.rope.to_string(), "    hello world\n    \n    next");
        assert_eq!((buf.cursor_line, buf.cursor_col), (1, 4));
        assert!(buf.undo());
        assert_eq!(buf.rope.to_string(), "    hello world\n    next");
    }

    #[test]
    fn test_delete_to_line_start_and_end_with_undo() {
        let mut buf = Buffer::new(1);
        buf.set_text("alpha beta gamma");
        buf.set_cursor_clamped(0, 6); // "alpha |beta gamma"
        buf.delete_to_line_start();
        assert_eq!(buf.rope.to_string(), "beta gamma");
        assert_eq!(buf.cursor_col, 0);
        assert!(buf.undo());
        assert_eq!(buf.rope.to_string(), "alpha beta gamma");

        buf.set_cursor_clamped(0, 10); // "alpha beta| gamma"
        buf.delete_to_line_end();
        assert_eq!(buf.rope.to_string(), "alpha beta");
        assert!(buf.undo());
        assert_eq!(buf.rope.to_string(), "alpha beta gamma");
    }

    #[test]
    fn test_buffer_stats_lines_words_chars_bytes() {
        let mut buf = Buffer::new(1);
        buf.set_text("hello world\n안녕 pyro");
        assert_eq!(buf.stats(), (2, 4, 19, 23));
    }

    #[test]
    fn test_left_right_across_empty_lines_and_crlf() {
        let mut buf = Buffer::new(1);
        buf.set_text("a\n\nb\r\n\r\nc");
        buf.set_cursor_clamped(0, 1); // after 'a'
        buf.move_right(false);
        assert_eq!((buf.cursor_line, buf.cursor_col), (1, 0)); // empty line
        buf.move_right(false);
        assert_eq!((buf.cursor_line, buf.cursor_col), (2, 0)); // before 'b'
        buf.move_right(false);
        assert_eq!((buf.cursor_line, buf.cursor_col), (2, 1)); // after 'b'
        buf.move_right(false);
        assert_eq!((buf.cursor_line, buf.cursor_col), (3, 0)); // CRLF empty line
        buf.move_right(false);
        assert_eq!((buf.cursor_line, buf.cursor_col), (4, 0)); // before 'c'

        // Walk all the way back left
        buf.move_left(false);
        assert_eq!((buf.cursor_line, buf.cursor_col), (3, 0));
        buf.move_left(false);
        assert_eq!((buf.cursor_line, buf.cursor_col), (2, 1));
        buf.move_left(false);
        assert_eq!((buf.cursor_line, buf.cursor_col), (2, 0));
        buf.move_left(false);
        assert_eq!((buf.cursor_line, buf.cursor_col), (1, 0));
        buf.move_left(false);
        assert_eq!((buf.cursor_line, buf.cursor_col), (0, 1));
    }

    #[test]
    fn test_auto_pair_surround_overtype_and_empty_backspace() {
        let mut buf = Buffer::new(1);
        buf.insert_typing_str("(");
        assert_eq!(buf.rope.to_string(), "()");
        assert_eq!(buf.cursor_col, 1);

        buf.insert_typing_str("x");
        assert_eq!(buf.rope.to_string(), "(x)");
        assert_eq!(buf.cursor_col, 2);

        // Overtype ')'
        buf.insert_typing_str(")");
        assert_eq!(buf.rope.to_string(), "(x)");
        assert_eq!(buf.cursor_col, 3);

        // Empty pair backspace
        buf.set_text("");
        buf.insert_typing_str("[");
        assert_eq!(buf.rope.to_string(), "[]");
        buf.backspace();
        assert_eq!(buf.rope.to_string(), "");

        // Surround selection
        buf.set_text("hello");
        buf.select_all();
        buf.insert_typing_str("\"");
        assert_eq!(buf.rope.to_string(), "\"hello\"");
        assert_eq!(buf.selected_text().as_deref(), Some("hello"));
        assert!(buf.undo());
        assert_eq!(buf.rope.to_string(), "hello");

        // Apostrophe inside word should NOT auto-pair
        buf.set_text("don");
        buf.move_doc_end(false);
        buf.insert_typing_str("'");
        buf.insert_typing_str("t");
        assert_eq!(buf.rope.to_string(), "don't");
    }

    #[test]
    fn test_multi_cursor_ctrl_d_edit_move_copy_and_undo() {
        let mut buf = Buffer::new(1);
        buf.set_text("foo = 1\nbar = foo + 2\nfoo = 3");
        buf.set_cursor_clamped(0, 1); // inside first "foo"
        assert!(buf.select_next_occurrence());
        assert_eq!(buf.cursor_count(), 1);
        assert_eq!(buf.selected_text().as_deref(), Some("foo"));

        assert!(buf.select_next_occurrence());
        assert_eq!(buf.cursor_count(), 2);
        assert!(buf.select_next_occurrence());
        assert_eq!(buf.cursor_count(), 3);
        assert_eq!(buf.selected_text().as_deref(), Some("foo\nfoo\nfoo"));

        // Simultaneous edit across all 3 cursors!
        buf.insert_typing_str("baz");
        assert_eq!(buf.rope.to_string(), "baz = 1\nbar = baz + 2\nbaz = 3");
        buf.backspace();
        assert_eq!(buf.rope.to_string(), "ba = 1\nbar = ba + 2\nba = 3");
        buf.move_left(false);
        buf.insert_typing_str("x");
        assert_eq!(buf.rope.to_string(), "bxa = 1\nbar = bxa + 2\nbxa = 3");

        // Esc clears extra cursors
        assert!(buf.clear_extra_cursors());
        assert_eq!(buf.cursor_count(), 1);

        // Single undo reverts last multi-cursor edit cleanly
        assert!(buf.undo());
        assert_eq!(buf.rope.to_string(), "ba = 1\nbar = ba + 2\nba = 3");

        // Alt+F3 select all occurrences
        buf.set_text("cat dog cat bird cat");
        buf.set_cursor_clamped(0, 0);
        assert_eq!(buf.select_all_occurrences(), 3);
        assert_eq!(buf.cursor_count(), 3);
    }

    #[test]
    fn test_bookmarks_toggle_next_prev_clear() {
        let mut buf = Buffer::new(1);
        buf.set_text("line0\nline1\nline2\nline3\nline4");

        // No bookmarks initially
        assert!(!buf.next_bookmark());
        assert!(!buf.prev_bookmark());

        // Toggle bookmarks on lines 1 and 3
        buf.set_cursor_clamped(1, 2);
        assert!(buf.toggle_bookmark());
        buf.set_cursor_clamped(3, 0);
        assert!(buf.toggle_bookmark());
        assert_eq!(buf.bookmarks.len(), 2);

        // Navigate forward with wrap-around
        buf.set_cursor_clamped(0, 0);
        assert!(buf.next_bookmark());
        assert_eq!(buf.cursor_line, 1);
        assert!(buf.next_bookmark());
        assert_eq!(buf.cursor_line, 3);
        assert!(buf.next_bookmark());
        assert_eq!(buf.cursor_line, 1);

        // Navigate backward with wrap-around
        assert!(buf.prev_bookmark());
        assert_eq!(buf.cursor_line, 3);
        assert!(buf.prev_bookmark());
        assert_eq!(buf.cursor_line, 1);

        // Toggle off line 1
        assert!(!buf.toggle_bookmark());
        assert_eq!(buf.bookmarks.len(), 1);

        // Clear remaining bookmarks
        assert_eq!(buf.clear_bookmarks(), 1);
        assert!(buf.bookmarks.is_empty());
        assert!(!buf.next_bookmark());
    }

    #[test]
    fn test_multi_cursor_split_lines_enter_delete_and_navigation() {
        let mut buf = Buffer::new(1);
        buf.set_text("alpha\nbeta\ngamma");
        buf.select_all();
        assert_eq!(buf.split_selection_into_lines(), 3);
        assert_eq!(buf.cursor_count(), 3);

        // Append "!" to all 3 lines
        buf.insert_typing_str("!");
        assert_eq!(buf.rope.to_string(), "alpha!\nbeta!\ngamma!");

        // Home moves all 3 cursors to line start, Delete removes first char on each line
        buf.move_home(false);
        buf.delete_forward();
        assert_eq!(buf.rope.to_string(), "lpha!\neta!\namma!");

        // End moves all 3 cursors to line end, Enter inserts newline on all 3 lines
        buf.move_end(false);
        buf.insert_newline();
        assert_eq!(buf.rope.to_string(), "lpha!\n\neta!\n\namma!\n");
    }

    #[test]
    fn test_expand_selection_to_indentation() {
        let mut buf = Buffer::new(1);
        buf.set_text("fn main() {\n    let a = 1;\n    let b = 2;\n    \n    let c = 3;\n}");
        buf.set_cursor_clamped(2, 6);
        assert!(buf.expand_selection_to_indentation());
        assert_eq!(
            buf.selected_text().as_deref(),
            Some("    let a = 1;\n    let b = 2;\n    \n    let c = 3;")
        );
    }

    #[test]
    fn test_add_cursor_vertical() {
        let mut buf = Buffer::new(1);
        buf.set_text("aaa\nbbb\nccc");
        buf.set_cursor_clamped(0, 2);
        assert!(buf.add_cursor_vertical(1));
        assert!(buf.add_cursor_vertical(1));
        assert_eq!(buf.cursor_count(), 3);
        assert!(!buf.add_cursor_vertical(1)); // at last line
        buf.insert_typing_str("X");
        assert_eq!(buf.rope.to_string(), "aaXa\nbbXb\nccXc");
    }

    #[test]
    fn test_extract_symbols() {
        let mut buf = Buffer::new(1);
        buf.set_text("# Title\npub struct Foo {\n    x: i32,\n}\nimpl Foo {\n    pub fn bar(&self) {}\n}\n");
        let syms = buf.extract_symbols();
        assert_eq!(
            syms,
            vec![
                (0, "# Title".to_string()),
                (1, "pub struct Foo".to_string()),
                (4, "impl Foo".to_string()),
                (5, "pub fn bar(&self)".to_string()),
            ]
        );

        let mut big = String::new();
        for i in 0..10_000 {
            if i % 100 == 0 {
                big.push_str(&format!("pub mod m_{i} {{}}\n"));
            } else {
                big.push_str("    let x = 1 + 2;\n");
            }
        }
        buf.set_text(&big);
        let big_syms = buf.extract_symbols();
        assert_eq!(big_syms.len(), 100);
    }

    #[test]
    fn ed13_extract_symbols_lang_is_language_scoped() {
        // `# heading` lines are Markdown symbols, NOT Python ones; python
        // comments must never surface as python symbols. The generic legacy
        // scan (None filename) keeps its old behavior untouched.
        let mut buf = Buffer::new(1);
        buf.set_text("# Heading one\n# def commented_out():\n\ndef real():\n    pass\n\nclass C:\n    def m(self):\n        pass\n");
        let py = buf.extract_symbols_lang(Some("app.py"));
        assert_eq!(
            py,
            vec![
                (3, "def real():".to_string()),
                (6, "class C:".to_string()),
                (7, "def m(self):".to_string()),
            ]
        );
        let md = buf.extract_symbols_lang(Some("NOTES.MD"));
        assert_eq!(
            md,
            vec![(0, "# Heading one".to_string()), (1, "# def commented_out():".to_string())]
        );
        // Unknown extension / untitled -> legacy generic prefix scan.
        let legacy = buf.extract_symbols_lang(Some("weird.xyz"));
        assert_eq!(legacy, buf.extract_symbols());
        assert!(legacy.iter().any(|(_, s)| s == "# Heading one"));
        assert!(buf.extract_symbols_lang(None).iter().any(|(_, s)| s == "class C:"));
    }

    #[test]
    fn ed13_extract_symbols_auto_follows_buffer_path() {
        let mut buf = Buffer::new(1);
        buf.set_text("# note\nfn alpha() {}\npub struct Beta;\n// fn ghost() {}\n");
        // Untitled buffer: generic scan picks the Markdown heading too.
        let generic = buf.extract_symbols_auto();
        assert!(generic.iter().any(|(_, s)| s == "# note"));
        buf.path = Some(std::path::PathBuf::from("/tmp/deep/dir/demo.rs"));
        let rs = buf.extract_symbols_auto();
        assert_eq!(
            rs,
            vec![(1, "fn alpha()".to_string()), (2, "pub struct Beta;".to_string())]
        );
    }

    #[test]
    fn ed13_line_count_never_zero() {
        let buf = Buffer::new(1);
        assert_eq!(buf.line_count(), 1); // empty buffer still has one line
        let mut buf2 = Buffer::new(1);
        buf2.set_text("a\nb\nc");
        assert_eq!(buf2.line_count(), 3);
        buf2.set_text("a\nb\n");
        assert_eq!(buf2.line_count(), 3); // trailing newline keeps its phantom row
    }

    #[test]
    fn test_transpose_and_expand_selection_and_multi_cursor_tab() {
        let mut buf = Buffer::new(1);
        buf.set_text("ab");
        buf.set_cursor_clamped(0, 1);
        assert!(buf.transpose());
        assert_eq!(buf.rope.to_string(), "ba");
        assert!(buf.undo());
        assert_eq!(buf.rope.to_string(), "ab");

        // Progressive expand selection: word -> line -> indentation -> all
        buf.set_text("fn f() {\n    let alpha = 1;\n    let beta = 2;\n}");
        buf.set_cursor_clamped(1, 9); // inside "alpha"
        assert!(buf.expand_selection());
        assert_eq!(buf.selected_text().as_deref(), Some("alpha"));
        assert!(buf.expand_selection());
        assert_eq!(buf.selected_text().as_deref(), Some("    let alpha = 1;"));
        assert!(buf.expand_selection());
        assert_eq!(
            buf.selected_text().as_deref(),
            Some("    let alpha = 1;\n    let beta = 2;")
        );
        assert!(buf.expand_selection());
        assert_eq!(
            buf.selected_text().as_deref(),
            Some("fn f() {\n    let alpha = 1;\n    let beta = 2;\n}")
        );

        // Multi-cursor Tab
        buf.set_text("a\nb");
        buf.set_cursor_clamped(0, 0);
        assert!(buf.add_cursor_vertical(1));
        buf.indent_or_insert_tab(2);
        assert_eq!(buf.rope.to_string(), "  a\n  b");
    }

    #[test]
    fn test_select_all_matching_query_and_find_ranges_in_lines() {
        let mut buf = Buffer::new(1);
        buf.set_text("foo 1\nbar 2\nfoo 3\nfoo 4");
        let ranges = buf.find_ranges_in_lines("foo", 1, 2, 100, true);
        assert_eq!(ranges.len(), 1);
        assert_eq!(ranges[0], (12, 15));

        assert_eq!(buf.select_all_matching_query("foo"), 3);
        assert_eq!(buf.cursor_count(), 3);
    }

    #[test]
    fn test_case_sensitive_find_replace_and_line_transforms() {
        let mut buf = Buffer::new(1);
        buf.set_text("Foo foo Foo");
        assert_eq!(buf.find_match_with_case("Foo", true, true, true), (1, 2));
        assert_eq!(buf.find_match_with_case("Foo", true, true, false), (1, 3));
        assert_eq!(buf.replace_all_with_case("Foo", "Bar", true), 2);
        assert_eq!(buf.rope.to_string(), "Bar foo Bar");

        // Unique / Reverse / Title Case
        buf.set_text("b\na\nb\nc");
        assert_eq!(buf.unique_lines(), 1);
        assert_eq!(buf.rope.to_string(), "b\na\nc");
        assert!(buf.reverse_lines());
        assert_eq!(buf.rope.to_string(), "c\na\nb");

        buf.set_text("hello world_test");
        buf.select_all();
        assert!(buf.to_title_case());
        assert_eq!(buf.rope.to_string(), "Hello World_Test");
    }

    #[test]
    fn test_multi_cursor_paste_per_cursor_and_word_delete() {
        let mut buf = Buffer::new(1);
        buf.set_text("a\nb\nc");
        buf.select_all();
        buf.split_selection_into_lines();
        // 3 cursors at end of lines "a", "b", "c"
        buf.paste_str("1\n2\n3");
        assert_eq!(buf.rope.to_string(), "a1\nb2\nc3");
        buf.undo();
        assert_eq!(buf.rope.to_string(), "a\nb\nc");

        // Multi-cursor word delete left
        buf.set_text("foo_one\nbar_two");
        buf.move_to_line_byte(0, 7, false);
        assert!(buf.add_cursor_vertical(1));
        buf.delete_word_left();
        assert_eq!(buf.rope.to_string(), "\n");
        buf.undo();
        assert_eq!(buf.rope.to_string(), "foo_one\nbar_two");

        // Multi-cursor delete_to_line_end & delete_to_line_start
        buf.set_text("abc def\n123 456");
        buf.move_to_line_byte(0, 3, false);
        assert!(buf.add_cursor_vertical(1));
        buf.delete_to_line_end();
        assert_eq!(buf.rope.to_string(), "abc\n123");
        buf.delete_to_line_start();
        assert_eq!(buf.rope.to_string(), "\n");
    }

    #[test]
    fn test_multi_cursor_line_ops() {
        let mut buf = Buffer::new(1);
        buf.set_text("one\ntwo\nthree\nfour");
        buf.move_to_line_byte(0, 1, false);
        assert!(buf.add_cursor_vertical(1));
        assert!(buf.add_cursor_vertical(1));
        // Duplicate lines at cursors 0, 1, 2
        buf.duplicate_line();
        assert_eq!(buf.rope.to_string(), "one\none\ntwo\ntwo\nthree\nthree\nfour");
        buf.undo();
        assert_eq!(buf.rope.to_string(), "one\ntwo\nthree\nfour");

        // Delete lines at cursors 0 and 2
        buf.set_text("a\nb\nc\nd");
        buf.move_to_line_byte(0, 0, false);
        buf.add_cursor_at_line_byte(2, 0);
        buf.delete_line();
        assert_eq!(buf.rope.to_string(), "b\nd");
        buf.undo();
        assert_eq!(buf.rope.to_string(), "a\nb\nc\nd");

        // Select line extend with multiple cursors
        buf.set_text("x\ny\nz");
        buf.move_to_line_byte(0, 0, false);
        buf.add_cursor_at_line_byte(2, 0);
        buf.select_line_extend();
        assert_eq!(buf.selected_text().as_deref(), Some("x\n\nz"));
    }

    #[test]
    fn test_multi_cursor_indent_unindent_lines() {
        let mut buf = Buffer::new(1);
        buf.set_text("a\nb\nc");
        buf.move_to_line_byte(0, 0, false);
        buf.add_cursor_at_line_byte(2, 0);
        buf.indent_lines(4);
        assert_eq!(buf.rope.to_string(), "    a\nb\n    c");
        buf.unindent(4);
        assert_eq!(buf.rope.to_string(), "a\nb\nc");
    }

    #[test]
    fn test_multi_cursor_insert_below_above_and_join() {
        let mut buf = Buffer::new(1);
        buf.set_text("  a\n  b");
        buf.move_to_line_byte(0, 2, false);
        assert!(buf.add_cursor_vertical(1));
        buf.insert_line_below();
        buf.insert_str("x");
        assert_eq!(buf.rope.to_string(), "  a\n  x\n  b\n  x");
        buf.undo();
        buf.undo();
        assert_eq!(buf.rope.to_string(), "  a\n  b");

        buf.set_text("a\nb\nc\nd");
        buf.move_to_line_byte(0, 0, false);
        buf.add_cursor_at_line_byte(2, 0);
        buf.join_lines();
        assert_eq!(buf.rope.to_string(), "a b\nc d");
        buf.undo();
        assert_eq!(buf.rope.to_string(), "a\nb\nc\nd");
    }

    #[test]
    fn test_multi_cursor_comment_and_case_transforms() {
        let mut buf = Buffer::new(1);
        buf.set_text("foo\nbar\nbaz");
        buf.move_to_line_byte(0, 0, false);
        buf.add_cursor_at_line_byte(2, 0);
        buf.toggle_comment();
        assert_eq!(buf.rope.to_string(), "// foo\nbar\n// baz");
        buf.toggle_comment();
        assert_eq!(buf.rope.to_string(), "foo\nbar\nbaz");

        buf.set_text("hello world\nfoo bar");
        buf.move_to_line_byte(0, 0, false);
        buf.select_word_at_cursor();
        buf.add_cursor_at_line_byte(1, 0);
        buf.select_next_occurrence();
        // Actually test explicit multi-selection case transform
        buf.clear_extra_cursors();
        buf.move_to_line_byte(0, 0, false);
        buf.move_to_line_byte(0, 5, true);
        buf.extra_cursors.push((15, Some(12)));
        assert!(buf.transform_selection_case(true));
        assert_eq!(buf.rope.to_string(), "HELLO world\nFOO bar");
        assert!(buf.to_title_case());
        assert_eq!(buf.rope.to_string(), "Hello world\nFoo bar");
    }

    #[test]
    fn test_multi_cursor_up_down() {
        let mut buf = Buffer::new(1);
        buf.set_text("aa\nbb\ncc\ndd");
        buf.move_to_line_byte(1, 1, false);
        assert!(buf.add_cursor_vertical(1));
        assert_eq!(buf.cursor_count(), 2);
        buf.move_up(false);
        assert_eq!(buf.cursor_count(), 2);
        buf.insert_str("!");
        assert_eq!(buf.rope.to_string(), "a!a\nb!b\ncc\ndd");
    }

    #[test]
    fn test_column_box_selection() {
        let mut buf = Buffer::new(1);
        buf.set_text("abcd\nefgh\nijkl");
        buf.select_column_box(0, 1, 2, 3);
        assert_eq!(buf.cursor_count(), 3);
        assert_eq!(buf.selected_text().as_deref(), Some("bc\nfg\njk"));
        buf.insert_str("X");
        assert_eq!(buf.rope.to_string(), "aXd\neXh\niXl");
    }

    // ed-07: keyboard column (box) selection via Alt+Shift+arrows.
    #[test]
    fn test_column_select_arrow_starts_and_extends_box() {
        let mut buf = Buffer::new(1);
        buf.set_text("abcdef\ngh\nijklm");
        buf.move_to_line_byte(0, 1, false);
        assert!(buf.column_select_arrow(0, 1));
        assert!(buf.column_select_arrow(0, 1));
        // Same-line box: one caret, selection [1..3) on line 0.
        assert_eq!(buf.cursor_count(), 1);
        assert_eq!(buf.selected_text().as_deref(), Some("bc"));
        assert!(buf.has_column_selection());
        assert!(buf.column_select_arrow(1, 0));
        // Line 1 ("gh", len 2) clamps the box column 3 to 2; primary is the end row.
        assert_eq!(buf.cursor_count(), 2);
        assert_eq!(buf.cursor_line, 1);
        assert_eq!(buf.cursor_col, 2);
        assert_eq!(buf.selection_anchor, Some(buf.rope.line_to_char(1) + 1));
        assert!(buf.column_select_arrow(1, 0));
        assert_eq!(buf.cursor_count(), 3);
        assert_eq!(buf.cursor_line, 2);
        assert_eq!(buf.cursor_col, 3);
        assert_eq!(buf.selection_anchor, Some(buf.rope.line_to_char(2) + 1));
        buf.insert_str("X");
        assert_eq!(buf.rope.to_string(), "aXdef\ngX\niXlm");
    }

    #[test]
    fn test_column_select_arrow_edge_clamps_and_shrink_back() {
        let mut buf = Buffer::new(1);
        buf.set_text("abcdef\ngh\nijklm");
        buf.move_to_line_byte(0, 0, false);
        // No box yet + nothing to the left/above: press is a no-op the caller may fall back on.
        assert!(!buf.column_select_arrow(0, -1));
        assert!(!buf.column_select_arrow(-1, 0));
        assert!(!buf.has_column_selection());
        assert_eq!(buf.cursor_count(), 1);
        buf.move_to_line_byte(0, 2, false);
        for _ in 0..3 {
            assert!(buf.column_select_arrow(0, 1));
        }
        assert_eq!(buf.selected_text().as_deref(), Some("cde"));
        // Shrink back through the anchor: end col 5 -> 1 in four presses, then 0.
        for _ in 0..4 {
            assert!(buf.column_select_arrow(0, -1));
        }
        assert_eq!(buf.cursor_col, 1);
        assert_eq!(buf.selection_anchor, Some(2)); // caret left of anchor (col 2)
        assert!(buf.column_select_arrow(0, -1)); // end col 0
        assert!(!buf.column_select_arrow(0, -1)); // clamped at 0 -> false
        assert_eq!(buf.selected_text().as_deref(), Some("ab"));
        // Vertical: end row also clamps at both buffer ends.
        assert!(!buf.column_select_arrow(-1, 0));
        assert!(buf.column_select_arrow(1, 0));
    }

    #[test]
    fn test_column_select_arrow_short_lines_keep_virtual_width() {
        let mut buf = Buffer::new(1);
        buf.set_text("abcdef\ngh\nijklm");
        let l1 = buf.rope.line_to_char(1);
        buf.move_to_line_byte(0, 0, false);
        assert!(buf.column_select_arrow(1, 0)); // equal cols -> bare carets, no selection
        assert_eq!(buf.selected_range(), None);
        assert_eq!(buf.cursor_count(), 2);
        for _ in 0..4 {
            assert!(buf.column_select_arrow(0, 1)); // virtual end col 4
        }
        // Primary (line 1, "gh") is clamped to the whole row; line 0 takes 4 cols.
        assert_eq!(buf.cursor_line, 1);
        assert_eq!(buf.cursor_col, 2);
        assert_eq!(buf.selection_anchor, Some(l1));
        assert!(buf
            .extra_cursors
            .iter()
            .any(|&(c, a)| c == 4 && a == Some(0)));
        assert!(buf.column_select_arrow(1, 0)); // extend to line 2
        assert_eq!(buf.cursor_count(), 3);
        assert!(!buf.column_select_arrow(1, 0)); // clamped at the last row
        assert!(buf
            .extra_cursors
            .iter()
            .any(|&(c, a)| c == l1 + 2 && a == Some(l1)));
        // Shrinking one column keeps the short line clamped to its own length.
        assert!(buf.column_select_arrow(0, -1)); // virtual end col 3, line 1 unchanged
        assert!(buf
            .extra_cursors
            .iter()
            .any(|&(c, a)| c == l1 + 2 && a == Some(l1)));
    }

    #[test]
    fn test_column_select_arrow_state_reset_by_plain_move_and_esc() {
        let mut buf = Buffer::new(1);
        buf.set_text("abcdef\nghij\nklmnop");
        let l1 = buf.rope.line_to_char(1);
        buf.move_to_line_byte(0, 1, false);
        assert!(buf.column_select_arrow(1, 0));
        assert!(buf.column_select_arrow(1, 0));
        assert_eq!(buf.cursor_count(), 3); // equal cols -> bare carets
        assert!(buf.has_column_selection());
        // A plain (non-column) caret op leaves column mode and drops the box.
        buf.move_right(true);
        assert!(!buf.has_column_selection());
        assert!(buf.column_select_arrow(0, 1)); // fresh box: primary row only
        assert_eq!(buf.cursor_count(), 1);
        assert_eq!(buf.cursor_line, 2);
        assert_eq!(buf.selected_text().as_deref(), Some("m"));
        // Esc collapses the box and clears column state.
        assert!(buf.column_select_arrow(-1, 0));
        assert!(buf.column_select_arrow(0, 2));
        assert!(buf.cursor_count() > 1);
        buf.clear_extra_cursors();
        assert_eq!(buf.cursor_count(), 1);
        assert!(!buf.has_column_selection());
        // After Esc the next press starts from the caret with no selection.
        assert!(buf.column_select_arrow(-1, 0));
        assert_eq!(buf.cursor_count(), 2);
        assert_eq!(buf.selection_anchor, None);
        assert!(buf.extra_cursors.iter().all(|&(_, a)| a.is_none()));
        assert_eq!(buf.cursor_line, 0); // end corner row is the primary caret
        assert!(l1 > 0);
    }

    #[test]
    fn test_column_select_arrow_continues_drag_box_and_bare_caret_parity() {
        let mut buf = Buffer::new(1);
        buf.set_text("aaa\nbbb\nccc\nddd\neee");
        // A mouse-drag box (select_column_box) is remembered, keyboard extends it.
        buf.select_column_box(2, 1, 4, 3);
        assert!(buf.has_column_selection());
        assert!(buf.column_select_arrow(-1, 0)); // end 4 -> 3: lines 2..=3
        assert_eq!(buf.cursor_count(), 2);
        let l2 = buf.rope.line_to_char(2);
        let _l3 = buf.rope.line_to_char(3); // doc anchor: end row moved 4 -> 3
        assert!(buf
            .extra_cursors
            .iter()
            .any(|&(c, a)| c == l2 + 3 && a == Some(l2 + 1)));
        assert_eq!(buf.cursor_line, 3);
        // Vertical-only press from a bare caret matches add_cursor_vertical's
        // result: an extra caret on the row above, same column, no selection.
        let mut b2 = Buffer::new(2);
        b2.set_text("aaaa\nbbbb\ncccc");
        b2.move_to_line_byte(1, 2, false);
        assert!(b2.column_select_arrow(-1, 0));
        assert_eq!(b2.cursor_count(), 2);
        assert_eq!(b2.cursor_line, 0);
        assert_eq!(b2.cursor_col, 2);
        assert_eq!(b2.selection_anchor, None);
        assert!(b2.extra_cursors.iter().all(|&(_, a)| a.is_none()));
    }

    #[test]
    fn test_multi_cursor_auto_pair_and_surround() {
        let mut buf = Buffer::new(1);
        buf.set_text("foo bar foo");
        buf.move_to_line_byte(0, 0, false);
        buf.select_word_at_cursor();
        assert!(buf.select_next_occurrence());
        buf.insert_typing_str("\"");
        assert_eq!(buf.rope.to_string(), "\"foo\" bar \"foo\"");
        assert!(buf.undo());
        assert_eq!(buf.rope.to_string(), "foo bar foo");

        buf.set_text("a\nb");
        buf.move_to_line_byte(0, 1, false);
        assert!(buf.add_cursor_vertical(1));
        buf.insert_typing_str("(");
        buf.backspace();
        assert_eq!(buf.rope.to_string(), "a\nb");
        buf.insert_typing_str("(");
        buf.insert_typing_str("1");
        assert_eq!(buf.rope.to_string(), "a(1)\nb(1)");
    }

    #[test]
    fn test_case_conversions_and_case_sensitive_sort() {
        let mut buf = Buffer::new(1);
        buf.set_text("b\nA\na\nB");
        assert!(buf.sort_lines_case_sensitive());
        assert_eq!(buf.rope.to_string(), "A\nB\na\nb");

        buf.set_text("HelloWorld\nfooBar");
        buf.move_to_line_byte(0, 0, false);
        buf.move_to_line_byte(0, 10, true);
        buf.extra_cursors.push((17, Some(11)));
        assert!(buf.to_snake_case());
        assert_eq!(buf.rope.to_string(), "hello_world\nfoo_bar");
        assert!(buf.to_camel_case());
        assert_eq!(buf.rope.to_string(), "helloWorld\nfooBar");
        assert!(buf.swap_case());
        assert_eq!(buf.rope.to_string(), "HELLOwORLD\nFOObAR");
    }

    #[test]
    fn test_smart_bracket_newline_single_and_multi() {
        let mut buf = Buffer::new(1);
        buf.set_text("fn a() {}");
        buf.move_to_line_byte(0, 8, false);
        buf.insert_newline();
        assert_eq!(buf.rope.to_string(), "fn a() {\n    \n}");
        assert_eq!((buf.cursor_line, buf.cursor_col), (1, 4));

        // Multi-cursor smart newline inside {}
        buf.set_text("a{}\nb{}");
        buf.move_to_line_byte(0, 2, false);
        assert!(buf.add_cursor_vertical(1));
        buf.insert_newline();
        buf.insert_str("x");
        assert_eq!(buf.rope.to_string(), "a{\n    x\n}\nb{\n    x\n}");
    }

    #[test]
    fn test_paste_and_indent() {
        let mut buf = Buffer::new(1);
        buf.set_text("    ");
        buf.move_to_line_byte(0, 4, false);
        buf.paste_and_indent("        let a = 1;\n        let b = 2;");
        assert_eq!(buf.rope.to_string(), "    let a = 1;\n    let b = 2;");
    }

    #[test]
    fn test_soft_undo_and_soft_redo() {
        let mut buf = Buffer::new(1);
        buf.set_text("foo bar foo baz foo");
        buf.move_to_line_byte(0, 0, false);
        assert!(buf.select_next_occurrence()); // selects first "foo"
        assert!(buf.select_next_occurrence()); // adds second "foo"
        assert_eq!(buf.cursor_count(), 2);
        assert!(buf.soft_undo()); // steps back to 1 cursor
        assert_eq!(buf.cursor_count(), 1);
        assert!(buf.soft_redo()); // steps forward to 2 cursors
        assert_eq!(buf.cursor_count(), 2);
    }

    #[test]
    fn test_reindent_lines() {
        let mut buf = Buffer::new(1);
        buf.set_text("fn main() {\nlet x = 1;\nif true {\nlet y = 2;\n}\n}");
        assert!(buf.reindent_lines(4));
        assert_eq!(
            buf.rope.to_string(),
            "fn main() {\n    let x = 1;\n    if true {\n        let y = 2;\n    }\n}"
        );
        assert!(buf.undo());
        assert_eq!(
            buf.rope.to_string(),
            "fn main() {\nlet x = 1;\nif true {\nlet y = 2;\n}\n}"
        );
    }

    #[test]
    fn test_wrap_lines_and_adjust_number() {
        let mut buf = Buffer::new(1);
        buf.set_text("  one two three four five six");
        assert!(buf.wrap_lines(20));
        assert_eq!(buf.rope.to_string(), "  one two three four\n  five six");

        buf.set_text("a = 10\nb = 20");
        buf.move_to_line_byte(0, 5, false);
        assert!(buf.add_cursor_vertical(1));
        assert!(buf.adjust_number_at_cursors(1));
        assert_eq!(buf.rope.to_string(), "a = 11\nb = 21");
        assert!(buf.adjust_number_at_cursors(-2));
        assert_eq!(buf.rope.to_string(), "a = 9\nb = 19");
    }

    #[test]
    fn test_multi_cursor_move_lines_vertical() {
        let mut buf = Buffer::new(1);
        buf.set_text("top\none\ntwo\nbot");
        buf.move_to_line_byte(1, 1, false);
        assert!(buf.add_cursor_vertical(1));
        buf.move_lines_vertical(true);
        assert_eq!(buf.rope.to_string(), "one\ntwo\ntop\nbot");
        assert_eq!(buf.cursor_count(), 2);
        buf.move_lines_vertical(false);
        assert_eq!(buf.rope.to_string(), "top\none\ntwo\nbot");
    }

    #[test]
    fn test_toggle_line_ending() {
        let mut buf = Buffer::new(1);
        buf.set_text("a\nb\nc");
        assert!(!buf.has_crlf());
        assert!(buf.toggle_line_ending());
        assert!(buf.has_crlf());
        assert_eq!(buf.rope.to_string(), "a\r\nb\r\nc");
        assert!(!buf.toggle_line_ending());
        assert!(!buf.has_crlf());
        assert_eq!(buf.rope.to_string(), "a\nb\nc");
    }

    #[test]
    fn test_large_buffer_edit_search_undo() {
        let mut text = String::with_capacity(512 * 1024);
        for i in 0..10_000 {
            use std::fmt::Write;
            let _ = writeln!(&mut text, "let item_{i:05} = pyro_benchmark_token + {i};");
        }
        let mut buf = Buffer::new(1);
        buf.set_text(&text);

        let ranges = buf.find_ranges_in_lines("pyro_benchmark_token", 0, 100, 500, false);
        assert_eq!(ranges.len(), 101);
        let replaced = buf.replace_all("pyro_benchmark_token", "pyro_fast");
        assert_eq!(replaced, 10_000);
        assert!(buf.undo());
        assert!(buf.redo());
        assert_eq!(buf.select_all_matching_query("pyro_fast"), 10_000);
    }

    #[test]
    #[ignore = "release perf benchmark: run with `cargo test --release -- --ignored --nocapture`"]
    fn perf_buffer_operations_linearity() {
        let make_src = |lines: usize| {
            let mut s = String::with_capacity(lines * 48);
            for i in 0..lines {
                use std::fmt::Write;
                if i % 100 == 0 {
                    let _ = writeln!(&mut s, "pub mod m_{i} {{}}   ");
                } else {
                    let _ = writeln!(&mut s, "let item_{i:05} = pyro_benchmark_token + {i};   ");
                }
            }
            s
        };

        let mut buf_1k = Buffer::new(1);
        buf_1k.set_text(&make_src(1_000));
        let t_1k = std::time::Instant::now();
        let _ = buf_1k.extract_symbols();
        assert_eq!(buf_1k.replace_all("pyro_benchmark_token", "pyro_fast"), 990);
        assert!(buf_1k.undo());
        assert!(buf_1k.redo());
        assert_eq!(buf_1k.trim_trailing_whitespace(), 1_000);
        assert!(buf_1k.sort_lines());
        let elapsed_1k = t_1k.elapsed();

        let mut buf_10k = Buffer::new(2);
        buf_10k.set_text(&make_src(10_000));
        let t_10k = std::time::Instant::now();
        let _ = buf_10k.extract_symbols();
        assert_eq!(buf_10k.replace_all("pyro_benchmark_token", "pyro_fast"), 9_900);
        assert!(buf_10k.undo());
        assert!(buf_10k.redo());
        assert_eq!(buf_10k.trim_trailing_whitespace(), 10_000);
        assert!(buf_10k.sort_lines());
        let elapsed_10k = t_10k.elapsed();

        eprintln!("perf_buffer_operations_linearity: 1k={elapsed_1k:?}, 10k={elapsed_10k:?}");
        if !elapsed_1k.is_zero() {
            assert!(
                elapsed_10k.as_secs_f64() <= elapsed_1k.as_secs_f64() * 25.0,
                "10k ops should scale near-linearly vs 1k: 1k={elapsed_1k:?}, 10k={elapsed_10k:?}"
            );
        }
    }

    #[test]
    fn test_crlf_display_text_preedit_and_find_ranges_in_lines() {
        let mut buf = Buffer::new(1);
        buf.set_text("foo alpha\r\nbar ALPHA foo\r\nbaz");
        buf.set_cursor_clamped(1, 4);
        let (disp, cbyte) = buf.display_text("한글");
        assert_eq!(disp, "foo alpha\nbar 한글ALPHA foo\nbaz");
        assert_eq!(cbyte, "foo alpha\nbar 한글".len());

        let ranges = buf.find_ranges_in_lines("alpha", 0, 2, 10, false);
        assert_eq!(
            ranges,
            vec![
                ("foo ".len(), "foo alpha".len()),
                ("foo alpha\nbar ".len(), "foo alpha\nbar ALPHA".len()),
            ]
        );
        let (lines, words, _, _) = buf.stats();
        assert_eq!(lines, 3);
        assert_eq!(words, 6);
    }

    #[test]
    fn test_matching_bracket_chunk_iter_and_multi_cursor_undo_group() {
        // Multi-chunk rope (> 4KB) nested bracket match forward and backward
        let mut big = String::from("(");
        big.push_str(&"a".repeat(5000));
        big.push_str("(inner)");
        big.push_str(&"b".repeat(5000));
        big.push(')');
        let mut buf = Buffer::new(2);
        buf.set_text(&big);
        buf.set_cursor_clamped(0, 0);
        assert_eq!(buf.matching_bracket_pair(), Some((0, big.len() - 1)));
        buf.set_cursor_clamped(0, big.len() - 1);
        assert_eq!(buf.matching_bracket_pair(), Some((big.len() - 1, 0)));

        // Multi-cursor group undo/redo restores final cursor position
        let mut mc = Buffer::new(3);
        mc.set_text("one\ntwo\nthree");
        mc.set_cursor_clamped(0, 0);
        mc.add_cursor_at_line_byte(1, 0);
        mc.add_cursor_at_line_byte(2, 0);
        mc.insert_typing_str("X");
        assert_eq!(mc.rope.to_string(), "Xone\nXtwo\nXthree");
        assert!(mc.undo());
        assert_eq!(mc.rope.to_string(), "one\ntwo\nthree");
        assert!(mc.redo());
        assert_eq!(mc.rope.to_string(), "Xone\nXtwo\nXthree");
    }

    #[test]
    fn test_extra_render_info_lf_crlf_and_find_replace_boundaries() {
        // LF fast path in extra_render_info matches expected render byte offsets with & without preedit
        let mut lf = Buffer::new(1);
        lf.set_text("alpha\nbeta\ngamma");
        lf.set_cursor_clamped(0, 2); // primary at byte 2
        lf.select_all_matching_query("a");
        let info_no_preedit = lf.extra_render_info(0, 0);
        assert_eq!(info_no_preedit.len(), 4);
        assert_eq!(info_no_preedit[0], (0, 5, Some((4, 5))));
        assert_eq!(info_no_preedit[1], (1, 4, Some((9, 10))));
        let info_with_preedit = lf.extra_render_info(3, 2);
        assert_eq!(info_with_preedit[0], (0, 8, Some((7, 8))));

        // CRLF path strips \r from render byte offsets
        let mut crlf = Buffer::new(2);
        crlf.set_text("ab\r\ncd\r\nef");
        crlf.set_cursor_clamped(0, 0);
        crlf.add_cursor_at_line_byte(2, 1);
        let crlf_info = crlf.extra_render_info(0, 0);
        assert_eq!(crlf_info, vec![(2, 1, None)]);

        // Empty query / no match / case-sensitive vs case-insensitive replace_all + undo
        let mut rep = Buffer::new(3);
        rep.set_text("Foo foo FOO");
        assert_eq!(rep.find_match_with_case("", true, false, false), (0, 0));
        assert_eq!(rep.replace_all_with_case("", "x", true), 0);
        assert_eq!(rep.replace_all_with_case("Foo", "Bar", true), 1);
        assert_eq!(rep.rope.to_string(), "Bar foo FOO");
        assert!(rep.undo());
        assert_eq!(rep.rope.to_string(), "Foo foo FOO");
        assert_eq!(rep.replace_all_with_case("foo", "", false), 3);
        assert_eq!(rep.rope.to_string(), "  ");
        assert!(rep.undo());
        assert_eq!(rep.rope.to_string(), "Foo foo FOO");
    }

    // ---- ed-01: caret movement audit -----------------------------------------
    // Audited layer: logical (char-column) caret movement in Buffer. Soft-wrap /
    // visual-row movement lives in main.rs (see test_visual_vertical_move_*).

    fn caret(buf: &Buffer) -> (usize, usize) {
        (buf.cursor_line, buf.cursor_col)
    }

    #[test]
    fn test_caret_move_line_start_end_across_boundaries() {
        let mut b = Buffer::new(1);
        b.set_text("alpha\nbeta\ngamma");
        // Left at column 0 of line 1 -> end of line 0
        b.set_cursor_clamped(1, 0);
        b.move_left(false);
        assert_eq!(caret(&b), (0, 5));
        // Right at end of line 0 -> start of line 1 (no phantom column past EOL)
        b.move_right(false);
        assert_eq!(caret(&b), (1, 0));
        // Home/End stay inside the logical line
        b.set_cursor_clamped(2, 3);
        b.move_home(false);
        assert_eq!(caret(&b), (2, 0));
        b.move_end(false);
        assert_eq!(caret(&b), (2, 5));
        // No-ops at the document edges
        b.move_doc_start(false);
        for _ in 0..3 {
            b.move_left(false);
            b.move_up(false);
        }
        b.move_home(false);
        assert_eq!(caret(&b), (0, 0));
        b.move_doc_end(false);
        for _ in 0..3 {
            b.move_right(false);
            b.move_down(false);
        }
        b.move_end(false);
        assert_eq!(caret(&b), (2, 5));
        // Shift-move across the line boundary selects across it
        b.set_cursor_clamped(0, 2);
        for _ in 0..6 {
            b.move_right(true);
        }
        assert_eq!(b.selected_text().as_deref(), Some("pha\nbe"));
    }

    #[test]
    fn test_caret_move_empty_buffer_and_empty_lines() {
        // Empty buffer: every movement is a safe no-op
        let mut b = Buffer::new(1);
        b.move_left(false);
        b.move_right(false);
        b.move_up(false);
        b.move_down(false);
        b.move_home(false);
        b.move_end(false);
        b.move_word_left(false);
        b.move_word_right(false);
        b.move_doc_end(false);
        b.move_page_up(false, 10);
        b.move_page_down(false, 10);
        assert_eq!(caret(&b), (0, 0));
        assert_eq!(b.cursor_char_idx(), 0);

        let mut b = Buffer::new(1);
        b.set_text("a\n\nbb\n\n\nc");
        // Down into a blank line clamps the column to 0 and the clamp persists on
        // further moves (no sticky-column restore yet: separate nicety, logged).
        b.set_cursor_clamped(0, 1);
        b.move_down(false);
        assert_eq!(caret(&b), (1, 0));
        b.move_down(false);
        assert_eq!(caret(&b), (2, 0));
        b.move_down(false);
        assert_eq!(caret(&b), (3, 0));
        b.move_up(false);
        assert_eq!(caret(&b), (2, 0));
        // Home/End on a blank line stay put (Right/Left cross the boundary by design)
        b.set_cursor_clamped(3, 0);
        for _ in 0..2 {
            b.move_home(false);
            b.move_end(false);
        }
        assert_eq!(caret(&b), (3, 0));
        // Page moves clamp line and column
        b.set_cursor_clamped(0, 1);
        b.move_page_down(false, 99);
        assert_eq!(caret(&b), (5, 1));
        b.move_page_up(false, 99);
        assert_eq!(caret(&b), (0, 1));
    }

    #[test]
    fn test_caret_move_trailing_newline_and_missing_newline() {
        // Trailing newline: the rope's final (empty) line is a real caret row
        let mut b = Buffer::new(1);
        b.set_text("one\ntwo\n");
        b.move_doc_end(false);
        assert_eq!(caret(&b), (2, 0));
        b.move_up(false);
        // Non-sticky: up from col 0 stays at col 0 on the previous line
        assert_eq!(caret(&b), (1, 0));
        b.move_down(false);
        assert_eq!(caret(&b), (2, 0));
        b.move_end(false);
        assert_eq!(caret(&b), (2, 0));
        b.move_right(false);
        assert_eq!(caret(&b), (2, 0));
        b.move_left(false);
        assert_eq!(caret(&b), (1, 3));
        // No trailing newline: doc end is the real last column, not a phantom line
        b.set_text("one\ntwo");
        b.move_doc_start(false);
        b.move_doc_end(false);
        assert_eq!(caret(&b), (1, 3));
        b.move_right(false);
        assert_eq!(caret(&b), (1, 3));
        b.move_down(false);
        assert_eq!(caret(&b), (1, 3));
    }

    #[test]
    fn test_caret_move_tabs() {
        let mut b = Buffer::new(1);
        b.set_text("\tx\n\t\ty\n");
        // A tab is one logical caret column; End clamps to the char length
        b.set_cursor_clamped(1, 9);
        assert_eq!(caret(&b), (1, 3));
        b.move_home(false);
        assert_eq!(caret(&b), (1, 0));
        b.move_right(false); // over the first tab
        assert_eq!(caret(&b), (1, 1));
        // Word-right skips the run of tabs to the end of "y"
        b.move_word_right(false);
        assert_eq!(caret(&b), (1, 3));
        b.move_word_left(false);
        assert_eq!(caret(&b), (1, 2));
        // Left at column 0 of line 1 lands after the last char of line 0
        b.set_cursor_clamped(1, 0);
        b.move_left(false);
        assert_eq!(caret(&b), (0, 2));
        b.move_right(false);
        assert_eq!(caret(&b), (1, 0));
    }

    #[test]
    fn test_caret_move_cjk_and_emoji_columns() {
        let mut b = Buffer::new(1);
        b.set_text("한글🚀x y");
        // Logical columns count Unicode scalar values (한=1, 글=1, 🚀=1)
        b.move_doc_start(false);
        assert_eq!(caret(&b), (0, 0));
        b.move_doc_end(false);
        assert_eq!(caret(&b), (0, 6));
        b.move_doc_start(false);
        let mut idxs = Vec::new();
        for _ in 0..6 {
            idxs.push(b.cursor_char_idx());
            b.move_right(false);
        }
        assert_eq!(idxs, vec![0, 1, 2, 3, 4, 5]);
        b.move_left(false);
        assert_eq!(caret(&b), (0, 5));
        // Selecting two CJK chars yields exactly those chars
        b.move_doc_start(false);
        b.move_right(true);
        b.move_right(true);
        assert_eq!(b.selected_text().as_deref(), Some("한글"));
        // Word motion treats Hangul/CJK as word chars and the emoji as punctuation
        b.move_doc_start(false);
        b.move_word_right(false);
        assert_eq!(caret(&b), (0, 2));
        b.move_word_right(false);
        assert_eq!(caret(&b), (0, 3)); // past 🚀
        b.move_word_right(false);
        assert_eq!(caret(&b), (0, 4)); // past x
        b.move_word_right(false);
        assert_eq!(caret(&b), (0, 6)); // past the space to end of y
        // Delete/backspace never split a codepoint
        b.move_doc_start(false);
        b.move_right(false);
        b.move_right(false);
        b.backspace(); // removes 글 whole
        assert_eq!(b.rope.to_string(), "한🚀x y");
        b.delete_forward(); // removes 🚀 whole
        assert_eq!(b.rope.to_string(), "한x y");
    }

    #[test]
    fn test_line_byte_to_line_col_snaps_multibyte_and_past_end() {
        let mut b = Buffer::new(1);
        b.set_text("한글x\nab");
        assert_eq!(b.line_byte_to_line_col(0, 0), (0, 0));
        assert_eq!(b.line_byte_to_line_col(0, 1), (0, 0)); // inside 한 -> snap back
        assert_eq!(b.line_byte_to_line_col(0, 3), (0, 1));
        assert_eq!(b.line_byte_to_line_col(0, 6), (0, 2));
        assert_eq!(b.line_byte_to_line_col(0, 7), (0, 3));
        assert_eq!(b.line_byte_to_line_col(0, 99), (0, 3)); // past EOL clamps
        assert_eq!(b.line_byte_to_line_col(1, 2), (1, 2)); // last line, no newline
        assert_eq!(b.line_byte_to_line_col(1, 99), (1, 2));
        assert_eq!(b.line_byte_to_line_col(9, 4), (1, 2)); // line clamp on 2-line rope
    }

    #[test]
    fn test_caret_move_and_words_over_crlf() {
        let mut b = Buffer::new(1);
        b.set_text("alpha\r\n\r\nbeta");
        // End ignores the trailing \r; Right jumps the whole CRLF to the next line
        b.set_cursor_clamped(0, 0);
        b.move_end(false);
        assert_eq!(caret(&b), (0, 5));
        b.move_right(false);
        assert_eq!(caret(&b), (1, 0));
        b.move_right(false);
        assert_eq!(caret(&b), (2, 0));
        // Word-left from the end of "beta" -> start of "beta"; again -> skips the
        // blank CRLF lines to the start of "alpha"
        b.set_cursor_clamped(2, 4);
        b.move_word_left(false);
        assert_eq!(caret(&b), (2, 0));
        b.move_word_left(false);
        assert_eq!(caret(&b), (0, 0));
        // Up/down over the blank CRLF line clamp columns safely
        b.set_cursor_clamped(0, 5);
        b.move_down(false);
        assert_eq!(caret(&b), (1, 0));
        b.move_down(false);
        assert_eq!(caret(&b), (2, 0));
        b.set_cursor_clamped(2, 4);
        b.move_up(false);
        assert_eq!(caret(&b), (1, 0));
        b.move_up(false);
        // Non-sticky: the column clamped on the blank CRLF line is not restored
        assert_eq!(caret(&b), (0, 0));
    }

    // ---- ed-02: selection basics ---------------------------------------------
    // Audited layer: the Buffer selection primitives behind Shift+arrows/Home/End/
    // PgUp/PgDn, Ctrl+Shift+Left/Right (word), double/triple click, and Ctrl+L.
    // Key/chord wiring is proven in main.rs (test_selection_key_chord_wiring) and
    // the click counting in test_next_click_count_cycles_word_then_line.

    #[test]
    fn test_selection_shift_arrows_home_end() {
        let mut b = Buffer::new(1);
        b.set_text("one two\nfour\nfive six");
        // Shift+Right grows the selection and keeps the anchor pinned
        b.set_cursor_clamped(0, 0);
        for _ in 0..3 {
            b.move_right(true);
        }
        assert_eq!(b.selection_anchor, Some(0));
        assert_eq!(b.selected_text().as_deref(), Some("one"));
        b.move_right(true);
        assert_eq!(b.selected_text().as_deref(), Some("one ")); // spaces are selectable
        b.move_end(true); // Shift+End -> real line end, never the newline
        assert_eq!(b.selected_text().as_deref(), Some("one two"));
        // Shift+Left shrinks from the caret side; the anchor never moves
        for _ in 0..2 {
            b.move_left(true);
        }
        assert_eq!(b.selected_text().as_deref(), Some("one t"));
        assert_eq!(b.selection_anchor, Some(0));
        // Shift+Home selects back to the line start and stops there
        b.set_cursor_clamped(0, 3);
        b.move_home(true);
        assert_eq!(caret(&b), (0, 0));
        assert_eq!(b.selection_anchor, Some(3));
        assert_eq!(b.selected_range(), Some((0, 3)));
        assert_eq!(b.selected_text().as_deref(), Some("one"));
        for _ in 0..3 {
            b.move_left(true);
        }
        assert_eq!(b.selected_range(), Some((0, 3))); // buffer start: no flip
        // An unshifted Left collapses to the near edge and clears the selection
        b.move_left(false);
        assert_eq!(caret(&b), (0, 0));
        assert_eq!(b.selected_range(), None);
        b.set_cursor_clamped(0, 1);
        b.move_right(true);
        b.move_home(true);
        assert_eq!(b.selected_range(), Some((0, 1)));
        b.move_right(false); // ... and Right collapses to the far edge
        assert_eq!(caret(&b), (0, 1));
        assert_eq!(b.selected_range(), None);
        // Shift+Down/Up extend across lines, clamping the column to short lines
        b.set_cursor_clamped(1, 2);
        b.move_down(true);
        assert_eq!(caret(&b), (2, 2));
        assert_eq!(b.selected_text().as_deref(), Some("ur\nfi"));
        b.move_up(true);
        assert_eq!(b.selected_range(), None); // caret is back on the anchor
        b.move_up(true);
        assert_eq!(caret(&b), (0, 2));
        assert_eq!(b.selected_text().as_deref(), Some("e two\nfo"));
    }

    #[test]
    fn test_selection_shift_page_up_down() {
        let mut b = Buffer::new(1);
        b.set_text("0123456789\nab\ncd\nef");
        b.set_cursor_clamped(0, 8);
        b.move_page_down(true, 1);
        assert_eq!(caret(&b), (1, 2)); // column clamped to the short line
        assert_eq!(b.selected_text().as_deref(), Some("89\nab"));
        b.move_page_up(true, 999);
        assert_eq!(caret(&b), (0, 2)); // non-sticky clamp (documented in ed-01)
        assert_eq!(b.selected_text().as_deref(), Some("234567"));
        // A whole page-down selects a 25-line page; both directions clamp safely
        let mut b = Buffer::new(1);
        let text: String = (0..60).map(|i| format!("line{}\n", i)).collect();
        b.set_text(&text);
        b.move_page_down(true, 25);
        assert_eq!(caret(&b), (25, 0));
        assert_eq!(b.selected_range(), Some((0, b.rope.line_to_char(25))));
        b.move_page_up(true, 25);
        assert_eq!(b.selected_range(), None);
        b.move_page_down(true, 999);
        assert_eq!(caret(&b), (60, 0)); // rope's final empty row after the last \n
        assert_eq!(b.selected_range(), Some((0, b.rope.len_chars())));
        b.move_page_up(true, 999);
        assert_eq!(b.selected_range(), None);
    }

    #[test]
    fn test_selection_by_word_ctrl_shift() {
        let mut b = Buffer::new(1);
        b.set_text("foo_bar baz-qux\n  \u{6f22}\u{5b57}ok");
        b.set_cursor_clamped(0, 0);
        b.move_word_right(true);
        assert_eq!(b.selected_text().as_deref(), Some("foo_bar")); // '_' is a word char
        b.move_word_right(true);
        assert_eq!(b.selected_text().as_deref(), Some("foo_bar baz")); // gap skipped
        b.move_word_right(true);
        assert_eq!(b.selected_text().as_deref(), Some("foo_bar baz-")); // punct run
        b.move_word_right(true);
        assert_eq!(b.selected_text().as_deref(), Some("foo_bar baz-qux"));
        b.move_word_right(true);
        assert_eq!(
            b.selected_text().as_deref(),
            Some("foo_bar baz-qux\n  \u{6f22}\u{5b57}ok")
        ); // CJK is word material; anchor never moves
        assert_eq!(b.selection_anchor, Some(0));
        b.move_word_right(true);
        assert_eq!(b.cursor_char_idx(), b.rope.len_chars()); // clamped at the end
        // Word-left shrinks the same selection from the caret side
        b.move_word_left(true);
        assert_eq!(b.selection_anchor, Some(0));
        assert_eq!(b.selected_text().as_deref(), Some("foo_bar baz-qux\n  "));
        // Unshifted Ctrl+arrows finish the selection instead of re-entering it
        b.move_word_right(false);
        assert_eq!(b.selected_range(), None);
        assert_eq!(b.cursor_char_idx(), 18);
        let mut b = Buffer::new(1);
        b.set_text("one two three");
        b.set_cursor_clamped(0, 14);
        b.move_word_left(true);
        assert_eq!(b.selected_text().as_deref(), Some("three"));
        b.move_word_left(false); // collapse to the left edge of the selection
        assert_eq!(b.selected_range(), None);
        assert_eq!(b.cursor_char_idx(), 8);
        // A bare caret anchors before it extends backwards by word
        b.set_cursor_clamped(0, 12); // between the two "e"s of "three"
        b.move_word_left(true);
        assert_eq!(b.selected_text().as_deref(), Some("thre"));
        // Word-right runs to the end of the word, across the anchor: the anchor is
        // the caret's original spot, never the far edge of the selection
        b.move_word_right(true);
        assert_eq!(b.selection_anchor, Some(12));
        assert_eq!(b.cursor_char_idx(), 13);
        assert_eq!(b.selected_text().as_deref(), Some("e"));
        // Two words back keeps the anchor pinned at the original caret
        b.set_cursor_clamped(0, 13);
        b.move_word_left(true);
        b.move_word_left(true);
        assert_eq!(b.cursor_char_idx(), 4);
        assert_eq!(b.selection_anchor, Some(13));
        assert_eq!(b.selected_text().as_deref(), Some("two three"));
    }

    #[test]
    fn test_selection_multi_cursor_word_move_collapse_and_extend() {
        let mut b = Buffer::new(1);
        b.set_text("alpha one\nbeta two\ngamma three");
        b.set_cursor_clamped(0, 6); // start of "one"
        b.add_cursor_at_line_byte(1, 5); // start of "two"
        assert_eq!(b.cursor_count(), 2);
        for _ in 0..2 {
            b.move_word_right(true);
        }
        // Each caret grew its own selection by whole words
        assert_eq!(b.selected_range(), Some((6, 14)));
        assert_eq!(b.rope.slice(6..14).to_string(), "one\nbeta");
        assert_eq!(b.extra_cursors.len(), 1);
        let (ec, ea) = b.extra_cursors[0];
        assert_eq!(ea.map(|a| (a.min(ec), a.max(ec))), Some((15, 24)));
        assert_eq!(b.rope.slice(15..24).to_string(), "two\ngamma");
        // Unshifted Ctrl+Right collapses every selection to its far edge
        b.move_word_right(false);
        assert_eq!(b.selected_range(), None);
        assert!(b.extra_cursors.iter().all(|&(_, a)| a.is_none()));
        let mut ends: Vec<usize> = vec![b.cursor_char_idx()];
        ends.extend(b.extra_cursors.iter().map(|&(c, _)| c));
        ends.sort_unstable();
        assert_eq!(ends, vec![14, 24]);
        // Extending again anchors every caret
        b.move_word_right(true);
        assert_eq!(b.selected_range(), Some((14, 18)));
        assert_eq!(b.selected_text().as_deref(), Some(" two\n three")); // per-caret
        assert!(b.extra_cursors.iter().all(|&(_, a)| a.is_some()));
    }

    #[test]
    fn test_selection_double_click_word_and_triple_click_line() {
        let mut b = Buffer::new(1);
        b.set_text("alpha beta;gamma\ndelta");
        // Double-click inside a word selects the whole word (caret is on 't')
        b.set_cursor_clamped(0, 8);
        b.select_word_at_cursor();
        assert_eq!(b.selected_text().as_deref(), Some("beta"));
        // ... and a punctuation run when the caret lands on one
        b.set_cursor_clamped(0, 10);
        b.select_word_at_cursor();
        assert_eq!(b.selected_text().as_deref(), Some(";"));
        // At the very end of the buffer the last word is still selectable
        b.move_doc_end(false);
        b.select_word_at_cursor();
        assert_eq!(b.selected_text().as_deref(), Some("delta"));
        // Repeated double-clicks are idempotent (the mouse cycles the click count)
        b.select_word_at_cursor();
        assert_eq!(b.selected_text().as_deref(), Some("delta"));
        // Empty buffer: safe no-op
        let mut empty = Buffer::new(1);
        empty.select_word_at_cursor();
        empty.select_line_at_cursor();
        assert_eq!(empty.selected_range(), None);

        // Triple-click selects the whole line including its newline terminator
        let mut b = Buffer::new(1);
        b.set_text("one\ntwo three\nfour");
        b.set_cursor_clamped(1, 4);
        b.select_line_at_cursor();
        assert_eq!(b.selected_text().as_deref(), Some("two three\n"));
        b.set_cursor_clamped(2, 2);
        b.select_line_at_cursor();
        assert_eq!(b.selected_text().as_deref(), Some("four")); // last line, no newline
        // With a trailing newline the caret can sit on the phantom empty row
        b.set_text("a\nb\n");
        b.set_cursor_clamped(1, 0);
        b.select_line_at_cursor();
        assert_eq!(b.selected_text().as_deref(), Some("b\n"));
        b.move_doc_end(false);
        b.select_line_at_cursor();
        assert_eq!(b.selected_range(), None);
    }

    #[test]
    fn test_selection_ctrl_l_expands_whole_lines() {
        let mut b = Buffer::new(1);
        b.set_text("one\ntwo\nthree\n");
        b.set_cursor_clamped(1, 1);
        b.select_line_extend(); // bare caret -> the whole current line
        assert_eq!(b.selected_text().as_deref(), Some("two\n"));
        b.select_line_extend(); // again -> one more line
        assert_eq!(b.selected_text().as_deref(), Some("two\nthree\n"));
        b.select_line_extend();
        assert_eq!(b.selected_text().as_deref(), Some("two\nthree\n")); // idempotent at EOF
        // A partial selection first grows to complete lines
        b.set_text("aaa\nbbb\nccc\n");
        b.set_cursor_clamped(0, 1);
        b.move_right(true);
        b.move_down(true);
        b.move_right(true);
        assert_eq!(b.selected_text().as_deref(), Some("aa\nbbb"));
        b.select_line_extend();
        assert_eq!(b.selected_text().as_deref(), Some("aaa\nbbb\n"));
        // A backward selection is normalized to whole lines too
        b.set_cursor_clamped(2, 1);
        b.move_up(true);
        b.move_up(true);
        assert_eq!(b.selected_range(), Some((1, 9)));
        b.select_line_extend();
        assert_eq!(b.selected_text().as_deref(), Some("aaa\nbbb\nccc\n"));
    }

    // ---- ed-03: undo/redo grouping ----

    fn type_word(buf: &mut Buffer, word: &str) {
        for ch in word.chars() {
            buf.insert_typing_str(&ch.to_string());
        }
    }

    #[test]
    fn test_undo_typed_word_is_one_step() {
        let mut b = Buffer::new(1);
        type_word(&mut b, "hello");
        b.insert_typing_str(" ");
        type_word(&mut b, "world");
        assert_eq!(b.rope.to_string(), "hello world");
        assert!(b.undo()); // the whole "world" word goes in one step
        assert_eq!(b.rope.to_string(), "hello ");
        assert!(b.undo()); // the space
        assert_eq!(b.rope.to_string(), "hello");
        assert!(b.undo()); // the whole "hello" word
        assert_eq!(b.rope.to_string(), "");
        assert!(!b.undo());
    }

    #[test]
    fn test_undo_word_typing_splits_on_caret_reposition() {
        // Mouse-click / goto placement must break the typing group (ed-03 fix).
        let mut b = Buffer::new(1);
        type_word(&mut b, "foo");
        b.set_cursor_clamped(0, 0);
        type_word(&mut b, "bar");
        assert_eq!(b.rope.to_string(), "barfoo");
        assert!(b.undo());
        assert_eq!(b.rope.to_string(), "foo"); // only the second word is undone
        assert!(b.undo());
        assert_eq!(b.rope.to_string(), "");
    }

    #[test]
    fn test_undo_word_typing_splits_on_keyboard_move() {
        let mut b = Buffer::new(1);
        type_word(&mut b, "foo");
        b.move_doc_start(false);
        type_word(&mut b, "baz");
        assert_eq!(b.rope.to_string(), "bazfoo");
        assert!(b.undo());
        assert_eq!(b.rope.to_string(), "foo");
    }

    #[test]
    fn test_paste_is_single_undo_step() {
        let mut b = Buffer::new(1);
        b.insert_str("ab");
        b.paste_str("one two three");
        assert_eq!(b.rope.to_string(), "abone two three");
        assert!(b.undo()); // the whole paste is one step
        assert_eq!(b.rope.to_string(), "ab");
        b.paste_str("x");
        b.paste_str("y");
        assert_eq!(b.rope.to_string(), "abxy");
        assert!(b.undo());
        assert_eq!(b.rope.to_string(), "abx"); // each paste is its own step
        assert!(b.undo());
        assert_eq!(b.rope.to_string(), "ab");
    }

    #[test]
    fn test_paste_single_char_not_merged_into_typing_group() {
        // ed-03 fix: paste_str("c") right after typing "ab" must be its own step.
        let mut b = Buffer::new(1);
        type_word(&mut b, "ab");
        b.paste_str("c");
        assert_eq!(b.rope.to_string(), "abc");
        assert!(b.undo());
        assert_eq!(b.rope.to_string(), "ab"); // the pasted char undoes alone
        assert!(b.undo());
        assert_eq!(b.rope.to_string(), ""); // the typed word as one step
    }

    #[test]
    fn test_undo_restores_selection_and_caret() {
        let mut b = Buffer::new(1);
        b.set_text("hello world");
        b.set_cursor_clamped(0, 6);
        for _ in 0..5 {
            b.move_right(true);
        }
        b.insert_typing_str("x"); // replaces the selection with one char
        assert_eq!(b.rope.to_string(), "hello x");
        assert!(b.undo());
        assert_eq!(b.rope.to_string(), "hello world");
        // the pre-edit selection and caret come back exactly as they were
        assert_eq!(b.selected_range(), Some((6, 11)));
        assert_eq!((b.cursor_line, b.cursor_col), (0, 11));
        assert_eq!(b.selection_anchor, Some(6));
    }

    #[test]
    fn test_redo_restores_caret_after_word_group() {
        let mut b = Buffer::new(1);
        type_word(&mut b, "hi");
        assert!(b.undo());
        assert_eq!(b.rope.to_string(), "");
        assert!(b.redo());
        assert_eq!(b.rope.to_string(), "hi");
        assert_eq!((b.cursor_line, b.cursor_col), (0, 2)); // caret after the word
        assert_eq!(b.selection_anchor, None);
    }

    #[test]
    fn test_backspace_run_undoes_as_one_step() {
        let mut b = Buffer::new(1);
        b.insert_str("hello");
        for _ in 0..4 {
            b.backspace();
        }
        assert_eq!(b.rope.to_string(), "h");
        assert!(b.undo()); // all four backspaces come back together...
        assert_eq!(b.rope.to_string(), "hello");
        // ...as one group, and the caret lands where it was before them
        assert_eq!((b.cursor_line, b.cursor_col), (0, 5));
    }

    #[test]
    fn test_typing_after_undo_clears_redo_and_starts_fresh_group() {
        let mut b = Buffer::new(1);
        b.insert_str("abc");
        assert!(b.undo());
        assert_eq!(b.rope.to_string(), "");
        type_word(&mut b, "z");
        assert!(!b.redo()); // the abandoned redo branch is gone
        assert_eq!(b.rope.to_string(), "z");
        assert!(b.undo()); // and the fresh typing is one undoable step
        assert_eq!(b.rope.to_string(), "");
    }

    // ---- ed-04: find/replace — regex, case, whole word, counts, wrap notice ----

    #[test]
    fn test_find_wraps_and_notices() {
        let mut buf = Buffer::new(1);
        buf.set_text("alpha beta gamma");
        let opts = search::SearchOptions::default();
        let out = buf.find_match_result("beta", true, false, &opts);
        assert_eq!(out, search::FindOutcome::Found { index: 1, total: 1, wrapped: false });
        // Nothing ahead of the current match -> wrap back to it, with notice.
        let out = buf.find_match_result("beta", true, false, &opts);
        assert_eq!(out, search::FindOutcome::Found { index: 1, total: 1, wrapped: true });
        assert_eq!(out.notice(), "wrapped");
        // Backward from index 0 wraps to the last match.
        buf.set_cursor_clamped(0, 0);
        let out = buf.find_match_result("beta", false, false, &opts);
        assert_eq!(out, search::FindOutcome::Found { index: 1, total: 1, wrapped: true });
        // No matches at all: NotFound, no position.
        let out = buf.find_match_result("zeta", true, false, &opts);
        assert_eq!(out, search::FindOutcome::NotFound);
        assert_eq!(out.match_pos(), (0, 0));
    }

    #[test]
    fn test_find_case_and_whole_word_options() {
        let mut buf = Buffer::new(1);
        buf.set_text("Cat cat CAT concatenate");
        let mut ww = search::SearchOptions::default();
        ww.whole_word = true;
        // Case-insensitive whole word: Cat/cat/CAT count, 'concatenate' does not.
        assert_eq!(buf.find_match_result("cat", true, true, &ww).match_pos(), (1, 3));
        let mut cs = search::SearchOptions::default();
        cs.case_sensitive = true;
        cs.whole_word = true;
        assert_eq!(buf.find_match_result("cat", true, true, &cs).match_pos(), (1, 1));
        assert_eq!(buf.selected_text().as_deref(), Some("cat"));
    }

    #[test]
    fn test_find_regex_via_buffer() {
        let mut buf = Buffer::new(1);
        buf.set_text("id=42 id=7 x");
        let mut o = search::SearchOptions::default();
        o.regex = true;
        let out = buf.find_match_result(r"\d+", true, true, &o);
        assert_eq!(out.match_pos(), (1, 2));
        assert_eq!(buf.selected_text().as_deref(), Some("42"));
        // Invalid patterns report instead of matching.
        let out = buf.find_match_result("(", true, true, &o);
        assert!(matches!(out, search::FindOutcome::InvalidRegex(_)));
        assert!(out.notice().starts_with("invalid regex:"));
    }

    #[test]
    fn test_replace_all_regex_expands_captures_and_counts() {
        let mut buf = Buffer::new(1);
        buf.set_text("john smith\njane doe");
        let mut o = search::SearchOptions::default();
        o.regex = true;
        let n = buf.replace_all_opts(r"(\w+) (\w+)", "$2 $1", &o).unwrap();
        assert_eq!(n, 2); // the count the UI shows (ed-04)
        assert_eq!(buf.rope.to_string(), "smith john\ndoe jane");
        assert!(buf.undo()); // one undo group restores everything
        assert_eq!(buf.rope.to_string(), "john smith\njane doe");
    }

    #[test]
    fn test_replace_all_literal_keeps_dollar_and_reports_zero_when_absent() {
        let mut buf = Buffer::new(1);
        buf.set_text("x + x = y");
        let n = buf.replace_all_opts("x", "$1z", &search::SearchOptions::default()).unwrap();
        assert_eq!(n, 2);
        assert_eq!(buf.rope.to_string(), "$1z + $1z = y"); // literal: no capture expansion
        assert_eq!(buf.replace_all_opts("q", "", &search::SearchOptions::default()).unwrap(), 0);
    }

    #[test]
    fn test_replace_current_regex_walks_one_step_per_press() {
        let mut buf = Buffer::new(1);
        buf.set_text("a X b X c");
        let mut o = search::SearchOptions::default();
        o.regex = true;
        // First press with no selection jumps to the first match only.
        let out = buf.replace_current_opts("X", "Y", &o).unwrap();
        assert_eq!(out.match_pos(), (1, 2));
        assert_eq!(buf.rope.to_string(), "a X b X c");
        assert_eq!(buf.selected_text().as_deref(), Some("X"));
        // Second press replaces it and lands on the next match (single step).
        let out = buf.replace_current_opts("X", "Y", &o).unwrap();
        assert_eq!(out.match_pos(), (1, 1));
        assert_eq!(buf.rope.to_string(), "a Y b X c");
        assert_eq!(buf.selected_text().as_deref(), Some("X"));
        // Third press replaces the last one; nothing left to find.
        let out = buf.replace_current_opts("X", "Y", &o).unwrap();
        assert_eq!(out, search::FindOutcome::NotFound);
        assert_eq!(buf.rope.to_string(), "a Y b Y c");
        // Replacing on the LAST match while earlier ones remain wraps ahead.
        let mut buf2 = Buffer::new(2);
        buf2.set_text("X a X");
        buf2.find_match_result("X", false, false, &o); // land on the last X
        let out = buf2.replace_current_opts("X", "Y", &o).unwrap();
        assert_eq!(buf2.rope.to_string(), "X a Y");
        assert_eq!(out, search::FindOutcome::Found { index: 1, total: 1, wrapped: true });
    }

    #[test]
    fn test_find_ranges_in_lines_regex_option() {
        let mut buf = Buffer::new(1);
        buf.set_text("id=1\nid=22\nother");
        let mut o = search::SearchOptions::default();
        o.regex = true;
        let rs = buf.find_ranges_in_lines_opts(r"\d+", 0, 2, 100, &o);
        assert_eq!(rs, vec![(3, 4), (8, 10)]);
        assert!(buf.find_ranges_in_lines_opts("[", 0, 2, 100, &o).is_empty()); // bad regex: no highlight
    }

    // ---- ed-05 line ops ----

    #[test]
    fn test_comment_prefix_per_language() {
        let mut buf = Buffer::new(1);
        let cases = [
            ("script.py", "#"),
            ("run.SH", "#"), // extensions match case-insensitively
            ("config.toml", "#"),
            ("ci.yaml", "#"),
            ("init.lua", "--"),
            ("app.moon", "--"),
            ("query.sql", "--"),
            ("main.rs", "//"),
            ("app.js", "//"),
            ("notes.txt", "//"),
            ("Makefile", "//"), // no extension -> default
        ];
        for (name, want) in cases {
            buf.path = Some(PathBuf::from(name));
            assert_eq!(buf.comment_prefix(), want, "{name}");
        }
    }

    #[test]
    fn test_toggle_comment_py_block_skips_blank_and_roundtrips() {
        let mut buf = Buffer::new(1);
        buf.path = Some(PathBuf::from("t.py"));
        buf.set_text("    alpha\n\n        beta");
        buf.move_to_line_byte(0, 4, false);
        buf.extra_cursors.push((buf.rope.line_to_char(2) + 8, None));
        buf.toggle_comment();
        // each line comments under its own indent; the blank line stays untouched
        assert_eq!(buf.rope.to_string(), "    # alpha\n\n        # beta");
        buf.toggle_comment();
        assert_eq!(buf.rope.to_string(), "    alpha\n\n        beta");
        // one undo restores the whole toggle (one group)
        buf.toggle_comment();
        assert!(buf.undo());
        assert_eq!(buf.rope.to_string(), "    alpha\n\n        beta");
    }

    #[test]
    fn test_duplicate_line_last_line_and_selection_copy() {
        let mut buf = Buffer::new(1);
        buf.set_text("aaa\nbbb"); // no trailing newline
        buf.set_cursor_clamped(1, 1);
        buf.duplicate_line();
        assert_eq!(buf.rope.to_string(), "aaa\nbbb\nbbb");
        assert_eq!((buf.cursor_line, buf.cursor_col), (2, 1));
        assert!(buf.undo());
        assert_eq!(buf.rope.to_string(), "aaa\nbbb");

        // a selection duplicates just the selected span; caret selection holds the copy
        buf.set_text("hello world");
        buf.move_to_line_byte(0, 6, false);
        buf.move_to_line_byte(0, 11, true);
        buf.duplicate_line();
        assert_eq!(buf.rope.to_string(), "hello worldworld");
        assert_eq!(buf.selected_text().as_deref(), Some("world"));
        assert!(buf.undo());
        assert_eq!(buf.rope.to_string(), "hello world");
    }

    #[test]
    fn test_delete_line_partial_selection_and_last_line() {
        let mut buf = Buffer::new(1);
        buf.set_text("a\nb\nc\nd");
        // selection ending at column 0 of line 2 must spare line 2
        buf.move_to_line_byte(0, 0, false);
        buf.move_to_line_byte(2, 0, true);
        buf.delete_line();
        assert_eq!(buf.rope.to_string(), "c\nd");
        assert!(buf.undo());
        assert_eq!(buf.rope.to_string(), "a\nb\nc\nd");

        // deleting the last line (no line below) eats the *preceding* newline
        buf.set_text("a\nb");
        buf.set_cursor_clamped(1, 0);
        buf.delete_line();
        assert_eq!(buf.rope.to_string(), "a");
    }

    #[test]
    fn test_move_lines_vertical_clamps_at_boundaries() {
        let mut buf = Buffer::new(1);
        buf.set_text("one\ntwo");
        buf.set_cursor_clamped(0, 0);
        buf.move_lines_vertical(true); // already first
        assert_eq!(buf.rope.to_string(), "one\ntwo");
        assert_eq!(buf.cursor_line, 0);
        buf.set_cursor_clamped(1, 0);
        buf.move_lines_vertical(false); // already last
        assert_eq!(buf.rope.to_string(), "one\ntwo");
        assert_eq!(buf.cursor_line, 1);
        // a full-buffer selection cannot move either way
        buf.move_to_line_byte(0, 0, false);
        buf.move_to_line_byte(1, 3, true);
        buf.move_lines_vertical(false);
        buf.move_lines_vertical(true);
        assert_eq!(buf.rope.to_string(), "one\ntwo");
    }

    #[test]
    fn test_tab_indents_multiline_selection() {
        let mut buf = Buffer::new(1);
        buf.set_text("a\nb\nc");
        // no selection: Tab inserts tab_size spaces at the caret
        buf.set_cursor_clamped(0, 1);
        buf.indent_or_insert_tab(4);
        assert_eq!(buf.rope.to_string(), "a    \nb\nc");

        // selection across lines: every touched line is indented, selection survives
        buf.set_text("a\nb\nc");
        buf.move_to_line_byte(0, 0, false);
        buf.move_to_line_byte(2, 1, true);
        buf.indent_or_insert_tab(4);
        assert_eq!(buf.rope.to_string(), "    a\n    b\n    c");
        assert!(buf.selected_range().is_some());
        buf.unindent(4);
        assert_eq!(buf.rope.to_string(), "a\nb\nc");

        // selection ending at column 0 of the next line spares that line
        buf.set_text("a\nb\nc");
        buf.move_to_line_byte(0, 0, false);
        buf.move_to_line_byte(2, 0, true);
        buf.indent_or_insert_tab(4);
        assert_eq!(buf.rope.to_string(), "    a\n    b\nc");
    }

    #[test]
    fn test_join_lines_selection_and_last_line_noop() {
        let mut buf = Buffer::new(1);
        buf.set_text("one\ntwo\nthree\nfour");
        buf.move_to_line_byte(0, 0, false);
        buf.move_to_line_byte(2, 5, true); // select lines 0..=2
        buf.join_lines();
        assert_eq!(buf.rope.to_string(), "one two three\nfour");
        // caret sits where the joined content begins (start of "two")
        assert_eq!((buf.cursor_line, buf.cursor_col), (0, 4));
        assert!(buf.undo());
        assert_eq!(buf.rope.to_string(), "one\ntwo\nthree\nfour");

        // caret on the last line: nothing to join
        buf.set_text("a\nb");
        buf.set_cursor_clamped(1, 0);
        buf.join_lines();
        assert_eq!(buf.rope.to_string(), "a\nb");
    }

    // ---- ed-06 multi-cursor ------------------------------------------------

    /// Every caret in document order as `(selected text, is primary caret)`.
    fn caret_spans(buf: &Buffer) -> Vec<(String, bool)> {
        buf.all_cursors_sorted()
            .into_iter()
            .map(|(c, a, prim)| {
                let text = match a {
                    Some(anc) if anc != c => buf.rope.slice(anc.min(c)..anc.max(c)).to_string(),
                    _ => String::new(),
                };
                (text, prim)
            })
            .collect()
    }

    /// Char index of every caret, document order.
    fn caret_points(buf: &Buffer) -> Vec<usize> {
        buf.all_cursors_sorted()
            .into_iter()
            .map(|(c, _, _)| c)
            .collect()
    }

    #[test]
    fn test_ctrl_d_select_next_occurrence_adds_and_wraps() {
        let mut buf = Buffer::new(1);
        buf.set_text("x apple y apple z apple");
        buf.set_cursor_clamped(0, 2); // inside the first "apple"
        // first press on a bare caret selects the word under it (Sublime Ctrl+D)
        assert!(buf.select_next_occurrence());
        assert_eq!(caret_spans(&buf), vec![("apple".to_string(), true)]);
        // every further press adds the NEXT occurrence as its own selection
        assert!(buf.select_next_occurrence());
        assert!(buf.select_next_occurrence());
        assert_eq!(
            caret_spans(&buf),
            vec![
                ("apple".to_string(), true),
                ("apple".to_string(), false),
                ("apple".to_string(), false),
            ]
        );
        // searching wraps, but re-picking an already-selected span never adds a caret
        assert!(buf.select_next_occurrence());
        assert_eq!(buf.cursor_count(), 3);

        // a wrapped pick before the first caret is added as a new selection
        buf.set_text("foo bar foo baz foo");
        buf.move_to_line_byte(0, 16, false);
        buf.move_to_line_byte(0, 19, true); // primary on the LAST "foo"
        assert!(buf.select_next_occurrence());
        assert_eq!(
            caret_spans(&buf),
            vec![
                ("foo".to_string(), false),
                ("foo".to_string(), true),
            ]
        );

        // a multi-line selection cannot be searched: fall back to word selection
        buf.set_text("one two\nthree");
        buf.move_to_line_byte(0, 4, false);
        buf.move_to_line_byte(1, 5, true); // "two\nthree"
        assert!(buf.select_next_occurrence());
        assert_eq!(buf.cursor_count(), 1);
        assert_eq!(buf.selected_text().as_deref(), Some("three"));

        // empty buffer: no panic, no caret
        let mut empty = Buffer::new(1);
        empty.set_text("");
        assert!(!empty.select_next_occurrence());
        assert_eq!(empty.cursor_count(), 1);
    }

    /// st-02 helper: inclusive (start, end) char range of every selection, doc order.
    fn sel_ranges(buf: &Buffer) -> Vec<(usize, usize)> {
        buf.all_cursors_sorted()
            .into_iter()
            .map(|(c, a, _)| a.map_or((c, c), |anc| (anc.min(c), anc.max(c))))
            .collect()
    }

    #[test]
    fn test_st02_ctrl_k_ctrl_d_skips_unwanted_occurrence() {
        // st-02 / Sublime find_under_expand_skip: the closest match is skipped,
        // the one after it joins, and NO existing selection is ever dropped
        // (the pre-fix pop-and-readd loop just re-picked the caret it removed).
        let mut buf = Buffer::new(1);
        buf.set_text("aa 1 aa 2 aa 3 aa 4");
        buf.move_to_line_byte(0, 0, false); // bare caret inside the first "aa"
        assert!(buf.skip_next_occurrence()); // like the first Ctrl+D: select the word
        assert_eq!(caret_spans(&buf), vec![("aa".to_string(), true)]);
        assert!(buf.skip_next_occurrence()); // skips the "aa" before 2, picks the one before 3
        assert_eq!(buf.cursor_count(), 2);
        assert_eq!(sel_ranges(&buf), vec![(0, 2), (10, 12)]);
        // Ctrl+D keeps normal semantics from here: adds the last "aa"
        assert!(buf.select_next_occurrence());
        assert_eq!(sel_ranges(&buf), vec![(0, 2), (10, 12), (15, 17)]);
        // skipping again advances past the wrap to the one match never selected
        assert!(buf.skip_next_occurrence()); // skips the first "aa", picks the second
        assert_eq!(sel_ranges(&buf), vec![(0, 2), (5, 7), (10, 12), (15, 17)]);
        // every match selected: further skips never add a caret (dedup like Ctrl+D)
        assert!(buf.skip_next_occurrence());
        assert_eq!(buf.cursor_count(), 4);
        // bare caret with no word under it: same fallback as Ctrl+D (the
        // whitespace class gets selected; the point is: no panic, one caret)
        let mut blank = Buffer::new(1);
        blank.set_text("   ");
        blank.move_to_line_byte(0, 1, false);
        assert!(blank.skip_next_occurrence());
        assert_eq!(blank.selected_text().as_deref(), Some("   "));
        assert_eq!(blank.cursor_count(), 1);
    }

    #[test]
    fn test_st02_soft_undo_walks_back_skip_and_adds() {
        // Ctrl+U steps back ONE keypress at a time - including the skip chord,
        // which must snapshot BEFORE moving carets, and never edits text.
        let mut buf = Buffer::new(1);
        buf.set_text("aa 1 aa 2 aa 3 aa 4");
        buf.move_to_line_byte(0, 0, false);
        assert!(buf.skip_next_occurrence()); // select the first "aa"
        assert!(buf.skip_next_occurrence()); // +third "aa" (second skipped)
        assert_eq!(buf.cursor_count(), 2);
        assert!(buf.select_next_occurrence()); // +fourth "aa"
        assert_eq!(buf.cursor_count(), 3);
        assert!(buf.soft_undo()); // back over the Ctrl+D add
        assert_eq!(buf.cursor_count(), 2);
        assert!(buf.soft_undo()); // back over the skip: the pre-skip selection survives
        assert_eq!(buf.cursor_count(), 1);
        assert_eq!(buf.selected_text().as_deref(), Some("aa"));
        assert!(buf.soft_undo()); // back over the first word selection
        assert_eq!(buf.selected_text(), None);
        assert_eq!(buf.rope.to_string(), "aa 1 aa 2 aa 3 aa 4"); // soft undo never edits
        assert!(buf.soft_redo()); // Ctrl+Shift+U walks forward again
        assert_eq!(buf.selected_text().as_deref(), Some("aa"));
    }

    #[test]
    fn test_st02_alt_f3_makes_every_occurrence_an_independent_selection() {
        let mut buf = Buffer::new(1);
        buf.set_text("x apple y apple z apple");
        buf.set_cursor_clamped(0, 2); // bare caret, no selection yet
        assert_eq!(buf.select_all_occurrences(), 3);
        let spans = caret_spans(&buf);
        assert_eq!(spans.len(), 3);
        assert!(spans.iter().all(|(t, _)| t == "apple"));
        assert_eq!(spans.iter().filter(|(_, p)| *p).count(), 1); // exactly one primary
        // independent means every cursor edits at once and one undo reverts the group
        buf.insert_typing_str("Z");
        assert_eq!(buf.rope.to_string(), "x Z y Z z Z");
        assert!(buf.undo());
        assert_eq!(buf.rope.to_string(), "x apple y apple z apple");
    }

    #[test]
    fn test_st03_line_mode_clipboard_distributes_one_line_per_cursor() {
        // st-03: pasting N lines into N cursors gives one line per cursor.
        // Whole-line copies arrive WITH a trailing newline (Ctrl+C on bare
        // carets) - that terminator must not break the N-for-N distribution
        // and paste the whole block at every cursor instead.
        let mut buf = Buffer::new(1);
        buf.set_text("a\nb\nc");
        buf.select_all();
        buf.split_selection_into_lines(); // 3 cursors at line ends
        buf.paste_str("1\n2\n3\n");
        assert_eq!(buf.rope.to_string(), "a1\nb2\nc3");
        // a CRLF clipboard behaves identically (the \r is stripped per line)
        buf.undo();
        assert_eq!(buf.rope.to_string(), "a\nb\nc");
        buf.select_all();
        buf.split_selection_into_lines(); // undo restores text, not the carets
        buf.paste_str("1\r\n2\r\n3\r\n");
        assert_eq!(buf.rope.to_string(), "a1\nb2\nc3");
        // mismatched line count: every cursor gets the WHOLE clipboard (ST)
        buf.undo();
        buf.select_all();
        buf.split_selection_into_lines();
        buf.paste_str("x\ny");
        assert_eq!(buf.rope.to_string(), "ax\ny\nbx\ny\ncx\ny");
        buf.undo();
        assert_eq!(buf.rope.to_string(), "a\nb\nc");
    }

    #[test]
    fn test_st03_column_box_paste_replaces_each_row_with_its_line() {
        let mut buf = Buffer::new(1);
        buf.set_text("aaaa\nbbbb\ncccc");
        buf.select_column_box(0, 1, 2, 3); // 2-char box selection per row
        assert_eq!(buf.cursor_count(), 3);
        buf.paste_str("1\n2\n3\n"); // line-mode clipboard, exact row count
        assert_eq!(buf.rope.to_string(), "a1a\nb2b\nc3c");
        assert!(buf.undo()); // one undo step for the whole box paste (ed-03)
        assert_eq!(buf.rope.to_string(), "aaaa\nbbbb\ncccc");
    }

    #[test]
    fn test_st04_line_ops_quartet_acceptance() {
        // st-04 acceptance in one walk: Ctrl+Shift+Up/Down swap (multi-line
        // selection AND multi-cursor), Ctrl+J join, Ctrl+Shift+K delete line,
        // F9 sort / Ctrl+F9 case-sensitive sort.
        let mut buf = Buffer::new(1);
        buf.set_text("1\n2\n3\n4\n5");
        buf.move_to_line_byte(1, 0, false);
        buf.move_to_line_byte(2, 1, true); // multi-line selection "2\n3"
        buf.move_lines_vertical(true); // Ctrl+Shift+Up
        assert_eq!(buf.rope.to_string(), "2\n3\n1\n4\n5");

        // multi-cursor: carets spanning a block move the block as one unit
        // (the semantics test_multi_cursor_move_lines_vertical pins)
        buf.set_text("x\nc\ny\nz");
        buf.move_to_line_byte(1, 0, false);
        assert!(buf.add_cursor_vertical(2)); // carets on "c" and "z"
        buf.move_lines_vertical(true);
        assert_eq!(buf.rope.to_string(), "c\ny\nz\nx");

        // Ctrl+Shift+K deletes the caret's whole line
        buf.set_text("keep\ndrop\nstay");
        buf.move_to_line_byte(1, 2, false);
        buf.delete_line();
        assert_eq!(buf.rope.to_string(), "keep\nstay");

        // Ctrl+J joins with whitespace collapse
        buf.set_text("alpha\n    beta");
        buf.set_cursor_clamped(0, 0);
        buf.join_lines();
        assert_eq!(buf.rope.to_string(), "alpha beta");

        // F9 is case-insensitive; Ctrl+F9 is byte-order case-sensitive
        buf.set_text("b\nA\na\nB");
        assert!(buf.sort_lines());
        assert_eq!(buf.rope.to_string(), "A\na\nB\nb");
        buf.set_text("b\nA\na\nB");
        assert!(buf.sort_lines_case_sensitive());
        assert_eq!(buf.rope.to_string(), "A\nB\na\nb");
    }

    #[test]
    fn test_st07a_indent_fold_model_wiring() {
        // st-07a acceptance walk over the pure model (src/editor/fold.rs):
        // fold/unfold the current block, fold-all at level, unfold-all, and
        // pruning after the body disappears.
        let mut buf = Buffer::new(1);
        buf.set_text("fn a() {\n    if x {\n        b();\n    }\n    tail();\n}\n\nfn c() {\n\td();\n}\nflat();");
        // caret inside the if -> fold the INNERMOST block only
        buf.set_cursor_clamped(2, 4);
        assert!(buf.fold_block());
        assert_eq!(buf.folds.fold_count(), 1);
        assert!(buf.folds.is_folded(1));
        assert!(!buf.fold_block()); // already folded: no state change
        assert!(buf.unfold_block());
        assert_eq!(buf.folds.fold_count(), 0);
        // fold-all at nesting level (1-based): the two fns, then the if
        assert_eq!(buf.fold_all_at_level(1), 2);
        assert_eq!(buf.fold_all_at_level(2), 1);
        assert_eq!(buf.folds.fold_count(), 3);
        assert_eq!(buf.fold_all_at_level(1), 0); // idempotent
        assert_eq!(buf.unfold_all(), 3);
        assert_eq!(buf.unfold_all(), 0);
        // top-level bare line: nothing to fold or unfold
        buf.set_cursor_clamped(10, 0);
        assert!(!buf.fold_block());
        assert!(!buf.unfold_block());
        // caret ON a foldable start folds THAT block
        buf.set_cursor_clamped(7, 0);
        assert!(buf.fold_block());
        assert!(buf.folds.is_folded(7));
        // edits that remove the body prune the dead start away
        buf.set_text("flat();\n");
        buf.prune_folds();
        assert_eq!(buf.folds.fold_count(), 0);
    }

    #[test]
    fn test_st06_auto_pair_surround_acceptance() {
        // st-06 acceptance in one walk: for EVERY trigger char ( [ { " '
        // selection wrap, closer overtype skip, empty-pair backspace. The
        // mechanisms were already present (test_auto_pair_surround_overtype_
        // and_empty_backspace proves them for '(' / ')' / '[' / '"'); this
        // walks all five triggers end to end, so a per-char table drift fails.
        let mut buf = Buffer::new(1);
        for open in ['(', '[', '{', '"', '\''] {
            let close = match open {
                '(' => ')',
                '[' => ']',
                '{' => '}',
                _ => open,
            };
            // 1. typing with a selection WRAPS it; selection kept over the text
            buf.set_text("wrap me");
            buf.select_all();
            buf.insert_typing_str(&open.to_string());
            assert_eq!(buf.rope.to_string(), format!("{open}wrap me{close}"), "surround {open}");
            assert_eq!(buf.selected_text().as_deref(), Some("wrap me"), "surround keeps selection {open}");
            // 2. typing the closer at the closer SKIPS it (no duplicate)
            buf.set_text("");
            buf.insert_typing_str(&open.to_string());
            assert_eq!(buf.rope.to_string(), format!("{open}{close}"), "auto-close {open}");
            assert_eq!(buf.cursor_col, 1);
            buf.insert_typing_str("hi");
            buf.insert_typing_str(&close.to_string());
            assert_eq!(buf.rope.to_string(), format!("{open}hi{close}"), "overtype {open}");
            assert_eq!(buf.cursor_col, 4, "overtype skips PAST the closer {open}");
            // 3. backspace on the empty pair deletes BOTH chars
            buf.set_text("");
            buf.insert_typing_str(&open.to_string());
            buf.backspace();
            assert_eq!(buf.rope.to_string(), "", "empty-pair backspace {open}");
        }
    }

    #[test]
    fn test_st05_bracket_ops_acceptance() {
        // st-05 acceptance in one walk: Ctrl+M jump to matching bracket,
        // Ctrl+Shift+M select to matching bracket, Ctrl+Shift+J expand to
        // indentation. All three were already implemented and wired in the
        // default key bindings; this pins the three default chords AND walks
        // the buffer semantics end to end (a rename/chord drift fails here).
        for (chord, cmd) in [
            ("ctrl+m", "jump_to_matching_bracket"),
            ("ctrl+shift+m", "select_to_matching_bracket"),
            ("ctrl+shift+j", "expand_selection_to_indentation"),
        ] {
            assert_eq!(
                crate::config::DEFAULT_KEYBINDING_PAIRS
                    .iter()
                    .find(|(k, _)| *k == chord)
                    .map(|(_, v)| *v),
                Some(cmd),
                "default key binding for {chord}"
            );
        }

        let mut buf = Buffer::new(1);
        buf.set_text("fn f() {\n    if a {\n        g(1);\n    }\n}");
        // Ctrl+M from the outer '{' (line 0 col 7) lands ON the matching '}'
        // (line 4 col 0), and back again.
        buf.set_cursor_clamped(0, 7);
        assert!(buf.jump_to_matching_bracket(false));
        assert_eq!((buf.cursor_line, buf.cursor_col), (4, 0));
        assert!(buf.jump_to_matching_bracket(false));
        assert_eq!((buf.cursor_line, buf.cursor_col), (0, 7));
        // from INSIDE a nested pair the NEAREST enclosing bracket answers,
        // not the outer one: caret on the '(' of g(1) -> its ')'
        buf.set_cursor_clamped(2, 9);
        assert!(buf.jump_to_matching_bracket(false));
        assert_eq!((buf.cursor_line, buf.cursor_col), (2, 11));
        // no brackets anywhere -> no-op, no cursor theft
        buf.set_text("no brackets");
        buf.set_cursor_clamped(0, 3);
        assert!(!buf.jump_to_matching_bracket(false));
        assert_eq!((buf.cursor_line, buf.cursor_col), (0, 3));

        // Ctrl+Shift+M from the outer '{': the selection spans to the '}'
        // (anchor stays on '{'; the range excludes the destination bracket).
        buf.set_text("fn f() {\n    if a {\n        g(1);\n    }\n}");
        buf.set_cursor_clamped(0, 7);
        assert!(buf.jump_to_matching_bracket(true));
        let sel = buf.selected_text().expect("extend jump selects");
        assert!(sel.starts_with("{\n") && sel.contains("g(1);") && sel.ends_with("    }\n"), "{sel:?}");
        assert_eq!((buf.cursor_line, buf.cursor_col), (4, 0));

        // Ctrl+Shift+J from a caret deep in the block selects exactly the
        // deepest indent run (line 2 only; the indent-4 lines break upward
        // and downward), indent included, on top of the live selection.
        buf.set_cursor_clamped(2, 12);
        assert!(buf.expand_selection_to_indentation());
        assert_eq!(buf.selected_text().as_deref(), Some("        g(1);"));
    }

    #[test]
    fn test_ctrl_click_adds_independent_carets() {
        let mut buf = Buffer::new(1);
        buf.set_text("ab\ncd");
        buf.move_to_line_byte(0, 0, false);
        buf.add_cursor_at_line_byte(1, 3);
        buf.add_cursor_at_line_byte(0, 42); // past the end: clamps to ITS line end
        assert_eq!(buf.cursor_count(), 3);
        assert_eq!(caret_points(&buf), vec![0, 2, 5]); // never wraps to the next line
        // clicking a spot that already holds a caret REMOVES it (documented toggle),
        // and removing the primary caret promotes the topmost survivor
        buf.add_cursor_at_line_byte(0, 42);
        assert_eq!(caret_points(&buf), vec![0, 5]);
        buf.add_cursor_at_line_byte(0, 0);
        assert_eq!(caret_points(&buf), vec![5]);
        assert_eq!(
            caret_spans(&buf),
            vec![(String::new(), true)],
            "a caret always stays primary"
        );
        // the last remaining caret can never be clicked away
        buf.add_cursor_at_line_byte(1, 3);
        assert_eq!(buf.cursor_count(), 1);
        assert_eq!(caret_points(&buf), vec![5]);
        // a clicked caret is a bare caret; the primary selection is untouched
        buf.set_text("alpha beta gamma");
        buf.move_to_line_byte(0, 6, false);
        buf.move_to_line_byte(0, 10, true); // select "beta"
        buf.add_cursor_at_line_byte(0, 15);
        assert_eq!(buf.cursor_count(), 2);
        assert_eq!(buf.selected_text().as_deref(), Some("beta"));
        // a click inside a multi-byte codepoint snaps back to its boundary
        buf.set_text("é\ndx");
        buf.move_to_line_byte(0, 0, false);
        buf.add_cursor_at_line_byte(0, 1); // mid "é": snaps to 0, so no new caret
        assert_eq!(caret_points(&buf), vec![0]);
        buf.add_cursor_at_line_byte(0, 2); // just past "é"
        assert_eq!(caret_points(&buf), vec![0, 1]);
    }

    #[test]
    fn test_escape_collapses_back_to_one_caret() {
        let mut buf = Buffer::new(1);
        buf.set_text("foo foo foo");
        buf.set_cursor_clamped(0, 0);
        buf.select_next_occurrence();
        buf.select_next_occurrence();
        assert_eq!(buf.cursor_count(), 2);
        assert!(buf.clear_extra_cursors()); // Esc: back to one caret
        assert_eq!(buf.cursor_count(), 1);
        // the primary caret keeps its own selection
        assert_eq!(buf.selected_text().as_deref(), Some("foo"));
        assert!(!buf.clear_extra_cursors()); // already single: nothing was cleared
    }

    #[test]
    fn test_typing_at_all_carets_one_undo_step_per_word() {
        let mut buf = Buffer::new(1);
        buf.set_text("aa\nbb\ncc");
        buf.set_cursor_clamped(0, 2);
        buf.add_cursor_at_line_byte(1, 2);
        buf.add_cursor_at_line_byte(2, 2);
        assert_eq!(buf.cursor_count(), 3);
        for ch in ["x", "y"] {
            buf.insert_typing_str(ch);
        }
        assert_eq!(buf.rope.to_string(), "aaxy\nbbxy\nccxy");
        // a typed word at N carets is ONE undo step (ed-03 rule, all carets)
        assert!(buf.undo());
        assert_eq!(buf.rope.to_string(), "aa\nbb\ncc");
        // known limit (noted in ed-03): undo restores the primary caret only
        assert_eq!(buf.cursor_count(), 1);

        // replacing selections at every caret is its own step, then typing groups
        buf.set_text("foo foo foo");
        buf.set_cursor_clamped(0, 0);
        buf.select_next_occurrence();
        buf.select_next_occurrence();
        buf.select_next_occurrence();
        assert_eq!(buf.cursor_count(), 3);
        for ch in ["b", "a", "r"] {
            buf.insert_typing_str(ch);
        }
        assert_eq!(buf.rope.to_string(), "bar bar bar");
        assert!(buf.undo());
        assert_eq!(buf.rope.to_string(), "b b b");
        assert!(buf.undo());
        assert_eq!(buf.rope.to_string(), "foo foo foo");
    }

    #[test]
    fn test_auto_close_at_all_carets_is_judged_per_caret() {
        // (a) two bare carets in pair-friendly spots: each gets its own pair
        let mut buf = Buffer::new(1);
        buf.set_text("a b");
        buf.set_cursor_clamped(0, 1);
        buf.add_cursor_at_line_byte(0, 3);
        buf.insert_typing_str("(");
        assert_eq!(buf.rope.to_string(), "a() b()");
        assert_eq!(caret_points(&buf), vec![2, 6]); // every caret sits in its own pair

        // (b) a caret in the middle of a word gets the plain character while a
        // pair-friendly caret still gets a pair (the context is NOT taken from
        // the primary caret alone)
        buf.set_text("ab\ncd");
        buf.set_cursor_clamped(0, 1);
        buf.add_cursor_at_line_byte(1, 2);
        buf.insert_typing_str("(");
        assert_eq!(buf.rope.to_string(), "a(b\ncd()");
        assert_eq!(caret_points(&buf), vec![2, 7]);

        // (c) mixed selections + bare carets: the character used to vanish at the
        // bare caret entirely whenever another caret held a selection
        buf.set_text("foo bar baz");
        buf.move_to_line_byte(0, 0, false);
        buf.move_to_line_byte(0, 3, true); // select "foo"
        buf.add_cursor_at_line_byte(0, 7); // bare caret before a space
        buf.insert_typing_str("(");
        assert_eq!(buf.rope.to_string(), "(foo) bar() baz");
        assert_eq!(buf.cursor_count(), 2);
        assert_eq!(caret_points(&buf), vec![4, 10]);
        assert!(buf.undo());
        assert_eq!(buf.rope.to_string(), "foo bar baz");
    }

    #[test]
    fn test_backspace_delete_and_newline_at_all_carets() {
        let mut buf = Buffer::new(1);
        buf.set_text("hello hello hello");
        buf.set_cursor_clamped(0, 5);
        buf.add_cursor_at_line_byte(0, 11);
        buf.add_cursor_at_line_byte(0, 17);
        buf.backspace();
        assert_eq!(buf.rope.to_string(), "hell hell hell");
        assert_eq!(caret_points(&buf), vec![4, 9, 14]);
        buf.delete_forward();
        assert_eq!(buf.rope.to_string(), "hellhellhell");
        buf.insert_newline();
        assert_eq!(buf.rope.to_string(), "hell\nhell\nhell\n");
        assert_eq!(buf.cursor_count(), 3);
    }

    #[test]
    fn test_paste_at_carets_duplicates_or_distributes_lines() {
        let mut buf = Buffer::new(1);
        buf.set_text("one\ntwo\nthree");
        buf.set_cursor_clamped(0, 3);
        buf.add_cursor_at_line_byte(1, 3);
        // one line of text repeats at every caret
        buf.paste_str(" X");
        assert_eq!(buf.rope.to_string(), "one X\ntwo X\nthree");
        // one line PER caret distributes them in order
        buf.paste_str("1\n2");
        assert_eq!(buf.rope.to_string(), "one X1\ntwo X2\nthree");
        // one undo step per paste (ed-03)
        assert!(buf.undo());
        assert_eq!(buf.rope.to_string(), "one X\ntwo X\nthree");
    }

    // ---- ed-08: encoding + line endings (fixture bytes) ----

    fn ed08_tmp(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("pyro_ed08_{}_{}", std::process::id(), tag))
    }

    #[test]
    fn test_from_file_utf8_bom_round_trip_byte_identical() {
        let p = ed08_tmp("bom");
        std::fs::write(&p, [0xEFu8, 0xBB, 0xBF].into_iter().chain("한글\r\n엔드".as_bytes().iter().copied()).collect::<Vec<u8>>()).unwrap();
        let mut buf = Buffer::from_file(1, p.clone()).unwrap();
        assert_eq!(buf.encoding, Encoding::Utf8Bom);
        assert!(buf.get_line_text(0).unwrap().starts_with('한'), "BOM must not sit in the text");
        assert_ne!(buf.rope.char(0), '\u{FEFF}');
        assert!(buf.has_crlf());
        assert_eq!(LineEnding::detect(&buf.rope.to_string()), LineEnding::CrLf);
        buf.save().unwrap();
        assert_eq!(std::fs::read(&p).unwrap().as_slice(), {
            let mut v = vec![0xEF, 0xBB, 0xBF];
            v.extend_from_slice("한글\r\n엔드".as_bytes());
            v
        });
        std::fs::remove_file(&p).ok();
    }

    #[test]
    fn test_from_file_utf16le_never_silently_transcodes_on_save() {
        let p = ed08_tmp("u16le");
        let mut bytes = vec![0xFFu8, 0xFE];
        for u in "Pyro 한글\n".encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        std::fs::write(&p, &bytes).unwrap();
        let mut buf = Buffer::from_file(1, p.clone()).unwrap();
        assert_eq!(buf.encoding, Encoding::Utf16Le);
        assert_eq!(buf.rope.to_string(), "Pyro 한글\n");
        // Editing text then saving must still write UTF-16LE, not UTF-8.
        buf.set_cursor_clamped(0, 4);
        buf.insert_str("!");
        buf.save().unwrap();
        let saved = std::fs::read(&p).unwrap();
        assert_eq!(&saved[..2], &[0xFF, 0xFE]);
        let text = String::from_utf16_lossy(
            &saved[2..]
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect::<Vec<_>>(),
        );
        assert_eq!(text, "Pyro! 한글\n");
        // Conversion command switches the save target; text is untouched.
        assert!(buf.set_encoding(Encoding::Utf8));
        assert_eq!(buf.rope.to_string(), "Pyro! 한글\n");
        buf.save().unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "Pyro! 한글\n");
        std::fs::remove_file(&p).ok();
    }

    #[test]
    fn test_from_file_euc_kr_round_trip_and_convert() {
        // "한국어 시험\r\nPyro" in EUC-KR, CRLF (fixture bytes).
        let p = ed08_tmp("euckr");
        let fixture: Vec<u8> = vec![
            0xC7, 0xD1, 0xB1, 0xB9, 0xBE, 0xEE, 0x20, 0xBD, 0xC3, 0xC7, 0xE8, 0x0D, 0x0A, 0x50, 0x79,
            0x72, 0x6F,
        ];
        std::fs::write(&p, &fixture).unwrap();
        let mut buf = Buffer::from_file(1, p.clone()).unwrap();
        assert_eq!(buf.encoding, Encoding::EucKr);
        assert_eq!(buf.rope.to_string(), "한국어 시험\r\nPyro");
        buf.save().unwrap(); // clean save is byte-identical (EUC-KR table is bijective)
        assert_eq!(std::fs::read(&p).unwrap(), fixture);
        // Explicit convert EUC-KR -> UTF-8 changes bytes on disk, never silently.
        assert!(buf.set_encoding(Encoding::Utf8));
        buf.save().unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "한국어 시험\r\nPyro");
        std::fs::remove_file(&p).ok();
    }

    #[test]
    fn test_binary_file_refused_not_lossily_opened() {
        let p = ed08_tmp("bin");
        std::fs::write(&p, [0x00u8, 0xFF, 0x80, 0x41, 0xC7, 0x41]).unwrap();
        let err = match Buffer::from_file(1, p.clone()) {
            Ok(_) => panic!("binary file must not open as a text buffer"),
            Err(e) => e,
        };
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        std::fs::remove_file(&p).ok();
    }

    #[test]
    fn test_convert_line_ending_and_cycle_encoding() {
        let mut buf = Buffer::new(1);
        buf.set_text("a\nb\r\nc");
        assert!(buf.convert_line_ending(LineEnding::CrLf));
        assert_eq!(buf.rope.to_string(), "a\r\nb\r\nc"); // lone \n normalized, lone \r too
        assert!(!buf.convert_line_ending(LineEnding::CrLf)); // no change -> false
        assert!(buf.convert_line_ending(LineEnding::Lf));
        assert_eq!(buf.rope.to_string(), "a\nb\nc");
        // cycle: Utf8 -> Utf8Bom only moves the save target (text + dirty untouched)
        let p = ed08_tmp("cycle");
        buf.dirty = false;
        assert_eq!(buf.cycle_encoding(), Encoding::Utf8Bom);
        assert!(!buf.dirty);
        assert_eq!(buf.rope.to_string(), "a\nb\nc");
        buf.path = Some(p.clone());
        buf.save().unwrap();
        let saved = std::fs::read(&p).unwrap();
        assert_eq!(&saved[..3], &[0xEF, 0xBB, 0xBF]);
        assert_eq!(buf.cycle_encoding(), Encoding::Utf16Le);
        assert_eq!(buf.cycle_encoding(), Encoding::Utf16Be);
        assert_eq!(buf.cycle_encoding(), Encoding::EucKr);
        assert_eq!(buf.cycle_encoding(), Encoding::Utf8);
        std::fs::remove_file(&p).ok();
    }

    // ---- ed-09: large files open as bounded read-only previews ----

    fn ed09_tmp(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("pyro_ed09_{}_{}", std::process::id(), tag))
    }

    #[test]
    fn large_file_plan_threshold_and_preview_cap() {
        // at/below threshold: full read, even by 1 byte
        assert_eq!(large_file_plan(100, 100, 10), LargeFilePlan::Full);
        assert_eq!(large_file_plan(99, 100, 10), LargeFilePlan::Full);
        assert_eq!(large_file_plan(0, 100, 10), LargeFilePlan::Full);
        // above threshold: preview, capped by the requested size...
        assert_eq!(
            large_file_plan(1_000_000, 100, 10),
            LargeFilePlan::Preview { preview_bytes: 10, total_bytes: 1_000_000 }
        );
        // ...and never larger than the file itself
        assert_eq!(
            large_file_plan(150, 100, 1000),
            LargeFilePlan::Preview { preview_bytes: 150, total_bytes: 150 }
        );
    }

    #[test]
    fn trim_partial_char_tail_cases() {
        let t = |b: &[u8]| {
            let mut v = b.to_vec();
            trim_partial_char_tail(&mut v);
            v
        };
        assert_eq!(t(b""), b"");
        assert_eq!(t(b"plain ascii"), b"plain ascii");
        // complete multi-byte sequences stay
        let ok = "한글🎉";
        assert_eq!(t(ok.as_bytes()), ok.as_bytes());
        // cut inside a 3-byte '한' (E A), and inside a 4-byte emoji
        let han = "한".as_bytes();
        assert_eq!(t(&han[0..2]), b"");
        assert_eq!(t(&han[0..1]), b"");
        let em = "🎉".as_bytes();
        assert_eq!(t(&em[0..3]), b"");
        // trailing partial drops only the tail, text before it survives
        let mut v: Vec<u8> = Vec::new();
        v.extend_from_slice(b"ab");
        v.extend_from_slice(&han[0..2]);
        trim_partial_char_tail(&mut v);
        assert_eq!(v, b"ab");
        // UTF-16 LE BOM: keep an even number of bytes
        assert_eq!(t(&[0xFF, 0xFE, 0x12, 0x34, 0x56]), [0xFF, 0xFE, 0x12, 0x34]);
        assert_eq!(t(&[0xFF, 0xFE, 0x12, 0x34]), [0xFF, 0xFE, 0x12, 0x34]);
        // UTF-16 BE BOM likewise
        assert_eq!(t(&[0xFE, 0xFF, 0x12]), [0xFE, 0xFF]);
    }

    #[test]
    fn preview_notice_text_readable_sizes() {
        assert_eq!(
            preview_notice_text(100 * 1024 * 1024, 8 * 1024 * 1024),
            "large file: showing first 8.0 MB of 100.0 MB (read-only)"
        );
        assert_eq!(
            preview_notice_text(2048, 512),
            "large file: showing first 512 B of 2.0 KB (read-only)"
        );
    }

    #[test]
    fn from_file_with_policy_previews_and_gates_writes() {
        // 1000-byte ASCII file; threshold 512, preview 256.
        let p = ed09_tmp("prev");
        let content: String = (0..125).map(|i| format!("line{i:0>3}\n")).collect();
        assert_eq!(content.len(), 1000);
        std::fs::write(&p, content.as_bytes()).unwrap();

        let mut buf = Buffer::from_file_with_policy(1, p.clone(), 512, 256).unwrap();
        assert!(buf.is_read_only());
        assert_eq!(buf.preview_total_bytes, Some(1000));
        assert!(!buf.dirty, "a preview is not an edit");
        assert_eq!(buf.rope.to_string(), &content[..256]);
        assert!(buf.title().ends_with("[read-only]"), "title: {}", buf.title());

        // plain save refuses and never touches the original file
        let err = buf.save().unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(err.to_string().contains("use Save As"), "{err}");
        assert_eq!(std::fs::read_to_string(&p).unwrap(), content);

        // Save As onto the SAME path would truncate the original: refuse
        assert!(buf.save_as(p.clone()).is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), content);

        // Save As elsewhere writes exactly the preview and frees the buffer
        let q = ed09_tmp("saved");
        buf.save_as(q.clone()).unwrap();
        assert_eq!(std::fs::read_to_string(&q).unwrap(), &content[..256]);
        assert!(!buf.is_read_only());
        assert_eq!(buf.preview_total_bytes, None);
        assert!(buf.save().is_ok(), "after Save As, saving our own file works");
        std::fs::remove_file(&p).ok();
        std::fs::remove_file(&q).ok();
    }

    #[test]
    fn from_file_with_policy_preview_never_splits_multibyte() {
        // '한'/'글' are 3 bytes; preview 101 cuts mid-character on purpose.
        let p = ed09_tmp("mb");
        let content = "한글".repeat(200); // 2400 bytes
        std::fs::write(&p, content.as_bytes()).unwrap();
        let buf = Buffer::from_file_with_policy(1, p.clone(), 100, 101).unwrap();
        let text = buf.rope.to_string();
        assert!(!text.is_empty());
        assert!(text.len() <= 101, "preview stays capped ({} bytes)", text.len());
        assert!(content.starts_with(&text), "preview is a true prefix");
        assert!(!text.chars().any(|c| c == '\u{FFFD}'), "no replacement char at the cut");
        assert!(buf.is_read_only());
        std::fs::remove_file(&p).ok();
    }

    #[test]
    fn from_file_default_policy_keeps_normal_files_editable() {
        let p = ed09_tmp("small");
        std::fs::write(&p, b"hello\n").unwrap();
        let buf = Buffer::from_file(1, p.clone()).unwrap();
        assert!(!buf.is_read_only());
        assert_eq!(buf.preview_total_bytes, None);
        assert_eq!(buf.title(), p.file_name().unwrap().to_str().unwrap()); // no read-only marker
        std::fs::remove_file(&p).ok();
    }

    /// ed-09 benchmark: a 100 MB file must open in bounded time (the point
    /// of the feature: no UI freeze). Timing test, ignored by default.
    #[test]
    #[ignore = "benchmark: writes a 100 MB temp file and measures open time"]
    fn bench_open_100mb_file_is_bounded() {
        use std::io::Write;
        let p = ed09_tmp("100mb");
        {
            let mut f = std::io::BufWriter::with_capacity(
                1 << 20,
                std::fs::File::create(&p).unwrap(),
            );
            let line = "0123456789".repeat(10);
            for _ in 0..1024 * 1024 {
                f.write_all(line.as_bytes()).unwrap();
                f.write_all(b"\n").unwrap();
            }
            f.flush().unwrap();
        }
        let total = std::fs::metadata(&p).unwrap().len();
        assert!(total >= 100 * 1024 * 1024, "fixture is {total} bytes");
        let started = std::time::Instant::now();
        let buf = Buffer::from_file(1, p.clone()).unwrap();
        let elapsed = started.elapsed();
        std::fs::remove_file(&p).ok();
        println!("opened {:.1} MB in {:.3?}", total as f64 / 1048576.0, elapsed);
        assert!(buf.is_read_only(), "100 MB must open as a preview");
        assert_eq!(buf.preview_total_bytes, Some(total));
        assert_eq!(buf.rope.len_bytes(), LARGE_FILE_PREVIEW_BYTES as usize);
        assert!(
            elapsed.as_secs_f64() < 10.0,
            "opening must not freeze the UI: {elapsed:?}"
        );
    }

    // ---- ed-11: auto-indent on Enter / auto-close & overtype ----

    #[test]
    fn ed11_enter_keeps_crlf_line_endings() {
        let mut buf = Buffer::new(1);
        buf.set_text("alpha\r\nbeta\r\n");
        buf.set_cursor_clamped(0, 2); // al|pha
        buf.insert_newline();
        assert_eq!(buf.rope.to_string(), "al\r\npha\r\nbeta\r\n");

        // Ctrl+Enter below/above keeps the CRLF endings too.
        buf.set_text("x = 1\r\ny = 2\r\n");
        buf.set_cursor_clamped(0, 5);
        buf.insert_line_below();
        assert_eq!(buf.rope.to_string(), "x = 1\r\n\r\ny = 2\r\n");
        buf.set_cursor_clamped(1, 0);
        buf.insert_line_above();
        assert_eq!(buf.rope.to_string(), "x = 1\r\n\r\n\r\ny = 2\r\n");
    }

    #[test]
    fn ed11_enter_on_last_line_falls_back_to_first_newline_eol() {
        let mut buf = Buffer::new(1);
        buf.set_text("a\r\nb");
        buf.set_cursor_clamped(1, 1);
        buf.insert_newline();
        assert_eq!(buf.rope.to_string(), "a\r\nb\r\n");

        let mut lf = Buffer::new(2);
        lf.set_text("a\nb");
        lf.set_cursor_clamped(1, 1);
        lf.insert_newline();
        assert_eq!(lf.rope.to_string(), "a\nb\n");

        // A buffer with no newline anywhere inserts a plain LF.
        let mut one = Buffer::new(3);
        one.set_text("hello");
        one.set_cursor_clamped(0, 5);
        one.insert_newline();
        assert_eq!(one.rope.to_string(), "hello\n");
    }

    #[test]
    fn ed11_multi_caret_enter_keeps_crlf_and_indent() {
        let mut buf = Buffer::new(1);
        buf.set_text("    aa\r\n    bb\r\n");
        buf.set_cursor_clamped(0, 6);
        buf.add_cursor_at_line_byte(1, 6);
        buf.insert_newline();
        assert_eq!(buf.rope.to_string(), "    aa\r\n    \r\n    bb\r\n    \r\n");
        assert_eq!(buf.cursor_count(), 2);
    }

    #[test]
    fn ed11_smart_bracket_newline_bump_follows_indent_style() {
        let mut buf = Buffer::new(1);
        buf.set_text("\t{}\n");
        buf.set_cursor_clamped(0, 2); // \t{|}
        buf.insert_newline();
        // Tab-indented line: the inner line gets ONE MORE TAB, not tab+4 spaces.
        assert_eq!(buf.rope.to_string(), "\t{\n\t\t\n\t}\n");
        assert_eq!((buf.cursor_line, buf.cursor_col), (1, 2));

        // Space-indented bump stays 4 spaces (contract of the old tests).
        let mut sp = Buffer::new(2);
        sp.set_text("  {}");
        sp.set_cursor_clamped(0, 3);
        sp.insert_newline();
        assert_eq!(sp.rope.to_string(), "  {\n      \n  }");
        assert_eq!((sp.cursor_line, sp.cursor_col), (1, 6));

        // Plain Enter on a tab-indented line just copies the indent.
        let mut pl = Buffer::new(3);
        pl.set_text("\tfoo();");
        pl.set_cursor_clamped(0, 7);
        pl.insert_newline();
        assert_eq!(pl.rope.to_string(), "\tfoo();\n\t");
        assert_eq!((pl.cursor_line, pl.cursor_col), (1, 1));
    }

    #[test]
    fn ed11_overtype_closing_at_all_carets() {
        let mut buf = Buffer::new(1);
        buf.set_text("f(a) g(b)");
        buf.set_cursor_clamped(0, 3);
        buf.add_cursor_at_line_byte(0, 8);
        assert_eq!(buf.cursor_count(), 2);
        buf.insert_typing_str(")");
        // Text untouched: both carets hopped over the existing ')'.
        assert_eq!(buf.rope.to_string(), "f(a) g(b)");
        assert_eq!(caret_points(&buf), vec![4, 9]);

        // Quotes hop the same way.
        let mut q = Buffer::new(2);
        q.set_text("\"a\" \"b\"");
        q.set_cursor_clamped(0, 2);
        q.add_cursor_at_line_byte(0, 6);
        q.insert_typing_str("\"");
        assert_eq!(q.rope.to_string(), "\"a\" \"b\"");
        assert_eq!(caret_points(&q), vec![3, 7]);
    }

    #[test]
    fn ed11_overtype_mixed_hop_and_plain_insert_is_undoable() {
        let mut buf = Buffer::new(1);
        buf.set_text("z(y) w");
        buf.set_cursor_clamped(0, 3); // before ')' -> hop
        buf.add_cursor_at_line_byte(0, 6); // end of text -> plain insert
        buf.insert_typing_str(")");
        assert_eq!(buf.rope.to_string(), "z(y) w)");
        assert_eq!(caret_points(&buf), vec![4, 7]);
        // The inserted character is a normal undoable edit; the hop is not.
        assert!(buf.undo());
        assert_eq!(buf.rope.to_string(), "z(y) w");
    }

    // ---------- ed-12: external file change detection ----------

    fn ed12_tmp(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("pyro_ed12_{}_{}", std::process::id(), tag))
    }

    #[test]
    fn ed12_classify_external_change_matrix() {
        use std::time::Duration;
        let base = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let a = DiskStamp { mtime: base, len: 10 };
        let newer = DiskStamp { mtime: base + Duration::from_secs(1), len: 10 };
        let bigger = DiskStamp { mtime: base, len: 11 };
        assert_eq!(classify_external_change(Some(a), Some(a)), ExternalChange::None);
        assert_eq!(classify_external_change(Some(a), Some(newer)), ExternalChange::Changed);
        assert_eq!(classify_external_change(Some(a), Some(bigger)), ExternalChange::Changed);
        assert_eq!(classify_external_change(Some(a), None), ExternalChange::Gone);
        // Never-synced buffers (untitled / session-restored dirty) observe nothing.
        assert_eq!(classify_external_change(None, Some(a)), ExternalChange::None);
        assert_eq!(classify_external_change(None, None), ExternalChange::None);
    }

    #[test]
    fn ed12_reload_choice_matrix() {
        use std::time::Duration;
        let base = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let saved = DiskStamp { mtime: base, len: 1 };
        let now = DiskStamp { mtime: base + Duration::from_secs(5), len: 2 };
        // Unmodified buffers: auto-reload on change, never a prompt; a deleted
        // file has nothing to load, so the clean buffer simply stays.
        assert_eq!(reload_choice(false, ExternalChange::Changed, None, Some(now)), ReloadChoice::AutoReload);
        assert_eq!(reload_choice(false, ExternalChange::Gone, None, None), ReloadChoice::Ignore);
        // Dirty buffers are only ever prompted: changed or gone.
        assert_eq!(reload_choice(true, ExternalChange::Changed, None, Some(now)), ReloadChoice::Prompt);
        assert_eq!(reload_choice(true, ExternalChange::Gone, None, None), ReloadChoice::Prompt);
        assert_eq!(reload_choice(true, ExternalChange::None, None, Some(now)), ReloadChoice::Ignore);
        assert_eq!(reload_choice(false, ExternalChange::None, None, None), ReloadChoice::Ignore);
        // "Keep my version" pins exactly the disk state it refused: a NEW
        // external edit (different stamp) may prompt again.
        assert_eq!(reload_choice(true, ExternalChange::Changed, Some(now), Some(now)), ReloadChoice::Ignore);
        assert_eq!(reload_choice(true, ExternalChange::Changed, Some(saved), Some(now)), ReloadChoice::Prompt);
        // Declining a GONE file pins the DELETED sentinel: stays quiet while
        // still gone, prompts again once the file is back with new content.
        assert_eq!(
            reload_choice(true, ExternalChange::Gone, Some(DiskStamp::DELETED), None),
            ReloadChoice::Ignore
        );
        assert_eq!(reload_choice(true, ExternalChange::Changed, Some(DiskStamp::DELETED), Some(now)), ReloadChoice::Prompt);
        // An old refusal never silences a different current state.
        assert_eq!(reload_choice(true, ExternalChange::Gone, Some(saved), None), ReloadChoice::Prompt);
    }

    #[test]
    fn ed12_reload_from_disk_reverts_to_external_edit_and_resyncs_stamp() {
        let p = ed12_tmp("reload");
        std::fs::write(&p, "mine v1\n").unwrap();
        let mut buf = Buffer::from_file(1, p.clone()).unwrap();
        assert_eq!(buf.external_change(), ExternalChange::None, "a fresh load is in sync");
        buf.cursor_line = 9; // pretend the caret was far down
        // Distinctly longer content: no dependence on mtime granularity.
        std::fs::write(&p, "an external tool rewrote this file with a much longer body\nsecond line\n").unwrap();
        assert_eq!(buf.external_change(), ExternalChange::Changed);
        assert_eq!(buf.reload_choice(), ReloadChoice::AutoReload);
        buf.reload_from_disk().unwrap();
        assert_eq!(buf.rope.to_string(), "an external tool rewrote this file with a much longer body\nsecond line\n");
        assert!(!buf.dirty, "a reload is a sync point, not an edit");
        assert_eq!((buf.cursor_line, buf.cursor_col), (2, 0), "caret clamped onto the phantom last row (ed-01 semantics)");
        assert_eq!(buf.external_change(), ExternalChange::None, "the reload itself never re-prompts");
        std::fs::remove_file(&p).ok();
    }

    #[test]
    fn ed12_save_re_stamps_so_our_own_write_is_never_an_external_change() {
        let p = ed12_tmp("save-stamp");
        std::fs::write(&p, "one\n").unwrap();
        let mut buf = Buffer::from_file(1, p.clone()).unwrap();
        buf.set_text("a much longer replacement body than before it was\n");
        assert!(buf.dirty);
        buf.save().unwrap();
        assert_eq!(buf.external_change(), ExternalChange::None);
        assert_eq!(buf.reload_choice(), ReloadChoice::Ignore);
        std::fs::remove_file(&p).ok();
    }

    #[test]
    fn ed12_delete_decline_sentinel_survives_and_reappearing_file_prompts() {
        let p = ed12_tmp("gone");
        std::fs::write(&p, "content\n").unwrap();
        let mut buf = Buffer::from_file(1, p.clone()).unwrap();
        buf.set_text("dirty local work that is longer\n");
        std::fs::remove_file(&p).unwrap();
        assert_eq!(buf.external_change(), ExternalChange::Gone);
        assert_eq!(buf.reload_choice(), ReloadChoice::Prompt, "first prompt about the deletion");
        // Decline: pinned to "still gone"; prompts stop while nothing changes.
        buf.reload_declined_stamp = Some(DiskStamp::DELETED);
        assert_eq!(buf.reload_choice(), ReloadChoice::Ignore);
        // The file comes back: the refusal no longer covers reality.
        std::fs::write(&p, "brand new content from elsewhere\n").unwrap();
        assert_eq!(buf.reload_choice(), ReloadChoice::Prompt);
        std::fs::remove_file(&p).ok();
    }

    #[test]
    fn ed12_unsynced_dirty_buffer_stays_out_of_detective_work() {
        // Session-restored dirty content has no observed sync point: it must
        // never auto-reload or prompt until the user saves it once.
        let p = ed12_tmp("unsynced");
        std::fs::write(&p, "disk says one thing\n").unwrap();
        let mut buf = Buffer::new(1);
        buf.path = Some(p.clone());
        buf.set_text("unsaved content carried across a restart and longer\n");
        assert_eq!(buf.reload_choice(), ReloadChoice::Ignore);
        std::fs::remove_file(&p).ok();
    }

    // ------------------------------------------------------------------
    // h-03: seeded random op-sequence property tests over Buffer editing.
    // A small independent shadow model (plain Vec<char> + flat caret and
    // anchor indices) mirrors the single-caret edit semantics documented
    // on the Buffer methods themselves: insert at caret (replacing any
    // selection), delete-forward / backspace with \r\n paired as one
    // unit, and left/right caret moves that collapse or extend a
    // selection at logical line ends (terminator-excluded columns).
    // After every op the rope text, flat caret, and anchor must agree
    // with the model, caret/selection invariants must hold, and a full
    // undo walk must land back on the initial (empty) buffer with a
    // full redo walk restoring the final text exactly — twice, so undo
    // and redo stacks are proven symmetric across typed groupings.
    // ------------------------------------------------------------------

    /// ed-12 regression (found by the h-03 property test): shift+right at
    /// end of text parks a degenerate anchor (== caret) on the last rope
    /// index; backspace deleted that char but kept the stale anchor, so
    /// selected_range() reported past the rope end and the next insert
    /// sliced out of range. The anchor must collapse onto the caret.
    #[test]
    fn test_degenerate_anchor_at_eot_cannot_dangle_past_backspace() {
        let mut buf = Buffer::new(1);
        buf.set_text("abc");
        buf.set_cursor_clamped(0, 3);
        buf.move_right(true); // anchor == caret == 3 (no selection)
        assert_eq!(buf.selected_range(), None);
        buf.backspace();
        assert_eq!(buf.rope.to_string(), "ab");
        assert_eq!(buf.selected_range(), None, "stale anchor reported as selection");
        buf.insert_str("x"); // used to slice the rope past its end
        assert_eq!(buf.rope.to_string(), "abx");

        // same dance through the empty-pair backspace path
        let mut buf = Buffer::new(2);
        buf.set_text("()");
        buf.set_cursor_clamped(0, 1);
        buf.move_right(true); // caret 2, anchor 1
        buf.move_left(true); // caret back to 1: degenerate anchor == caret
        assert_eq!(buf.selected_range(), None);
        buf.backspace(); // deletes the whole "()" pair
        assert_eq!(buf.rope.to_string(), "");
        assert_eq!(buf.selected_range(), None, "stale pair-path anchor");
        buf.insert_str("x");
        assert_eq!(buf.rope.to_string(), "x");
    }

    /// xorshift64* — tiny deterministic PRNG; no dev-dependency needed.
    struct Rng(u64);

    impl Rng {
        fn next_u64(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn below(&mut self, n: u64) -> usize {
            (self.next_u64() % n) as usize
        }
    }

    /// ASCII + CJK + emoji + line-ending atoms. Deliberately excludes
    /// `()[]{}` and quotes, which backspace deletes as empty pairs.
    const PROP_ALPHABET: [char; 41] = [
        'a', 'b', 'c', 'X', 'Y', 'z', '9', '0', ' ', ' ', ',', '.', ':', '-', '_', '#', '*', '/',
        '?', ';', '한', '글', '文', '字', '日', '本', '語', '中', '国', '首', '尔', '\u{3000}',
        '🦀', '🐛', '🌍', '✅', '🧪', '│', '─', '→', 'Ω',
    ];

    fn prop_random_insert(rng: &mut Rng) -> String {
        let roll = rng.below(100);
        if roll < 55 {
            PROP_ALPHABET[rng.below(PROP_ALPHABET.len() as u64)].to_string()
        } else if roll < 75 {
            let n = 2 + rng.below(4);
            (0..n)
                .map(|_| PROP_ALPHABET[rng.below(PROP_ALPHABET.len() as u64)])
                .collect()
        } else if roll < 84 {
            "\n".to_string()
        } else if roll < 93 {
            "\r\n".to_string()
        } else {
            "\t".to_string()
        }
    }

    #[derive(Debug)]
    struct ShadowBuffer {
        text: Vec<char>,
        caret: usize,
        anchor: Option<usize>,
    }

    impl ShadowBuffer {
        fn new() -> Self {
            Self { text: Vec::new(), caret: 0, anchor: None }
        }
        fn text_string(&self) -> String {
            self.text.iter().collect()
        }
        fn sel(&self) -> Option<(usize, usize)> {
            self.anchor
                .filter(|a| *a != self.caret)
                .map(|a| (a.min(self.caret), a.max(self.caret)))
        }
        fn delete_selection(&mut self) {
            if let Some((s, e)) = self.sel() {
                self.text.drain(s..e);
                self.caret = s;
            }
            self.anchor = None;
        }
        /// Start index of every line, same rule as the rope: line k+1
        /// starts right after the kth `\n` (a trailing terminator opens
        /// a final empty line).
        fn line_starts(&self) -> Vec<usize> {
            let mut v = vec![0usize];
            for (i, c) in self.text.iter().enumerate() {
                if *c == '\n' {
                    v.push(i + 1);
                }
            }
            v
        }
        /// Line length excluding the `\n` or `\r\n` terminator, like
        /// Buffer::line_len_chars.
        fn line_len(&self, starts: &[usize], li: usize) -> usize {
            let start = starts[li];
            let has_term = li + 1 < starts.len();
            let mut end = if has_term { starts[li + 1] - 1 } else { self.text.len() };
            if has_term && end > start && self.text[end - 1] == '\r' {
                end -= 1;
            }
            end - start
        }
        fn caret_line(&self) -> usize {
            self.text[..self.caret].iter().filter(|c| **c == '\n').count()
        }
        fn insert(&mut self, s: &str) {
            self.delete_selection();
            for (k, c) in s.chars().enumerate() {
                self.text.insert(self.caret + k, c);
            }
            self.caret += s.chars().count();
        }
        fn delete_forward(&mut self) {
            if self.sel().is_some() {
                self.delete_selection();
                return;
            }
            let n = self.text.len();
            if self.caret >= n {
                return;
            }
            let two =
                self.text[self.caret] == '\r' && self.caret + 1 < n && self.text[self.caret + 1] == '\n';
            self.text.drain(self.caret..self.caret + if two { 2 } else { 1 });
        }
        fn backspace(&mut self) {
            if self.sel().is_some() {
                self.delete_selection();
                return;
            }
            if self.caret == 0 {
                return;
            }
            let two = self.caret >= 2
                && self.text[self.caret - 1] == '\n'
                && self.text[self.caret - 2] == '\r';
            let d = if two { 2 } else { 1 };
            self.text.drain(self.caret - d..self.caret);
            self.caret -= d;
            // mirrors Buffer::backspace (ed-12): a degenerate anchor
            // parked on the deleted char collapses onto the caret
            self.anchor = self.anchor.map(|_| self.caret);
        }
        fn move_left(&mut self, extend: bool) {
            if !extend {
                if let Some((s, _)) = self.sel() {
                    self.caret = s;
                    self.anchor = None;
                    return;
                }
                // Buffer::prepare_move(false) always drops the anchor
                self.anchor = None;
            } else if self.anchor.is_none() {
                self.anchor = Some(self.caret);
            }
            let starts = self.line_starts();
            let line = self.caret_line();
            if self.caret > starts[line] {
                self.caret -= 1;
            } else if line > 0 {
                self.caret = starts[line - 1] + self.line_len(&starts, line - 1);
            }
        }
        fn move_right(&mut self, extend: bool) {
            if !extend {
                if let Some((_, e)) = self.sel() {
                    self.caret = e;
                    self.anchor = None;
                    return;
                }
                // Buffer::prepare_move(false) always drops the anchor
                self.anchor = None;
            } else if self.anchor.is_none() {
                self.anchor = Some(self.caret);
            }
            let starts = self.line_starts();
            let nlines = starts.len();
            let line = self.caret_line();
            let len = self.line_len(&starts, line);
            if self.caret - starts[line] < len {
                self.caret += 1;
            } else if line + 1 < nlines {
                if self.caret < self.text.len() && self.text[self.caret] == '\r' {
                    self.caret += 2;
                } else if self.caret < self.text.len() && self.text[self.caret] == '\n' {
                    self.caret += 1;
                }
            }
        }
        /// Re-anchor the model to the buffer after an undo/redo step,
        /// which the shadow model cannot predict (grouped entries).
        fn resync_from(&mut self, buf: &Buffer) {
            self.text = buf.rope.to_string().chars().collect();
            self.caret = buf.cursor_char_idx();
            self.anchor = buf.selection_anchor;
        }
    }

    fn prop_check_invariants(buf: &Buffer, seed: u64, where_: &str) {
        assert!(buf.cursor_line < buf.line_count(), "seed {seed} {where_}: cursor_line out of range");
        assert!(
            buf.cursor_col <= buf.line_len_chars(buf.cursor_line),
            "seed {seed} {where_}: cursor_col {} past line length on line {}",
            buf.cursor_col,
            buf.cursor_line
        );
        assert!(
            buf.cursor_char_idx() <= buf.rope.len_chars(),
            "seed {seed} {where_}: caret index past rope end"
        );
        if let Some((s, e)) = buf.selected_range() {
            assert!(s < e, "seed {seed} {where_}: empty selection reported as active");
            assert!(e <= buf.rope.len_chars(), "seed {seed} {where_}: selection past rope end");
        }
    }

    fn prop_drain(buf: &mut Buffer, seed: u64, forward: bool) -> usize {
        let mut n = 0usize;
        loop {
            let moved = if forward { buf.redo() } else { buf.undo() };
            if !moved {
                return n;
            }
            n += 1;
            assert!(n < 20_000, "seed {seed}: undo/redo drain did not terminate");
            prop_check_invariants(buf, seed, if forward { "redo-drain" } else { "undo-drain" });
        }
    }

    #[test]
    fn test_property_random_edit_undo_redo_sequences_maintain_invariants() {
        for seed in 0..256u64 {
            let mut rng = Rng(seed.wrapping_add(0x9E37_79B9_7F4A_7C15) | 1);
            let mut buf = Buffer::new(1);
            let mut model = ShadowBuffer::new();
            let mut log: Vec<String> = Vec::new();
            for step in 0..140u32 {
                let roll = rng.below(100);
                let resync = if roll < 34 {
                    let s = prop_random_insert(&mut rng);
                    log.push(format!("ins {s:?}"));
                    model.insert(&s);
                    buf.insert_str(&s);
                    false
                } else if roll < 46 {
                    log.push("del".into());
                    model.delete_forward();
                    buf.delete_forward();
                    false
                } else if roll < 58 {
                    log.push("bs".into());
                    model.backspace();
                    buf.backspace();
                    false
                } else if roll < 66 {
                    log.push("l".into());
                    model.move_left(false);
                    buf.move_left(false);
                    false
                } else if roll < 72 {
                    log.push("L".into());
                    model.move_left(true);
                    buf.move_left(true);
                    false
                } else if roll < 80 {
                    log.push("r".into());
                    model.move_right(false);
                    buf.move_right(false);
                    false
                } else if roll < 86 {
                    log.push("R".into());
                    model.move_right(true);
                    buf.move_right(true);
                    false
                } else if roll < 93 {
                    log.push("u".into());
                    buf.undo()
                } else {
                    log.push("D".into()); // redo (undo/redo are no-ops without effect on the text model until applied)
                    buf.redo()
                };
                if resync {
                    model.resync_from(&buf);
                }
                if let Some(last) = log.last_mut() {
                    if (last == "u" || last == "D") && !resync {
                        last.push('0'); // stack was empty: no-op
                    } else if resync {
                        last.push('*');
                    }
                } else {
                    let where_ = format!("step {step}");
                    assert_eq!(buf.rope.to_string(), model.text_string(), "seed {seed} {where_}: text");
                    assert_eq!(buf.cursor_char_idx(), model.caret, "seed {seed} {where_}: caret");
                    assert_eq!(buf.selection_anchor, model.anchor, "seed {seed} {where_}: anchor");
                }
                prop_check_invariants(&buf, seed, "step");
            }

            // Full undo must return to the pristine initial buffer (all
            // content came from undoable edits), full redo must restore
            // the exact end-of-walk text — and the whole cycle must be
            // repeatable, proving both stacks symmetric under grouping.
            // The checkpoint is taken after draining any pending redo,
            // because the full-redo endpoint is "every stack entry
            // applied" — a redo stack left mid-walk must be part of that
            // reference state, not replayed on top of it.
            prop_drain(&mut buf, seed, true);
            let final_text = buf.rope.to_string();
            prop_drain(&mut buf, seed, false);
            assert_eq!(buf.rope.to_string(), "", "seed {seed}: full undo did not reach initial state\nops: {}", log.join(" "));
            assert_eq!(buf.cursor_char_idx(), 0, "seed {seed}: caret not home after full undo");
            prop_drain(&mut buf, seed, true);
            assert_eq!(buf.rope.to_string(), final_text, "seed {seed}: full redo lost text\nops: {}", log.join(" "));
            prop_drain(&mut buf, seed, false);
            assert_eq!(buf.rope.to_string(), "", "seed {seed}: second full undo did not reach initial state\nops: {}", log.join(" "));
            prop_drain(&mut buf, seed, true);
            assert_eq!(buf.rope.to_string(), final_text, "seed {seed}: second full redo lost text\nops: {}", log.join(" "));
        }
    }
}

#[cfg(test)]
mod h05_panic_audit_tests {
    use super::*;

    #[test]
    fn move_lines_vertical_guarded_on_empty_buffer() {
        // h-05 panic audit: move_lines_vertical's `lines.last().unwrap()` sits
        // behind an is_empty early-return; an empty buffer with stray extra
        // cursors must be a no-op, never a panic.
        let mut b = Buffer::new(1);
        b.extra_cursors.push((0, None));
        b.move_lines_vertical(true);
        b.move_lines_vertical(false);
        assert_eq!(b.rope.len_chars(), 0);
    }
}
