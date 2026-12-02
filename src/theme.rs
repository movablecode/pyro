use cosmic_text::Color as TextColor;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct UiTheme {
    pub name: String,
    pub default_color_scheme: Option<String>,
    pub editor_bg: [f32; 4],
    pub editor_fg: TextColor,
    pub gutter_bg: [f32; 4],
    pub gutter_fg: TextColor,
    pub current_line_bg: [f32; 4],
    pub selection_bg: [f32; 4],
    pub cursor_color: [f32; 4],
    pub menu_bar_bg: [f32; 4],
    pub tab_bar_bg: [f32; 4],
    pub tab_active_bg: [f32; 4],
    pub tab_inactive_bg: [f32; 4],
    pub sidebar_bg: [f32; 4],
    pub status_bar_bg: [f32; 4],
    pub modal_bg: [f32; 4],
    pub modal_border: [f32; 4],
    pub hover_bg: [f32; 4],
    pub accent: [f32; 4],
    pub text_primary: TextColor,
    pub text_muted: TextColor,
}

impl Default for UiTheme {
    fn default() -> Self {
        Self::pyro_dark()
    }
}

impl UiTheme {
    pub fn pyro_dark() -> Self {
        Self {
            name: "Pyro Dark".to_string(),
            default_color_scheme: None,
            editor_bg: [0.008, 0.012, 0.020, 1.0],
            editor_fg: TextColor::rgb(228, 232, 240),
            gutter_bg: [0.006, 0.009, 0.015, 1.0],
            gutter_fg: TextColor::rgb(96, 110, 130),
            current_line_bg: [0.022, 0.032, 0.052, 1.0],
            selection_bg: [0.10, 0.24, 0.44, 0.65],
            cursor_color: [0.35, 0.68, 1.0, 1.0],
            menu_bar_bg: [0.016, 0.022, 0.032, 1.0],
            tab_bar_bg: [0.014, 0.018, 0.026, 1.0],
            tab_active_bg: [0.035, 0.052, 0.080, 1.0],
            tab_inactive_bg: [0.018, 0.024, 0.035, 1.0],
            sidebar_bg: [0.012, 0.016, 0.024, 1.0],
            status_bar_bg: [0.016, 0.022, 0.032, 1.0],
            modal_bg: [0.016, 0.020, 0.028, 0.98],
            modal_border: [0.14, 0.30, 0.50, 1.0],
            hover_bg: [0.05, 0.12, 0.24, 1.0],
            accent: [0.30, 0.65, 1.0, 1.0],
            text_primary: TextColor::rgb(235, 240, 248),
            text_muted: TextColor::rgb(138, 155, 178),
        }
    }

