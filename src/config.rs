use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PntBudgetConfig {
    pub soft_ms: u64,
    pub hard_ms: u64,
    pub window_s: u64,
    pub warn: usize,
    pub suspend: usize,
}

impl Default for PntBudgetConfig {
    fn default() -> Self {
        Self {
            soft_ms: 5,
            hard_ms: 250,
            window_s: 10,
            warn: 20,
            suspend: 100,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginIndexChannel {
    pub name: String,
    pub url: String,
    pub pubkey: Option<String>,
    pub allow_unsigned: bool,
}

#[derive(Clone, Debug)]
pub struct PyroConfig {
    pub font_family: String,
    pub font_size: f32,
    pub line_height: f32,
    pub tab_size: usize,
    pub show_line_numbers: bool,
    pub show_menu_bar: bool,
    pub show_sidebar: bool,
    pub word_wrap: bool,
    pub check_update_on_startup: bool,
    pub color_scheme: String,
    pub theme: String,
    pub bg_color: [f64; 3],
    pub cursor_color: [f32; 3],
    pub pnt: PntBudgetConfig,
    pub plugin_index_ttl_hours: u64,
    pub plugin_auto_update: bool,
    pub plugin_indexes: Vec<PluginIndexChannel>,
}

impl Default for PyroConfig {
    fn default() -> Self {
        Self {
            font_family: "Fira Code".to_string(),
            font_size: 16.0,
            line_height: 24.0,
            tab_size: 4,
            show_line_numbers: true,
            show_menu_bar: true,
            show_sidebar: true,
            word_wrap: true,
            check_update_on_startup: true,
            color_scheme: "base16-ocean.dark".to_string(),
            theme: "Pyro Dark".to_string(),
            bg_color: [0.015, 0.017, 0.020],
            cursor_color: [0.95, 0.80, 0.35],
            pnt: PntBudgetConfig::default(),
            plugin_index_ttl_hours: 24,
            plugin_auto_update: false,
            plugin_indexes: Vec::new(),
        }
    }
}

impl PyroConfig {
    pub fn zoom_font(&mut self, delta: Option<f32>) {
        match delta {
            Some(d) => {
                self.font_size = (self.font_size + d).clamp(9.0, 36.0);
                self.line_height = (self.font_size * 1.5).round();
            }
            None => {
                self.font_size = 16.0;
                self.line_height = 24.0;
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct ProjectConfig {
    pub folders: Vec<PathBuf>,
    pub folder_exclude_patterns: Vec<String>,
    pub file_exclude_patterns: Vec<String>,
}

impl Default for ProjectConfig {
    fn default() -> Self {
        Self {
            folders: Vec::new(),
            folder_exclude_patterns: vec![
                ".git".into(),
                "target".into(),
                "node_modules".into(),
                "__pycache__".into(),
                ".idea".into(),
            ],
            file_exclude_patterns: vec![
                "*.pdb".into(),
                "*.exe".into(),
                "*.dll".into(),
                "*.o".into(),
            ],
        }
    }
}

pub fn save_project_file(path: &std::path::Path, proj: &ProjectConfig) -> std::io::Result<()> {
    let mut out = String::from("-- pyro project / workspace configuration\n{\n  folders: {\n");
    for f in &proj.folders {
        out.push_str(&format!("    {}\n", lua_quote(&f.to_string_lossy())));
    }
    out.push_str("  }\n  folder_exclude_patterns: {\n");
    for p in &proj.folder_exclude_patterns {
        out.push_str(&format!("    {}\n", lua_quote(p)));
    }
    out.push_str("  }\n  file_exclude_patterns: {\n");
    for p in &proj.file_exclude_patterns {
        out.push_str(&format!("    {}\n", lua_quote(p)));
    }
    out.push_str("  }\n}\n");
    std::fs::write(path, out)
}

pub const DEFAULT_SETTINGS_MOON: &str = r#"-- pyro settings (save with Ctrl+S to apply immediately)
{
  font_family: "Fira Code"
  font_size: 16.0
  line_height: 24.0
  tab_size: 4
  show_line_numbers: true
  show_menu_bar: true
  show_sidebar: true
  word_wrap: true
  check_update_on_startup: true
  color_scheme: "base16-ocean.dark"
  theme: "Pyro Dark"
  -- Linear RGB background color (Tango dark default)
  bg_r: 0.015
  bg_g: 0.017
  bg_b: 0.020
  -- Cursor RGB color
  cursor_r: 0.95
  cursor_g: 0.80
  cursor_b: 0.35
}
"#;

pub const DEFAULT_KEYBINDINGS_MOON: &str = r#"-- pyro key bindings (save with Ctrl+S to apply immediately)
-- Format: ["ctrl+shift+key"]: "command_name"
{
  ["ctrl+n"]: "new_tab"
  ["ctrl+w"]: "close_tab"
  ["ctrl+shift+t"]: "reopen_closed_tab"
  ["ctrl+o"]: "open"
  ["ctrl+shift+o"]: "term_file_selector:open"
  ["ctrl+alt+t"]: "ssh_terminal:open"
  ["ctrl+alt+f"]: "ftp_sftp:open"
  ["ctrl+s"]: "save"
  ["ctrl+shift+s"]: "save_as"
  ["ctrl+a"]: "select_all"
  ["ctrl+l"]: "select_line"
  ["ctrl+shift+k"]: "delete_line"
  ["ctrl+shift+d"]: "duplicate_line"
  ["ctrl+j"]: "join_lines"
  ["ctrl+enter"]: "insert_line_below"
  ["ctrl+shift+enter"]: "insert_line_above"
  ["ctrl+m"]: "jump_to_matching_bracket"
  ["ctrl+shift+m"]: "select_to_matching_bracket"
  ["ctrl+/"]: "toggle_comment"
  ["ctrl+z"]: "undo"
  ["ctrl+y"]: "redo"
  ["ctrl+shift+z"]: "redo"
  ["ctrl+u"]: "soft_undo"
  ["ctrl+shift+u"]: "soft_redo"
  ["ctrl+c"]: "copy"
  ["ctrl+x"]: "cut"
  ["ctrl+v"]: "paste"
  ["ctrl+shift+v"]: "paste_and_indent"
  ["ctrl+pagedown"]: "next_tab"
  ["ctrl+pageup"]: "prev_tab"
  ["ctrl+shift+pagedown"]: "move_tab_right"
  ["ctrl+shift+pageup"]: "move_tab_left"
  ["ctrl+tab"]: "next_tab"
  ["ctrl+home"]: "doc_start"
  ["ctrl+shift+home"]: "doc_start_select"
  ["ctrl+end"]: "doc_end"
  ["ctrl+shift+end"]: "doc_end_select"
  ["ctrl+shift+p"]: "command_palette"
  ["ctrl+p"]: "goto_anything"
  ["ctrl+r"]: "goto_symbol"
  ["ctrl+f"]: "find"
  ["ctrl+shift+f"]: "find_in_files"
  ["ctrl+h"]: "replace"
  ["ctrl+g"]: "goto_line"
  ["ctrl+d"]: "select_word"
  ["ctrl+shift+l"]: "split_selection_into_lines"
  ["ctrl+shift+j"]: "expand_selection_to_indentation"
  ["ctrl+shift+space"]: "expand_selection"
  ["ctrl+shift+["]: "fold_block"
  ["ctrl+shift+]"]: "unfold_block"
  ["ctrl+k ctrl+1"]: "fold_all_level_1"
  ["ctrl+k ctrl+2"]: "fold_all_level_2"
  ["ctrl+k ctrl+3"]: "fold_all_level_3"
  ["ctrl+k ctrl+4"]: "fold_all_level_4"
  ["ctrl+k ctrl+5"]: "fold_all_level_5"
  ["ctrl+k ctrl+6"]: "fold_all_level_6"
  ["ctrl+k ctrl+7"]: "fold_all_level_7"
  ["ctrl+k ctrl+8"]: "fold_all_level_8"
  ["ctrl+k ctrl+9"]: "fold_all_level_9"
  ["ctrl+k ctrl+j"]: "unfold_all"
  ["ctrl+t"]: "transpose"
  ["ctrl+]"]: "indent_lines"
  ["ctrl+["]: "unindent_lines"
  ["ctrl+\\"]: "split_right"
  ["ctrl+alt+\\"]: "split_down"
  ["ctrl+alt+left"]: "focus_prev_pane"
  ["ctrl+alt+right"]: "focus_next_pane"
  ["ctrl+alt+w"]: "close_pane"
  ["alt+f3"]: "select_all_occurrences"
  ["alt+q"]: "wrap_lines"
  ["ctrl+alt+m"]: "toggle_menu_bar"
  ["ctrl+b"]: "toggle_sidebar"
  ["ctrl+k ctrl+b"]: "toggle_sidebar"
  ["ctrl+k ctrl+u"]: "to_uppercase"
  ["ctrl+k ctrl+l"]: "to_lowercase"
  ["ctrl+k ctrl+t"]: "to_title_case"
  ["ctrl+k ctrl+k"]: "delete_to_line_end"
  ["ctrl+k ctrl+backspace"]: "delete_to_line_start"
  ["ctrl+k ctrl+c"]: "center_cursor"
  ["ctrl+k ctrl+d"]: "skip_and_select_next"
  ["ctrl+shift+up"]: "move_line_up"
  ["ctrl+shift+down"]: "move_line_down"
  ["alt+shift+up"]: "add_cursor_up"
  ["alt+shift+down"]: "add_cursor_down"
  ["ctrl+alt+up"]: "add_cursor_up"
  ["ctrl+alt+down"]: "add_cursor_down"
  ["alt+left"]: "jump_back"
  ["alt+right"]: "jump_forward"
  ["alt+1"]: "switch_tab_1"
  ["alt+2"]: "switch_tab_2"
  ["alt+3"]: "switch_tab_3"
  ["alt+4"]: "switch_tab_4"
  ["alt+5"]: "switch_tab_5"
  ["alt+6"]: "switch_tab_6"
  ["alt+7"]: "switch_tab_7"
  ["alt+8"]: "switch_tab_8"
  ["alt+9"]: "switch_tab_9"
  ["f9"]: "sort_lines"
  ["ctrl+f9"]: "sort_lines_case_sensitive"
  ["ctrl+f2"]: "toggle_bookmark"
  ["f2"]: "next_bookmark"
  ["shift+f2"]: "prev_bookmark"
  ["ctrl+shift+f2"]: "clear_bookmarks"
  ["ctrl+="]: "zoom_in"
  ["ctrl+-"]: "zoom_out"
  ["ctrl+0"]: "zoom_reset"
  ["alt+z"]: "toggle_word_wrap"
  ["f1"]: "help:context"
}
"#;

/// m2-02: the built-in default chords as ONE auditable table (context
/// `editor`). `default_keybindings_map()` is derived from it, and the
/// keybinding audit (`crate::keymap`) fails if a chord appears twice here or
/// if this table drifts from `DEFAULT_KEYBINDINGS_MOON` (the shipped file).
pub const DEFAULT_KEYBINDING_PAIRS: &[(&str, &str)] = &[
        ("ctrl+n", "new_tab"),
        ("ctrl+w", "close_tab"),
        ("ctrl+shift+t", "reopen_closed_tab"),
        ("ctrl+o", "open"),
        ("ctrl+shift+o", "term_file_selector:open"),
        ("ctrl+alt+t", "ssh_terminal:open"),
        ("ctrl+alt+f", "ftp_sftp:open"),
        ("ctrl+s", "save"),
        ("ctrl+shift+s", "save_as"),
        ("ctrl+a", "select_all"),
        ("ctrl+l", "select_line"),
        ("ctrl+shift+k", "delete_line"),
        ("ctrl+shift+d", "duplicate_line"),
        ("ctrl+j", "join_lines"),
        ("ctrl+enter", "insert_line_below"),
        ("ctrl+shift+enter", "insert_line_above"),
        ("ctrl+m", "jump_to_matching_bracket"),
        ("ctrl+shift+m", "select_to_matching_bracket"),
        ("ctrl+/", "toggle_comment"),
        ("ctrl+z", "undo"),
        ("ctrl+y", "redo"),
        ("ctrl+shift+z", "redo"),
        ("ctrl+u", "soft_undo"),
        ("ctrl+shift+u", "soft_redo"),
        ("ctrl+c", "copy"),
        ("ctrl+x", "cut"),
        ("ctrl+v", "paste"),
        ("ctrl+shift+v", "paste_and_indent"),
        ("ctrl+pagedown", "next_tab"),
        ("ctrl+pageup", "prev_tab"),
        ("ctrl+shift+pagedown", "move_tab_right"),
        ("ctrl+shift+pageup", "move_tab_left"),
        ("ctrl+tab", "next_tab"),
        ("ctrl+home", "doc_start"),
        ("ctrl+shift+home", "doc_start_select"),
        ("ctrl+end", "doc_end"),
        ("ctrl+shift+end", "doc_end_select"),
        ("ctrl+shift+p", "command_palette"),
        ("ctrl+p", "goto_anything"),
        ("ctrl+r", "goto_symbol"),
        ("ctrl+f", "find"),
        ("ctrl+shift+f", "find_in_files"),
        ("ctrl+h", "replace"),
        ("ctrl+g", "goto_line"),
        ("ctrl+d", "select_word"),
        ("ctrl+shift+l", "split_selection_into_lines"),
        ("ctrl+shift+j", "expand_selection_to_indentation"),
        ("ctrl+shift+space", "expand_selection"),
        ("ctrl+shift+[", "fold_block"),
        ("ctrl+shift+]", "unfold_block"),
        ("ctrl+k ctrl+1", "fold_all_level_1"),
        ("ctrl+k ctrl+2", "fold_all_level_2"),
        ("ctrl+k ctrl+3", "fold_all_level_3"),
        ("ctrl+k ctrl+4", "fold_all_level_4"),
        ("ctrl+k ctrl+5", "fold_all_level_5"),
        ("ctrl+k ctrl+6", "fold_all_level_6"),
        ("ctrl+k ctrl+7", "fold_all_level_7"),
        ("ctrl+k ctrl+8", "fold_all_level_8"),
        ("ctrl+k ctrl+9", "fold_all_level_9"),
        ("ctrl+k ctrl+j", "unfold_all"),
        ("ctrl+t", "transpose"),
        ("ctrl+]", "indent_lines"),
        ("ctrl+[", "unindent_lines"),
        // ed-17b2a: split view chords over the ed-17b1 commands. No
        // shift+punctuation chord for split-down (shift+\ is layout-
        // dependent), so down gets ctrl+alt+\\; panes cycle with
        // ctrl+alt+arrows and close with ctrl+alt+w.
        ("ctrl+\\", "split_right"),
        ("ctrl+alt+\\", "split_down"),
        ("ctrl+alt+left", "focus_prev_pane"),
        ("ctrl+alt+right", "focus_next_pane"),
        ("ctrl+alt+w", "close_pane"),
        ("alt+f3", "select_all_occurrences"),
        ("alt+q", "wrap_lines"),
        ("ctrl+alt+m", "toggle_menu_bar"),
        ("ctrl+b", "toggle_sidebar"),
        ("ctrl+k ctrl+b", "toggle_sidebar"),
        ("ctrl+k ctrl+u", "to_uppercase"),
        ("ctrl+k ctrl+l", "to_lowercase"),
        ("ctrl+k ctrl+t", "to_title_case"),
        ("ctrl+k ctrl+k", "delete_to_line_end"),
        ("ctrl+k ctrl+backspace", "delete_to_line_start"),
        ("ctrl+k ctrl+c", "center_cursor"),
        ("ctrl+k ctrl+d", "skip_and_select_next"),
        ("ctrl+shift+up", "move_line_up"),
        ("ctrl+shift+down", "move_line_down"),
        ("alt+shift+up", "add_cursor_up"),
        ("alt+shift+down", "add_cursor_down"),
        ("ctrl+alt+up", "add_cursor_up"),
        ("ctrl+alt+down", "add_cursor_down"),
        ("alt+left", "jump_back"),
        ("alt+right", "jump_forward"),
        ("alt+1", "switch_tab_1"),
        ("alt+2", "switch_tab_2"),
        ("alt+3", "switch_tab_3"),
        ("alt+4", "switch_tab_4"),
        ("alt+5", "switch_tab_5"),
        ("alt+6", "switch_tab_6"),
        ("alt+7", "switch_tab_7"),
        ("alt+8", "switch_tab_8"),
        ("alt+9", "switch_tab_9"),
        ("f9", "sort_lines"),
        ("ctrl+f9", "sort_lines_case_sensitive"),
        ("ctrl+f2", "toggle_bookmark"),
        ("f2", "next_bookmark"),
        ("shift+f2", "prev_bookmark"),
        ("ctrl+shift+f2", "clear_bookmarks"),
        ("ctrl+=", "zoom_in"),
        ("ctrl+-", "zoom_out"),
        ("ctrl+0", "zoom_reset"),
        ("alt+z", "toggle_word_wrap"),
        ("f1", "help:context"),
];

pub fn default_keybindings_map() -> HashMap<String, String> {
    DEFAULT_KEYBINDING_PAIRS
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn exe_dir_file(name: &str) -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            return dir.join(name);
        }
    }
    PathBuf::from(name)
}

pub fn settings_file_path() -> PathBuf {
    exe_dir_file("pyro_settings.moon")
}

pub fn legacy_settings_lua_path() -> PathBuf {
    exe_dir_file("pyro_settings.lua")
}

pub fn ensure_settings_file() -> std::io::Result<PathBuf> {
    let path = settings_file_path();
    if !path.exists() {
        std::fs::write(&path, DEFAULT_SETTINGS_MOON)?;
    }
    Ok(path)
}

pub fn save_settings_file(cfg: &PyroConfig) -> std::io::Result<()> {
    let content = format!(
        r#"-- pyro settings (save with Ctrl+S to apply immediately)
{{
  font_family: {}
  font_size: {}
  line_height: {}
  tab_size: {}
  show_line_numbers: {}
  show_menu_bar: {}
  show_sidebar: {}
  word_wrap: {}
  check_update_on_startup: {}
  color_scheme: {}
  theme: {}
  -- Linear RGB background color (Tango dark default)
  bg_r: {}
  bg_g: {}
  bg_b: {}
  -- Cursor RGB color
  cursor_r: {}
  cursor_g: {}
  cursor_b: {}
  plugin_index_ttl_hours: {}
  plugin_auto_update: {}
}}
"#,
        lua_quote(&cfg.font_family),
        cfg.font_size,
        cfg.line_height,
        cfg.tab_size,
        cfg.show_line_numbers,
        cfg.show_menu_bar,
        cfg.show_sidebar,
        cfg.word_wrap,
        cfg.check_update_on_startup,
        lua_quote(&cfg.color_scheme),
        lua_quote(&cfg.theme),
        cfg.bg_color[0],
        cfg.bg_color[1],
        cfg.bg_color[2],
        cfg.cursor_color[0],
        cfg.cursor_color[1],
        cfg.cursor_color[2],
        cfg.plugin_index_ttl_hours,
        cfg.plugin_auto_update,
    );
    std::fs::write(settings_file_path(), content)
}

pub fn keybindings_file_path() -> PathBuf {
    exe_dir_file("pyro_keybindings.moon")
}

pub fn legacy_keybindings_lua_path() -> PathBuf {
    exe_dir_file("pyro_keybindings.lua")
}

pub fn ensure_keybindings_file() -> std::io::Result<PathBuf> {
    let path = keybindings_file_path();
    if !path.exists() {
        std::fs::write(&path, DEFAULT_KEYBINDINGS_MOON)?;
    }
    Ok(path)
}

#[derive(Clone, Debug)]
pub struct SessionTab {
    pub path: Option<String>,
    pub dirty: bool,
    pub cursor_line: usize,
    pub cursor_col: usize,
    pub content: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct SessionState {
    pub active_tab: usize,
    pub last_dir: Option<String>,
    pub project_file: Option<String>,
    pub folders: Vec<String>,
    /// ed-18: persisted recent-files MRU (most-recent first, capped).
    /// Rebuilt through RecentFiles::from_saved, which prunes missing entries.
    pub recent_files: Vec<String>,
    pub tabs: Vec<SessionTab>,
}

pub fn session_file_path() -> PathBuf {
    exe_dir_file("pyro_session.lua")
}

pub fn plugins_dir_path() -> PathBuf {
    exe_dir_file("plugins")
}

pub fn cache_dir_path() -> PathBuf {
    exe_dir_file("cache")
}

#[allow(dead_code)]
pub fn plugins_builtin_dir_path() -> PathBuf {
    plugins_dir_path().join("builtin")
}

#[allow(dead_code)]
pub fn plugins_installed_dir_path() -> PathBuf {
    plugins_dir_path().join("installed")
}

#[allow(dead_code)]
pub fn plugins_local_dir_path() -> PathBuf {
    plugins_dir_path().join("local")
}

pub fn ensure_default_plugins() -> std::io::Result<()> {
    ensure_plugins_in_dir(&plugins_dir_path())
}

pub(crate) fn ensure_plugins_in_dir(dir: &std::path::Path) -> std::io::Result<()> {
    let builtin_dir = dir.join("builtin");
    let installed_dir = dir.join("installed");
    let local_dir = dir.join("local");
    std::fs::create_dir_all(&builtin_dir)?;
    std::fs::create_dir_all(&installed_dir)?;
    std::fs::create_dir_all(&local_dir)?;

    let bundled: &[(&str, &str, &str, &str)] = &[
        (
            "term_file_selector",
            "term_file_selector.moon",
            include_str!("../plugins/term_file_selector.moon"),
            include_str!("../plugins/term_file_selector.pyro-plugin.moon"),
        ),
        (
            "ssh_terminal",
            "ssh_terminal.moon",
            include_str!("../plugins/ssh_terminal.moon"),
            include_str!("../plugins/ssh_terminal.pyro-plugin.moon"),
        ),
        (
            "ftp_sftp",
            "ftp_sftp.moon",
            include_str!("../plugins/ftp_sftp.moon"),
            include_str!("../plugins/ftp_sftp.pyro-plugin.moon"),
        ),
        (
            "tui_chart_demo",
            "tui_chart_demo.moon",
            include_str!("../plugins/tui_chart_demo.moon"),
            include_str!("../plugins/tui_chart_demo.pyro-plugin.moon"),
        ),
    ];

    // Migrate legacy root plugins/* entries without overwriting user customizations.
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if matches!(fname, "builtin" | "installed" | "local" | "cache" | "plugins.lock")
                || fname.starts_with('.')
            {
                continue;
            }
            if let Some(&(_, _, bundled_src, _)) = bundled.iter().find(|&&(_, f, _, _)| f == fname) {
                let existing = std::fs::read_to_string(&path).unwrap_or_default();
                let is_unmodified_bundled = existing == bundled_src
                    || existing.contains("pyro.tui.line_v")
                    || existing.contains("pyro.tui.write");
                if is_unmodified_bundled {
                    let _ = std::fs::remove_file(&path);
                } else {
                    let dst = local_dir.join(fname);
                    if !dst.exists() {
                        let _ = std::fs::rename(&path, &dst);
                    }
                }
            } else {
                let dst = local_dir.join(fname);
                if !dst.exists() {
                    let _ = std::fs::rename(&path, &dst);
                }
            }
        }
    }

    // Write/refresh core bundled plugins under plugins/builtin/<name>/{init.moon,pyro-plugin.moon}
    for &(pkg_name, _, src, manifest_src) in bundled {
        let pkg_dir = builtin_dir.join(pkg_name);
        std::fs::create_dir_all(&pkg_dir)?;
        let init_path = pkg_dir.join("init.moon");
        let need_write = match std::fs::read_to_string(&init_path) {
            Ok(existing) => existing != src,
            Err(_) => true,
        };
        if need_write {
            std::fs::write(&init_path, src)?;
        }
        let manifest_path = pkg_dir.join("pyro-plugin.moon");
        let need_manifest = match std::fs::read_to_string(&manifest_path) {
            Ok(existing) => existing != manifest_src,
            Err(_) => true,
        };
        if need_manifest {
            std::fs::write(&manifest_path, manifest_src)?;
        }
    }
    Ok(())
}

pub fn syntax_dir_path() -> PathBuf {
    exe_dir_file("syntax")
}

pub fn themes_dir_path() -> PathBuf {
    exe_dir_file("themes")
}

pub fn lua_quote(s: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\{:03}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Serializes a session to the portable Lua table text written to
/// `pyro_session.lua`. Split from `save_session_file` so the exact bytes that
/// a restart re-parses (`LuaVm::load_session`) are unit-testable pure logic.
pub fn session_file_text(session: &SessionState) -> String {
    use std::fmt::Write as _;
    let mut out = String::from("-- pyro portable session state\nreturn {\n");
    let _ = writeln!(out, "    active_tab = {},", session.active_tab);
    if let Some(dir) = &session.last_dir {
        let _ = writeln!(out, "    last_dir = {},", lua_quote(dir));
    }
    if let Some(pf) = &session.project_file {
        let _ = writeln!(out, "    project_file = {},", lua_quote(pf));
    }
    out.push_str("    folders = {\n");
    for f in &session.folders {
        let _ = writeln!(out, "        {},", lua_quote(f));
    }
    out.push_str("    },\n");
    out.push_str("    recent_files = {\n");
    for f in &session.recent_files {
        let _ = writeln!(out, "        {},", lua_quote(f));
    }
    out.push_str("    },\n");
    out.push_str("    tabs = {\n");
    for tab in &session.tabs {
        out.push_str("        {\n");
        if let Some(p) = &tab.path {
            let _ = writeln!(out, "            path = {},", lua_quote(p));
        }
        let _ = writeln!(out, "            dirty = {},", tab.dirty);
        let _ = writeln!(out, "            cursor_line = {},", tab.cursor_line);
        let _ = writeln!(out, "            cursor_col = {},", tab.cursor_col);
        if let Some(content) = &tab.content {
            let _ = writeln!(out, "            content = {},", lua_quote(content));
        }
        out.push_str("        },\n");
    }
    out.push_str("    },\n}\n");
    out
}

pub fn save_session_file(session: &SessionState) -> std::io::Result<()> {
    std::fs::write(session_file_path(), session_file_text(session))
}

// ---------------------------------------------------------------------------
// win-01a: main-window geometry persistence.
//
// The geometry lives in its own generated file next to the executable (same
// file family as pyro_session.lua / pyro_settings.moon). It is a strict,
// pyro-written single-table format parsed in plain Rust (no Lua round-trip),
// so the exact bytes a restart consumes are unit-testable pure logic.
// ---------------------------------------------------------------------------

/// Debounce for move/resize persistence: nothing is written while the OS is
/// still emitting events; one save lands after this much quiet time.
pub const WINDOW_GEOMETRY_DEBOUNCE_MS: u128 = 500;

/// Physical-pixel geometry of the monitor a window last lived on.
#[derive(Clone, Debug, PartialEq)]
pub struct MonitorGeometry {
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub scale: f64,
}

/// Main-window placement. `x`/`y` are the OUTER (frame) top-left in physical
/// pixels, `w`/`h` the inner (client) size in physical pixels. While the
/// window is maximized the NORMAL rect is kept (`maximized` carries the
/// state) so un-maximizing later restores the size the window had before it
/// was maximized. `x == 0 && y == 0` doubles as "position unknown" (Wayland
/// reports no positions) and skips position restore.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowGeometry {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub maximized: bool,
    pub monitor: Option<MonitorGeometry>,
}

pub fn window_file_path() -> PathBuf {
    exe_dir_file("pyro_window.moon")
}

/// The exact text written to `pyro_window.moon` (pure; `parse_window_geometry`
/// is its inverse on any value this function produces).
pub fn window_geometry_text(g: &WindowGeometry) -> String {
    let mut out =
        String::from("-- pyro window geometry (auto-generated; delete to reset)\n{\n");
    out.push_str(&format!(
        "  x: {}\n  y: {}\n  w: {}\n  h: {}\n  maximized: {}\n",
        g.x, g.y, g.w, g.h, g.maximized
    ));
    if let Some(m) = &g.monitor {
        out.push_str("  monitor: {\n");
        out.push_str(&format!(
            "    name: {}\n    x: {}\n    y: {}\n    w: {}\n    h: {}\n    scale: {}\n  }}\n",
            lua_quote(&m.name),
            m.x,
            m.y,
            m.w,
            m.h,
            m.scale
        ));
    }
    out.push_str("}\n");
    out
}

/// Inverse of `lua_quote`'s escaping (`\\` `\"` `\n` `\r` `\t`, `\ddd` for
/// control bytes); anything else inside an escape is a parse error.
fn unquote_lua_string(s: &str) -> Option<String> {
    let s = s.trim();
    let inner = s.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(inner.len());
    let mut it = inner.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next()? {
            '\\' => out.push('\\'),
            '"' => out.push('"'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            d @ ('0'..='9') => {
                let d2 = it.next()?;
                let d3 = it.next()?;
                let v: u32 = format!("{d}{d2}{d3}").parse().ok()?;
                out.push(char::from_u32(v)?);
            }
            _ => return None,
        }
    }
    Some(out)
}

fn parse_f64(v: &str) -> Option<f64> {
    let v: f64 = v.trim().parse().ok()?;
    (v.is_finite() && v > 0.0).then_some(v)
}

/// Parse a file produced by `window_geometry_text`. Anything malformed —
/// missing/invalid keys, a zero-size window, a corrupted non-positive
/// monitor scale — yields `None` so startup falls back to defaults rather
/// than trusting a half-readable placement.
pub fn parse_window_geometry(text: &str) -> Option<WindowGeometry> {
    let (mut x, mut y, mut w, mut h, mut maximized) =
        (None, None, None, None, None);
    let (mut mname, mut mx, mut my, mut mw, mut mh, mut mscale) =
        (None, None, None, None, None, None);
    let mut in_monitor = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("--") {
            continue;
        }
        if line == "{" {
            continue;
        }
        if line == "monitor: {" {
            in_monitor = true;
            continue;
        }
        if line == "}" {
            in_monitor = false;
            continue;
        }
        // Split on the FIRST colon only: quoted values may contain colons.
        let (key, val) = line.split_once(':')?;
        let (key, val) = (key.trim(), val.trim());
        if in_monitor {
            match key {
                "name" => mname = Some(unquote_lua_string(val)?),
                "x" => mx = Some(val.parse().ok()?),
                "y" => my = Some(val.parse().ok()?),
                "w" => mw = Some(val.parse().ok()?),
                "h" => mh = Some(val.parse().ok()?),
                "scale" => mscale = Some(parse_f64(val)?),
                _ => {}
            }
        } else {
            match key {
                "x" => x = Some(val.parse().ok()?),
                "y" => y = Some(val.parse().ok()?),
                "w" => w = Some(val.parse().ok()?),
                "h" => h = Some(val.parse().ok()?),
                "maximized" => {
                    maximized = Some(match val {
                        "true" => true,
                        "false" => false,
                        _ => return None,
                    })
                }
                _ => {}
            }
        }
    }
    let (x, y, w, h, maximized) = (x?, y?, w?, h?, maximized?);
    if w == 0 || h == 0 {
        return None;
    }
    let monitor = if mname.is_some() || mx.is_some() {
        Some(MonitorGeometry {
            name: mname?,
            x: mx?,
            y: my?,
            w: mw?,
            h: mh?,
            scale: mscale?,
        })
    } else {
        None
    };
    Some(WindowGeometry { x, y, w, h, maximized, monitor })
}

pub fn save_window_geometry(g: &WindowGeometry) -> std::io::Result<()> {
    std::fs::write(window_file_path(), window_geometry_text(g))
}

pub fn load_window_geometry() -> Option<WindowGeometry> {
    std::fs::read_to_string(window_file_path())
        .ok()
        .and_then(|t| parse_window_geometry(&t))
}

/// Pure debounce decision for the geometry tick: persist only when a live
/// snapshot exists, differs from the last file on disk, and `elapsed_ms`
/// (time since the most recent move/resize event) has settled for at least
/// `WINDOW_GEOMETRY_DEBOUNCE_MS`. Close/blur paths bypass this and save.
pub fn window_geometry_save_due(
    candidate: Option<&WindowGeometry>,
    last_saved: Option<&WindowGeometry>,
    elapsed_ms: Option<u128>,
) -> bool {
    let Some(c) = candidate else {
        return false;
    };
    if last_saved == Some(c) {
        return false;
    }
    matches!(elapsed_ms, Some(ms) if ms >= WINDOW_GEOMETRY_DEBOUNCE_MS)
}

/// Fold a live window snapshot into the previously known geometry. While the
/// window is maximized the previous NORMAL rect is kept — its current frame
/// is the maximized one, and the moment it is un-maximized a Resized event
/// arrives and records the real normal rect again. `outer_pos == None` means
/// the platform reports no position (Wayland): the previous x/y survives.
pub fn merge_window_geometry(
    prev: Option<&WindowGeometry>,
    outer_pos: Option<(i32, i32)>,
    inner: (u32, u32),
    maximized: bool,
    monitor: Option<MonitorGeometry>,
) -> WindowGeometry {
    let (x, y, w, h) = if maximized {
        match prev {
            Some(p) => (p.x, p.y, p.w, p.h),
            None => (outer_pos.unwrap_or((0, 0)).0, outer_pos.unwrap_or((0, 0)).1, inner.0, inner.1),
        }
    } else {
        let (x, y) = outer_pos.or_else(|| prev.map(|p| (p.x, p.y))).unwrap_or((0, 0));
        (x, y, inner.0, inner.1)
    };
    WindowGeometry { x, y, w, h, maximized, monitor }
}

// ---------------------------------------------------------------------------
// win-01b: never restore onto a lost display (pure placement fitting).
//
// `fit_to_monitors` validates a saved placement against the monitors that
// are connected right now. Everything is physical pixels, matching what
// winit reports at startup (monitor rects on Wayland are unavailable — the
// caller then passes an empty list and the saved placement passes through
// untouched). Popup TUI windows are NEVER position-remembered (user
// decision); `popup_tui_position` centers each one over the main window so
// it always lands on the monitor the main window is on.
// ---------------------------------------------------------------------------

/// Minimum title-bar patch (px) that must be visible on some current
/// monitor before a saved position is trusted.
pub const TITLEBAR_VISIBLE_MIN: (i32, i32) = (100, 40);

/// A saved placement after validation against live monitors. `x`/`y` stay
/// the OUTER top-left in physical px (`(0,0)` keeps its "position unknown"
/// meaning), `w`/`h` the inner size, `maximized` passes straight through.
/// `moved` is true when the saved rect was recentred/clamped.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowPlacement {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub maximized: bool,
    pub moved: bool,
}

/// Plain integer rectangle helpers (private to this layer).
#[derive(Clone, Copy, Debug, PartialEq)]
struct PxRect {
    x: i32,
    y: i32,
    w: u32,
    h: u32,
}

impl PxRect {
    fn monitor(m: &MonitorGeometry) -> Self {
        PxRect { x: m.x, y: m.y, w: m.w, h: m.h }
    }
    fn intersection(&self, o: &PxRect) -> Option<PxRect> {
        let x0 = self.x.max(o.x);
        let y0 = self.y.max(o.y);
        let x1 = (self.x + self.w as i32).min(o.x + o.w as i32);
        let y1 = (self.y + self.h as i32).min(o.y + o.h as i32);
        if x1 > x0 && y1 > y0 {
            Some(PxRect { x: x0, y: y0, w: (x1 - x0) as u32, h: (y1 - y0) as u32 })
        } else {
            None
        }
    }
    fn area(&self) -> i64 {
        self.w as i64 * self.h as i64
    }
}

/// True when at least a TITLEBAR_VISIBLE_MIN patch (or the whole, smaller,
/// title strip) of `rect`'s title bar sits inside some monitor.
fn title_visible(rect: &PxRect, monitors: &[MonitorGeometry]) -> bool {
    let strip_h = rect.h.min(TITLEBAR_VISIBLE_MIN.1 as u32);
    let need_w = rect.w.min(TITLEBAR_VISIBLE_MIN.0 as u32);
    let strip = PxRect { x: rect.x, y: rect.y, w: rect.w, h: strip_h };
    monitors.iter().any(|m| {
        strip
            .intersection(&PxRect::monitor(m))
            .is_some_and(|i| i.w >= need_w && i.h >= strip_h)
    })
}

/// Squared distance from `r`'s center to `m` (0 when the center is inside).
/// Used to pick the monitor nearest a rect that must be rescued.
fn monitor_distance(r: &PxRect, m: &PxRect) -> i64 {
    let cx = r.x + r.w as i32 / 2;
    let cy = r.y + r.h as i32 / 2;
    let dx = (m.x - cx).max(cx - (m.x + m.w as i32)).max(0) as i64;
    let dy = (m.y - cy).max(cy - (m.y + m.h as i32)).max(0) as i64;
    dx * dx + dy * dy
}

fn nearest_monitor<'a>(r: &PxRect, monitors: &'a [MonitorGeometry]) -> &'a MonitorGeometry {
    monitors
        .iter()
        .min_by_key(|m| monitor_distance(r, &PxRect::monitor(m)))
        .expect("non-empty")
}

