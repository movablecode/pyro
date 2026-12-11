//! Pure per-language symbol outline extraction (ed-13 "go to symbol").
//!
//! Deliberately simple: one small set of anchored regexes per language —
//! no parser, no comment stripper. A line is a symbol when it MATCHES a rule
//! at the start of the (indent-allowed) line, which naturally keeps comments
//! out (`// fn fake`, `# def fake` never match their language's rules).
//! Unknown/untitled languages fall back to the generic prefix scan in
//! `buffer::Buffer::extract_symbols` — the caller decides.

use regex::Regex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutlineLang {
    Rust,
    Python,
    JavaScript,
    TypeScript,
    Lua,
    Go,
    Markdown,
}

/// Map a file name (or extension alone, case-insensitive) to an outline
/// language. Takes the LAST extension (`build.test.ts` -> TypeScript).
pub fn lang_for_filename(filename: Option<&str>) -> Option<OutlineLang> {
    let name = filename?;
    let ext = name.rsplit('.').next()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "rs" => OutlineLang::Rust,
        "py" | "pyi" => OutlineLang::Python,
        "js" | "jsx" | "mjs" | "cjs" => OutlineLang::JavaScript,
        "ts" | "tsx" | "mts" | "cts" => OutlineLang::TypeScript,
        "lua" => OutlineLang::Lua,
        "go" => OutlineLang::Go,
        "md" | "markdown" => OutlineLang::Markdown,
        _ => return None,
    })
}

/// The anchored per-language rules. Each pattern matches against the RAW
/// line (leading indentation allowed) and marks it as a symbol line.
fn patterns(lang: OutlineLang) -> Vec<Regex> {
    let pats: &[&str] = match lang {
        OutlineLang::Rust => &[
            r#"^\s*(pub(\([^)]*\))?\s+)?(async\s+|unsafe\s+|const\s+|extern\s+"[^"]*"\s+)*(fn|struct|enum|union|trait|mod|type)\s+\w"#,
            r"^\s*impl(\s*<[^>]*>)?\s+\w",
            r"^\s*macro_rules!\s*\w+",
        ],
        OutlineLang::Python => &[
            r"^\s*(async\s+)?def\s+\w",
            r"^\s*class\s+\w",
        ],
        OutlineLang::JavaScript | OutlineLang::TypeScript => &[
            r"^\s*(export\s+)?(default\s+)?(async\s+)?function\s+\w",
            r"^\s*(export\s+)?(abstract\s+)?class\s+\w",
            r"^\s*(export\s+)?(const|let|var)\s+\w+\s*(:[^=]*)?=\s*(async\s+)?(\(|function\b|class\b)",
            r"^\s*(export\s+)?(default\s+)?(async\s+)?\w[\w$]*\s*\([^)]*\)\s*\{\s*$",
        ],
        OutlineLang::Lua => &[
            r"^\s*(local\s+)?function\s+[\w.:]+",
            r"^\s*[\w.]+\s*=\s*function\b",
        ],
        OutlineLang::Go => &[
            r"^func\s+(\(\s*\w*\s*\*?\w+\s*\)\s*)?\w",
            r"^type\s+\w+\s+(struct|interface)\b",
        ],
        OutlineLang::Markdown => &[
            r"^#{1,6}\s+\S",
        ],
    };
    pats.iter()
        .map(|p| Regex::new(p).expect("outline pattern is a valid regex"))
        .collect()
}

/// Same summary shape the generic scanner has always produced:
/// drop everything from the first `{`, trim, cap at 64 chars.
pub fn summarize(line: &str) -> String {
    line.split('{')
        .next()
        .unwrap_or(line)
        .trim()
        .chars()
        .take(64)
        .collect()
}

/// True when `line` opens a symbol of `lang` at its start.
// h-02b: outline-line classifier used by cfg(test) proofs only.
#[cfg(test)]
pub fn is_symbol_line(lang: OutlineLang, line: &str) -> bool {
    patterns(lang).iter().any(|re| re.is_match(line))
}

