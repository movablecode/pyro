use cosmic_text::Color as TextColor;
use std::path::Path;
use syntect::highlighting::{HighlightIterator, HighlightState, Highlighter, Theme, ThemeSet};
use syntect::parsing::{ParseState, ScopeStack, SyntaxSet};
use syntect::util::LinesWithEndings;

#[derive(Clone)]
struct CachedLine {
    line_text: String,
    start_parse: ParseState,
    start_hl: HighlightState,
    end_parse: ParseState,
    end_hl: HighlightState,
    spans: Vec<(usize, TextColor)>,
}

/// Per-file incremental line-state cache for `syntect`.
#[derive(Default)]
pub struct IncrementalHighlightCache {
    syntax_name: String,
    theme_rev: u64,
    lines: Vec<CachedLine>,
}

pub struct SyntaxEngine {
    syntax_set: SyntaxSet,
    theme: Theme,
    theme_rev: u64,
}

impl SyntaxEngine {
    pub fn new(syntax_dir: &Path) -> Self {
        if !syntax_dir.exists() {
            let _ = std::fs::create_dir_all(syntax_dir);
        }
        let mut builder = SyntaxSet::load_defaults_newlines().into_builder();
        if syntax_dir.is_dir() {
            let _ = builder.add_from_folder(syntax_dir, true);
        }
        let syntax_set = builder.build();
        let mut ts = ThemeSet::load_defaults();
        let theme = ts
            .themes
            .remove("base16-ocean.dark")
            .or_else(|| ts.themes.into_values().next())
            .expect("Default syntect theme missing");

        Self {
            syntax_set,
            theme,
            theme_rev: 1,
        }
    }

    pub fn active_theme(&self) -> &Theme {
        &self.theme
    }

    /// Loads a single `.tmTheme` on demand by name (from `themes/`, `plugins/*/themes/`, or built-in defaults).
    pub fn set_color_scheme(&mut self, name: &str, themes_dir: &Path, plugins_dir: &Path) -> bool {
        let entries = crate::theme::discover_color_schemes(themes_dir, plugins_dir);
        if let Some(entry) = entries.into_iter().find(|e| e.name.eq_ignore_ascii_case(name)) {
            if let Some(path) = entry.path {
                if let Ok(xml) = std::fs::read_to_string(&path) {
                    if let Some(loaded) = crate::theme::parse_tmtheme_str(&xml) {
                        self.theme = loaded;
                        self.theme_rev = self.theme_rev.wrapping_add(1);
                        return true;
                    }
                }
            } else {
                let mut ts = ThemeSet::load_defaults();
                if let Some(loaded) = ts.themes.remove(&entry.name) {
                    self.theme = loaded;
                    self.theme_rev = self.theme_rev.wrapping_add(1);
                    return true;
                }
            }
        }
        false
    }

    pub fn syntax_name(&self, file_path: Option<&Path>) -> String {
        let Some(p) = file_path else {
            return "Plain Text".to_string();
        };
        let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
        if ext.eq_ignore_ascii_case("moon") {
            return "MoonScript".to_string();
        }
        let syntax = self
            .syntax_set
            .find_syntax_for_file(p)
            .ok()
            .flatten()
            .or_else(|| self.syntax_set.find_syntax_by_extension(ext))
            .unwrap_or_else(|| self.syntax_set.find_syntax_plain_text());
        syntax.name.clone()
    }

