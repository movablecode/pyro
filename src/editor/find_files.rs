//! ed-15a: find-in-files engine — scan a folder (or an explicit file list)
//! for a literal/regex query and return a plain results model. No rope, no
//! UI state, no callbacks: `Hit` carries everything the results panel
//! (ed-15b) needs to jump (path, 1-based line, char columns of the first
//! match in the raw line) and to render one line (trimmed snippet).
//!
//! Filters applied while searching: case/word/regex matching options
//! (shared with the buffer search layer), folder/file ignore rules
//! (same glob style as the project config excludes), a per-file size cap,
//! a binary sniff (NUL in the first bytes), a depth cap, and a total hit
//! cap (`truncated` when it was reached — more results may exist).

use std::path::{Path, PathBuf};

use super::search::{LineMatcher, SearchOptions};
use super::workspace::is_excluded;

pub const DEFAULT_MAX_FILE_SIZE: u64 = 1_048_576; // 1 MiB
pub const DEFAULT_MAX_RESULTS: usize = 200;
pub const DEFAULT_MAX_DEPTH: usize = 8;
/// Snippets never grow past this many chars; matches are reported with
/// columns on the RAW line, so trimming the snippet never shifts them.
pub const SNIPPET_MAX_CHARS: usize = 100;
/// NUL byte within this many leading bytes => binary, skipped.
pub const BINARY_SNIFF_BYTES: usize = 512;

#[derive(Debug, Clone)]
pub struct FindOptions {
    pub query: String,
    /// Case / whole-word / regex toggles (same semantics as buffer search).
    pub match_opts: SearchOptions,
    /// Files larger than this many bytes are skipped and counted.
    pub max_file_size: u64,
    /// Stop after this many hits; `FindResults::truncated` says so.
    pub max_results: usize,
    pub max_depth: usize,
    /// Folder-name globs that are never entered (e.g. ".git", "node_modules").
    pub folder_excludes: Vec<String>,
    /// File-name globs that are never opened (e.g. "*.dll").
    pub file_excludes: Vec<String>,
}

impl Default for FindOptions {
    fn default() -> Self {
        Self {
            query: String::new(),
            match_opts: SearchOptions::default(),
            max_file_size: DEFAULT_MAX_FILE_SIZE,
            max_results: DEFAULT_MAX_RESULTS,
            max_depth: DEFAULT_MAX_DEPTH,
            folder_excludes: Vec::new(),
            file_excludes: Vec::new(),
        }
    }
}

impl FindOptions {
    /// Case-insensitive literal query with the default caps (palette-style).
    pub fn literal(query: &str) -> Self {
        Self { query: query.to_string(), match_opts: SearchOptions::literal(false), ..Self::default() }
    }
}

/// One line with a match. Columns are CHAR indices into the raw (unttrimmed,
/// un-truncated) line: `col_start..col_end` is the first match on that line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub path: PathBuf,
    /// Repo-relative path with '/' separators (for display).
    pub rel_path: String,
    /// 1-based line number.
    pub line: usize,
    pub col_start: usize,
    pub col_end: usize,
    /// Line trimmed and capped to [`SNIPPET_MAX_CHARS`] chars.
    pub snippet: String,
}

/// Plain results model handed to the caller (ed-15b renders it).
#[derive(Debug, Clone, Default)]
pub struct FindResults {
    pub hits: Vec<Hit>,
    /// Text files actually read and scanned.
    pub files_scanned: usize,
    pub files_skipped_large: usize,
    pub files_skipped_binary: usize,
    pub files_errored: usize,
    /// The hit cap was reached: more results may exist.
    pub truncated: bool,
    /// Set (and nothing scanned) when `match_opts.regex` had a bad pattern.
    pub invalid_regex: Option<String>,
}