/// Outline for `text`: (0-based line index, summary) in file order.
pub fn extract_outline(text: &str, lang: OutlineLang) -> Vec<(usize, String)> {
    let rules = patterns(lang);
    text.lines()
        .enumerate()
        .filter(|(_, line)| rules.iter().any(|re| re.is_match(line)))
        .map(|(i, line)| (i, summarize(line)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str, lang: OutlineLang) -> Vec<String> {
        extract_outline(text, lang).into_iter().map(|(_, s)| s).collect()
    }

    #[test]
    fn lang_detection_by_extension() {
        assert_eq!(lang_for_filename(Some("main.rs")), Some(OutlineLang::Rust));
        assert_eq!(lang_for_filename(Some("SCRIPT.PY")), Some(OutlineLang::Python));
        assert_eq!(lang_for_filename(Some("build.test.ts")), Some(OutlineLang::TypeScript));
        assert_eq!(lang_for_filename(Some("app.jsx")), Some(OutlineLang::JavaScript));
        assert_eq!(lang_for_filename(Some("init.lua")), Some(OutlineLang::Lua));
        assert_eq!(lang_for_filename(Some("server.go")), Some(OutlineLang::Go));
        assert_eq!(lang_for_filename(Some("README.markdown")), Some(OutlineLang::Markdown));
        assert_eq!(lang_for_filename(Some("Makefile")), None);
        assert_eq!(lang_for_filename(Some("archive.tar.gz")), None);
        assert_eq!(lang_for_filename(None), None);
    }

    #[test]
    fn rust_outline_finds_defs_skips_comments() {
        let text = "\
// fn fake_in_comment() {}
/// pub struct AlsoFake
pub(crate) fn helper(x: u8) -> u8 {
    let y = 1;
}
async fn fetch() {}
pub struct Thing {
    field: u32,
}
impl Thing {
    pub fn method(&self) {}
}
macro_rules! shim {
    () => {};
}
const CONST_LIKE: &str = \"x\";
";
        let got = lines(text, OutlineLang::Rust);
        assert_eq!(
            got,
            vec![
                "pub(crate) fn helper(x: u8) -> u8",
                "async fn fetch()",
                "pub struct Thing",
                "impl Thing",
                "pub fn method(&self)",
                "macro_rules! shim",
            ]
        );
    }

    #[test]
    fn python_outline_skips_comments_and_uses_indent() {
        let text = "\
# def commented_out():
import os

class Loader:
    def load(self, path):
        pass

    async def fetch(self):
        pass

def main():
    pass
";
        let got = lines(text, OutlineLang::Python);
        assert_eq!(
            got,
            vec!["class Loader:", "def load(self, path):", "async def fetch(self):", "def main():"]
        );
    }

    #[test]
    fn js_ts_outline_functions_classes_arrows() {
        let text = "\
// function commented() {}
export function connect(host) {
}
class Pane {
const handler = (ev) => {
const url = compute();
export const Runner = class {
";
        let got = lines(text, OutlineLang::TypeScript);
        assert_eq!(
            got,
            vec![
                "export function connect(host)",
                "class Pane",
                "const handler = (ev) =>",
                "export const Runner = class",
            ]
        );
    }

    #[test]
    fn lua_outline_functions_and_assignments() {
        let text = "\
-- function commented()
local function helper(a)
end
function M.open(path)
M.close = function(self)
";
        let got = lines(text, OutlineLang::Lua);
        assert_eq!(
            got,
            vec![
                "local function helper(a)",
                "function M.open(path)",
                "M.close = function(self)",
            ]
        );
    }

    #[test]
    fn go_outline_receivers_and_types() {
        let text = "\
// func commented()
package main

func main() {
}

func (s *Server) Listen(port int) error {
}

type Config struct {
	Addr string
}
";
        let got = lines(text, OutlineLang::Go);
        assert_eq!(
            got,
            vec!["func main()", "func (s *Server) Listen(port int) error", "type Config struct"]
        );
    }

    #[test]
    fn markdown_headings_only_with_space() {
        let text = "\
# Title
## Section
###### Deep
#NotAHeading
#!/bin/sh
body text
";
        let got = lines(text, OutlineLang::Markdown);
        assert_eq!(got, vec!["# Title", "## Section", "###### Deep"]);
    }

    #[test]
    fn summary_cuts_at_brace_and_caps_64() {
        let long = format!("fn {}() {{", "a".repeat(100));
        let s = summarize(&long);
        assert_eq!(s.chars().count(), 64);
        assert!(!s.contains('{'));
        assert_eq!(summarize("  class A:  "), "class A:");
    }

    #[test]
    fn empty_text_yields_no_symbols() {
        assert_eq!(extract_outline("", OutlineLang::Rust), vec![]);
        assert_eq!(extract_outline("   \n\n", OutlineLang::Python), Vec::<(usize, String)>::new());
    }

    #[test]
    fn every_pattern_compiles_and_is_language_scoped() {
        // A line that is a symbol in exactly one language must not leak:
        // `# Title` is markdown-only, `fn x()` is rust-only.
        assert!(is_symbol_line(OutlineLang::Markdown, "# Title"));
        assert!(!is_symbol_line(OutlineLang::Python, "# Title"));
        assert!(is_symbol_line(OutlineLang::Rust, "fn x() {}"));
        assert!(!is_symbol_line(OutlineLang::Lua, "fn x() {}"));
    }
}