    pub fn apply_color_scheme_canvas(&mut self, theme: &syntect::highlighting::Theme) {
        let s = &theme.settings;
        if let Some(c) = s.background {
            self.editor_bg = [
                (c.r as f32 / 255.0).powf(2.2),
                (c.g as f32 / 255.0).powf(2.2),
                (c.b as f32 / 255.0).powf(2.2),
                1.0,
            ];
            self.gutter_bg = [
                (self.editor_bg[0] * 0.85).max(0.002),
                (self.editor_bg[1] * 0.85).max(0.002),
                (self.editor_bg[2] * 0.85).max(0.002),
                1.0,
            ];
        }
        if let Some(c) = s.foreground {
            self.editor_fg = TextColor::rgb(c.r, c.g, c.b);
        }
        if let Some(c) = s.caret {
            self.cursor_color = [
                (c.r as f32 / 255.0).powf(2.2),
                (c.g as f32 / 255.0).powf(2.2),
                (c.b as f32 / 255.0).powf(2.2),
                1.0,
            ];
        }
        if let Some(c) = s.selection {
            self.selection_bg = [
                (c.r as f32 / 255.0).powf(2.2),
                (c.g as f32 / 255.0).powf(2.2),
                (c.b as f32 / 255.0).powf(2.2),
                0.70,
            ];
        }
        if let Some(c) = s.line_highlight {
            let a = c.a as f32 / 255.0;
            let r = (c.r as f32 / 255.0).powf(2.2);
            let g = (c.g as f32 / 255.0).powf(2.2);
            let b = (c.b as f32 / 255.0).powf(2.2);
            self.current_line_bg = [
                self.editor_bg[0] * (1.0 - a) + r * a,
                self.editor_bg[1] * (1.0 - a) + g * a,
                self.editor_bg[2] * (1.0 - a) + b * a,
                1.0,
            ];
        } else if self.editor_bg[0] + self.editor_bg[1] + self.editor_bg[2] > 1.5 {
            self.current_line_bg = [
                (self.editor_bg[0] * 0.94).max(0.0),
                (self.editor_bg[1] * 0.94).max(0.0),
                (self.editor_bg[2] * 0.94).max(0.0),
                1.0,
            ];
        }
        if let Some(c) = s.gutter {
            self.gutter_bg = [
                (c.r as f32 / 255.0).powf(2.2),
                (c.g as f32 / 255.0).powf(2.2),
                (c.b as f32 / 255.0).powf(2.2),
                1.0,
            ];
        }
        if let Some(c) = s.gutter_foreground {
            self.gutter_fg = TextColor::rgb(c.r, c.g, c.b);
        }
    }
}

pub fn parse_hex_rgba(raw: &str) -> Option<[f32; 4]> {
    let hex = raw.trim().strip_prefix('#')?;
    if hex.len() != 6 && hex.len() != 8 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    let a = if hex.len() == 8 {
        u8::from_str_radix(&hex[6..8], 16).ok()? as f32 / 255.0
    } else {
        1.0
    };
    Some([
        (r as f32 / 255.0).powf(2.2),
        (g as f32 / 255.0).powf(2.2),
        (b as f32 / 255.0).powf(2.2),
        a,
    ])
}

pub fn parse_hex_text_color(raw: &str) -> Option<TextColor> {
    let hex = raw.trim().strip_prefix('#')?;
    if hex.len() != 6 && hex.len() != 8 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(TextColor::rgb(r, g, b))
}

#[derive(Clone, Debug)]
pub struct ThemeEntry {
    pub name: String,
    pub path: Option<PathBuf>,
}

pub const BUILTIN_SYNTECT_SCHEMES: &[&str] = &[
    "base16-ocean.dark",
    "base16-eighties.dark",
    "base16-mocha.dark",
    "base16-ocean.light",
    "Solarized (dark)",
    "Solarized (light)",
    "InspiredGitHub",
];

fn scan_theme_files(dir: &Path, ext: &str, suffix_strip: Option<&str>, out: &mut Vec<ThemeEntry>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let fname = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if let Some(strip) = suffix_strip {
            if let Some(stem) = fname.strip_suffix(strip) {
                out.push(ThemeEntry {
                    name: stem.to_string(),
                    path: Some(p),
                });
            }
        } else if p
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case(ext))
        {
            if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                out.push(ThemeEntry {
                    name: stem.to_string(),
                    path: Some(p),
                });
            }
        }
    }
}

fn collect_and_sort_themes(
    themes_dir: &Path,
    plugins_dir: &Path,
    ext: &str,
    suffix: Option<&str>,
    out: &mut Vec<ThemeEntry>,
) {
    scan_theme_files(themes_dir, ext, suffix, out);
    let scan_plugin_container = |container: &Path, out: &mut Vec<ThemeEntry>| {
        if let Ok(entries) = std::fs::read_dir(container) {
            for entry in entries.flatten() {
                let sub = entry.path().join("themes");
                if sub.is_dir() {
                    scan_theme_files(&sub, ext, suffix, out);
                }
            }
        }
    };
    for tier in ["local", "installed", "builtin"] {
        let tier_dir = plugins_dir.join(tier);
        if tier_dir.is_dir() {
            scan_plugin_container(&tier_dir, out);
        }
    }
    scan_plugin_container(plugins_dir, out);
    out.sort_by(|a, b| {
        if a.name.is_ascii() && b.name.is_ascii() {
            a.name
                .bytes()
                .map(|c| c.to_ascii_lowercase())
                .cmp(b.name.bytes().map(|c| c.to_ascii_lowercase()))
        } else {
            a.name.to_lowercase().cmp(&b.name.to_lowercase())
        }
    });
    out.dedup_by(|a, b| a.name.eq_ignore_ascii_case(&b.name));
}