fn scale_size(v: u32, ratio: f64) -> u32 {
    if !ratio.is_finite() || ratio <= 0.0 {
        return v.max(1);
    }
    ((v as f64 * ratio).round().max(1.0)) as u32
}

fn scale_offset(v: i32, ratio: f64) -> i32 {
    if !ratio.is_finite() || ratio <= 0.0 {
        return v;
    }
    (v as f64 * ratio).round() as i32
}

fn center_on(m: &MonitorGeometry, w: u32, h: u32) -> (i32, i32) {
    (
        m.x + ((m.w.saturating_sub(w) / 2) as i32),
        m.y + ((m.h.saturating_sub(h) / 2) as i32),
    )
}

/// Clamp `rect` so it lies fully inside `home`, shrinking first. Returns
/// (x, y, w, h).
fn fit_inside(m: &MonitorGeometry, rect: PxRect) -> (i32, i32, u32, u32) {
    let w = rect.w.min(m.w).max(1);
    let h = rect.h.min(m.h).max(1);
    let x = rect.x.clamp(m.x, m.x + (m.w.saturating_sub(w)) as i32);
    let y = rect.y.clamp(m.y, m.y + (m.h.saturating_sub(h)) as i32);
    (x, y, w, h)
}

/// Validate a saved placement against the currently connected monitors.
///
/// * Saved monitor still connected (matched by name): the saved rect is
///   re-anchored onto that monitor's CURRENT rect (so rearranging monitors
///   left<->right follows the display it was saved on) and rescaled when
///   its scale factor changed. A visible result is kept as-is except for
///   clamping into the landing monitor (resolution-shrink rescue).
/// * Saved monitor gone: the raw coordinates are never trusted — the
///   window is centered on the primary monitor (or the one nearest the old
///   rect when no primary is flagged), rescaled to that monitor, and its
///   size clamped to it.
/// * No monitor recorded: keep the raw position while its title bar is
///   still visible on some monitor, else rescue like the lost-monitor case.
/// * No monitors reported at all (Wayland) or the `(0,0)` position-unknown
///   sentinel: pass through untouched and let the WM place the window.
///
/// `maximized` always restores as maximized — on the chosen monitor, since
/// a maximized window simply fills it.
pub fn fit_to_monitors(
    saved: &WindowGeometry,
    monitors: &[MonitorGeometry],
    primary: Option<usize>,
) -> WindowPlacement {
    let pass = WindowPlacement {
        x: saved.x,
        y: saved.y,
        w: saved.w,
        h: saved.h,
        maximized: saved.maximized,
        moved: false,
    };
    // Nothing to validate against / nothing to place: trust the WM.
    if monitors.is_empty() || (saved.x == 0 && saved.y == 0) {
        return pass;
    }
    let saved_rect = PxRect { x: saved.x, y: saved.y, w: saved.w, h: saved.h };
    let primary: Option<&MonitorGeometry> = match primary {
        Some(i) if i < monitors.len() => Some(&monitors[i]),
        _ => None,
    };
    // Rescue: center on primary (else nearest the old rect), rescaled to
    // that monitor's scale and clamped to its size.
    let rescue = |target: &MonitorGeometry, from_scale: Option<f64>| -> WindowPlacement {
        let ratio = match from_scale {
            Some(fs) if fs > 0.0 => target.scale / fs,
            _ => 1.0,
        };
        let w = scale_size(saved.w, ratio).min(target.w).max(1);
        let h = scale_size(saved.h, ratio).min(target.h).max(1);
        let (x, y) = center_on(target, w, h);
        WindowPlacement { x, y, w, h, maximized: saved.maximized, moved: true }
    };

    match (&saved.monitor, saved.monitor.as_ref().and_then(|sm| monitors.iter().find(|m| m.name == sm.name))) {
        // Saved monitor still connected: re-anchor onto its CURRENT rect.
        (Some(sm), Some(m)) => {
            let ratio = if sm.scale > 0.0 { m.scale / sm.scale } else { 1.0 };
            let rect = PxRect {
                x: m.x + scale_offset(saved.x - sm.x, ratio),
                y: m.y + scale_offset(saved.y - sm.y, ratio),
                w: scale_size(saved.w, ratio).min(m.w).max(1),
                h: scale_size(saved.h, ratio).min(m.h).max(1),
            };
            if title_visible(&rect, monitors) {
                // Landing monitor = the one the title strip sits on.
                let landing = monitors
                    .iter()
                    .filter_map(|mm| Some((rect.intersection(&PxRect::monitor(mm))?.area(), mm)))
                    .max_by_key(|(a, _)| *a)
                    .map(|(_, mm)| mm)
                    .unwrap_or(m);
                let (x, y, w, h) = fit_inside(landing, rect);
                WindowPlacement {
                    x,
                    y,
                    w,
                    h,
                    maximized: saved.maximized,
                    moved: (x, y, w, h) != (saved.x, saved.y, saved.w, saved.h),
                }
            } else {
                // Rearranged off-screen or shrunk away: home on the same
                // (still connected) monitor.
                rescue(m, Some(sm.scale))
            }
        }
        // Saved monitor unplugged/renamed: never restore raw coordinates.
        (Some(sm), None) => {
            let target = primary.unwrap_or_else(|| nearest_monitor(&saved_rect, monitors));
            rescue(target, Some(sm.scale))
        }
        // No monitor recorded (e.g. written before win-01a): trust the raw
        // position only while its title bar is provably on screen.
        (None, _) => {
            if title_visible(&saved_rect, monitors) {
                let landing = monitors
                    .iter()
                    .filter_map(|mm| Some((saved_rect.intersection(&PxRect::monitor(mm))?.area(), mm)))
                    .max_by_key(|(a, _)| *a)
                    .map(|(_, mm)| mm);
                match landing {
                    Some(mm) => {
                        let (x, y, w, h) = fit_inside(mm, saved_rect);
                        WindowPlacement {
                            x,
                            y,
                            w,
                            h,
                            maximized: saved.maximized,
                            moved: (x, y, w, h) != (saved.x, saved.y, saved.w, saved.h),
                        }
                    }
                    None => {
                        let target = primary.unwrap_or_else(|| nearest_monitor(&saved_rect, monitors));
                        rescue(target, None)
                    }
                }
            } else {
                let target = primary.unwrap_or_else(|| nearest_monitor(&saved_rect, monitors));
                rescue(target, None)
            }
        }
    }
}

