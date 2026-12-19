use crate::config::{ProjectConfig, SessionState, SessionTab};
use crate::editor::autocomplete;
use crate::editor::buffer::{Buffer, ReloadChoice};
use crate::editor::filetree;
use crate::editor::treeops;
use crate::term_group::Group;
use crate::terminal::TerminalSession;
use ropey::Rope;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

/// Discriminates editor document tabs from terminal emulator tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabKind {
    Editor(usize),
    Terminal(usize),
}

/// Represents a tab in the workspace.
#[derive(Clone, Copy, Debug)]
pub struct Tab {
    pub kind: TabKind,
    pub is_preview: bool,
}

impl Tab {
    pub fn editor(id: usize, is_preview: bool) -> Self {
        Self {
            kind: TabKind::Editor(id),
            is_preview,
        }
    }

    pub fn terminal(id: usize) -> Self {
        Self {
            kind: TabKind::Terminal(id),
            is_preview: false,
        }
    }

    #[inline]
    pub fn buffer_id(&self) -> Option<usize> {
        match self.kind {
            TabKind::Editor(id) => Some(id),
            TabKind::Terminal(_) => None,
        }
    }

    #[inline]
    pub fn terminal_id(&self) -> Option<usize> {
        match self.kind {
            TabKind::Terminal(id) => Some(id),
            TabKind::Editor(_) => None,
        }
    }
}

/// ed-12: Outcome of one [`Workspace::check_external_changes`] pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExternalSweep {
    /// Clean buffers that were silently reloaded from disk.
    pub reloaded: usize,
    /// Active dirty buffer whose file changed: the caller must prompt.
    pub prompt_buffer: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct SidebarItem {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub depth: usize,
    pub expanded: bool,
}

/// ed-14: In-memory most-recently-opened file list (MRU, most-recent first).
/// Powers Ctrl+P recency ranking; ed-18 persists it through the session file
/// (rebuild via [`RecentFiles::from_saved`], which prunes missing entries).
#[derive(Debug, Default, Clone)]
pub struct RecentFiles {
    paths: Vec<PathBuf>,
}

/// ed-14: Entries kept for ranking; old ones get no bonus via
/// `recency_bonus` rather than being forgotten (a file opened 9th ago is
/// still recent, it just no longer outranks stronger fuzzy matches).
pub const RECENT_FILES_CAP: usize = 32;

/// ed-14: Separator-insensitive comparison key for paths.
pub fn path_key(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

impl RecentFiles {
    /// Mark `path` as most-recent. Re-touching moves it back to the front;
    /// the list never exceeds [`RECENT_FILES_CAP`] entries.
    pub fn touch(&mut self, path: &Path) {
        let key = path_key(path);
        self.paths.retain(|p| path_key(p) != key);
        self.paths.insert(0, path.to_path_buf());
        self.paths.truncate(RECENT_FILES_CAP);
    }

    /// Position of `path` in the list (0 = most recent).
    pub fn rank(&self, path: &Path) -> Option<usize> {
        let key = path_key(path);
        self.paths.iter().position(|p| path_key(p) == key)
    }

    /// MRU order, separator-normalized (for palette ranking).
    pub fn snapshot(&self) -> Vec<String> {
        self.paths.iter().map(|p| path_key(p)).collect()
    }

    /// ed-18: rebuild the MRU from a saved session list. Front stays most
    /// recent; separator-style duplicates collapse, empty entries are skipped,
    /// entries `exists` rejects (deleted while the editor was closed) are
    /// pruned, and the list is capped at [`RECENT_FILES_CAP`].
    pub fn from_saved(paths: &[String], mut exists: impl FnMut(&Path) -> bool) -> Self {
        let mut rf = RecentFiles::default();
        for raw in paths {
            if raw.is_empty() || rf.rank(Path::new(raw)).is_some() {
                continue;
            }
            let p = PathBuf::from(raw);
            if !exists(&p) {
                continue;
            }
            rf.paths.push(p);
            if rf.paths.len() >= RECENT_FILES_CAP {
                break;
            }
        }
        rf
    }

    /// ed-16b1: a rename on disk moves every remembered path at/under `old`
    /// to the new location, in place (MRU order untouched).
    pub fn remap(&mut self, old: &Path, new: &Path) {
        for p in &mut self.paths {
            if let Some(np) = treeops::remap_path(old, new, p) {
                *p = np;
            }
        }
    }

    /// ed-16b1: forget entries at/under `dir` once it is deleted.
    pub fn remove_under(&mut self, dir: &Path) {
        self.paths.retain(|p| !treeops::is_under(dir, p));
    }

    pub fn len(&self) -> usize {
        self.paths.len()
    }

    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }
}

/// Manages open buffers, tabs, and the project/workspace folders & exclude rules.
pub struct Workspace {
    pub project_root: Option<PathBuf>,
    pub project: ProjectConfig,
    pub project_file: Option<PathBuf>,
    pub expanded_dirs: HashSet<PathBuf>,
    pub sidebar_items: Vec<SidebarItem>,
    pub buffers: Vec<Buffer>,
    pub terminals: Vec<TerminalSession>,
    pub tabs: Vec<Tab>,
    pub active_tab: usize,
    pub closed_tabs: Vec<PathBuf>,
    /// ed-14: files opened most recently (front = newest), feeds Ctrl+P ranking.
    pub recent_files: RecentFiles,
    /// term-02b2: split-pane groups keyed by the terminal tab's own session id
    /// (the id its `TabKind::Terminal` points at, forever: input, resize and
    /// close callbacks stay registered under it even when the tab's original
    /// session pane closes and focus lands on a split pane).
    pub term_groups: BTreeMap<usize, TermGroupState>,
    /// term-02b2: `close_tab_at` parks the pane ids of a dying group here so
    /// every close path (Ctrl-W, close-others, modal close...) can kill each
    /// pane's PTY via `drain_closed_group_panes` + `emit_term_pane_close`.
    pub closed_term_groups: Vec<(usize, Vec<usize>)>,
    next_buffer_id: usize,
    next_terminal_id: usize,
}

/// term-02b2: one split-pane group owned by a terminal tab. The tab's own
/// TerminalSession joins as pane 0; further panes are extra TerminalSessions
/// in `Workspace.terminals` without their own tabs (the tab is their only
/// handle, and closing the tab closes every pane).
#[derive(Clone, Debug)]
pub struct TermGroupState {
    pub group: Group,
    /// Layout pane id -> TerminalSession id.
    pub panes: BTreeMap<u32, usize>,
}

/// What a routed key did to a split-pane group (term-02b2). The caller in
/// main.rs performs the real side effects: ask the tab's plugin to launch a
/// shell into an opened pane, and emit the pane close (killing its PTY).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TermGroupOutcome {
    /// Layout did not change (or only focus moved): repaint.
    Nothing,
    /// A pane session was created at `cols x rows` and is now focused.
    /// `resized` lists SURVIVING panes `(session, cols, rows)` whose cells
    /// shrank: the caller emits one term resize per entry.
    Opened {
        pane_sess: usize,
        cols: usize,
        rows: usize,
        resized: Vec<(usize, usize, usize)>,
    },
    /// The pane session was destroyed. `tab_closed = true` means the last
    /// pane closed: the tab is already gone, the caller just emits closes.
    /// `resized` lists survivors `(session, cols, rows)` that reclaimed the
    /// closed pane's cells.
    Closed {
        pane_sess: usize,
        tab_closed: bool,
        resized: Vec<(usize, usize, usize)>,
    },
}

impl Workspace {
    pub fn new(project_root: Option<PathBuf>) -> Self {
        let mut project = ProjectConfig::default();
        let mut expanded_dirs = HashSet::new();
        if let Some(ref root) = project_root {
            if root.is_dir() {
                project.folders.push(root.clone());
                expanded_dirs.insert(root.clone());
            }
        }
        let mut ws = Self {
            project_root,
            project,
            project_file: None,
            expanded_dirs,
            sidebar_items: Vec::new(),
            buffers: Vec::new(),
            terminals: Vec::new(),
            tabs: Vec::new(),
            active_tab: 0,
            closed_tabs: Vec::new(),
            recent_files: RecentFiles::default(),
            term_groups: BTreeMap::new(),
            closed_term_groups: Vec::new(),
            next_buffer_id: 1,
            next_terminal_id: 1,
        };
        ws.new_tab();
        ws.refresh_sidebar();
        ws
    }

    pub fn add_folder(&mut self, dir: PathBuf) {
        if !dir.is_dir() {
            return;
        }
        if !self.project.folders.contains(&dir) {
            self.project.folders.push(dir.clone());
        }
        if self.project_root.is_none() {
            self.project_root = Some(dir.clone());
        }
        self.expanded_dirs.insert(dir);
        self.refresh_sidebar();
    }

    pub fn remove_folder(&mut self, dir: &Path) {
        self.project.folders.retain(|f| f != dir);
        self.expanded_dirs.remove(dir);
        self.project_root = self.project.folders.first().cloned();
        self.refresh_sidebar();
    }

    pub fn set_project(&mut self, proj: ProjectConfig, proj_file: Option<PathBuf>) {
        self.project_root = proj.folders.first().cloned();
        self.expanded_dirs.clear();
        for f in &proj.folders {
            self.expanded_dirs.insert(f.clone());
        }
        self.project = proj;
        self.project_file = proj_file;
        self.refresh_sidebar();
    }

    pub fn toggle_sidebar_dir(&mut self, path: &Path) {
        if self.expanded_dirs.contains(path) {
            self.expanded_dirs.remove(path);
        } else {
            self.expanded_dirs.insert(path.to_path_buf());
        }
        self.refresh_sidebar();
    }

    /// ed-16a1: expand collapsed ancestors so `path` becomes a VISIBLE
    /// sidebar row and return that row's index — the selection/scroll
    /// target the sidebar UI (ed-16a2) highlights. `None` without touching
    /// anything when the path is not under any project folder; `None` with
    /// the expansions applied when an exclude rule or the tree depth cap
    /// keeps the path out of the visible rows. Re-revealing a visible path
    /// is cheap and never rebuilds the tree.
    pub fn reveal_file(&mut self, path: &Path) -> Option<usize> {
        let dirs = filetree::reveal_dirs(&self.project.folders, path);
        if dirs.is_empty() {
            return None;
        }
        if filetree::expand_into(&mut self.expanded_dirs, &dirs) {
            self.refresh_sidebar();
        }
        self.sidebar_items.iter().position(|it| it.path == path)
    }

    // ---- ed-16b1: file-tree operations (new / rename / delete) ----

    /// Folder a new file/folder created from sidebar row `selected` lands
    /// in: a selected folder takes it directly, a selected file goes
    /// beside it, and no selection at all means the first project folder.
    /// A stale row (its folder vanished from disk) also falls back to the
    /// root rather than writing into nothing. `None` = no project folder.
    pub fn tree_target_dir(&self, selected: Option<&Path>) -> Option<PathBuf> {
        let root = self.project.folders.first().cloned();
        let Some(sel) = selected else { return root };
        let dir = if sel.is_dir() {
            sel.to_path_buf()
        } else {
            sel.parent()?.to_path_buf()
        };
        if self
            .project
            .folders
            .iter()
            .any(|r| treeops::is_under(r, &dir))
        {
            Some(dir)
        } else {
            root
        }
    }