    pub fn highlight<'a>(
        &self,
        text: &'a str,
        file_path: Option<&Path>,
        cache: &mut IncrementalHighlightCache,
    ) -> Vec<(&'a str, TextColor)> {
        if text.is_empty() {
            cache.lines.clear();
            return Vec::new();
        }
        let syntax = file_path
            .and_then(|p| {
                let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
                if ext.eq_ignore_ascii_case("moon") {
                    self.syntax_set
                        .find_syntax_by_extension("moon")
                        .or_else(|| self.syntax_set.find_syntax_by_extension("lua"))
                } else {
                    self.syntax_set
                        .find_syntax_for_file(p)
                        .ok()
                        .flatten()
                        .or_else(|| self.syntax_set.find_syntax_by_extension(ext))
                }
            })
            .unwrap_or_else(|| self.syntax_set.find_syntax_plain_text());

        if cache.syntax_name != syntax.name || cache.theme_rev != self.theme_rev {
            cache.syntax_name = syntax.name.clone();
            cache.theme_rev = self.theme_rev;
            cache.lines.clear();
        }
        if syntax.name == "Plain Text" {
            cache.lines.clear();
            return Vec::new();
        }

        let highlighter = Highlighter::new(&self.theme);
        let mut cur_parse = ParseState::new(syntax);
        let mut cur_hl = HighlightState::new(&highlighter, ScopeStack::new());
        let mut spans = Vec::with_capacity(cache.lines.len().saturating_mul(4).max(64));
        let mut line_idx = 0_usize;

        for line in LinesWithEndings::from(text) {
            let hit = cache.lines.get(line_idx).map_or(false, |c| {
                c.line_text == line && c.start_parse == cur_parse && c.start_hl == cur_hl
            });
            if hit {
                let c = &cache.lines[line_idx];
                let mut offset = 0_usize;
                for &(len, col) in &c.spans {
                    spans.push((&line[offset..offset + len], col));
                    offset += len;
                }
                cur_parse = c.end_parse.clone();
                cur_hl = c.end_hl.clone();
            } else {
                let start_parse = cur_parse.clone();
                let start_hl = cur_hl.clone();
                let mut line_spans = Vec::new();
                if let Ok(ops) = cur_parse.parse_line(line, &self.syntax_set) {
                    let iter = HighlightIterator::new(&mut cur_hl, &ops, line, &highlighter);
                    for (style, slice) in iter {
                        let fg = style.foreground;
                        let col = TextColor::rgb(fg.r, fg.g, fg.b);
                        spans.push((slice, col));
                        line_spans.push((slice.len(), col));
                    }
                } else {
                    let col = TextColor::rgb(225, 230, 238);
                    spans.push((line, col));
                    line_spans.push((line.len(), col));
                }
                let entry = CachedLine {
                    line_text: line.to_string(),
                    start_parse,
                    start_hl,
                    end_parse: cur_parse.clone(),
                    end_hl: cur_hl.clone(),
                    spans: line_spans,
                };
                if line_idx < cache.lines.len() {
                    cache.lines[line_idx] = entry;
                } else {
                    cache.lines.push(entry);
                }
            }
            line_idx += 1;
        }
        cache.lines.truncate(line_idx);
        spans
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn test_incremental_highlight_cache_consistency() {
        let engine = SyntaxEngine::new(&PathBuf::from("."));
        let mut cache = IncrementalHighlightCache::default();
        let path = Some(PathBuf::from("demo.rs"));
        let text1 = "fn main() {\n    let x = 1;\n    println!(\"{}\", x);\n}\n";
        let spans1 = engine.highlight(text1, path.as_deref(), &mut cache);
        let reconstructed1: String = spans1.iter().map(|(s, _)| *s).collect();
        assert_eq!(reconstructed1, text1);

        // Edit middle line and verify incremental cache produces exact full text & matches fresh highlight
        let text2 = "fn main() {\n    let x = 42;\n    println!(\"{}\", x);\n}\n";
        let spans2 = engine.highlight(text2, path.as_deref(), &mut cache);
        let reconstructed2: String = spans2.iter().map(|(s, _)| *s).collect();
        assert_eq!(reconstructed2, text2);

        let mut fresh_cache = IncrementalHighlightCache::default();
        let fresh_spans = engine.highlight(text2, path.as_deref(), &mut fresh_cache);
        let colors_inc: Vec<(String, TextColor)> = spans2.into_iter().map(|(s, c)| (s.to_string(), c)).collect();
        let colors_fresh: Vec<(String, TextColor)> = fresh_spans.into_iter().map(|(s, c)| (s.to_string(), c)).collect();
        assert_eq!(colors_inc, colors_fresh);
    }

    #[test]
    fn test_syntax_incremental_highlight_and_theme_invalidation() {
        let mut engine = SyntaxEngine::new(&PathBuf::from("."));
        let mut cache = IncrementalHighlightCache::default();
        let path = Some(PathBuf::from("bench.rs"));

        let mut lines = Vec::with_capacity(2000);
        for i in 0..2000 {
            lines.push(format!("fn func_{i}(arg: usize) -> usize {{ arg + {i} }}"));
        }
        let text1 = lines.join("\n");
        let s1 = engine.highlight(&text1, path.as_deref(), &mut cache);
        assert!(!s1.is_empty());

        // Single-line edit near the bottom
        lines[1990] = "fn func_1990(arg: usize) -> usize { arg * 2 }".to_string();
        let text2 = lines.join("\n");
        let s2 = engine.highlight(&text2, path.as_deref(), &mut cache);
        assert!(!s2.is_empty());

        // Switching color scheme must automatically invalidate cached span colors
        let before_colors: Vec<TextColor> = s2.iter().take(12).map(|(_, c)| *c).collect();
        assert!(engine.set_color_scheme("InspiredGitHub", Path::new("."), Path::new(".")));
        let s3 = engine.highlight(&text2, path.as_deref(), &mut cache);
        let after_colors: Vec<TextColor> = s3.iter().take(12).map(|(_, c)| *c).collect();
        assert_ne!(before_colors, after_colors, "Theme switch must invalidate highlight cache colors");
    }

    #[test]
    #[ignore = "release perf benchmark: run with `cargo test --release -- --ignored --nocapture`"]
    fn perf_syntax_incremental_highlight_speedup() {
        let engine = SyntaxEngine::new(&PathBuf::from("."));
        let mut cache = IncrementalHighlightCache::default();
        let path = Some(PathBuf::from("bench.rs"));

        let mut lines = Vec::with_capacity(2000);
        for i in 0..2000 {
            lines.push(format!("fn func_{i}(arg: usize) -> usize {{ arg + {i} }}"));
        }
        let text1 = lines.join("\n");
        let t0 = std::time::Instant::now();
        let s1 = engine.highlight(&text1, path.as_deref(), &mut cache);
        let full_elapsed = t0.elapsed();
        assert!(!s1.is_empty());

        lines[1990] = "fn func_1990(arg: usize) -> usize { arg * 2 }".to_string();
        let text2 = lines.join("\n");
        let t1 = std::time::Instant::now();
        let s2 = engine.highlight(&text2, path.as_deref(), &mut cache);
        let inc_elapsed = t1.elapsed();
        assert!(!s2.is_empty());

        eprintln!("perf_syntax_incremental_highlight_speedup: full={full_elapsed:?}, inc={inc_elapsed:?}");
        assert!(
            inc_elapsed < full_elapsed,
            "Incremental highlight must be faster than full highlight: inc={inc_elapsed:?}, full={full_elapsed:?}"
        );
    }
}
