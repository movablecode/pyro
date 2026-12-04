//! Pure find/replace search layer (ed-04): no rope, no I/O, no UI state.
//!
//! All ranges are CHAR indices (not byte indices) into the text so callers
//! can map them straight onto rope positions. Matching is deterministic:
//! literal matching is a plain scan; regex matching uses the bundled regex
//! crate. Zero-length regex matches are skipped so "find next" always
//! advances.

use regex::RegexBuilder;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SearchOptions {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
}

impl SearchOptions {
    /// Literal search with just the case toggle (legacy call sites).
    pub fn literal(case_sensitive: bool) -> Self {
        Self { case_sensitive, whole_word: false, regex: false }
    }
}

/// One match: `[start, end)` in char indices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatchRange {
    pub start: usize,
    pub end: usize,
}

/// Result of a buffer search; `index` is 1-based like the old UI tuple.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FindOutcome {
    Found { index: usize, total: usize, wrapped: bool },
    NotFound,
    InvalidRegex(String),
}

impl FindOutcome {
    /// Back-compatible (index, total) pair for callers that ignore notices.
    pub fn match_pos(&self) -> (usize, usize) {
        match self {
            FindOutcome::Found { index, total, .. } => (*index, *total),
            _ => (0, 0),
        }
    }

    /// Short user-facing notice: wrap warning / regex error, empty otherwise.
    /// (The `(i/total)` counter itself is rendered from `match_pos`.)
    pub fn notice(&self) -> String {
        match self {
            FindOutcome::Found { wrapped: true, .. } => "wrapped".to_string(),
            FindOutcome::InvalidRegex(msg) => format!("invalid regex: {msg}"),
            _ => String::new(),
        }
    }
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// 1:1 case folding (first lowercase mapping), keeps char-index alignment.
fn fold_char(ch: char) -> char {
    ch.to_lowercase().next().unwrap_or(ch)
}

fn build_regex(pattern: &str, opts: &SearchOptions) -> Result<regex::Regex, String> {
    // Whole-word wraps in a non-capturing group so $1.. still refer to the user's captures.
    let full = if opts.whole_word { format!(r"\b(?:{pattern})\b") } else { pattern.to_string() };
    RegexBuilder::new(&full)
        .case_insensitive(!opts.case_sensitive)
        .build()
        .map_err(|e| e.to_string())
}

/// A query compiled once to match many strings (ed-15a find-in-files
/// engine). Literal matching mirrors `find_all` exactly (char indices,
/// 1:1 case fold, word boundaries); regex matching compiles once and
/// reuses the build across every line.
#[derive(Debug, Clone)]
pub struct LineMatcher {
    /// Literal needle, case-folded when case-insensitive.
    needle: Vec<char>,
    /// Case-insensitive literal: fold the haystack too so both sides compare.
    fold_haystack: bool,
    whole_word: bool,
    rx: Option<regex::Regex>,
}

impl LineMatcher {
    /// Err(human message) when `opts.regex` and the pattern is invalid.
    pub fn new(query: &str, opts: SearchOptions) -> Result<Self, String> {
        if opts.regex {
            let re = build_regex(query, &opts)?;
            Ok(Self { needle: Vec::new(), fold_haystack: false, whole_word: false, rx: Some(re) })
        } else {
            let q: Vec<char> = query.chars().collect();
            let needle = if opts.case_sensitive {
                q
            } else {
                q.iter().map(|&c| fold_char(c)).collect()
            };
            Ok(Self { needle, fold_haystack: !opts.case_sensitive, whole_word: opts.whole_word, rx: None })
        }
    }