pub fn discover_color_schemes(themes_dir: &Path, plugins_dir: &Path) -> Vec<ThemeEntry> {
    let mut out: Vec<ThemeEntry> = BUILTIN_SYNTECT_SCHEMES
        .iter()
        .map(|&name| ThemeEntry {
            name: name.to_string(),
            path: None,
        })
        .collect();
    collect_and_sort_themes(themes_dir, plugins_dir, "tmTheme", None, &mut out);
    out
}

pub fn discover_ui_themes(themes_dir: &Path, plugins_dir: &Path) -> Vec<ThemeEntry> {
    let mut out = vec![ThemeEntry {
        name: "Pyro Dark".to_string(),
        path: None,
    }];
    collect_and_sort_themes(themes_dir, plugins_dir, "moon", Some(".pyro-theme.moon"), &mut out);
    out
}

pub fn ensure_default_themes(themes_dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(themes_dir)?;
    let bundled: &[(&str, &str)] = &[
        ("Monokai.tmTheme", MONOKAI_TMTHEME),
        ("Dracula.tmTheme", DRACULA_TMTHEME),
        ("One Dark.tmTheme", ONE_DARK_TMTHEME),
        ("Nord.tmTheme", NORD_TMTHEME),
        ("Gruvbox Dark.tmTheme", GRUVBOX_DARK_TMTHEME),
        ("Midnight Blue.pyro-theme.moon", MIDNIGHT_BLUE_UI_THEME),
        ("Dracula UI.pyro-theme.moon", DRACULA_UI_THEME),
    ];
    for &(filename, content) in bundled {
        let path = themes_dir.join(filename);
        if !path.exists() {
            std::fs::write(path, content)?;
        }
    }
    Ok(())
}

const MIDNIGHT_BLUE_UI_THEME: &str = r##"{
  name: "Midnight Blue"
  default_color_scheme: "Nord"
  ui: {
    menu_bar_bg: "#0b111a"
    tab_bar_bg: "#0e1622"
    tab_active_bg: "#18263a"
    tab_inactive_bg: "#101927"
    sidebar_bg: "#0a1019"
    status_bar_bg: "#0b111a"
    modal_bg: "#090e16"
    modal_border: "#2b5288"
    hover_bg: "#142742"
    accent: "#58a6ff"
    text_primary: "#e6edf3"
    text_muted: "#8b9bb4"
  }
}
"##;

const DRACULA_UI_THEME: &str = r##"{
  name: "Dracula UI"
  default_color_scheme: "Dracula"
  ui: {
    menu_bar_bg: "#1e1f29"
    tab_bar_bg: "#21222c"
    tab_active_bg: "#282a36"
    tab_inactive_bg: "#1d1e26"
    sidebar_bg: "#191a21"
    status_bar_bg: "#191a21"
    modal_bg: "#21222c"
    modal_border: "#6272a4"
    hover_bg: "#343746"
    accent: "#bd93f9"
    text_primary: "#f8f8f2"
    text_muted: "#6272a4"
  }
}
"##;

fn parse_syntect_color(hex: &str) -> Option<syntect::highlighting::Color> {
    let h = hex.trim().strip_prefix('#')?;
    if h.len() != 6 && h.len() != 8 {
        return None;
    }
    let r = u8::from_str_radix(&h[0..2], 16).ok()?;
    let g = u8::from_str_radix(&h[2..4], 16).ok()?;
    let b = u8::from_str_radix(&h[4..6], 16).ok()?;
    let a = if h.len() == 8 {
        u8::from_str_radix(&h[6..8], 16).ok()?
    } else {
        0xFF
    };
    Some(syntect::highlighting::Color { r, g, b, a })
}