    /// Create an empty file or folder in the tree and expand its parent so
    /// the new row is actually visible. Errors (with a user-readable
    /// reason) without touching disk when the name is unusable or taken.
    pub fn create_tree_entry(
        &mut self,
        dir: &Path,
        name: &str,
        as_dir: bool,
    ) -> Result<PathBuf, String> {
        let created = if as_dir {
            treeops::create_dir(dir, name)?
        } else {
            treeops::create_file(dir, name)?
        };
        self.expanded_dirs.insert(dir.to_path_buf());
        self.refresh_sidebar();
        Ok(created)
    }

    /// Rename a tree entry and carry the workspace across: buffer paths
    /// (including every file inside a renamed folder), expansion state,
    /// the recent list, and reopen-closed history all follow the new path.
    pub fn rename_tree_entry(&mut self, path: &Path, new_name: &str) -> Result<PathBuf, String> {
        let target = treeops::rename(path, new_name)?;
        if target == path {
            return Ok(target); // same name: nothing moved
        }
        for buf in &mut self.buffers {
            if let Some(old) = buf.path.clone() {
                if let Some(np) = treeops::remap_path(path, &target, &old) {
                    buf.path = Some(np);
                }
            }
        }
        let expanded: Vec<PathBuf> = std::mem::take(&mut self.expanded_dirs)
            .into_iter()
            .map(|d| treeops::remap_path(path, &target, &d).unwrap_or(d))
            .collect();
        self.expanded_dirs = expanded.into_iter().collect();
        self.recent_files.remap(path, &target);
        for p in &mut self.closed_tabs {
            if let Some(np) = treeops::remap_path(path, &target, p) {
                *p = np;
            }
        }
        self.refresh_sidebar();
        Ok(target)
    }