    /// All non-overlapping matches in one line, char indices, in order.
    /// An empty needle never matches (same guard as `find_all`).
    pub fn find_in_line(&self, text: &str) -> Vec<MatchRange> {
        let mut out = Vec::new();
        if let Some(re) = &self.rx {
            let mut prev_byte = 0_usize;
            let mut base_chars = 0_usize;
            for m in re.find_iter(text) {
                if m.start() == m.end() {
                    continue; // empty match: never useful for find/replace-all
                }
                base_chars += text[prev_byte..m.start()].chars().count();
                prev_byte = m.start();
                let start = base_chars;
                let end = start + m.as_str().chars().count();
                out.push(MatchRange { start, end });
            }
            return out;
        }
        if self.needle.is_empty() {
            return out;
        }
        let raw: Vec<char> = text.chars().collect();
        let hay: Vec<char> = if self.fold_haystack {
            raw.iter().map(|&c| fold_char(c)).collect()
        } else {
            raw
        };
        let mut i = 0_usize;
        while i + self.needle.len() <= hay.len() {
            if hay[i..i + self.needle.len()] == self.needle[..] {
                let end = i + self.needle.len();
                // Folding preserves alphanumeric-ness in practice; word checks
                // on the folded text match the checks on the original.
                let left_ok = i == 0 || !is_word_char(hay[i - 1]);
                let right_ok = end == hay.len() || !is_word_char(hay[end]);
                if !self.whole_word || (left_ok && right_ok) {
                    out.push(MatchRange { start: i, end });
                }
                i = end;
            } else {
                i += 1;
            }
        }
        out
    }