fn extract_tag_value<'a>(s: &'a str, tag: &str) -> Option<(&'a str, &'a str)> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = s.find(&open)? + open.len();
    let end = s[start..].find(&close)? + start;
    Some((s[start..end].trim(), &s[(end + close.len())..]))
}

/// Zero-dependency `.tmTheme` (XML plist) parser for Sublime Text / TextMate color schemes.
pub fn parse_tmtheme_str(xml: &str) -> Option<syntect::highlighting::Theme> {
    use std::str::FromStr;
    use syntect::highlighting::{FontStyle, ScopeSelectors, StyleModifier, Theme, ThemeItem, ThemeSettings};

    let mut theme = Theme::default();
    if let Some((name, _)) = xml
        .find("<key>name</key>")
        .and_then(|i| extract_tag_value(&xml[i..], "string"))
    {
        theme.name = Some(name.to_string());
    }
    let arr_start = xml.find("<key>settings</key>")?;
    let rest = &xml[arr_start..];
    let mut cursor = rest.find("<array>")? + "<array>".len();
    let mut first_global = true;

    while let Some(dict_rel) = rest[cursor..].find("<dict>") {
        let block_start = cursor + dict_rel + "<dict>".len();
        // Find matching </dict> handling nested <dict> inside <key>settings</key><dict>...</dict>
        let mut depth = 1usize;
        let mut pos = block_start;
        while depth > 0 && pos < rest.len() {
            let next_open = rest[pos..].find("<dict>").map(|x| pos + x);
            let next_close = rest[pos..].find("</dict>").map(|x| pos + x);
            match (next_open, next_close) {
                (Some(o), Some(c)) if o < c => {
                    depth += 1;
                    pos = o + "<dict>".len();
                }
                (_, Some(c)) => {
                    depth -= 1;
                    pos = c + "</dict>".len();
                }
                _ => break,
            }
        }
        let block = &rest[block_start..pos];
        cursor = pos;

        // Parse <key>k</key><string>v</string> pairs in this item
        let mut scope_str: Option<&str> = None;
        let mut fg: Option<syntect::highlighting::Color> = None;
        let mut bg: Option<syntect::highlighting::Color> = None;
        let mut caret: Option<syntect::highlighting::Color> = None;
        let mut selection: Option<syntect::highlighting::Color> = None;
        let mut line_hl: Option<syntect::highlighting::Color> = None;
        let mut gutter: Option<syntect::highlighting::Color> = None;
        let mut gutter_fg: Option<syntect::highlighting::Color> = None;
        let mut font_style: Option<FontStyle> = None;

        let mut scan = block;
        while let Some((key, after_key)) = extract_tag_value(scan, "key") {
            if key == "settings" {
                scan = after_key;
                continue;
            }
            if let Some((val, after_val)) = extract_tag_value(after_key, "string") {
                match key {
                    "scope" => scope_str = Some(val),
                    "foreground" => fg = parse_syntect_color(val),
                    "background" => bg = parse_syntect_color(val),
                    "caret" => caret = parse_syntect_color(val),
                    "selection" => selection = parse_syntect_color(val),
                    "lineHighlight" => line_hl = parse_syntect_color(val),
                    "gutter" => gutter = parse_syntect_color(val),
                    "gutterForeground" => gutter_fg = parse_syntect_color(val),
                    "fontStyle" => {
                        let mut fs = FontStyle::empty();
                        if val.contains("bold") {
                            fs |= FontStyle::BOLD;
                        }
                        if val.contains("italic") {
                            fs |= FontStyle::ITALIC;
                        }
                        if val.contains("underline") {
                            fs |= FontStyle::UNDERLINE;
                        }
                        font_style = Some(fs);
                    }
                    _ => {}
                }
                scan = after_val;
            } else {
                scan = after_key;
            }
        }

        if first_global && scope_str.is_none() {
            first_global = false;
            theme.settings = ThemeSettings {
                foreground: fg,
                background: bg,
                caret,
                selection,
                line_highlight: line_hl,
                gutter,
                gutter_foreground: gutter_fg,
                ..ThemeSettings::default()
            };
        } else if let Some(sc) = scope_str {
            if let Ok(selectors) = ScopeSelectors::from_str(sc) {
                theme.scopes.push(ThemeItem {
                    scope: selectors,
                    style: StyleModifier {
                        foreground: fg,
                        background: bg,
                        font_style,
                    },
                });
            }
        }
    }
    Some(theme)
}