impl FindResults {
    /// Distinct files the hits live in.
    pub fn files_matched(&self) -> usize {
        let mut seen: Vec<&Path> = Vec::new();
        for h in &self.hits {
            if !seen.contains(&h.path.as_path()) {
                seen.push(&h.path);
            }
        }
        seen.len()
    }

    /// One-line status for the results panel header.
    pub fn summary_text(&self) -> String {
        if let Some(err) = &self.invalid_regex {
            return format!("invalid regex: {err}");
        }
        match self.hits.len() {
            0 => "No results".to_string(),
            n => {
                let f = self.files_matched();
                format!(
                    "{n} hit{} in {f} file{}",
                    if n == 1 { "" } else { "s" },
                    if f == 1 { "" } else { "s" }
                )
            }
        }
    }
}

/// NUL byte in the leading window => treat as binary.
pub fn looks_binary(bytes: &[u8]) -> bool {
    bytes[..bytes.len().min(BINARY_SNIFF_BYTES)].contains(&0)
}

/// Trimmed, capped display snippet for a matched line.
pub fn snippet_for(line: &str) -> String {
    line.trim().chars().take(SNIPPET_MAX_CHARS).collect()
}

/// Search a whole folder: walk with the ignore rules and depth cap, then
/// scan every collected file. A bad regex is reported without walking.
pub fn find_in_files(root: &Path, opts: &FindOptions) -> FindResults {
    if let Err(err) = LineMatcher::new(&opts.query, opts.match_opts) {
        let mut out = FindResults::default();
        out.invalid_regex = Some(err);
        return out;
    }
    let files = collect_files(root, opts);
    search_files(&files, opts)
}

/// Search an explicit `(rel_path, path)` list — for callers that already
/// collected files (the Ctrl+Shift+F palette). Ignore rules and max_depth
/// in `opts` do not apply to a pre-filtered list; the caps do.
pub fn search_files(files: &[(String, PathBuf)], opts: &FindOptions) -> FindResults {
    let mut out = FindResults::default();
    let matcher = match LineMatcher::new(&opts.query, opts.match_opts) {
        Ok(m) => m,
        Err(err) => {
            out.invalid_regex = Some(err);
            return out;
        }
    };
    if opts.query.is_empty() {
        return out;
    }
    for (rel, path) in files {
        scan_file(path, rel, &matcher, opts, &mut out);
        if out.hits.len() >= opts.max_results {
            out.truncated = true;
            break;
        }
    }
    out
}

/// Files under `root` matching the ignore rules (dirs not entered, files
/// not listed), depth-capped, sorted case-insensitively by relative path.
pub fn collect_files(root: &Path, opts: &FindOptions) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    if root.is_dir() {
        walk(root, root, 0, opts, &mut out);
    }
    out.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
    out
}

fn walk(base: &Path, dir: &Path, depth: usize, opts: &FindOptions, out: &mut Vec<(String, PathBuf)>) {
    if depth > opts.max_depth {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    // Deterministic order regardless of filesystem readdir order.
    let mut names: Vec<_> = entries.flatten().collect();
    names.sort_by_key(|e| e.file_name().to_string_lossy().into_owned());
    for entry in names {
        let p = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_dir = entry.file_type().map_or_else(|_| p.is_dir(), |ft| ft.is_dir());
        if is_dir {
            if !is_excluded(&name, &opts.folder_excludes) {
                walk(base, &p, depth + 1, opts, out);
            }
        } else if !is_excluded(&name, &opts.file_excludes) {
            let rel = p
                .strip_prefix(base)
                .unwrap_or(&p)
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, p));
        }
    }
}