    /// Delete a planned entry — the caller MUST have shown the confirm
    /// prompt first. A clean buffer over a deleted file closes; a dirty one
    /// stays open with its disk link cleared, so saving recreates the file
    /// instead of losing the work (and the ed-12 sweep never nags about it).
    pub fn delete_tree_entry(&mut self, plan: &treeops::DeletePlan) -> Result<(), String> {
        treeops::apply_delete(plan)?;
        let target = plan.target.as_path();
        let under = |p: Option<&PathBuf>| p.is_some_and(|p| treeops::is_under(target, p));
        let to_close: Vec<usize> = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, t)| {
                t.buffer_id().is_some_and(|bid| {
                    self.buffers
                        .iter()
                        .any(|b| b.id == bid && !b.dirty && under(b.path.as_ref()))
                })
            })
            .map(|(i, _)| i)
            .collect();
        for i in to_close.into_iter().rev() {
            self.close_tab_at(i);
        }
        for buf in &mut self.buffers {
            if under(buf.path.as_ref()) {
                buf.disk_stamp = None;
            }
        }
        self.expanded_dirs.retain(|d| !treeops::is_under(target, d));
        self.recent_files.remove_under(target);
        self.closed_tabs.retain(|p| !treeops::is_under(target, p));
        self.refresh_sidebar();
        Ok(())
    }

    pub fn refresh_sidebar(&mut self) {
        self.sidebar_items.clear();
        let folders = self.project.folders.clone();
        for root in folders {
            if !root.is_dir() {
                continue;
            }
            let name = root
                .file_name()
                .and_then(|s| s.to_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| root.to_string_lossy().into_owned());
            let expanded = self.expanded_dirs.contains(&root);
            self.sidebar_items.push(SidebarItem {
                name,
                path: root.clone(),
                is_dir: true,
                depth: 0,
                expanded,
            });
            if expanded {
                self.collect_dir(&root, 1);
            }
        }
    }

    fn collect_dir(&mut self, dir: &Path, depth: usize) {
        if depth > 6 {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        for entry in entries.flatten() {
            let p = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let is_dir = entry.file_type().map_or_else(|_| p.is_dir(), |ft| ft.is_dir());
            if is_dir {
                if !is_excluded(&name, &self.project.folder_exclude_patterns) {
                    dirs.push((name, p));
                }
            } else if !is_excluded(&name, &self.project.file_exclude_patterns) {
                files.push((name, p));
            }
        }
        dirs.sort_by(|a, b| cmp_str_ci(&a.0, &b.0));
        files.sort_by(|a, b| cmp_str_ci(&a.0, &b.0));

        for (name, p) in dirs {
            let expanded = self.expanded_dirs.contains(&p);
            self.sidebar_items.push(SidebarItem {
                name,
                path: p.clone(),
                is_dir: true,
                depth,
                expanded,
            });
            if expanded {
                self.collect_dir(&p, depth + 1);
            }
        }
        for (name, p) in files {
            self.sidebar_items.push(SidebarItem {
                name,
                path: p,
                is_dir: false,
                depth,
                expanded: false,
            });
        }
    }

    fn retain_open_backing_stores(&mut self) {
        self.buffers
            .retain(|b| self.tabs.iter().any(|t| t.buffer_id() == Some(b.id)));
        // term-02b2: split panes have no tab of their own; they stay alive as
        // long as their group's tab is open (groups die in close_tab_at).
        let pane_ids: Vec<usize> = self
            .term_groups
            .values()
            .flat_map(|st| st.panes.values().copied())
            .collect();
        self.terminals.retain(|term| {
            pane_ids.contains(&term.id)
                || self.tabs.iter().any(|t| t.terminal_id() == Some(term.id))
        });
    }

    fn close_preview_tabs(&mut self) {
        let mut i = 0;
        while i < self.tabs.len() {
            if self.tabs[i].is_preview {
                self.tabs.remove(i);
                if self.active_tab > i {
                    self.active_tab -= 1;
                } else if self.active_tab >= self.tabs.len() && !self.tabs.is_empty() {
                    self.active_tab = self.tabs.len() - 1;
                }
            } else {
                i += 1;
            }
        }
        self.retain_open_backing_stores();
    }

    /// Switches to `idx` and closes any transient preview tab when focus moves to a non-preview tab.
    pub fn switch_tab(&mut self, mut idx: usize) {
        if idx >= self.tabs.len() {
            return;
        }
        if !self.tabs[idx].is_preview {
            let mut i = 0;
            while i < self.tabs.len() {
                if self.tabs[i].is_preview {
                    self.tabs.remove(i);
                    if i < idx {
                        idx -= 1;
                    }
                } else {
                    i += 1;
                }
            }
            self.retain_open_backing_stores();
        }
        self.active_tab = idx;
    }

    pub fn new_tab(&mut self) -> usize {
        self.close_preview_tabs();
        let id = self.next_buffer_id;
        self.next_buffer_id += 1;
        self.buffers.push(Buffer::new(id));
        self.tabs.push(Tab::editor(id, false));
        self.active_tab = self.tabs.len() - 1;
        id
    }

    pub fn open_terminal_tab(&mut self, title: impl Into<String>, cols: usize, rows: usize) -> usize {
        self.close_preview_tabs();
        let id = self.next_terminal_id;
        self.next_terminal_id += 1;
        self.terminals.push(TerminalSession::new(id, title, cols, rows));
        self.tabs.push(Tab::terminal(id));
        self.active_tab = self.tabs.len() - 1;
        id
    }

    /// The session keyboard input goes to for a terminal tab: the group's
    /// focused pane when split, else the tab's own session (term-02b2).
    fn tab_focused_session(&self, tab_tid: usize) -> usize {
        self.term_groups
            .get(&tab_tid)
            .and_then(|st| st.group.focus().and_then(|p| st.panes.get(&p).copied()))
            .unwrap_or(tab_tid)
    }

    /// term-02b2: the id the active terminal TAB points at (its group key).
    /// Differs from `active_terminal().id` when the tab is split and focus
    /// sits on a pane other than the tab's own session.
    pub fn active_terminal_tab_id(&self) -> Option<usize> {
        self.tabs.get(self.active_tab)?.terminal_id()
    }

    pub fn active_terminal(&self) -> Option<&TerminalSession> {
        let tid = self.tabs.get(self.active_tab)?.terminal_id()?;
        let sid = self.tab_focused_session(tid);
        self.terminals.iter().find(|t| t.id == sid)
    }

    pub fn active_terminal_mut(&mut self) -> Option<&mut TerminalSession> {
        let tid = self.tabs.get(self.active_tab)?.terminal_id()?;
        let sid = self.tab_focused_session(tid);
        self.terminals.iter_mut().find(|t| t.id == sid)
    }

    pub fn terminal_by_id_mut(&mut self, id: usize) -> Option<&mut TerminalSession> {
        self.terminals.iter_mut().find(|t| t.id == id)
    }

    pub fn close_terminal_id(&mut self, id: usize) {
        if let Some(idx) = self.tabs.iter().position(|t| t.terminal_id() == Some(id)) {
            self.close_tab_at(idx);
        }
    }

    /// term-02b2: the active tab's split panes as `(session, x, y, w, h)`
    /// cell rects, empty when the tab is not split (the single-pane paint
    /// path). A group that collapsed back to one pane paints as a normal
    /// tab; the group stays for future splits.
    pub fn active_group_panes(&self) -> Vec<(&TerminalSession, u32, u32, u32, u32)> {
        let tid = match self.tabs.get(self.active_tab).and_then(|t| t.terminal_id()) {
            Some(t) => t,
            None => return Vec::new(),
        };
        let st = match self.term_groups.get(&tid) {
            Some(st) if st.panes.len() > 1 => st,
            _ => return Vec::new(),
        };
        st.group
            .rects()
            .into_iter()
            .filter_map(|(pid, x, y, w, h)| {
                let sid = *st.panes.get(&pid)?;
                self.terminals.iter().find(|t| t.id == sid).map(|t| (t, x, y, w, h))
            })
            .collect()
    }

    /// term-02b2: the tab's content area changed — re-tile the group and
    /// resize every pane session. Returns the `(session, cols, rows)` that
    /// actually changed (the caller emits one term resize per entry), or
    /// None when the active tab has no group (single-session path).
    pub fn resize_active_group(&mut self, cols: usize, rows: usize) -> Option<Vec<(usize, usize, usize)>> {
        let tid = self.tabs.get(self.active_tab)?.terminal_id()?;
        let resizes = self.term_groups.get_mut(&tid)?.group.resize(cols as u32, rows as u32);
        let st = self.term_groups.get(&tid)?;
        let mut changed = Vec::new();
        for (pid, w, h) in resizes {
            if let Some(sid) = st.panes.get(&pid).copied() {
                if let Some(idx) = self.terminals.iter().position(|t| t.id == sid) {
                    let (c, r) = (self.terminals[idx].cols, self.terminals[idx].rows);
                    if c != w as usize || r != h as usize {
                        self.terminals[idx].resize(w as usize, h as usize);
                        changed.push((sid, w as usize, h as usize));
                    }
                }
            }
        }
        Some(changed)
    }

    /// term-02b2: route a key through a terminal tab's split-pane commands
    /// BEFORE it reaches the shell. Returns None when the caller should send
    /// the key to the focused pane: either the key is not a group command, or
    /// this tab has no group yet and `split_supported` is false (the first
    /// split needs the tab's plugin `on_pane_open` to launch a PTY shell into
    /// the new pane). The caller passes `tab_tid` = the TAB's id, not the
    /// focused pane's session id (see `active_terminal_tab_id`).
    pub fn terminal_group_key(
        &mut self,
        tab_tid: usize,
        ctrl: bool,
        shift: bool,
        alt: bool,
        key_name: &str,
        text: Option<&str>,
        split_supported: bool,
    ) -> Option<TermGroupOutcome> {
        use crate::term_group::{route_key, Cmd, Effect};
        let cmd = route_key(ctrl, shift, alt, key_name, text);
        if !self.term_groups.contains_key(&tab_tid) {
            if !matches!(cmd, Cmd::SplitH | Cmd::SplitV) || !split_supported {
                return None;
            }
            // First split: the group starts from the tab's own session.
            let (cols, rows) = self
                .terminals
                .iter()
                .find(|t| t.id == tab_tid)
                .map(|t| (t.cols as u32, t.rows as u32))?;
            let mut st = TermGroupState {
                group: Group::new(cols, rows),
                panes: BTreeMap::new(),
            };
            st.panes.insert(0, tab_tid);
            self.term_groups.insert(tab_tid, st);
        }
        let effect = {
            let st = self.term_groups.get_mut(&tab_tid)?;
            let (cmd, e) = st.group.key(ctrl, shift, alt, key_name, text);
            // `Pane` = not a group chord: the focused pane's shell wants it.
            if matches!(cmd, Cmd::Pane) {
                return None;
            }
            e
        };
        match effect {
            Effect::Nothing | Effect::Refocus => Some(TermGroupOutcome::Nothing),
            Effect::Opened { id, resizes } => {
                let (w, h) = resizes
                    .iter()
                    .find(|(pid, _, _)| *pid == id)
                    .map(|(_, w, h)| (*w, *h))
                    .unwrap_or((80, 24));
                let sess_id = self.next_terminal_id;
                self.next_terminal_id += 1;
                self.terminals
                    .push(TerminalSession::new(sess_id, "pane", w as usize, h as usize));
                let st = self.term_groups.get_mut(&tab_tid)?;
                st.panes.insert(id, sess_id);
                let mut resized = Vec::new();
                for (pid, pw, ph) in resizes {
                    if pid == id {
                        continue;
                    }
                    if let Some(sid) = st.panes.get(&pid).copied() {
                        if let Some(term) = self.terminals.iter_mut().find(|t| t.id == sid) {
                            if term.cols != pw as usize || term.rows != ph as usize {
                                term.resize(pw as usize, ph as usize);
                                resized.push((sid, pw as usize, ph as usize));
                            }
                        }
                    }
                }
                Some(TermGroupOutcome::Opened {
                    pane_sess: sess_id,
                    cols: w as usize,
                    rows: h as usize,
                    resized,
                })
            }
            Effect::Closed { id, empty, resizes } => {
                let closed_sess = self.term_groups.get_mut(&tab_tid)?.panes.remove(&id)?;
                if empty {
                    // Last pane: the tab itself closes. `close_tab_at` removes
                    // the group and parks the surviving pane ids for the
                    // caller (emit_term_close_tab kills each PTY, then the
                    // tab's own close) exactly like a normal Ctrl-W here.
                    if let Some(idx) = self
                        .tabs
                        .iter()
                        .position(|t| t.terminal_id() == Some(tab_tid))
                    {
                        self.close_tab_at(idx);
                    }
                    return Some(TermGroupOutcome::Closed {
                        pane_sess: closed_sess,
                        tab_closed: true,
                        resized: Vec::new(),
                    });
                }
                self.terminals.retain(|t| t.id != closed_sess);
                // The tab's own id stays the group key even when pane 0 was
                // the session that closed: every plugin callback (input,
                // resize, close) stays registered under it, and the focused
                // session is resolved through the group on every access.
                // Survivors reclaim the closed pane's cells.
                let st = self.term_groups.get_mut(&tab_tid)?;
                let mut resized = Vec::new();
                for (pid, pw, ph) in resizes {
                    if let Some(sid) = st.panes.get(&pid).copied() {
                        if let Some(term) = self.terminals.iter_mut().find(|t| t.id == sid) {
                            if term.cols != pw as usize || term.rows != ph as usize {
                                term.resize(pw as usize, ph as usize);
                                resized.push((sid, pw as usize, ph as usize));
                            }
                        }
                    }
                }
                Some(TermGroupOutcome::Closed {
                    pane_sess: closed_sess,
                    tab_closed: false,
                    resized,
                })
            }
        }
    }

    pub fn open_file(&mut self, path: PathBuf) -> std::io::Result<usize> {
        if let Some(existing_idx) = self.tabs.iter().position(|t| {
            t.buffer_id().is_some_and(|bid| {
                self.buffers
                    .iter()
                    .find(|b| b.id == bid)
                    .and_then(|b| b.path.as_ref())
                    == Some(&path)
            })
        }) {
            self.tabs[existing_idx].is_preview = false;
            self.switch_tab(existing_idx);
            self.recent_files.touch(&path);
            return Ok(self.tabs[self.active_tab].buffer_id().unwrap_or(0));
        }
        self.close_preview_tabs();
        let id = self.next_buffer_id;
        self.next_buffer_id += 1;
        let buf = Buffer::from_file(id, path)?;
        if let Some(bp) = buf.path.as_ref() {
            self.recent_files.touch(bp);
        }
        self.buffers.push(buf);
        self.tabs.push(Tab::editor(id, false));
        self.active_tab = self.tabs.len() - 1;
        Ok(id)
    }

    pub fn preview_file(&mut self, path: PathBuf) -> std::io::Result<usize> {
        if let Some(existing_idx) = self.tabs.iter().position(|t| {
            t.buffer_id().is_some_and(|bid| {
                self.buffers
                    .iter()
                    .find(|b| b.id == bid)
                    .and_then(|b| b.path.as_ref())
                    == Some(&path)
            })
        }) {
            self.recent_files.touch(&path);
            self.switch_tab(existing_idx);
            return Ok(self.tabs[self.active_tab].buffer_id().unwrap_or(0));
        }
        if let Some(prev_idx) = self.tabs.iter().position(|t| t.is_preview && t.buffer_id().is_some()) {
            let old_buf_id = self.tabs[prev_idx].buffer_id().unwrap_or(0);
            let new_id = self.next_buffer_id;
            self.next_buffer_id += 1;
            let buf = Buffer::from_file(new_id, path)?;
            if let Some(bp) = buf.path.as_ref() {
                self.recent_files.touch(bp);
            }
            self.buffers.retain(|b| b.id != old_buf_id);
            self.buffers.push(buf);
            self.tabs[prev_idx].kind = TabKind::Editor(new_id);
            self.active_tab = prev_idx;
            return Ok(new_id);
        }
        let id = self.next_buffer_id;
        self.next_buffer_id += 1;
        let buf = Buffer::from_file(id, path)?;
        if let Some(bp) = buf.path.as_ref() {
            self.recent_files.touch(bp);
        }
        self.buffers.push(buf);
        self.tabs.push(Tab::editor(id, true));
        self.active_tab = self.tabs.len() - 1;
        Ok(id)
    }

    pub fn promote_active_preview(&mut self) {
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            tab.is_preview = false;
        }
    }

    pub fn to_session(&self, last_dir: &Path) -> SessionState {
        let mut tabs = Vec::with_capacity(self.tabs.len());
        let mut saved_active = 0usize;
        for (idx, tab) in self.tabs.iter().enumerate() {
            if tab.is_preview {
                continue;
            }
            if idx == self.active_tab {
                saved_active = tabs.len();
            }
            if let Some(bid) = tab.buffer_id() {
                if let Some(buf) = self.buffers.iter().find(|b| b.id == bid) {
                    let path = buf.path.as_ref().map(|p| p.to_string_lossy().into_owned());
                    let content = if buf.dirty || buf.path.is_none() {
                        Some(buf.rope.to_string())
                    } else {
                        None
                    };
                    tabs.push(SessionTab {
                        path,
                        dirty: buf.dirty,
                        cursor_line: buf.cursor_line,
                        cursor_col: buf.cursor_col,
                        content,
                    });
                }
            }
        }
        SessionState {
            active_tab: saved_active.min(tabs.len().saturating_sub(1)),
            last_dir: Some(last_dir.to_string_lossy().into_owned()),
            project_file: self.project_file.as_ref().map(|p| p.to_string_lossy().into_owned()),
            folders: self
                .project
                .folders
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect(),
            recent_files: self.recent_files.snapshot(),
            tabs,
        }
    }

    pub fn restore_session(&mut self, session: SessionState) {
        if !session.folders.is_empty() {
            self.project.folders.clear();
            self.expanded_dirs.clear();
            for f in &session.folders {
                let p = PathBuf::from(f);
                if p.is_dir() {
                    self.project.folders.push(p.clone());
                    self.expanded_dirs.insert(p);
                }
            }
            self.project_root = self.project.folders.first().cloned();
            self.refresh_sidebar();
        }
        if let Some(pf) = session.project_file {
            self.project_file = Some(PathBuf::from(pf));
        }
        // ed-18: rebuild the persisted recent-files MRU, pruning entries that
        // vanished from disk while the editor was closed.
        self.recent_files = RecentFiles::from_saved(&session.recent_files, |p| p.exists());
        if session.tabs.is_empty() {
            return;
        }
        self.buffers.clear();
        self.tabs.clear();
        for st in session.tabs {
            let id = self.next_buffer_id;
            self.next_buffer_id += 1;
            let path = st.path.map(PathBuf::from);
            let mut buf = if let Some(content) = st.content {
                let mut b = Buffer::new(id);
                b.path = path;
                b.rope = Rope::from_str(&content);
                b.mark_session_dirty(st.dirty);
                b.cursor_line = st.cursor_line;
                b.cursor_col = st.cursor_col;
                b
            } else if let Some(p) = &path {
                match Buffer::from_file(id, p.clone()) {
                    Ok(mut b) => {
                        b.cursor_line = st.cursor_line;
                        b.cursor_col = st.cursor_col;
                        b
                    }
                    Err(_) => continue,
                }
            } else {
                Buffer::new(id)
            };
            let max_line = buf.rope.len_lines().saturating_sub(1);
            buf.cursor_line = buf.cursor_line.min(max_line);
            self.buffers.push(buf);
            self.tabs.push(Tab::editor(id, false));
        }
        if self.tabs.is_empty() {
            self.new_tab();
        } else {
            self.active_tab = session.active_tab.min(self.tabs.len() - 1);
        }
    }

    /// ed-10 hot exit: cheap content/structure stamp of what `to_session`
    /// would write right now. A change since the last persisted stamp means
    /// the on-disk session file is stale (tab set/order/preview flags, buffer
    /// ids, edit versions, dirty flags). Deliberately ignores pure caret and
    /// scroll moves — those ride along with focus-lost/command saves and the
    /// next content change — so plain navigation never hits the disk.
    pub fn session_stamp(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325; // FNV-1a 64
        let mut mix = |v: u64| {
            h ^= v;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        };
        mix(self.tabs.len() as u64 + 1);
        mix(self.active_tab as u64 + 1);
        for t in &self.tabs {
            mix(match t.kind {
                TabKind::Editor(id) => 0x6500_0000_0000_0000 | (id as u64),
                TabKind::Terminal(id) => 0x7400_0000_0000_0000 | (id as u64),
            });
            mix(t.is_preview as u64);
        }
        for b in &self.buffers {
            mix(b.id as u64 + 1);
            mix(b.edit_version);
            mix(b.dirty as u64 + 1);
        }
        h
    }

    pub fn active_buffer(&self) -> Option<&Buffer> {
        let bid = self.tabs.get(self.active_tab)?.buffer_id()?;
        self.buffers.iter().find(|b| b.id == bid)
    }

    pub fn active_buffer_mut(&mut self) -> Option<&mut Buffer> {
        let bid = self.tabs.get(self.active_tab)?.buffer_id()?;
        self.buffers.iter_mut().find(|b| b.id == bid)
    }

    /// Index of the nearest tab that owns a text buffer, used as a fallback
    /// for the Lua `pyro.buffer.*` bindings when the active tab is a terminal
    /// (workarea) tab with no buffer of its own. Scans outward from the active
    /// tab: backwards first, then forwards. Returns `None` if no editor tab
    /// exists. (v0.7.1)
    pub fn lua_text_tab_index(&self) -> Option<usize> {
        if self.tabs.is_empty() {
            return None;
        }
        if let Some(bid) = self.tabs.get(self.active_tab)?.buffer_id() {
            let _ = bid;
            return Some(self.active_tab);
        }
        let mut i = self.active_tab;
        loop {
            if i == 0 {
                break;
            }
            i -= 1;
            if self.tabs[i].buffer_id().is_some() {
                return Some(i);
            }
        }
        for j in (self.active_tab + 1)..self.tabs.len() {
            if self.tabs[j].buffer_id().is_some() {
                return Some(j);
            }
        }
        None
    }

    /// Like [`Workspace::active_buffer`] but falls back to the nearest text
    /// buffer when the active tab has none. Only for the Lua `pyro.buffer.*`
    /// surface; editor input routing keeps using `active_buffer`.
    pub fn lua_text_buffer(&self) -> Option<&Buffer> {
        let idx = self.lua_text_tab_index()?;
        let bid = self.tabs[idx].buffer_id()?;
        self.buffers.iter().find(|b| b.id == bid)
    }

    pub fn lua_text_buffer_mut(&mut self) -> Option<&mut Buffer> {
        let idx = self.lua_text_tab_index()?;
        let bid = self.tabs[idx].buffer_id()?;
        self.buffers.iter_mut().find(|b| b.id == bid)
    }

    pub fn next_tab(&mut self) {
        if !self.tabs.is_empty() {
            let next = (self.active_tab + 1) % self.tabs.len();
            self.switch_tab(next);
        }
    }

    fn record_closed_tab(&mut self, tab: &Tab) {
        if let Some(bid) = tab.buffer_id() {
            if let Some(buf) = self.buffers.iter().find(|b| b.id == bid) {
                if let Some(ref p) = buf.path {
                    self.closed_tabs.push(p.clone());
                    if self.closed_tabs.len() > 32 {
                        self.closed_tabs.remove(0);
                    }
                }
            }
        }
    }

    pub fn close_tab_at(&mut self, idx: usize) {
        if idx >= self.tabs.len() {
            return;
        }
        let removed = self.tabs.remove(idx);
        // term-02b2: split panes belong to their tab's group; drop the group
        // so retain_open_backing_stores also reaps the pane sessions (the
        // caller emits a term close for every id from tab_term_sessions).
        if let Some(tid) = removed.terminal_id() {
            if let Some(st) = self.term_groups.remove(&tid) {
                // Panes other than the tab's own session die with it; their
                // ids outlive the group only long enough for the caller to
                // emit one term close each.
                let panes: Vec<usize> = st.panes.values().copied().filter(|&s| s != tid).collect();
                if !panes.is_empty() {
                    self.closed_term_groups.push((tid, panes));
                }
            }
        }
        self.record_closed_tab(&removed);
        self.retain_open_backing_stores();
        if self.tabs.is_empty() {
            self.new_tab();
        } else if self.active_tab > idx || self.active_tab >= self.tabs.len() {
            self.active_tab = self.active_tab.saturating_sub(1).min(self.tabs.len() - 1);
        }
    }

    pub fn close_active_tab(&mut self) {
        let idx = self.active_tab;
        self.close_tab_at(idx);
    }

    /// term-02b2: take the split-pane session ids that died with terminal tab
    /// `tid` (recorded by `close_tab_at`), so the caller can kill each PTY
    /// before emitting the tab's own term close.
    pub fn drain_closed_group_panes(&mut self, tid: usize) -> Vec<usize> {
        let mut out = Vec::new();
        self.closed_term_groups.retain(|(k, v)| {
            if *k == tid {
                out.extend(v.iter().copied());
                false
            } else {
                true
            }
        });
        out
    }

    /// Closes all tabs except the currently active tab.
    pub fn close_other_tabs(&mut self) {
        if self.tabs.len() <= 1 || self.active_tab >= self.tabs.len() {
            return;
        }
        let keep_kind = self.tabs[self.active_tab].kind;
        let to_record: Vec<Tab> = self
            .tabs
            .iter()
            .enumerate()
            .filter(|&(i, _)| i != self.active_tab)
            .map(|(_, t)| t.clone())
            .collect();
        for t in &to_record {
            self.record_closed_tab(t);
        }
        self.tabs.retain(|t| t.kind == keep_kind);
        self.retain_open_backing_stores();
        self.active_tab = 0;
    }

    /// Closes all tabs to the right of `tab_idx`.
    pub fn close_tabs_to_right(&mut self, tab_idx: usize) {
        if tab_idx + 1 >= self.tabs.len() {
            return;
        }
        let removed: Vec<_> = self.tabs.drain((tab_idx + 1)..).collect();
        for t in &removed {
            self.record_closed_tab(t);
        }
        self.retain_open_backing_stores();
        if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len().saturating_sub(1);
        }
    }

    pub fn reopen_closed_tab(&mut self) -> Option<PathBuf> {
        while let Some(path) = self.closed_tabs.pop() {
            if path.is_file() && self.open_file(path.clone()).is_ok() {
                return Some(path);
            }
        }
        None
    }

    pub fn save_all(&mut self) -> Result<usize, String> {
        let mut saved = 0_usize;
        for buf in &mut self.buffers {
            if buf.dirty && buf.path.is_some() {
                buf.save().map_err(|e| format!("{}: {e}", buf.title()))?;
                saved += 1;
            }
        }
        Ok(saved)
    }

    /// ed-12: One pass of external-change detection over every buffer.
    /// Clean buffers whose file changed on disk reload silently. A dirty
    /// buffer is never touched: if it is the ACTIVE tab it comes back as
    /// `prompt_buffer` (the user decides Reload vs Keep my version); dirty
    /// background tabs simply re-surface when they become active.
    pub fn check_external_changes(&mut self) -> ExternalSweep {
        let active_buf = self.active_buffer().map(|b| b.id);
        let mut sweep = ExternalSweep { reloaded: 0, prompt_buffer: None };
        for buf in &mut self.buffers {
            match buf.reload_choice() {
                ReloadChoice::Ignore => {}
                ReloadChoice::AutoReload => {
                    // Gone/permission errors: leave the buffer alone; the
                    // next pass re-evaluates from the same saved stamp.
                    if buf.reload_from_disk().is_ok() {
                        sweep.reloaded += 1;
                    }
                }
                ReloadChoice::Prompt => {
                    if Some(buf.id) == active_buf && sweep.prompt_buffer.is_none() {
                        sweep.prompt_buffer = Some(buf.id);
                    }
                }
            }
        }
        sweep
    }

    /// ed-12: User chose "Reload from disk" in the change prompt.
    /// Returns true when the buffer actually came back clean from disk.
    pub fn accept_reload(&mut self, buffer_id: usize) -> bool {
        match self.buffers.iter_mut().find(|b| b.id == buffer_id) {
            Some(buf) => buf.reload_from_disk().is_ok(),
            None => false,
        }
    }

    /// ed-12: User chose "Keep my version": pin the refusal to the exact
    /// current disk state so the same state never prompts twice.
    pub fn decline_reload(&mut self, buffer_id: usize) {
        if let Some(buf) = self.buffers.iter_mut().find(|b| b.id == buffer_id) {
            let now = buf.current_disk_stamp().or(Some(crate::editor::buffer::DiskStamp::DELETED));
            buf.reload_declined_stamp = now;
        }
    }

    /// ed-12: Display title of a buffer by id (for the change prompt).
    pub fn buffer_title_by_id(&self, buffer_id: usize) -> Option<String> {
        self.buffers.iter().find(|b| b.id == buffer_id).map(|b| b.title())
    }

    /// ed-19a: word dictionary for autocomplete, harvested from every open
    /// buffer. The active buffer's words are marked current-buffer and carry
    /// their line distance to the caret (recency); other open buffers
    /// contribute words without position. ed-19b turns a caret prefix into a
    /// popup via [`autocomplete::Dictionary::rank`].
    pub fn autocomplete_dictionary(&self) -> autocomplete::Dictionary {
        let mut dict = autocomplete::Dictionary::new();
        let active_id = self.active_buffer().map(|b| b.id);
        let caret_line = self.active_buffer().map(|b| b.cursor_line).unwrap_or(0);
        for buf in &self.buffers {
            if dict.is_full() {
                break;
            }
            let in_current = Some(buf.id) == active_id;
            for (i, line) in buf.rope.lines().enumerate() {
                let text = std::borrow::Cow::<str>::from(line);
                dict.add_line(
                    &text,
                    in_current,
                    if in_current { Some(i.abs_diff(caret_line)) } else { None },
                );
                if dict.is_full() {
                    break;
                }
            }
        }
        dict
    }

    /// Collects all non-excluded files across project folders (or project_root) for Goto Anything (Ctrl+P).
    pub fn collect_project_files(&self, limit: usize) -> Vec<(String, PathBuf)> {
        let mut roots: Vec<PathBuf> = self
            .project
            .folders
            .iter()
            .filter(|p| p.is_dir())
            .cloned()
            .collect();
        if roots.is_empty() {
            if let Some(ref root) = self.project_root {
                if root.is_dir() {
                    roots.push(root.clone());
                }
            }
        }
        let mut out = Vec::new();
        for root in &roots {
            self.walk_project_files(root, root, 0, limit, &mut out);
            if out.len() >= limit {
                break;
            }
        }
        out.sort_by(|a, b| cmp_str_ci(&a.0, &b.0));
        out
    }

    fn walk_project_files(
        &self,
        base: &Path,
        dir: &Path,
        depth: usize,
        limit: usize,
        out: &mut Vec<(String, PathBuf)>,
    ) {
        if depth > 8 || out.len() >= limit {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            if out.len() >= limit {
                break;
            }
            let p = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let is_dir = entry.file_type().map_or_else(|_| p.is_dir(), |ft| ft.is_dir());
            if is_dir {
                if !is_excluded(&name, &self.project.folder_exclude_patterns) {
                    self.walk_project_files(base, &p, depth + 1, limit, out);
                }
            } else if !is_excluded(&name, &self.project.file_exclude_patterns) {
                let rel = p
                    .strip_prefix(base)
                    .unwrap_or(&p)
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push((rel, p));
            }
        }
    }

    pub fn prev_tab(&mut self) {
        if !self.tabs.is_empty() {
            let prev = if self.active_tab == 0 {
                self.tabs.len() - 1
            } else {
                self.active_tab - 1
            };
            self.switch_tab(prev);
        }
    }

    pub fn move_tab_left(&mut self) {
        if self.tabs.len() > 1 && self.active_tab > 0 {
            self.tabs.swap(self.active_tab, self.active_tab - 1);
            self.active_tab -= 1;
        }
    }

    pub fn move_tab_right(&mut self) {
        if self.tabs.len() > 1 && self.active_tab + 1 < self.tabs.len() {
            self.tabs.swap(self.active_tab, self.active_tab + 1);
            self.active_tab += 1;
        }
    }

    pub fn tab_titles(&self) -> Vec<(String, bool, bool)> {
        self.tabs
            .iter()
            .enumerate()
            .filter_map(|(idx, tab)| match tab.kind {
                TabKind::Editor(bid) => self
                    .buffers
                    .iter()
                    .find(|b| b.id == bid)
                    .map(|b| (b.title(), idx == self.active_tab, tab.is_preview)),
                TabKind::Terminal(tid) => self
                    .terminals
                    .iter()
                    .find(|t| t.id == tid)
                    .map(|t| (t.title.clone(), idx == self.active_tab, false)),
            })
            .collect()
    }
}