const MONOKAI_TMTHEME: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>name</key><string>Monokai</string>
  <key>settings</key>
  <array>
    <dict>
      <key>settings</key>
      <dict>
        <key>background</key><string>#272822</string>
        <key>foreground</key><string>#F8F8F2</string>
        <key>caret</key><string>#F8F8F0</string>
        <key>selection</key><string>#49483E</string>
        <key>lineHighlight</key><string>#3E3D32</string>
      </dict>
    </dict>
    <dict><key>name</key><string>Comment</string><key>scope</key><string>comment</string><key>settings</key><dict><key>foreground</key><string>#75715E</string></dict></dict>
    <dict><key>name</key><string>String</string><key>scope</key><string>string</string><key>settings</key><dict><key>foreground</key><string>#E6DB74</string></dict></dict>
    <dict><key>name</key><string>Number</string><key>scope</key><string>constant.numeric, constant.language</string><key>settings</key><dict><key>foreground</key><string>#AE81FF</string></dict></dict>
    <dict><key>name</key><string>Keyword</string><key>scope</key><string>keyword, storage.type, storage.modifier</string><key>settings</key><dict><key>foreground</key><string>#F92672</string></dict></dict>
    <dict><key>name</key><string>Function</string><key>scope</key><string>entity.name.function, support.function</string><key>settings</key><dict><key>foreground</key><string>#A6E22E</string></dict></dict>
    <dict><key>name</key><string>Type</string><key>scope</key><string>entity.name.type, entity.name.class, support.type</string><key>settings</key><dict><key>foreground</key><string>#66D9EF</string></dict></dict>
  </array>
</dict>
</plist>
"#;

const DRACULA_TMTHEME: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>name</key><string>Dracula</string>
  <key>settings</key>
  <array>
    <dict>
      <key>settings</key>
      <dict>
        <key>background</key><string>#282A36</string>
        <key>foreground</key><string>#F8F8F2</string>
        <key>caret</key><string>#F8F8F0</string>
        <key>selection</key><string>#44475A</string>
        <key>lineHighlight</key><string>#343746</string>
      </dict>
    </dict>
    <dict><key>name</key><string>Comment</string><key>scope</key><string>comment</string><key>settings</key><dict><key>foreground</key><string>#6272A4</string></dict></dict>
    <dict><key>name</key><string>String</string><key>scope</key><string>string</string><key>settings</key><dict><key>foreground</key><string>#F1FA8C</string></dict></dict>
    <dict><key>name</key><string>Number</string><key>scope</key><string>constant.numeric, constant.language</string><key>settings</key><dict><key>foreground</key><string>#BD93F9</string></dict></dict>
    <dict><key>name</key><string>Keyword</string><key>scope</key><string>keyword, storage.type, storage.modifier</string><key>settings</key><dict><key>foreground</key><string>#FF79C6</string></dict></dict>
    <dict><key>name</key><string>Function</string><key>scope</key><string>entity.name.function, support.function</string><key>settings</key><dict><key>foreground</key><string>#50FA7B</string></dict></dict>
    <dict><key>name</key><string>Type</string><key>scope</key><string>entity.name.type, entity.name.class, support.type</string><key>settings</key><dict><key>foreground</key><string>#8BE9FD</string></dict></dict>
  </array>