fn scan_file(
    path: &Path,
    rel: &str,
    matcher: &LineMatcher,
    opts: &FindOptions,
    out: &mut FindResults,
) {
    let Ok(meta) = std::fs::metadata(path) else {
        out.files_errored += 1;
        return;
    };
    if meta.len() > opts.max_file_size {
        out.files_skipped_large += 1;
        return;
    }
    let Ok(bytes) = std::fs::read(path) else {
        out.files_errored += 1;
        return;
    };
    if looks_binary(&bytes) {
        out.files_skipped_binary += 1;
        return;
    }
    out.files_scanned += 1;
    let text = String::from_utf8_lossy(&bytes);
    for (idx, line) in text.lines().enumerate() {
        if let Some(m) = matcher.find_in_line(line).into_iter().next() {
            out.hits.push(Hit {
                path: path.to_path_buf(),
                rel_path: rel.to_string(),
                line: idx + 1,
                col_start: m.start,
                col_end: m.end,
                snippet: snippet_for(line),
            });
            if out.hits.len() >= opts.max_results {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pyro_find_files_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn write(path: &Path, content: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn opts(_root: &Path, q: &str) -> FindOptions {
        FindOptions { folder_excludes: vec![".git".into(), "node_modules".into()], ..FindOptions::literal(q) }
    }

    #[test]
    fn literal_ci_hit_columns_and_trimmed_snippet() {
        let d = tmp_dir("literal");
        write(&d.join("src/a.rs"), "fn f() {\n    let Pyro_Find_Target = 1;\n}\n");
        let r = find_in_files(&d, &opts(&d, "pyro_find_target"));
        assert_eq!(r.hits.len(), 1);
        let h = &r.hits[0];
        assert_eq!(h.rel_path, "src/a.rs");
        assert_eq!(h.line, 2);
        // Columns are char indices into the RAW line: 4 spaces + "let ".
        assert_eq!((h.col_start, h.col_end), (8, 24));
        assert_eq!(h.snippet, "let Pyro_Find_Target = 1;");
        assert_eq!(r.files_scanned, 1);
        assert!(!r.truncated);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn case_sensitive_toggle() {
        let d = tmp_dir("case");
        write(&d.join("f.txt"), "foo FOO\n");
        let ci = find_in_files(&d, &opts(&d, "foo"));
        assert_eq!(ci.hits.len(), 1); // one line, both forms match ci
        let cs = find_in_files(
            &d,
            &FindOptions { query: "FOO".into(), match_opts: SearchOptions::literal(true), ..FindOptions::default() },
        );
        assert_eq!(cs.hits[0].col_start, 4); // only the uppercase form
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn whole_word_toggle() {
        let d = tmp_dir("word");
        write(&d.join("f.txt"), "random rand randy\n");
        let any = find_in_files(&d, &opts(&d, "rand"));
        assert_eq!(any.hits[0].col_start, 0);
        let ww = find_in_files(
            &d,
            &FindOptions {
                query: "rand".into(),
                match_opts: SearchOptions { whole_word: true, ..SearchOptions::literal(false) },
                ..FindOptions::default()
            },
        );
        assert_eq!(ww.hits[0].col_start, 7); // only the standalone "rand"
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn regex_and_invalid_regex() {
        let d = tmp_dir("regex");
        write(&d.join("f.txt"), "block lock flocked\n");
        let rx = FindOptions {
            query: "lo.k".into(),
            match_opts: SearchOptions { regex: true, ..SearchOptions::default() },
            ..FindOptions::default()
        };
        let r = find_in_files(&d, &rx);
        assert_eq!(r.hits[0].col_start, 1); // "lock" in "block"
        let bad = FindOptions { query: "([".into(), ..rx.clone() };
        let r = find_in_files(&d, &bad);
        assert!(r.hits.is_empty());
        assert!(r.invalid_regex.is_some());
        assert_eq!(r.summary_text(), format!("invalid regex: {}", r.invalid_regex.unwrap()));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn size_cap_skips_large_files() {
        let d = tmp_dir("size");
        write(&d.join("small.txt"), "needle\n");
        write(&d.join("big.txt"), &"needle and ".repeat(200)); // > 1000 bytes
        let r = find_in_files(&d, &FindOptions { max_file_size: 1000, ..opts(&d, "needle") });
        assert_eq!(r.hits.len(), 1);
        assert_eq!(r.files_skipped_large, 1);
        assert_eq!(r.files_scanned, 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn ignore_rules_skip_dirs_and_files() {
        let d = tmp_dir("ignore");
        write(&d.join("keep.txt"), "needle\n");
        write(&d.join("node_modules/dep/x.js"), "needle\n");
        write(&d.join(".git/hook.sh"), "needle\n");
        write(&d.join("build.log"), "needle\n");
        let o = FindOptions { file_excludes: vec!["*.log".into()], ..opts(&d, "needle") };
        let files = collect_files(&d, &o);
        let names: Vec<&str> = files.iter().map(|(r, _)| r.as_str()).collect();
        assert_eq!(names, ["keep.txt"]);
        let r = find_in_files(&d, &o);
        assert_eq!(r.hits.len(), 1);
        assert_eq!(r.hits[0].rel_path, "keep.txt");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn binary_files_skipped_and_counted() {
        let d = tmp_dir("binary");
        std::fs::write(d.join("blob.bin"), b"\x00\x01needle").unwrap();
        write(&d.join("text.txt"), "needle\n");
        let r = find_in_files(&d, &opts(&d, "needle"));
        assert_eq!(r.hits.len(), 1);
        assert_eq!(r.files_skipped_binary, 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn hit_cap_sets_truncated() {
        let d = tmp_dir("cap");
        write(&d.join("f.txt"), "x\nx\nx\nx\nx\n");
        let r = find_in_files(&d, &FindOptions { max_results: 2, ..opts(&d, "x") });
        assert_eq!(r.hits.len(), 2);
        assert!(r.truncated);
        assert_eq!(r.summary_text(), "2 hits in 1 file");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn ordering_is_alphabetical_then_lines_and_multibyte_columns() {
        let d = tmp_dir("order");
        write(&d.join("b.txt"), "needle second\n");
        write(&d.join("a.txt"), "needle one\nplain\nneedle three\n");
        write(&d.join("cjk.txt"), "값이 있는 needle 줄\n");
        let r = find_in_files(&d, &opts(&d, "needle"));
        let rels: Vec<&str> = r.hits.iter().map(|h| h.rel_path.as_str()).collect();
        assert_eq!(rels, ["a.txt", "a.txt", "b.txt", "cjk.txt"]);
        assert_eq!((r.hits[0].line, r.hits[1].line), (1, 3));
        // Char columns, not byte columns: "값이 있는 " is 6 chars.
        assert_eq!(r.hits[3].col_start, 6);
        assert_eq!(r.files_matched(), 3);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn depth_cap_stops_walk() {
        let d = tmp_dir("depth");
        write(&d.join("l1/l2/l3/deep.txt"), "needle\n");
        let deep = find_in_files(&d, &FindOptions { max_depth: 2, ..opts(&d, "needle") });
        assert!(deep.hits.is_empty());
        let ok = find_in_files(&d, &FindOptions { max_depth: 3, ..opts(&d, "needle") });
        assert_eq!(ok.hits.len(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn explicit_file_list_search_and_summary() {
        let d = tmp_dir("list");
        write(&d.join("a.txt"), "needle here\n");
        write(&d.join("skip.txt"), "needle here\n");
        let list = vec![("a.txt".to_string(), d.join("a.txt"))];
        let r = search_files(&list, &FindOptions::literal("needle"));
        assert_eq!(r.hits.len(), 1);
        assert_eq!(r.summary_text(), "1 hit in 1 file");
        let none = search_files(&list, &FindOptions::literal("haystack"));
        assert_eq!(none.summary_text(), "No results");
        // An empty query searches nothing instead of matching everything.
        let empty = search_files(&list, &FindOptions::literal(""));
        assert!(empty.hits.is_empty());
        assert_eq!(empty.files_scanned, 0);
        let _ = std::fs::remove_dir_all(&d);
    }
}