    /// Replace every match in one line with `replacement` (ed-15b replace
    /// engine). Same matcher semantics as `find_in_line`. Regex mode expands
    /// `$0..$9`/`${name}` captures in the replacement (regex-crate syntax);
    /// literal replacements are inserted verbatim (`$` stays `$`) — matching
    /// `search::replacement_plan` exactly. `None` = nothing matched.
    pub fn replace_in_line(&self, text: &str, replacement: &str) -> Option<(String, usize)> {
        if let Some(re) = &self.rx {
            let mut out = String::new();
            let mut prev = 0_usize;
            let mut n = 0_usize;
            for caps in re.captures_iter(text) {
                match caps.get(0) {
                    Some(m) if m.start() != m.end() => {
                        out.push_str(&text[prev..m.start()]);
                        caps.expand(replacement, &mut out);
                        prev = m.end();
                        n += 1;
                    }
                    _ => continue, // empty match: same skip rule as find_in_line
                }
            }
            if n == 0 {
                return None;
            }
            out.push_str(&text[prev..]);
            return Some((out, n));
        }
        let matches = self.find_in_line(text);
        if matches.is_empty() {
            return None;
        }
        let chars: Vec<char> = text.chars().collect();
        let mut out = String::new();
        let mut prev = 0_usize;
        for m in &matches {
            out.extend(chars[prev..m.start].iter());
            out.push_str(replacement);
            prev = m.end;
        }
        out.extend(chars[prev..].iter());
        Some((out, matches.len()))
    }
}

/// All non-overlapping matches of `query` in `text`, in order.
/// Err(human message) when `opts.regex` and the pattern is invalid.
pub fn find_all(text: &str, query: &str, opts: &SearchOptions) -> Result<Vec<MatchRange>, String> {
    if query.is_empty() {
        return Ok(Vec::new());
    }
    Ok(LineMatcher::new(query, *opts)?.find_in_line(text))
}

/// Matches paired with their replacement text. Regex replacements expand
/// `$0..$9`/`${name}` captures (regex-crate syntax); literal replacements
/// are inserted verbatim (`$` stays `$`).
pub fn replacement_plan(
    text: &str,
    query: &str,
    replacement: &str,
    opts: &SearchOptions,
) -> Result<Vec<(MatchRange, String)>, String> {
    let matches = find_all(text, query, opts)?;
    if !opts.regex {
        return Ok(matches.into_iter().map(|m| (m, replacement.to_string())).collect());
    }
    if matches.is_empty() {
        return Ok(Vec::new());
    }
    let re = build_regex(query, opts)?;
    let mut out = Vec::new();
    let mut prev_byte = 0_usize;
    let mut base_chars = 0_usize;
    for caps in re.captures_iter(text) {
        let m = match caps.get(0) {
            Some(m) if m.start() != m.end() => m,
            _ => continue,
        };
        base_chars += text[prev_byte..m.start()].chars().count();
        prev_byte = m.start();
        let start = base_chars;
        let end = start + m.as_str().chars().count();
        let mut rep = String::new();
        caps.expand(replacement, &mut rep);
        out.push((MatchRange { start, end }, rep));
    }
    Ok(out)
}

/// Next forward match from char `anchor`. Returns (index, wrapped).
pub fn pick_forward(matches: &[MatchRange], anchor: usize) -> Option<(usize, bool)> {
    match matches.iter().position(|m| m.start >= anchor) {
        Some(i) => Some((i, false)),
        None if matches.is_empty() => None,
        None => Some((0, true)),
    }
}

/// Next backward match from char `anchor`. Returns (index, wrapped).
pub fn pick_backward(matches: &[MatchRange], anchor: usize) -> Option<(usize, bool)> {
    match matches.iter().rposition(|m| m.start < anchor) {
        Some(i) => Some((i, false)),
        None if matches.is_empty() => None,
        None => Some((matches.len() - 1, true)),
    }
}

/// "Replaced 3 occurrences" style feedback for replace-all (ed-04: show count).
/// ed-13: Go-to-Line (Ctrl+G) target for the raw bar input. Digits-only
/// input, 1-based like the UI; returns a 0-based line clamped into the
/// buffer (`line_count` from `Buffer::line_count`). `None` = nothing to do
/// (empty / non-numeric input; the bar just closes). `"0"` lands on the
/// first line, matching the historical behavior.
pub fn goto_line_target(query: &str, line_count: usize) -> Option<usize> {
    let line_1 = query.trim().parse::<usize>().ok()?;
    Some(line_1.saturating_sub(1).min(line_count.saturating_sub(1)))
}

pub fn replace_status(count: usize) -> String {
    match count {
        0 => "Nothing replaced".to_string(),
        1 => "Replaced 1 occurrence".to_string(),
        n => format!("Replaced {n} occurrences"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(f: fn(&mut SearchOptions)) -> SearchOptions {
        let mut o = SearchOptions::default();
        f(&mut o);
        o
    }
    fn ci(o: &mut SearchOptions) {
        o.case_sensitive = false; // default is already false; kept for readability
    }

    // --- ed-13 Go to Line (Ctrl+G) pure target resolution ---

    // --- ed-15a LineMatcher: compiled once, identical to find_all ---

    #[test]
    fn line_matcher_matches_find_all_across_options() {
        let lines = [
            "random rand randy RAND",
            "let x = find_it(); // find_it again",
            "\u{ac00}\u{ac01} x\u{b54c}y \u{d55c}\u{ae00}",
            "block lock flocked",
            "",
        ];
        let cases: Vec<(&str, SearchOptions)> = vec![
            ("rand", SearchOptions::literal(false)),
            ("rand", SearchOptions::literal(true)),
            ("rand", SearchOptions { whole_word: true, ..SearchOptions::literal(false) }),
            ("RAND", SearchOptions { whole_word: true, ..SearchOptions::literal(false) }),
            ("x.y", SearchOptions { regex: true, ..SearchOptions::default() }),
            ("rand|lock", SearchOptions { regex: true, whole_word: true, ..SearchOptions::default() }),
            ("\u{ac01} x", SearchOptions::literal(false)),
        ];
        for (q, o) in cases {
            let m = LineMatcher::new(q, o).unwrap();
            for line in lines {
                assert_eq!(
                    m.find_in_line(line),
                    find_all(line, q, &o).unwrap(),
                    "LineMatcher/find_all differ for {q:?} on {line:?}"
                );
            }
            // A multi-line scan line-by-line equals one find_all on the text.
        }
        assert!(LineMatcher::new("([", SearchOptions { regex: true, ..SearchOptions::default() }).is_err());
    }

    #[test]
    fn line_matcher_empty_query_never_matches() {
        let m = LineMatcher::new("", SearchOptions::default()).unwrap();
        assert!(m.find_in_line("anything").is_empty());
    }

    #[test]
    fn goto_line_target_basic_and_whitespace() {
        assert_eq!(goto_line_target("42", 100), Some(41));
        assert_eq!(goto_line_target(" 7 ", 100), Some(6));
        assert_eq!(goto_line_target("1", 100), Some(0));
    }

    #[test]
    fn goto_line_target_clamps_and_rejects() {
        // Past the end lands on the last line, not nowhere.
        assert_eq!(goto_line_target("999999", 10), Some(9));
        // "0" historically lands on the first line (no underflow).
        assert_eq!(goto_line_target("0", 10), Some(0));
        // Non-numeric / empty input closes the bar without moving.
        assert_eq!(goto_line_target("", 10), None);
        assert_eq!(goto_line_target("  ", 10), None);
        assert_eq!(goto_line_target("abc", 10), None);
        assert_eq!(goto_line_target("12x", 10), None);
        assert_eq!(goto_line_target("-3", 10), None);
    }

    #[test]
    fn goto_line_target_empty_buffer_single_line() {
        assert_eq!(goto_line_target("5", 1), Some(0));
    }


    fn starts(text: &str, query: &str, o: &SearchOptions) -> Vec<usize> {
        find_all(text, query, o).unwrap().into_iter().map(|m| m.start).collect()
    }

    #[test]
    fn literal_case_sensitivity() {
        let cs = opts(|o| o.case_sensitive = true);
        let oi = opts(ci);
        assert_eq!(starts("Cat cat CAT", "cat", &cs), vec![4]);
        assert_eq!(starts("Cat cat CAT", "cat", &oi), vec![0, 4, 8]);
        assert_eq!(find_all("abc", "abc", &oi).unwrap()[0], MatchRange { start: 0, end: 3 });
    }

    #[test]
    fn literal_whole_word_boundaries() {
        let mut o = SearchOptions::default();
        o.whole_word = true;
        assert_eq!(starts("the cat concatenated cat.", "cat", &o), vec![4, 21]);
        assert_eq!(starts("category Catamaran", "cat", &o), Vec::<usize>::new());
        assert_eq!(starts("_cat cat", "cat", &o), vec![5]); // underscore is a word char
        assert_eq!(starts("cat, cat", "cat", &o), vec![0, 5]); // punctuation edges count
        // A CJK neighbor counts as a word char, so "한cat" is not a whole-word "cat".
        assert_eq!(starts("한cat cat", "cat", &o), vec![5]);
    }

    #[test]
    fn literal_returns_char_not_byte_ranges() {
        let o = SearchOptions::default();
        // "한" is 3 bytes but 1 char.
        let ms = find_all("한 cat", "cat", &o).unwrap();
        assert_eq!(ms, vec![MatchRange { start: 2, end: 5 }]);
    }

    #[test]
    fn literal_matches_do_not_overlap() {
        let o = SearchOptions::default();
        assert_eq!(starts("aaaa", "aa", &o), vec![0, 2]);
    }

    #[test]
    fn empty_query_never_matches_and_never_errors() {
        let mut o = SearchOptions::default();
        assert!(find_all("abc", "", &o).unwrap().is_empty());
        o.regex = true;
        assert!(find_all("abc", "", &o).unwrap().is_empty());
    }

    #[test]
    fn regex_basic_classes_and_alternation() {
        let mut o = SearchOptions::default();
        o.regex = true;
        assert_eq!(starts("a1 bb 22 c", r"\d+", &o), vec![1, 6]);
        assert_eq!(starts("foo bar baz", "bar|baz", &o), vec![4, 8]);
        assert_eq!(starts("tack tick tok", "t[aeiou]ck", &o), vec![0, 5]);
        // '.' does not cross the newline.
        assert_eq!(starts("ab\ncd", "b.c", &o), Vec::<usize>::new());
    }

    #[test]
    fn regex_respects_case_toggle() {
        let mut o = SearchOptions::default();
        o.regex = true;
        o.case_sensitive = true;
        assert_eq!(starts("Ab aB AB", "[Aa]b", &o), vec![0]);
        o.case_sensitive = false;
        assert_eq!(starts("Cat CAT cat", "[a-z]+", &o), vec![0, 4, 8]);
        o.case_sensitive = true;
        assert_eq!(starts("Cat cat", "CAT", &o), Vec::<usize>::new());
    }

    #[test]
    fn regex_whole_word_wraps_without_breaking_captures() {
        let mut o = SearchOptions::default();
        o.regex = true;
        o.whole_word = true;
        assert_eq!(starts("cat catenary (cat)", r"(\w)(at)", &o), vec![0, 14]);
        let plan = replacement_plan("cat catenary", r"(\w)(at)", "[$2$1]", &o).unwrap();
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].1, "[atc]"); // $1/$2 still bind to the user's group
    }

    #[test]
    fn regex_invalid_pattern_reports_readable_error() {
        let mut o = SearchOptions::default();
        o.regex = true;
        let err = find_all("abc", "a(", &o).unwrap_err();
        assert!(err.contains("a(") || err.to_lowercase().contains("unclosed") || err.to_lowercase().contains("group"), "err: {err}");
        assert!(replacement_plan("abc", "*", "x", &o).is_err());
    }

    #[test]
    fn regex_zero_length_matches_are_skipped() {
        let mut o = SearchOptions::default();
        o.regex = true;
        assert_eq!(starts("abc", "x*", &o), Vec::<usize>::new());
        assert_eq!(starts("abxc", "x*", &o), vec![2]);
    }

    #[test]
    fn replacement_plan_expands_regex_captures_but_not_literal_dollars() {
        let mut o = SearchOptions::default();
        o.regex = true;
        let plan = replacement_plan("john smith", r"(\w+) (\w+)", "$2 $1", &o).unwrap();
        assert_eq!(plan[0].1, "smith john");
        let lit = replacement_plan("a.b", r"\.", r"[$0$1]", &o).unwrap();
        assert_eq!(lit[0].1, "[.]"); // $0 = whole match; unset $1 expands to empty
        let plain = replacement_plan("cost 5", "cost", "$9 dollars", &SearchOptions::default()).unwrap();
        assert_eq!(plain[0].1, "$9 dollars"); // literal mode: no expansion
    }

    #[test]
    fn pick_forward_picks_and_wraps() {
        let ms = find_all("one two one", "one", &SearchOptions::default()).unwrap();
        assert_eq!(pick_forward(&ms, 0), Some((0, false)));
        assert_eq!(pick_forward(&ms, 1), Some((1, false))); // skips to the 2nd "one"
        assert_eq!(pick_forward(&ms, 8), Some((1, false))); // lands on the 2nd "one"
        assert_eq!(pick_forward(&ms, 11), Some((0, true))); // end -> wrap
        assert_eq!(pick_forward(&[], 0), None);
    }

    #[test]
    fn pick_backward_picks_and_wraps() {
        let ms = find_all("one two one", "one", &SearchOptions::default()).unwrap();
        assert_eq!(pick_backward(&ms, 11), Some((1, false)));
        assert_eq!(pick_backward(&ms, 4), Some((0, false))); // strictly before the anchor
        assert_eq!(pick_backward(&ms, 0), Some((1, true))); // nothing before -> wrap to last
        assert_eq!(pick_backward(&[], 3), None);
    }

    #[test]
    fn notices_and_status_text() {
        let found = FindOutcome::Found { index: 3, total: 9, wrapped: true };
        assert_eq!(found.notice(), "wrapped");
        assert_eq!(found.match_pos(), (3, 9));
        let plain = FindOutcome::Found { index: 1, total: 9, wrapped: false };
        assert_eq!(plain.notice(), "");
        assert_eq!(FindOutcome::NotFound.match_pos(), (0, 0));
        assert_eq!(FindOutcome::InvalidRegex("oops".into()).notice(), "invalid regex: oops");
        assert_eq!(replace_status(0), "Nothing replaced");
        assert_eq!(replace_status(1), "Replaced 1 occurrence");
        assert_eq!(replace_status(12), "Replaced 12 occurrences");
    }
}