</dict>
</plist>
"#;

const ONE_DARK_TMTHEME: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>name</key><string>One Dark</string>
  <key>settings</key>
  <array>
    <dict>
      <key>settings</key>
      <dict>
        <key>background</key><string>#282C34</string>
        <key>foreground</key><string>#ABB2BF</string>
        <key>caret</key><string>#528BFF</string>
        <key>selection</key><string>#3E4451</string>
        <key>lineHighlight</key><string>#2C313C</string>
      </dict>
    </dict>
    <dict><key>name</key><string>Comment</string><key>scope</key><string>comment</string><key>settings</key><dict><key>foreground</key><string>#5C6370</string></dict></dict>
    <dict><key>name</key><string>String</string><key>scope</key><string>string</string><key>settings</key><dict><key>foreground</key><string>#98C379</string></dict></dict>
    <dict><key>name</key><string>Number</string><key>scope</key><string>constant.numeric, constant.language</string><key>settings</key><dict><key>foreground</key><string>#D19A66</string></dict></dict>
    <dict><key>name</key><string>Keyword</string><key>scope</key><string>keyword, storage.type, storage.modifier</string><key>settings</key><dict><key>foreground</key><string>#C678DD</string></dict></dict>
    <dict><key>name</key><string>Function</string><key>scope</key><string>entity.name.function, support.function</string><key>settings</key><dict><key>foreground</key><string>#61AFEF</string></dict></dict>
    <dict><key>name</key><string>Type</string><key>scope</key><string>entity.name.type, entity.name.class, support.type</string><key>settings</key><dict><key>foreground</key><string>#E5C07B</string></dict></dict>
  </array>
</dict>
</plist>
"#;

const NORD_TMTHEME: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>name</key><string>Nord</string>
  <key>settings</key>
  <array>
    <dict>
      <key>settings</key>
      <dict>
        <key>background</key><string>#2E3440</string>
        <key>foreground</key><string>#D8DEE9</string>
        <key>caret</key><string>#D8DEE9</string>
        <key>selection</key><string>#434C5E</string>
        <key>lineHighlight</key><string>#3B4252</string>
      </dict>
    </dict>
    <dict><key>name</key><string>Comment</string><key>scope</key><string>comment</string><key>settings</key><dict><key>foreground</key><string>#616E88</string></dict></dict>
    <dict><key>name</key><string>String</string><key>scope</key><string>string</string><key>settings</key><dict><key>foreground</key><string>#A3BE8C</string></dict></dict>
    <dict><key>name</key><string>Number</string><key>scope</key><string>constant.numeric, constant.language</string><key>settings</key><dict><key>foreground</key><string>#B48EAD</string></dict></dict>
    <dict><key>name</key><string>Keyword</string><key>scope</key><string>keyword, storage.type, storage.modifier</string><key>settings</key><dict><key>foreground</key><string>#81A1C1</string></dict></dict>
    <dict><key>name</key><string>Function</string><key>scope</key><string>entity.name.function, support.function</string><key>settings</key><dict><key>foreground</key><string>#88C0D0</string></dict></dict>
    <dict><key>name</key><string>Type</string><key>scope</key><string>entity.name.type, entity.name.class, support.type</string><key>settings</key><dict><key>foreground</key><string>#8FBCBB</string></dict></dict>
  </array>
</plist>
"#;

