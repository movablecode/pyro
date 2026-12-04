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
  ["ctrl+t"]: "transpose"
  ["ctrl+]"]: "indent_lines"
  ["ctrl+["]: "unindent_lines"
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
}
"#;

pub fn default_keybindings_map() -> HashMap<String, String> {
    [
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
        ("ctrl+t", "transpose"),
        ("ctrl+]", "indent_lines"),
        ("ctrl+[", "unindent_lines"),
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
    ]
    .into_iter()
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