/// Popup TUI placement: center a popup of `popup` physical px over the main
/// window's OUTER rect (also physical px). A popup larger than the main
/// window simply overhangs it symmetrically — never clamped, because the
/// main window is always on a live monitor and overhang stays on-display far
/// more often than a corner push would.
pub fn popup_tui_position(
    main: (i32, i32, u32, u32),
    popup: (u32, u32),
) -> (i32, i32) {
    (
        main.0 + (main.2 as i32 - popup.0 as i32) / 2,
        main.1 + (main.3 as i32 - popup.1 as i32) / 2,
    )
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn h05_fit_to_monitors_empty_and_unplugged_never_panics() {
        // h-05 panic audit: nearest_monitor()'s `.expect("non-empty")` is only
        // reachable past fit_to_monitors' empty-monitors guard. Headless/Wayland
        // report no monitors at all: window restore must pass through, never rescue.
        let saved = WindowGeometry {
            x: 500,
            y: 400,
            w: 800,
            h: 600,
            maximized: false,
            monitor: Some(MonitorGeometry {
                name: "gone".into(),
                x: 0,
                y: 0,
                w: 1920,
                h: 1080,
                scale: 1.0,
            }),
        };
        // No monitors at all: pass through untouched, no rescue attempt.
        let p = fit_to_monitors(&saved, &[], None);
        assert_eq!((p.x, p.y, p.w, p.h), (500, 400, 800, 600));
        assert!(!p.moved);
        // Recorded monitor unplugged, one different monitor present: rescued
        // onto it (this is the branch whose expect sits on nearest_monitor).
        let here =
            MonitorGeometry { name: "eDP-1".into(), x: 0, y: 0, w: 1024, h: 768, scale: 1.0 };
        let p2 = fit_to_monitors(&saved, &[here.clone()], None);
        assert!(p2.moved);
        // (0,0) position-unknown sentinel: pass through even with monitors up.
        let sentinel = WindowGeometry { x: 0, y: 0, ..saved };
        let p3 = fit_to_monitors(&sentinel, &[here], None);
        assert_eq!((p3.x, p3.y), (0, 0));
        assert!(!p3.moved);
    }

    #[test]
    fn test_lua_quote_escapes_and_session_text_shape() {
        // ed-10: session content flows through lua_quote; anything that could
        // terminate the Lua string or smuggle raw control bytes must be escaped.
        assert_eq!(lua_quote("plain/path.txt"), "\"plain/path.txt\"");
        assert_eq!(lua_quote("a\"b\\c"), "\"a\\\"b\\\\c\"");
        assert_eq!(lua_quote("x\ny\rz\tw"), "\"x\\ny\\rz\\tw\"");
        assert_eq!(lua_quote("bell\u{7}"), "\"bell\\007\"");
        assert_eq!(lua_quote("nul\u{0}x"), "\"nul\\000x\"");
        // Exactly-3-digit decimal escapes: a following digit cannot be swallowed.
        assert_eq!(lua_quote("\u{1}5"), "\"\\0015\"");
        assert_eq!(lua_quote("한글 \u{1F389}"), "\"한글 \u{1F389}\"");

        // Session text keeps the one-tab-per-Lua-entry shape even with hostile content.
        let s = SessionState {
            active_tab: 0,
            last_dir: None,
            project_file: None,
            folders: vec![],
            recent_files: vec![],
            tabs: vec![SessionTab {
                path: Some("we\"ird.txt".into()),
                dirty: true,
                cursor_line: 1,
                cursor_col: 2,
                content: Some("line1\nline2".into()),
            }],
        };
        let text = session_file_text(&s);
        assert!(text.starts_with("-- pyro portable session state\nreturn {\n"));
        let content_line = text
            .lines()
            .find(|l| l.trim().starts_with("content ="))
            .expect("content key present");
        assert_eq!(
            content_line.trim(),
            "content = \"line1\\nline2\",",
            "content must be one escaped line"
        );
        assert!(text.contains("path = \"we\\\"ird.txt\","));
    }

    #[test]
    fn test_zoom_font_clamping_and_reset() {
        let mut cfg = PyroConfig::default();
        assert_eq!(cfg.font_size, 16.0);
        cfg.zoom_font(Some(2.0));
        assert_eq!(cfg.font_size, 18.0);
        assert_eq!(cfg.line_height, 27.0);
        cfg.zoom_font(Some(100.0));
        assert_eq!(cfg.font_size, 36.0);
        cfg.zoom_font(Some(-100.0));
        assert_eq!(cfg.font_size, 9.0);
        cfg.zoom_font(None);
        assert_eq!((cfg.font_size, cfg.line_height), (16.0, 24.0));
    }

    #[test]
    fn test_ensure_default_plugins_installs_all_three() {
        let dir = std::env::temp_dir().join(format!("pyro_test_1st_plugins_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Seed stale bundled ssh_terminal.moon, user-modified ftp_sftp.moon, and custom my_macro.moon
        std::fs::write(dir.join("ssh_terminal.moon"), "pyro.tui.write 0,0,'old'").unwrap();
        std::fs::write(dir.join("ftp_sftp.moon"), "-- user customized").unwrap();
        std::fs::write(dir.join("my_macro.moon"), "_my_macro = true").unwrap();

        ensure_plugins_in_dir(&dir).unwrap();
        assert!(dir.join("builtin/term_file_selector/init.moon").exists());
        let ssh_src = std::fs::read_to_string(dir.join("builtin/ssh_terminal/init.moon")).unwrap();
        let ftp_src = std::fs::read_to_string(dir.join("builtin/ftp_sftp/init.moon")).unwrap();
        assert!(ssh_src.contains("Press [r] or [Enter] to reconnect"));
        assert!(ftp_src.contains("prompt_mode") && ftp_src.contains("15~"));

        // Stale unmodified bundled ssh_terminal.moon removed from root; user files protected in local/
        assert!(!dir.join("ssh_terminal.moon").exists());
        assert_eq!(
            std::fs::read_to_string(dir.join("local/ftp_sftp.moon")).unwrap(),
            "-- user customized"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("local/my_macro.moon")).unwrap(),
            "_my_macro = true"
        );
        assert!(dir.join("installed").is_dir());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn win_geom_full() -> WindowGeometry {
        WindowGeometry {
            x: -1234,
            y: 60,
            w: 1546,
            h: 872,
            maximized: false,
            monitor: Some(MonitorGeometry {
                name: "SyncMaster 27\" (DP-1) \\ \u{1}5\t한글".into(),
                x: 0,
                y: -1080,
                w: 3840,
                h: 2160,
                scale: 1.25,
            }),
        }
    }

    #[test]
    fn test_window_geometry_text_roundtrips_hostile_names() {
        // The file a restart parses must reproduce every field byte-exactly,
        // including quotes, backslashes, escapes a following digit could
        // swallow (\0015), tabs, unicode, negative coords, fractional scale.
        let g = win_geom_full();
        let text = window_geometry_text(&g);
        assert_eq!(parse_window_geometry(&text), Some(g.clone()));

        let g2 = WindowGeometry {
            maximized: true,
            monitor: Some(MonitorGeometry {
                name: "\\\\.\\DISPLAY2".into(),
                x: 1920,
                y: 0,
                w: 1920,
                h: 1200,
                scale: 1.0,
            }),
            ..g
        };
        assert_eq!(parse_window_geometry(&window_geometry_text(&g2)), Some(g2));

        // Odd-but-valid scales keep full f64 roundtrip precision.
        let g3 = WindowGeometry {
            monitor: Some(MonitorGeometry { scale: 1.7976931348623157e-3, ..g.monitor.clone().unwrap() }),
            ..g
        };
        assert_eq!(parse_window_geometry(&window_geometry_text(&g3)), Some(g3));

        // Monitor is optional (headless/undetectable): text without the block
        // parses back with monitor == None.
        let g4 = WindowGeometry { monitor: None, maximized: true, ..g };
        assert_eq!(parse_window_geometry(&window_geometry_text(&g4)), Some(g4));
    }

    #[test]
    fn test_parse_window_geometry_rejects_malformed() {
        let good = window_geometry_text(&win_geom_full());
        assert!(parse_window_geometry("").is_none(), "empty file");
        assert!(parse_window_geometry("garbage").is_none());
        assert!(parse_window_geometry("{\n  x: 1\n  y: 2\n  w: 10\n  h: 10\n}\n").is_none(), "no maximized");
        assert!(parse_window_geometry("{\n  x: 1\n  y: 2\n  w: 0\n  h: 10\n  maximized: false\n}\n").is_none(), "zero width");
        assert!(parse_window_geometry("{\n  x: 1\n  y: 2\n  w: 10\n  h: 10\n  maximized: maybe\n}\n").is_none(), "bad bool");
        assert!(parse_window_geometry("{\n  x: a\n  y: 2\n  w: 10\n  h: 10\n  maximized: false\n}\n").is_none(), "bad int");
        assert!(parse_window_geometry(&good.replace("scale: 1.25", "scale: -2")).is_none(), "non-positive scale");
        assert!(parse_window_geometry(&good.replace("scale: 1.25", "scale: abc")).is_none(), "bad scale");
        assert!(parse_window_geometry(&good.replace("    name: \"", "    name: '")).is_none(), "unquoted name");
        // Unknown keys are tolerated (forward compat); CRLF line endings parse.
        let crlf = good.replace('\n', "\r\n");
        assert!(parse_window_geometry(&crlf).is_some());
        let with_extra = good.replace("  x:", "  future_key: 7\n  x:");
        assert!(parse_window_geometry(&with_extra).is_some());
    }

    #[test]
    fn test_window_geometry_save_due_debounce() {
        let g = win_geom_full();
        let changed = WindowGeometry { w: 900, ..win_geom_full() };
        // Nothing live, or identical to what is on disk: never write.
        assert!(!window_geometry_save_due(None, None, Some(10_000)));
        assert!(!window_geometry_save_due(Some(&g), Some(&g), Some(10_000)));
        // Changed while the user is still dragging: stay quiet until settled.
        assert!(!window_geometry_save_due(Some(&changed), Some(&g), None));
        assert!(!window_geometry_save_due(Some(&changed), Some(&g), Some(499)));
        // Settled for the debounce window: one write lands.
        assert!(window_geometry_save_due(Some(&changed), Some(&g), Some(500)));
        assert!(window_geometry_save_due(Some(&changed), Some(&g), Some(1_000_000)));
        // After that write, quiet again until the next real change.
        assert!(!window_geometry_save_due(Some(&changed), Some(&changed), Some(10_000)));
    }

    #[test]
    fn test_merge_window_geometry_keeps_normal_rect_while_maximized() {
        let mon = Some(MonitorGeometry { name: "HDMI-0".into(), x: 0, y: 0, w: 1920, h: 1080, scale: 1.0 });
        let normal = WindowGeometry { x: 100, y: 80, w: 1200, h: 800, maximized: false, monitor: mon.clone() };

        // Normal snapshot: takes live outer pos + inner size.
        let m = merge_window_geometry(Some(&normal), Some((30, 40)), (1400, 900), false, mon.clone());
        assert_eq!((m.x, m.y, m.w, m.h, m.maximized), (30, 40, 1400, 900, false));

        // Maximized: keeps the previous NORMAL rect, flips only the flag/monitor.
        let m = merge_window_geometry(Some(&normal), Some((0, 0)), (1920, 1080), true, mon.clone());
        assert_eq!((m.x, m.y, m.w, m.h, m.maximized), (100, 80, 1200, 800, true));

        // Un-maximize: live rect returns (the maximized frame is gone).
        let maxed = merge_window_geometry(Some(&normal), None, (1920, 1080), true, mon.clone());
        let m = merge_window_geometry(Some(&maxed), Some((55, 66)), (1200, 800), false, mon.clone());
        assert_eq!((m.x, m.y, m.w, m.h, m.maximized), (55, 66, 1200, 800, false));

        // Wayland (no outer position ever): previous x/y survives snapshots.
        let m = merge_window_geometry(Some(&normal), None, (1000, 700), false, mon.clone());
        assert_eq!((m.x, m.y, m.w, m.h), (100, 80, 1000, 700));

        // First-ever snapshot with no history: falls back to live values, (0,0) when positionless.
        let m = merge_window_geometry(None, Some((12, 34)), (1100, 720), true, mon.clone());
        assert_eq!((m.x, m.y, m.w, m.h, m.maximized), (12, 34, 1100, 720, true));
        let m = merge_window_geometry(None, None, (1100, 720), false, None);
        assert_eq!((m.x, m.y, m.w, m.h, m.monitor), (0, 0, 1100, 720, None));
    }

    // --- win-01b: fit_to_monitors / popup centering ---------------------

    fn mgeom(name: &str, x: i32, y: i32, w: u32, h: u32, scale: f64) -> MonitorGeometry {
        MonitorGeometry { name: name.into(), x, y, w, h, scale }
    }

    fn saved_on(
        mon: &MonitorGeometry,
        x: i32,
        y: i32,
        w: u32,
        h: u32,
        maximized: bool,
    ) -> WindowGeometry {
        WindowGeometry { x, y, w, h, maximized, monitor: Some(mon.clone()) }
    }

    #[test]
    fn test_fit_to_monitors_unplugged_monitor_centers_on_primary() {
        let dp1 = mgeom("DP-1", 0, 0, 2560, 1440, 1.0);
        let dp2 = mgeom("DP-2", 0, 0, 1920, 1080, 1.0);
        // Saved on DP-1 near its right edge; DP-1 is gone, only DP-2 lives.
        let saved = saved_on(&dp1, 1500, 300, 800, 600, false);

        let p = fit_to_monitors(&saved, &[dp2.clone()], None);
        // Raw coordinates are never trusted for a lost monitor: centered.
        assert_eq!((p.x, p.y, p.w, p.h, p.moved), (560, 240, 800, 600, true));

        // With a flagged primary among two, centering lands on the primary.
        let left = mgeom("Left", -1920, 0, 1920, 1080, 1.0);
        let p = fit_to_monitors(&saved, &[left, dp2.clone()], Some(1));
        assert_eq!((p.x, p.y, p.moved), (560, 240, true));

        // A window larger than the rescuing monitor is clamped to it.
        let tiny = mgeom("Tiny", 0, 0, 1024, 768, 1.0);
        let p = fit_to_monitors(&saved, &[tiny], None);
        assert_eq!((p.x, p.y, p.w, p.h), (112, 84, 800, 600));
    }

    #[test]
    fn test_fit_to_monitors_rearranged_monitors_follow_the_named_display() {
        // Saved on DP-1 while DP-1 was LEFT; DP-1 and DP-2 then swapped
        // places (e.g. cables moved). The window must follow DP-1's NEW rect.
        let dp1_now_right = mgeom("DP-1", 2560, 0, 2560, 1440, 1.0);
        let dp2_now_left = mgeom("DP-2", 0, 0, 2560, 1440, 1.0);
        let dp1_was_left = mgeom("DP-1", 0, 0, 2560, 1440, 1.0);
        let saved = saved_on(&dp1_was_left, 100, 100, 900, 500, false);

        let p = fit_to_monitors(&saved, &[dp2_now_left, dp1_now_right], Some(0));
        // Old offset (100,100) re-anchored onto DP-1's new origin (2560,0).
        assert_eq!((p.x, p.y, p.w, p.h), (2660, 100, 900, 500));
    }

    #[test]
    fn test_fit_to_monitors_shrunk_resolution_clamps_and_fits() {
        // Same monitor name, but its mode shrank 2560x1440 -> 800x600.
        let now = mgeom("HDMI-1", 0, 0, 800, 600, 1.0);
        let was = mgeom("HDMI-1", 0, 0, 2560, 1440, 1.0);
        let saved = saved_on(&was, 100, 100, 1000, 800, false);

        let p = fit_to_monitors(&saved, &[now], None);
        // Clamped to the smaller screen and pushed fully inside it.
        assert_eq!((p.x, p.y, p.w, p.h, p.moved), (0, 0, 800, 600, true));
    }


    #[test]
    fn test_fit_to_monitors_negative_coordinates() {
        // Left-of-primary display uses negative x; a window mostly visible
        // there (>= 100px of title bar) must NOT be moved.
        let left = mgeom("DP-0", -1920, 0, 1920, 1080, 1.0);
        let right = mgeom("DP-1", 0, 0, 1920, 1080, 1.0);
        let saved = saved_on(&left, -1080, 300, 800, 600, false);

        let p = fit_to_monitors(&saved, &[left.clone(), right.clone()], Some(1));
        assert_eq!((p.x, p.y, p.w, p.h, p.moved), (-1080, 300, 800, 600, false));

        // Only a sliver visible (< 100px of title bar) does NOT count: the
        // saved monitor still exists, so the window recenters ON IT.
        let edge = saved_on(&left, -2680, 300, 800, 600, false);
        let p = fit_to_monitors(&edge, &[left.clone(), right.clone()], Some(1));
        assert_eq!((p.x, p.y, p.moved), (-1360, 240, true), "recentered on DP-0");

        // DP-0 unplugged entirely: rescued off the lost display too.
        let p = fit_to_monitors(&saved, &[right], Some(0));
        assert_eq!((p.x, p.y, p.moved), (560, 240, true));
    }

    #[test]
    fn test_fit_to_monitors_dpi_change_rescales() {
        // Same monitor, DPI 100% -> 150%: keep the LOGICAL size/spot, so
        // physical px (and the offset from the monitor origin) scale x1.5.
        let now = mgeom("HDMI-1", 0, 0, 2560, 1440, 1.5);
        let was = mgeom("HDMI-1", 0, 0, 2560, 1440, 1.0);
        let saved = saved_on(&was, 100, 100, 1200, 700, false);

        let p = fit_to_monitors(&saved, &[now], None);
        assert_eq!((p.x, p.y, p.w, p.h), (150, 150, 1800, 1050));

        // Moving a window x1.5 -> x1.0 (1500px-wide monitor keeps it fully):
        let now100 = mgeom("HDMI-1", 0, 0, 1500, 1000, 1.0);
        let saved150 = saved_on(&mgeom("HDMI-1", 0, 0, 2560, 1440, 1.5), 300, 150, 1200, 700, false);
        let p = fit_to_monitors(&saved150, &[now100], None);
        assert_eq!((p.x, p.y, p.w, p.h), (200, 100, 800, 467));
    }

    #[test]
    fn test_fit_to_monitors_maximized_and_pass_through_cases() {
        // Maximized restores maximized — on the rescue monitor it centers on.
        let dp1 = mgeom("DP-1", 0, 0, 2560, 1440, 1.0);
        let dp2 = mgeom("DP-2", 0, 0, 1920, 1080, 1.0);
        let saved = saved_on(&dp1, 1500, 300, 800, 600, true);
        let p = fit_to_monitors(&saved, &[dp2], None);
        assert!(p.maximized);
        assert_eq!((p.x, p.y, p.w, p.h, p.moved), (560, 240, 800, 600, true));

        // While maximized the saved NORMAL rect is what gets fit: same
        // numbers as the normal case, flag carried through.
        assert!(!fit_to_monitors(&WindowGeometry { maximized: false, ..saved.clone() }, &[mgeom("DP-1", 0, 0, 2560, 1440, 1.0)], None).maximized);

        // No monitors reported (Wayland): pass through untouched.
        let p = fit_to_monitors(&saved, &[], None);
        assert_eq!((p.x, p.y, p.w, p.h, p.maximized, p.moved), (1500, 300, 800, 600, true, false));

        // (0,0) = position unknown sentinel: never moved, WM places it.
        let sentinel = WindowGeometry { x: 0, y: 0, w: 1100, h: 720, maximized: false, monitor: Some(dp1.clone()) };
        let p = fit_to_monitors(&sentinel, &[mgeom("OTHER", 0, 0, 1024, 768, 1.0)], None);
        assert_eq!((p.x, p.y, p.w, p.h, p.moved), (0, 0, 1100, 720, false));

        // Legacy file with no monitor recorded: visible raw position kept,
        // off-screen raw position rescued without rescaling (no scale known).
        let legacy = WindowGeometry { x: 200, y: 150, w: 800, h: 600, maximized: false, monitor: None };
        let p = fit_to_monitors(&legacy, &[mgeom("X", 0, 0, 1920, 1080, 1.5)], None);
        assert_eq!((p.x, p.y, p.w, p.h, p.moved), (200, 150, 800, 600, false));
        let legacy_off = WindowGeometry { x: 5000, y: 500, w: 800, h: 600, ..legacy };
        let p = fit_to_monitors(&legacy_off, &[mgeom("X", 0, 0, 1920, 1080, 1.5)], None);
        assert_eq!((p.x, p.y, p.w, p.h, p.moved), (560, 240, 800, 600, true));
    }

    #[test]
    fn test_popup_tui_position_centers_over_main() {
        // Popup strictly inside: exact centering over the main outer rect.
        assert_eq!(popup_tui_position((100, 100, 1200, 800), (400, 300)), (500, 350));
        // Odd sizes: integer centering (Sublime-ish, no sub-px fuss).
        assert_eq!(popup_tui_position((0, 0, 1001, 801), (400, 300)), (300, 250));
        // Popup LARGER than main: symmetric overhang (never corner-pushed).
        assert_eq!(popup_tui_position((100, 100, 1200, 800), (2000, 1000)), (-300, 0));
        // Negative main origin (left monitor) still centers correctly.
        assert_eq!(popup_tui_position((-1920, 0, 1920, 1080), (80, 24)), (-1000, 528));
    }
}