/// Shared glob-style name exclusion (`*suffix`, `prefix*`, or exact, CI).
/// Also drives the find-in-files ignore rules (ed-15a).
pub fn is_excluded(name: &str, patterns: &[String]) -> bool {
    let lower = name.to_ascii_lowercase();
    patterns.iter().any(|pat| {
        let p = pat.to_ascii_lowercase();
        if let Some(suffix) = p.strip_prefix('*') {
            lower.ends_with(suffix)
        } else if let Some(prefix) = p.strip_suffix('*') {
            lower.starts_with(prefix)
        } else {
            lower == p
        }
    })
}

fn cmp_str_ci(a: &str, b: &str) -> std::cmp::Ordering {
    if a.is_ascii() && b.is_ascii() {
        a.bytes()
            .map(|c| c.to_ascii_lowercase())
            .cmp(b.bytes().map(|c| c.to_ascii_lowercase()))
    } else {
        a.to_lowercase().cmp(&b.to_lowercase())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_workspace_tabs_move_and_close_keeps_non_empty() {
        let mut ws = Workspace::new(None);
        assert_eq!(ws.tabs.len(), 1);
        ws.new_tab();
        ws.new_tab();
        assert_eq!(ws.tabs.len(), 3);
        assert_eq!(ws.active_tab, 2);

        ws.move_tab_left();
        assert_eq!(ws.active_tab, 1);
        ws.move_tab_right();
        assert_eq!(ws.active_tab, 2);

        ws.close_active_tab();
        ws.close_active_tab();
        assert_eq!(ws.tabs.len(), 1);
        // Closing last tab automatically creates a fresh empty tab
        ws.close_active_tab();
        assert_eq!(ws.tabs.len(), 1);
    }

    #[test]
    fn test_workspace_preview_promote_and_switch() {
        let dir = std::env::temp_dir().join(format!("pyro_ws_test_preview_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f1 = dir.join("a.txt");
        let f2 = dir.join("b.txt");
        std::fs::write(&f1, "hello").unwrap();
        std::fs::write(&f2, "world").unwrap();

        let mut ws = Workspace::new(None);
        assert!(ws.preview_file(f1.clone()).is_ok());
        assert_eq!(ws.tabs.len(), 2);
        assert!(ws.tabs[1].is_preview);

        // Previewing another file reuses the preview tab
        assert!(ws.preview_file(f2.clone()).is_ok());
        assert_eq!(ws.tabs.len(), 2);
        assert!(ws.tabs[1].is_preview);

        // Promote preview tab, then switch to tab 0 -> promoted tab stays
        ws.promote_active_preview();
        assert!(!ws.tabs[1].is_preview);
        ws.switch_tab(0);
        assert_eq!(ws.tabs.len(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_workspace_session_roundtrip_excludes_preview() {
        let mut ws = Workspace::new(None);
        if let Some(b) = ws.active_buffer_mut() {
            b.insert_str("hello\nworld");
            b.set_cursor_clamped(1, 3);
        }
        ws.new_tab();
        if let Some(b) = ws.active_buffer_mut() {
            b.insert_str("second tab");
        }
        // Mark tab 1 as transient preview
        ws.tabs[1].is_preview = true;
        ws.active_tab = 0;

        let sess = ws.to_session(Path::new("."));
        assert_eq!(sess.tabs.len(), 1);
        assert_eq!(sess.tabs[0].content.as_deref(), Some("hello\nworld"));
        assert_eq!((sess.tabs[0].cursor_line, sess.tabs[0].cursor_col), (1, 3));

        let mut ws2 = Workspace::new(None);
        ws2.restore_session(sess);
        assert_eq!(ws2.tabs.len(), 1);
        let b2 = ws2.active_buffer().unwrap();
        assert_eq!(b2.rope.to_string(), "hello\nworld");
        assert_eq!((b2.cursor_line, b2.cursor_col), (1, 3));
        assert!(b2.dirty);
    }

    #[test]
    fn test_lua_text_buffer_falls_back_past_terminal_tab() {
        // v0.7.1: Lua pyro.buffer.* must keep working while a terminal
        // (workarea) tab is active by falling back to the nearest text tab.
        let mut ws = Workspace::new(None);
        if let Some(b) = ws.active_buffer_mut() {
            b.insert_str("hello\n");
        }
        assert_eq!(ws.lua_text_buffer().unwrap().rope.to_string(), "hello\n");

        ws.open_terminal_tab("drawer", 100, 30);
        assert!(ws.active_buffer().is_none());
        assert!(ws.active_buffer_mut().is_none());
        assert_eq!(ws.lua_text_buffer().unwrap().rope.to_string(), "hello\n");
        ws.lua_text_buffer_mut().unwrap().insert_str("from lua");
        assert_eq!(
            ws.lua_text_buffer().unwrap().rope.to_string(),
            "hello\nfrom lua"
        );

        // Terminal-only workspace: no text tab to fall back to.
        let mut ws2 = Workspace::new(None);
        let first = ws2.tabs[0].buffer_id();
        assert!(first.is_some());
        ws2.open_terminal_tab("term", 80, 24);
        ws2.close_tab_at(0); // remove the only editor tab
        assert!(ws2.lua_text_tab_index().is_none());
        assert!(ws2.lua_text_buffer_mut().is_none());
    }

    #[test]
    fn test_reopen_closed_tab_and_save_all() {
        let tmp = std::env::temp_dir().join(format!("pyro_test_reopen_save_all_{}.txt", std::process::id()));
        let _ = std::fs::write(&tmp, "initial");
        let mut ws = Workspace::new(None);
        ws.open_file(tmp.clone()).unwrap();
        if let Some(b) = ws.active_buffer_mut() {
            b.insert_str("!");
            assert!(b.dirty);
        }
        assert_eq!(ws.save_all().unwrap(), 1);
        assert!(!ws.active_buffer().unwrap().dirty);
        assert_eq!(std::fs::read_to_string(&tmp).unwrap(), "!initial");

        ws.close_active_tab();
        assert_eq!(ws.tabs.len(), 1);
        let reopened = ws.reopen_closed_tab();
        assert_eq!(reopened.as_deref(), Some(tmp.as_path()));
        assert_eq!(ws.tabs.len(), 2);
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn test_collect_project_files_respects_excludes() {
        let root = std::env::temp_dir().join(format!("pyro_test_collect_files_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("target")).unwrap();
        std::fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        std::fs::create_dir_all(root.join(".git/objects/ab")).unwrap();
        std::fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();
        std::fs::write(root.join("target/ignored.bin"), "x").unwrap();
        std::fs::write(root.join("node_modules/pkg/index.js"), "x").unwrap();
        std::fs::write(root.join(".git/objects/ab/cdef"), "x").unwrap();

        let ws = Workspace::new(Some(root.clone()));
        let files = ws.collect_project_files(100);
        assert!(files.iter().any(|(rel, _)| rel == "src/main.rs"));
        // ed-14: the Ctrl+P source list must never surface these.
        assert!(!files.iter().any(|(rel, _)| rel.contains("ignored.bin")));
        assert!(!files.iter().any(|(rel, _)| rel.contains("node_modules")));
        assert!(!files.iter().any(|(rel, _)| rel.contains(".git")));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_recent_files_touch_order_dedupe_and_cap() {
        let mut rf = RecentFiles::default();
        rf.touch(Path::new("/p/a.rs"));
        rf.touch(Path::new("/p/b.rs"));
        rf.touch(Path::new("/p/c.rs"));
        assert_eq!(rf.snapshot(), vec!["/p/c.rs", "/p/b.rs", "/p/a.rs"]);
        // Re-touching moves back to the front instead of duplicating.
        rf.touch(Path::new("/p/a.rs"));
        assert_eq!(rf.snapshot(), vec!["/p/a.rs", "/p/c.rs", "/p/b.rs"]);
        assert_eq!(rf.rank(Path::new("/p/b.rs")), Some(2));
        assert_eq!(rf.rank(Path::new("/p/gone.rs")), None);
        // Capped, oldest dropped.
        for i in 0..(RECENT_FILES_CAP + 10) {
            rf.touch(Path::new(&format!("/p/f{i}.rs")));
        }
        assert_eq!(rf.len(), RECENT_FILES_CAP);
        assert_eq!(rf.rank(Path::new("/p/f0.rs")), None);
        assert_eq!(rf.rank(Path::new(&format!("/p/f{}.rs", RECENT_FILES_CAP + 9))), Some(0));
    }

    #[test]
    fn test_recent_files_snapshot_and_rank_ignore_separator_style() {
        let mut rf = RecentFiles::default();
        rf.touch(Path::new("crate\\src\\main.rs"));
        // Normalized snapshot for the palette, and lookup across styles.
        assert_eq!(rf.snapshot(), vec!["crate/src/main.rs"]);
        assert_eq!(rf.rank(Path::new("crate/src/main.rs")), Some(0));
    }

    #[test]
    fn ed18_from_saved_prunes_missing_dedupes_and_caps() {
        // Fake filesystem: only the /keep/* subtree exists.
        let exists = |p: &Path| p.to_string_lossy().starts_with("/keep/");
        let saved = vec![
            "/keep/a.rs".to_string(),
            String::new(),           // empty entries are skipped
            "/gone/b.rs".to_string(), // pruned: missing on disk
            "\\keep\\a.rs".to_string(), // separator-style duplicate of the front entry
            "/keep/c.rs".to_string(),
        ];
        let rf = RecentFiles::from_saved(&saved, exists);
        assert_eq!(rf.snapshot(), vec!["/keep/a.rs", "/keep/c.rs"]);
        assert_eq!(rf.rank(Path::new("/keep/c.rs")), Some(1));
        // A longer saved file still lands capped at the front, oldest dropped.
        let many: Vec<String> =
            (0..RECENT_FILES_CAP + 5).map(|i| format!("/keep/f{i}.rs")).collect();
        let rf = RecentFiles::from_saved(&many, exists);
        assert_eq!(rf.len(), RECENT_FILES_CAP);
        assert_eq!(rf.rank(Path::new("/keep/f0.rs")), Some(0));
        assert_eq!(rf.rank(Path::new(&format!("/keep/f{}.rs", RECENT_FILES_CAP + 4))), None);
    }

    #[test]
    fn ed18_recent_files_survive_session_roundtrip_and_prune_missing() {
        let tmp = std::env::temp_dir()
            .join(format!("pyro_test_recent_persist_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let a = tmp.join("a.rs");
        let b = tmp.join("b.rs");
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&b, "b").unwrap();

        let mut ws = Workspace::new(None);
        ws.recent_files.touch(&a);
        ws.recent_files.touch(&b);
        let session = ws.to_session(&tmp);
        assert_eq!(session.recent_files.len(), 2);
        assert!(session.recent_files[0].ends_with("b.rs"), "MRU order persisted");
        assert!(session.recent_files[1].ends_with("a.rs"));

        // b is deleted while the editor is closed; restore prunes it.
        std::fs::remove_file(&b).unwrap();
        let mut ws2 = Workspace::new(None);
        ws2.restore_session(session);
        assert_eq!(ws2.recent_files.len(), 1);
        assert_eq!(ws2.recent_files.rank(&a), Some(0));
        assert_eq!(ws2.recent_files.rank(&b), None);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_open_file_touches_recent_files() {
        let tmp = std::env::temp_dir().join(format!("pyro_test_recent_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let a = tmp.join("a.rs");
        let b = tmp.join("b.rs");
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&b, "b").unwrap();

        let mut ws = Workspace::new(None);
        ws.open_file(a.clone()).unwrap();
        ws.open_file(b.clone()).unwrap();
        // Re-opening an already-open tab ranks it up too.
        ws.open_file(a.clone()).unwrap();
        let snap = ws.recent_files.snapshot();
        assert_eq!(snap.len(), 2);
        assert!(snap[0].ends_with("a.rs"));
        assert!(snap[1].ends_with("b.rs"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_close_other_tabs() {
        let mut ws = Workspace::new(None);
        ws.new_tab();
        ws.new_tab();
        assert_eq!(ws.tabs.len(), 3);
        ws.switch_tab(1);
        let keep_id = ws.active_buffer().unwrap().id;
        ws.close_other_tabs();
        assert_eq!(ws.tabs.len(), 1);
        assert_eq!(ws.active_tab, 0);
        assert_eq!(ws.active_buffer().unwrap().id, keep_id);
    }

    #[test]
    fn test_close_tabs_to_right() {
        let mut ws = Workspace::new(None);
        ws.new_tab();
        ws.new_tab();
        ws.new_tab();
        assert_eq!(ws.tabs.len(), 4);
        ws.switch_tab(3);
        ws.close_tabs_to_right(1);
        assert_eq!(ws.tabs.len(), 2);
        assert_eq!(ws.active_tab, 1);
    }

    #[test]
    fn test_workspace_session_roundtrip_with_terminal_tabs() {
        let mut ws = Workspace::new(None);
        ws.active_buffer_mut().unwrap().set_text("hello session");
        ws.open_terminal_tab("ssh:prod", 80, 24);
        assert_eq!(ws.tabs.len(), 2);
        assert_eq!(ws.active_tab, 1);
        let state = ws.to_session(Path::new("."));
        assert_eq!(state.tabs.len(), 1);
        assert_eq!(state.active_tab, 0);

        let mut ws2 = Workspace::new(None);
        ws2.restore_session(state);
        assert_eq!(ws2.tabs.len(), 1);
        assert_eq!(ws2.active_buffer().unwrap().rope.to_string(), "hello session");
    }

    #[test]
    fn test_session_stamp_tracks_content_not_caret() {
        let mut ws = Workspace::new(None);
        let base = ws.session_stamp();
        assert_eq!(ws.session_stamp(), base, "stamp must be pure");

        // Pure caret move must NOT dirty the snapshot (documented hot-exit intent).
        ws.active_buffer_mut().unwrap().set_cursor_clamped(0, 0);
        if let Some(b) = ws.active_buffer_mut() {
            b.insert_str("x");
        }
        let after_edit = ws.session_stamp();
        assert_ne!(after_edit, base, "typing must change the stamp");
        ws.active_buffer_mut().unwrap().set_cursor_clamped(0, 1);
        assert_eq!(ws.session_stamp(), after_edit, "caret move alone must not change it");

        // Undo that clears the dirty flag is a snapshot change even at the old text.
        ws.active_buffer_mut().unwrap().undo();
        assert_ne!(ws.session_stamp(), after_edit, "dirty-flag flip must change the stamp");

        // Structure changes: new tab, preview flag.
        let before = ws.session_stamp();
        ws.new_tab();
        assert_ne!(ws.session_stamp(), before);
        let before = ws.session_stamp();
        ws.tabs[0].is_preview = true;
        assert_ne!(ws.session_stamp(), before);
    }

    #[test]
    fn test_session_dirty_content_carries_and_clean_tab_reloads_disk() {
        let dir = std::env::temp_dir().join(format!("pyro_ws_test_hotexit_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("on_disk.txt");
        std::fs::write(&f, "v1").unwrap();

        let mut ws = Workspace::new(None);
        // tab0: the initial scratch tab, made into the unsaved buffer.
        ws.active_buffer_mut().unwrap().insert_str("unsaved \"work\" \n tab");
        ws.active_buffer_mut().unwrap().set_cursor_clamped(1, 2);
        // tab1: clean file buffer (active after open_file).
        ws.open_file(f.clone()).unwrap();

        let sess = ws.to_session(Path::new("."));
        assert_eq!(sess.tabs.len(), 2);
        assert_eq!(sess.tabs[0].path, None);
        assert_eq!(sess.tabs[0].content.as_deref(), Some("unsaved \"work\" \n tab"));
        assert!(sess.tabs[0].dirty);
        assert_eq!(sess.tabs[1].content, None, "clean file tab must not snapshot content");

        // File edited on disk after the snapshot: restore must show the disk, not a stale copy.
        std::fs::write(&f, "v2 from disk").unwrap();

        let mut ws2 = Workspace::new(None);
        ws2.restore_session(sess);
        assert_eq!(ws2.tabs.len(), 2);
        ws2.switch_tab(0);
        let b = ws2.active_buffer().unwrap();
        assert_eq!(b.rope.to_string(), "unsaved \"work\" \n tab");
        assert!(b.dirty, "restored unsaved buffer must still be dirty");
        assert_eq!((b.cursor_line, b.cursor_col), (1, 2));
        ws2.switch_tab(1);
        assert_eq!(ws2.active_buffer().unwrap().rope.to_string(), "v2 from disk");

        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---------- ed-12: external file change detection sweep ----------

    #[test]
    fn ed12_sweep_autoreloads_clean_buffers_and_prompts_only_the_active_dirty_one() {
        let dir = std::env::temp_dir().join(format!("pyro_ws_ed12_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let clean_f = dir.join("clean.txt");
        let idle_f = dir.join("idle.txt");
        let dirty_f = dir.join("dirty.txt");
        std::fs::write(&clean_f, "clean v1\n").unwrap();
        std::fs::write(&idle_f, "idle v1\n").unwrap();
        std::fs::write(&dirty_f, "dirty v1\n").unwrap();

        let mut ws = Workspace::new(None);
        let clean_id = ws.open_file(clean_f.clone()).unwrap();
        let idle_id = ws.open_file(idle_f.clone()).unwrap();
        let dirty_id = ws.open_file(dirty_f.clone()).unwrap();
        ws.active_buffer_mut().unwrap().set_text("my unsaved edit, distinctly longer than disk\n");

        // All three files change on disk (clearly different lengths, so no
        // dependence on mtime granularity).
        std::fs::write(&clean_f, "the outside world rewrote the clean file completely\n").unwrap();
        std::fs::write(&idle_f, "the outside world rewrote the background clean file too\n").unwrap();
        std::fs::write(&dirty_f, "external overwrite of the dirty file as well\n").unwrap();

        let sweep = ws.check_external_changes();
        assert_eq!(sweep.reloaded, 2, "both clean buffers reload silently");
        assert_eq!(sweep.prompt_buffer, Some(dirty_id));
        assert_eq!(
            ws.buffers.iter().find(|b| b.id == clean_id).unwrap().rope.to_string(),
            "the outside world rewrote the clean file completely\n"
        );
        assert_eq!(
            ws.buffers.iter().find(|b| b.id == idle_id).unwrap().rope.to_string(),
            "the outside world rewrote the background clean file too\n"
        );
        let dirty_buf = ws.buffers.iter().find(|b| b.id == dirty_id).unwrap();
        assert!(dirty_buf.dirty, "the dirty buffer is never touched");
        assert_eq!(dirty_buf.rope.to_string(), "my unsaved edit, distinctly longer than disk\n");

        // "Keep my version": quiet until the disk state changes again.
        ws.decline_reload(dirty_id);
        let again = ws.check_external_changes();
        assert_eq!(again.prompt_buffer, None);
        assert_eq!(again.reloaded, 0);

        // A NEW external edit reopens the question.
        std::fs::write(&dirty_f, "yet another external rewrite happened\n").unwrap();
        assert_eq!(ws.check_external_changes().prompt_buffer, Some(dirty_id));

        // "Reload from disk" discards the edit and lands in sync.
        assert!(ws.accept_reload(dirty_id));
        let b = ws.buffers.iter().find(|b| b.id == dirty_id).unwrap();
        assert_eq!(b.rope.to_string(), "yet another external rewrite happened\n");
        assert!(!b.dirty);
        assert_eq!(ws.check_external_changes().prompt_buffer, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ed12_sweep_never_prompts_for_a_dirty_background_tab() {
        let dir = std::env::temp_dir().join(format!("pyro_ws_ed12_bg_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a_f = dir.join("a.txt");
        let b_f = dir.join("b.txt");
        std::fs::write(&a_f, "a v1\n").unwrap();
        std::fs::write(&b_f, "b v1\n").unwrap();

        let mut ws = Workspace::new(None);
        let a_id = ws.open_file(a_f.clone()).unwrap();
        let b_id = ws.open_file(b_f.clone()).unwrap();
        ws.active_buffer_mut().unwrap().set_text("unsaved work in the background tab, longer\n");
        let a_tab = ws.tabs.iter().position(|t| t.buffer_id() == Some(a_id)).unwrap();
        ws.switch_tab(a_tab);

        std::fs::write(&b_f, "background tab's file got rewritten outside\n").unwrap();
        let sweep = ws.check_external_changes();
        assert_eq!(sweep.prompt_buffer, None, "no modal over an unrelated tab");
        assert_eq!(sweep.reloaded, 0, "the dirty buffer was not reloaded");
        let b = ws.buffers.iter().find(|b| b.id == b_id).unwrap();
        assert_eq!(b.rope.to_string(), "unsaved work in the background tab, longer\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- ed-16a1: sidebar file-tree model ----

    fn ed16_root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("pyro_ws_ed16_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        root
    }

    #[test]
    fn ed16_sidebar_tree_sorts_dirs_first_ci_and_applies_excludes() {
        let root = ed16_root("order");
        std::fs::create_dir_all(root.join("Beta")).unwrap();
        std::fs::create_dir_all(root.join("alpha")).unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join("node_modules")).unwrap();
        std::fs::write(root.join("m.rs"), "m").unwrap();
        std::fs::write(root.join("Bee.rs"), "b").unwrap();
        std::fs::write(root.join("tool.exe"), "x").unwrap();

        let ws = Workspace::new(Some(root.clone()));
        let root_name = root.file_name().unwrap().to_string_lossy().into_owned();
        let rows: Vec<(String, bool, usize)> = ws
            .sidebar_items
            .iter()
            .map(|i| (i.name.clone(), i.is_dir, i.depth))
            .collect();
        assert_eq!(
            rows,
            vec![
                (root_name, true, 0),
                ("alpha".into(), true, 1),
                ("Beta".into(), true, 1),
                ("Bee.rs".into(), false, 1),
                ("m.rs".into(), false, 1),
            ],
            "root row, then dirs-first case-insensitive, then files; excludes honored"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ed16_toggle_sidebar_dir_collapses_and_expands_subtree() {
        let root = ed16_root("toggle");
        std::fs::create_dir_all(root.join("alpha")).unwrap();
        std::fs::write(root.join("alpha/a1.txt"), "1").unwrap();
        std::fs::write(root.join("alpha/a2.txt"), "2").unwrap();
        std::fs::write(root.join("z.txt"), "z").unwrap();

        let mut ws = Workspace::new(Some(root.clone()));
        assert!(!ws.sidebar_items.iter().any(|i| i.name == "a1.txt"), "collapsed by default");
        ws.toggle_sidebar_dir(&root.join("alpha"));
        let rows: Vec<String> = ws.sidebar_items.iter().map(|i| i.name.clone()).collect();
        assert_eq!(rows, vec![root.file_name().unwrap().to_str().unwrap(), "alpha", "a1.txt", "a2.txt", "z.txt"]);
        assert_eq!(ws.sidebar_items[2].depth, 2, "children sit below their parent");
        ws.toggle_sidebar_dir(&root.join("alpha"));
        assert!(!ws.sidebar_items.iter().any(|i| i.name == "a1.txt"), "collapse drops the subtree rows");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ed16_reveal_file_expands_collapsed_ancestors_and_returns_row() {
        let root = ed16_root("reveal");
        std::fs::create_dir_all(root.join("src/editor")).unwrap();
        std::fs::write(root.join("src/editor/deep.rs"), "d").unwrap();
        std::fs::write(root.join("top.rs"), "t").unwrap();
        let deep = root.join("src/editor/deep.rs");

        let mut ws = Workspace::new(Some(root.clone()));
        assert!(!ws.sidebar_items.iter().any(|i| i.path == deep));
        let idx = ws.reveal_file(&deep).expect("deep file revealed");
        let item = &ws.sidebar_items[idx];
        assert!(!item.is_dir && item.path == deep && item.depth == 3);
        // Every ancestor row sits above it, root -> leaf, in tree order.
        for (d, name) in [(1usize, "src"), (2, "editor")] {
            let ai = ws.sidebar_items.iter().position(|i| i.name == name).unwrap();
            assert!(ai < idx && ws.sidebar_items[ai].depth == d);
        }
        // Already visible: same row again, idempotent.
        assert_eq!(ws.reveal_file(&deep), Some(idx));

        // Collapse the ROOT, then reveal: everything comes back expanded.
        ws.toggle_sidebar_dir(&root);
        assert_eq!(ws.sidebar_items.len(), 1, "only the root row remains");
        let idx = ws.reveal_file(&deep).expect("reveal re-expands the root too");
        assert!(ws.sidebar_items[idx].path == deep);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ed16_reveal_file_never_touches_outside_excluded_or_too_deep_paths() {
        let root = ed16_root("reveal_no");
        std::fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        std::fs::write(root.join("node_modules/pkg/i.js"), "i").unwrap();
        let deep7 = root.join("a1/a2/a3/a4/a5/a6/a7.txt");
        std::fs::create_dir_all(deep7.parent().unwrap()).unwrap();
        std::fs::write(&deep7, "7").unwrap();
        std::fs::write(root.join("top.rs"), "t").unwrap();

        let mut ws = Workspace::new(Some(root.clone()));
        // Not under any project folder: no-op, tree untouched.
        let before = ws.sidebar_items.len();
        assert_eq!(ws.reveal_file(std::path::Path::new("/definitely/elsewhere/x.rs")), None);
        assert_eq!(ws.sidebar_items.len(), before);
        // Excluded by the project rules: expansions may apply, but the row never exists.
        assert_eq!(ws.reveal_file(&root.join("node_modules/pkg/i.js")), None);
        assert!(!ws.sidebar_items.iter().any(|i| i.name == "node_modules"));
        // Past the tree's depth cap (rows reach depth 6): same contract.
        assert_eq!(ws.reveal_file(&deep7), None);
        assert!(!ws.sidebar_items.iter().any(|i| i.name == "a7.txt"));
        let _ = std::fs::remove_dir_all(&root);
    }

    // ---- ed-16b1: file-tree operations ----

    fn ed16b_root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("pyro_ws_ed16b_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn ed16b_tree_target_dir_follows_the_selection() {
        let root = ed16b_root("target");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/a.rs"), "a").unwrap();
        let ws = Workspace::new(Some(root.clone()));
        // No selection / a selected folder / a selected file's own folder.
        assert_eq!(ws.tree_target_dir(None), Some(root.clone()));
        assert_eq!(
            ws.tree_target_dir(Some(&root.join("src"))),
            Some(root.join("src"))
        );
        assert_eq!(
            ws.tree_target_dir(Some(&root.join("src/a.rs"))),
            Some(root.join("src"))
        );
        // A stale row outside the project never writes there.
        assert_eq!(
            ws.tree_target_dir(std::path::Path::new("/definitely/elsewhere/x.rs").into()),
            Some(root.clone())
        );
        // No project folder open: nothing to create into.
        let empty = Workspace::new(None);
        assert_eq!(empty.tree_target_dir(None), None);
        assert_eq!(empty.tree_target_dir(Some(&root)), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ed16b_create_file_and_folder_appear_in_the_tree() {
        let root = ed16b_root("create");
        std::fs::create_dir_all(root.join("src")).unwrap();
        let mut ws = Workspace::new(Some(root.clone()));
        // `src` starts collapsed: creating inside it expands the folder so
        // the new row is visible instead of silently invisible.
        let f = ws
            .create_tree_entry(&root.join("src"), "b.rs", false)
            .unwrap();
        assert!(f.is_file());
        assert!(ws.sidebar_items.iter().any(|i| i.path == f), "row visible");
        assert!(ws.expanded_dirs.contains(&root.join("src")));
        let d = ws.create_tree_entry(&root, "assets", true).unwrap();
        assert!(d.is_dir());
        assert!(ws
            .sidebar_items
            .iter()
            .find(|i| i.path == d)
            .is_some_and(|i| i.is_dir));
        // Refused creates say why and write nothing.
        assert_eq!(
            ws.create_tree_entry(&root, "assets", true).unwrap_err(),
            "assets already exists."
        );
        assert_eq!(
            ws.create_tree_entry(&root, "a/b", false).unwrap_err(),
            "A name cannot contain / or \\."
        );
        assert_eq!(
            ws.create_tree_entry(&root, "   ", true).unwrap_err(),
            "Enter a name."
        );
        assert_eq!(
            ws.sidebar_items.iter().filter(|i| i.path == d).count(),
            1,
            "a refused create never added a row"
        );
        assert!(!root.join("a/b").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ed16b_rename_carries_buffers_expansion_and_the_recent_list() {
        let root = ed16b_root("rename");
        std::fs::create_dir_all(root.join("src")).unwrap();
        let a = root.join("src/a.rs");
        let keep = root.join("src/keep.rs");
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&keep, "k").unwrap();
        let mut ws = Workspace::new(Some(root.clone()));
        let bid = ws.open_file(a.clone()).unwrap();
        ws.toggle_sidebar_dir(&root.join("src")); // expand to see children

        let target = ws.rename_tree_entry(&root.join("src"), "code").unwrap();
        assert_eq!(target, root.join("code"));
        assert!(root.join("code/a.rs").is_file() && root.join("code/keep.rs").is_file());
        assert!(!root.join("src").exists(), "the old name is gone");
        assert_eq!(
            ws.buffers
                .iter()
                .find(|b| b.id == bid)
                .unwrap()
                .path
                .as_deref(),
            Some(root.join("code/a.rs").as_path()),
            "the open tab follows the file into the renamed folder"
        );
        assert!(ws.sidebar_items.iter().any(|i| i.name == "code"));
        assert!(!ws.sidebar_items.iter().any(|i| i.name == "src"));
        assert!(ws.expanded_dirs.contains(&root.join("code")));
        assert!(ws
            .sidebar_items
            .iter()
            .any(|i| i.path == root.join("code/keep.rs")));
        // MRU moved with the file (rank 0 = most recent).
        assert_eq!(ws.recent_files.rank(&root.join("code/a.rs")), Some(0));
        assert_eq!(ws.recent_files.rank(&a), None);
        // A collision is refused before any fs call; the same name is a no-op.
        assert_eq!(
            ws.rename_tree_entry(&root.join("code/keep.rs"), "a.rs")
                .unwrap_err(),
            "a.rs already exists."
        );
        assert!(root.join("code/keep.rs").is_file());
        let moved_a = root.join("code/a.rs");
        assert_eq!(
            ws.rename_tree_entry(&moved_a, "a.rs").unwrap(),
            moved_a,
            "renaming to its own name changes nothing"
        );
        assert!(moved_a.is_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ed16b_delete_closes_clean_tabs_and_shields_dirty_work() {
        let root = ed16b_root("delete");
        std::fs::create_dir_all(root.join("src")).unwrap();
        let clean = root.join("src/a.rs");
        let dirty = root.join("src/dirty.rs");
        std::fs::write(&clean, "a").unwrap();
        std::fs::write(&dirty, "on disk").unwrap();
        let mut ws = Workspace::new(Some(root.clone()));
        ws.open_file(clean.clone()).unwrap();
        let dirty_id = ws.open_file(dirty.clone()).unwrap();
        ws.active_buffer_mut().unwrap().set_text("unsaved work\n");
        let tabs_before = ws.tabs.len();

        // A project folder is never deleted from disk.
        let folders = ws.project.folders.clone();
        assert!(treeops::plan_delete(&folders, &root).is_err());

        // The prompt counts what the folder really holds before it goes.
        let plan = treeops::plan_delete(&folders, &root.join("src")).unwrap();
        assert_eq!((plan.files, plan.dirs, plan.bytes), (2, 0, 8));
        assert!(
            plan.confirm_text()
                .starts_with("Delete 2 files in 0 folders (8 B) at "),
            "{}",
            plan.confirm_text()
        );

        ws.delete_tree_entry(&plan).unwrap();
        assert!(!root.join("src").exists());
        assert_eq!(ws.tabs.len(), tabs_before - 1, "only the clean tab closed");
        let buf = ws
            .buffers
            .iter()
            .find(|b| b.id == dirty_id)
            .expect("unsaved work survives a folder delete");
        assert!(buf.dirty);
        assert_eq!(buf.path.as_deref(), Some(dirty.as_path()));
        assert_eq!(buf.rope.to_string(), "unsaved work\n");
        assert_eq!(buf.disk_stamp, None, "its disk link is cleared");
        // Having deleted it ourselves, the ed-12 sweep must stay quiet.
        let sweep = ws.check_external_changes();
        assert_eq!(sweep.prompt_buffer, None);
        assert_eq!(sweep.reloaded, 0);
        // State under the deleted folder is forgotten, the rest is intact.
        assert_eq!(ws.recent_files.rank(&clean), None);
        assert_eq!(ws.recent_files.rank(&dirty), None);
        assert!(!ws
            .expanded_dirs
            .iter()
            .any(|d| treeops::is_under(&root.join("src"), d)));
        assert!(!ws.sidebar_items.iter().any(|i| i.name == "src"));

        // A single-file delete also prunes reopen-closed history.
        let note = root.join("note.md");
        std::fs::write(&note, "n").unwrap();
        ws.open_file(note.clone()).unwrap();
        let plan2 = treeops::plan_delete(&[], &note).unwrap();
        assert_eq!((plan2.files, plan2.bytes), (1, 1));
        ws.delete_tree_entry(&plan2).unwrap();
        assert!(!note.exists());
        assert!(
            !ws.closed_tabs.contains(&note),
            "reopen-closed never offers a deleted file"
        );
        assert!(!ws.sidebar_items.iter().any(|i| i.name == "note.md"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_autocomplete_dictionary_spans_open_buffers() {
        let mut ws = Workspace::new(None);
        ws.buffers[0].rope = Rope::from("crates compile quickly\nrustc rustc\n");
        ws.buffers[0].cursor_line = 1;
        let mut b2 = Buffer::new(99);
        b2.rope = Rope::from("zebra fromother\nrustc\n");
        ws.buffers.push(b2);

        let dict = ws.autocomplete_dictionary();
        let words = |p: &str| -> Vec<String> {
            dict.rank(p, autocomplete::MAX_CANDIDATES)
                .into_iter()
                .map(|c| c.word)
                .collect()
        };
        // word only in the active buffer, and word only in the other open buffer
        assert_eq!(words("comp"), vec!["compile"]);
        assert_eq!(words("from"), vec!["fromother"]);
        assert_eq!(words("zebr"), vec!["zebra"]);
        // merged across buffers: rustc occurs 3x total; the typed word itself
        // never ranks, a strict prefix does
        assert!(words("rustc").is_empty());
        assert_eq!(words("rust"), vec!["rustc"]);
    }

    #[test]
    fn test_autocomplete_dictionary_marks_current_buffer() {
        let mut ws = Workspace::new(None);
        ws.buffers[0].rope = Rope::from("nearword\n");
        ws.buffers[0].cursor_line = 0;
        let mut b2 = Buffer::new(77);
        b2.rope = Rope::from("farqword\n");
        ws.buffers.push(b2);

        let dict = ws.autocomplete_dictionary();
        let n = dict.rank("near", 9)[0].score;
        let f = dict.rank("farq", 9)[0].score;
        // same length, same frequency: the caret-buffer mark + distance-0
        // recency is exactly the difference
        assert_eq!(n - f, autocomplete::CURRENT_BUFFER_BONUS + autocomplete::RECENCY_WINDOW);
    }

    // ---- term-02b2: split-pane group wiring -------------------------------

    fn chord_split(ws: &mut Workspace, tid: usize, ch: &str) -> TermGroupOutcome {
        ws.terminal_group_key(tid, true, true, false, "Char", Some(ch), true)
            .expect("split chord must be consumed once the plugin supports panes")
    }

    fn chord_focus(ws: &mut Workspace, tid: usize, dir: &str) {
        let out = ws
            .terminal_group_key(tid, false, false, true, dir, None, true)
            .expect("Alt+arrow is a group chord once a group exists");
        assert_eq!(out, TermGroupOutcome::Nothing, "focus move changes no sessions");
    }

    fn chord_close(ws: &mut Workspace, tid: usize) -> TermGroupOutcome {
        ws.terminal_group_key(tid, true, true, false, "Char", Some("w"), true)
            .expect("Ctrl+Shift+W closes the focused pane once a group exists")
    }

    #[test]
    fn test_term_group_split_focus_close_and_session_lifecycle() {
        let mut ws = Workspace::new(None);
        let tid = ws.open_terminal_tab("shell", 80, 24);

        // Plain tab (no group): the split chord falls through when the tab's
        // plugin cannot launch a pane shell, and pass-through keys are never
        // group commands even when panes are supported.
        assert!(ws.terminal_group_key(tid, true, true, false, "Char", Some("d"), false).is_none());
        assert!(ws.terminal_group_key(tid, false, false, false, "Char", Some("x"), true).is_none());
        assert!(ws.term_groups.is_empty());

        // Ctrl+Shift+D: a fresh session joins, focused, and both panes get
        // less than the full tab; the tab's own session shrank.
        let pane = match chord_split(&mut ws, tid, "d") {
            TermGroupOutcome::Opened { pane_sess, cols, rows, resized } => {
                assert!(cols > 0 && cols < 80 && rows == 24, "new pane at {cols}x{rows}");
                assert!(!resized.is_empty(), "the old pane gives up cells");
                pane_sess
            }
            other => panic!("expected Opened, got {other:?}"),
        };
        assert_eq!(ws.terminals.len(), 2);
        assert_eq!(ws.active_terminal().map(|t| t.id), Some(pane));
        assert_eq!(ws.active_terminal_tab_id(), Some(tid), "tab keeps its id forever");
        assert_eq!(ws.active_group_panes().len(), 2, "paint path sees both panes");

        // Alt+Left/Right cycle pane focus; input routing follows the focus.
        chord_focus(&mut ws, tid, "Left");
        assert_eq!(ws.active_terminal().map(|t| t.id), Some(tid));
        chord_focus(&mut ws, tid, "Right");
        assert_eq!(ws.active_terminal().map(|t| t.id), Some(pane));

        // Ctrl+Shift+W on the pane: session destroyed, survivors reclaimed.
        match chord_close(&mut ws, tid) {
            TermGroupOutcome::Closed { pane_sess, tab_closed: false, resized } => {
                assert_eq!(pane_sess, pane);
                assert!(!resized.is_empty(), "the survivor grows back");
            }
            other => panic!("expected Closed, got {other:?}"),
        }
        assert!(ws.terminals.iter().all(|t| t.id != pane), "pane session reaped");
        assert_eq!(ws.active_terminal().map(|t| t.id), Some(tid));
        assert!(ws.active_group_panes().is_empty(), "one pane paints as a plain tab");
        assert!(ws.term_groups.contains_key(&tid), "group stays for the next split");
    }

    #[test]
    fn test_term_group_last_pane_close_closes_the_tab() {
        let mut ws = Workspace::new(None);
        let tid = ws.open_terminal_tab("shell", 80, 24);
        let pane = match chord_split(&mut ws, tid, "o") {
            TermGroupOutcome::Opened { pane_sess, .. } => pane_sess,
            other => panic!("expected Opened, got {other:?}"),
        };
        // Close the tab's own session first: the tab must SURVIVE anchored on
        // the pane (callbacks keep using the tab's id as the group key).
        chord_focus(&mut ws, tid, "Left");
        assert_eq!(ws.active_terminal().map(|t| t.id), Some(tid));
        match chord_close(&mut ws, tid) {
            TermGroupOutcome::Closed { pane_sess, tab_closed: false, .. } => {
                assert_eq!(pane_sess, tid);
            }
            other => panic!("expected Closed, got {other:?}"),
        }
        assert!(ws.tabs.iter().any(|t| t.terminal_id() == Some(tid)));
        assert_eq!(ws.active_terminal().map(|t| t.id), Some(pane));

        // Last pane: closing it closes the whole tab (fresh empty tab in).
        match chord_close(&mut ws, tid) {
            TermGroupOutcome::Closed { pane_sess, tab_closed: true, .. } => {
                assert_eq!(pane_sess, pane);
            }
            other => panic!("expected tab-closing Closed, got {other:?}"),
        }
        assert!(ws.terminals.iter().all(|t| t.id != pane && t.id != tid));
        assert!(!ws.term_groups.contains_key(&tid));
    }

    #[test]
    fn test_term_group_tab_close_parks_panes_for_pty_teardown() {
        let mut ws = Workspace::new(None);
        let tid = ws.open_terminal_tab("shell", 80, 24);
        let pane = match chord_split(&mut ws, tid, "d") {
            TermGroupOutcome::Opened { pane_sess, .. } => pane_sess,
            other => panic!("expected Opened, got {other:?}"),
        };
        let idx = ws.tabs.iter().position(|t| t.terminal_id() == Some(tid)).unwrap();
        ws.close_tab_at(idx);
        // Ctrl-W on a split tab: every pane id survives the group long enough
        // for the caller to kill its PTY, and the sessions are reaped.
        assert_eq!(ws.drain_closed_group_panes(tid), vec![pane]);
        assert!(ws.drain_closed_group_panes(tid).is_empty(), "drained once");
        assert!(ws.terminals.iter().all(|t| t.id != pane && t.id != tid));
    }

    #[test]
    fn test_term_group_tab_resize_tiles_all_panes() {
        let mut ws = Workspace::new(None);
        let tid = ws.open_terminal_tab("shell", 80, 24);
        let pane = match chord_split(&mut ws, tid, "d") {
            TermGroupOutcome::Opened { pane_sess, .. } => pane_sess,
            other => panic!("expected Opened, got {other:?}"),
        };
        // The tab's content area shrank: BOTH pane sessions resize.
        let changes = ws
            .resize_active_group(60, 20)
            .expect("active tab has a group");
        let ids: Vec<usize> = changes.iter().map(|(id, _, _)| *id).collect();
        assert!(ids.contains(&tid) && ids.contains(&pane), "both panes resized: {changes:?}");
        for t in &ws.terminals {
            assert_eq!((t.cols, t.rows), changes.iter().find(|(id, _, _)| *id == t.id).map(|(_, c, r)| (*c, *r)).unwrap());
            assert!(t.cols < 60, "neither pane keeps the old width");
        }
        // A plain tab has no group: the caller keeps the single-session path.
        ws.open_terminal_tab("plain", 80, 24);
        assert!(ws.resize_active_group(50, 20).is_none(), "plain tab keeps the single path");
    }
}