const GRUVBOX_DARK_TMTHEME: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>name</key><string>Gruvbox Dark</string>
  <key>settings</key>
  <array>
    <dict>
      <key>settings</key>
      <dict>
        <key>background</key><string>#282828</string>
        <key>foreground</key><string>#EBDBB2</string>
        <key>caret</key><string>#EBDBB2</string>
        <key>selection</key><string>#504945</string>
        <key>lineHighlight</key><string>#3C3836</string>
      </dict>
    </dict>
    <dict><key>name</key><string>Comment</string><key>scope</key><string>comment</string><key>settings</key><dict><key>foreground</key><string>#928374</string></dict></dict>
    <dict><key>name</key><string>String</string><key>scope</key><string>string</string><key>settings</key><dict><key>foreground</key><string>#B8BB26</string></dict></dict>
    <dict><key>name</key><string>Number</string><key>scope</key><string>constant.numeric, constant.language</string><key>settings</key><dict><key>foreground</key><string>#D3869B</string></dict></dict>
    <dict><key>name</key><string>Keyword</string><key>scope</key><string>keyword, storage.type, storage.modifier</string><key>settings</key><dict><key>foreground</key><string>#FB4934</string></dict></dict>
    <dict><key>name</key><string>Function</string><key>scope</key><string>entity.name.function, support.function</string><key>settings</key><dict><key>foreground</key><string>#FABD2F</string></dict></dict>
    <dict><key>name</key><string>Type</string><key>scope</key><string>entity.name.type, entity.name.class, support.type</string><key>settings</key><dict><key>foreground</key><string>#8EC07C</string></dict></dict>
  </array>
</plist>
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_hex_parsing_and_default_themes_discovery() {
        let rgba = parse_hex_rgba("#ff0000").unwrap();
        assert!((rgba[0] - 1.0).abs() < 1e-4 && rgba[1] == 0.0 && rgba[3] == 1.0);
        let dir = std::env::temp_dir().join(format!("pyro_test_themes_v050_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        ensure_default_themes(&dir).unwrap();
        let schemes = discover_color_schemes(&dir, &dir);
        assert!(schemes.iter().any(|s| s.name == "Monokai"));
        assert!(schemes.iter().any(|s| s.name == "Dracula"));
        assert!(schemes.iter().any(|s| s.name == "One Dark"));
        let ui = discover_ui_themes(&dir, &dir);
        assert!(ui.iter().any(|u| u.name == "Pyro Dark"));
        assert!(ui.iter().any(|u| u.name == "Midnight Blue"));
        let parsed = parse_tmtheme_str(MONOKAI_TMTHEME).unwrap();
        assert_eq!(parsed.name.as_deref(), Some("Monokai"));
        assert!(!parsed.scopes.is_empty());
        assert!(parsed.settings.background.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_tier_plugin_theme_discovery() {
        let tmp = std::env::temp_dir().join(format!("pyro_tier_themes_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let themes_dir = tmp.join("themes");
        let plugins_dir = tmp.join("plugins");
        let inst_themes = plugins_dir.join("installed").join("custom_pack").join("themes");
        std::fs::create_dir_all(&themes_dir).unwrap();
        std::fs::create_dir_all(&inst_themes).unwrap();
        std::fs::write(inst_themes.join("PackNight.tmTheme"), MONOKAI_TMTHEME).unwrap();

        let schemes = discover_color_schemes(&themes_dir, &plugins_dir);
        assert!(
            schemes.iter().any(|s| s.name == "PackNight"),
            "installed/<plugin>/themes/*.tmTheme must be discovered"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_parse_tmtheme_edge_cases() {
        assert!(parse_tmtheme_str("<plist><dict></dict></plist>").is_none());
        let minimal = r#"<plist><dict>
            <key>name</key><string>Edge</string>
            <key>settings</key><array>
                <dict><key>settings</key><dict><key>foreground</key><string>#112233</string></dict></dict>
                <dict><key>scope</key><string>comment</string><key>settings</key><dict><key>fontStyle</key><string>bold italic underline</string></dict></dict>
            </array>
        </dict></plist>"#;
        let t = parse_tmtheme_str(minimal).unwrap();
        assert_eq!(t.name.as_deref(), Some("Edge"));
        assert_eq!(t.scopes.len(), 1);
        assert!(t.scopes[0].style.font_style.is_some());
    }
}
