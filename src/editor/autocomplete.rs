//! ed-19a: word-autocompletion MODEL (pure, no UI).
//!
//! Words are harvested from the text of the open buffers into a [`Dictionary`]
//! (word -> occurrences, plus whether it lives in the caret's buffer and how
//! many lines away). [`Dictionary::rank`] turns a caret prefix into a capped,
//! deterministically ordered candidate list that ed-19b renders as a popup
//! (Tab/Enter accept, Esc dismiss).
//!
//! Ranking signals, in order of weight (all integer math — deterministic):
//! 1. prefix match, exact case beats case-insensitive,
//! 2. frequency (occurrences, capped so one huge buffer cannot drown the rest),
//! 3. same-buffer preference + recency (line distance to the caret),
//! 4. shorter words win remaining ties.

use std::collections::HashMap;

/// Words shorter than this never enter the dictionary (noise).
pub const MIN_WORD_LEN: usize = 2;
/// A caret prefix shorter than this never shows the popup (typing noise).
pub const MIN_PREFIX_LEN: usize = 2;
/// A "word" longer than this is code noise, not vocabulary.
pub const MAX_WORD_LEN: usize = 64;
/// Default popup size (ed-19b renders at most this many rows).
pub const MAX_CANDIDATES: usize = 9;
/// Stop scanning after this many accepted word tokens across all buffers.
pub const MAX_DICTIONARY_WORDS: usize = 20_000;
/// Occurrences above this contribute no extra score (per word).
pub const FREQUENCY_CAP: u32 = 50;

const CASE_EXACT_BONUS: i64 = 6_000;
const CASE_INSENSITIVE_BONUS: i64 = 3_000;
const PER_OCCURRENCE: i64 = 10;
pub const CURRENT_BUFFER_BONUS: i64 = 200;
pub const RECENCY_WINDOW: i64 = 100;

/// Word characters: letters (any script), digits, and `_`.
pub fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The word prefix immediately before column `col` (char index) of `line`.
/// Empty when the caret does not sit right after a word character.
pub fn prefix_at_line(line: &str, col: usize) -> String {
    let chars: Vec<char> = line.chars().take(col).collect();
    let mut out: Vec<char> = Vec::new();
    for &c in chars.iter().rev() {
        if !is_word_char(c) {
            break;
        }
        out.push(c);
    }
    out.iter().rev().collect()
}

/// Should the popup be offered for this caret prefix at all?
pub fn should_show(prefix: &str) -> bool {
    prefix.chars().count() >= MIN_PREFIX_LEN
}

#[derive(Clone, Debug)]
struct Entry {
    count: u32,
    in_current: bool,
    /// Smallest line distance to the caret among occurrences (current buffer only).
    min_distance: Option<usize>,
}

/// Bag of words harvested from buffer text.
#[derive(Clone, Debug, Default)]
pub struct Dictionary {
    entries: HashMap<String, Entry>,
    scanned: usize,
    cap: usize,
}

impl Dictionary {
    pub fn new() -> Self {
        Self::with_cap(MAX_DICTIONARY_WORDS)
    }

    /// Dictionary with a custom scan cap (tests use small caps).
    pub fn with_cap(cap: usize) -> Self {
        Self { entries: HashMap::new(), scanned: 0, cap }
    }

    /// Add one already-extracted word token.
    pub fn add_word(&mut self, word: &str, in_current: bool, distance: Option<usize>) {
        if self.scanned >= self.cap {
            return;
        }
        let len = word.chars().count();
        if !(MIN_WORD_LEN..=MAX_WORD_LEN).contains(&len) {
            return;
        }
        self.scanned += 1;
        let e = self.entries.entry(word.to_string()).or_insert_with(|| Entry {
            count: 0,
            in_current: false,
            min_distance: None,
        });
        e.count = e.count.saturating_add(1);
        e.in_current |= in_current;
        if let Some(d) = distance {
            e.min_distance = Some(e.min_distance.map_or(d, |m| m.min(d)));
        }
    }

    /// Harvest every word token of `text`. When `in_current` and `caret_line`
    /// are given, each occurrence records its line distance to the caret.
    // h-02b: dictionary harvesting is driven from cfg(test) only for now.
    #[cfg(test)]
    pub fn add_text(&mut self, text: &str, in_current: bool, caret_line: Option<usize>) {
        for (i, line) in text.lines().enumerate() {
            self.add_line(line, in_current, distance_for(in_current, caret_line, i));
            if self.scanned >= self.cap {
                return;
            }
        }
    }

    /// Harvest the word tokens of a single line. `distance` is the line's
    /// distance to the caret (current buffer only, None for other buffers).
    pub fn add_line(&mut self, line: &str, in_current: bool, distance: Option<usize>) {
        let mut token = String::new();
        for c in line.chars() {
            if is_word_char(c) {
                token.push(c);
            } else {
                if !token.is_empty() {
                    self.add_word(&token, in_current, distance);
                    token.clear();
                    if self.scanned >= self.cap {
                        return;
                    }
                }
            }
        }
        if !token.is_empty() {
            self.add_word(&token, in_current, distance);
        }
    }

    /// True once the scan cap is reached (callers may stop feeding text).
    pub fn is_full(&self) -> bool {
        self.scanned >= self.cap
    }

    // h-02b: size accessors used by cfg(test) assertions only.
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    #[allow(dead_code)] // h-02c2: reserved cfg(test) helper (parity with len()).
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Rank every dictionary word against `prefix`, best first, capped at
    /// `limit`. Words equal to the prefix (exact case) never appear; case
    /// variants of one word collapse to its best-scoring spelling.
    pub fn rank(&self, prefix: &str, limit: usize) -> Vec<Candidate> {
        if prefix.is_empty() || limit == 0 {
            return Vec::new();
        }
        let prefix_lower = prefix.to_lowercase();
        let mut scored: Vec<Candidate> = Vec::new();
        for (word, e) in &self.entries {
            if word == prefix {
                continue; // exactly what is already typed
            }
            let case_exact = starts_with_case_sensitive(word, prefix);
            if !case_exact && !word.to_lowercase().starts_with(&prefix_lower) {
                continue;
            }
            let mut score = if case_exact { CASE_EXACT_BONUS } else { CASE_INSENSITIVE_BONUS };
            score += e.count.min(FREQUENCY_CAP) as i64 * PER_OCCURRENCE;
            if e.in_current {
                score += CURRENT_BUFFER_BONUS;
                if let Some(d) = e.min_distance {
                    score += (RECENCY_WINDOW - d as i64).max(0);
                }
            }
            score += (40 - word.chars().count() as i64).max(0);
            scored.push(Candidate { word: word.clone(), score, case_exact });
        }
        scored.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then(a.word.chars().count().cmp(&b.word.chars().count()))
                .then(a.word.to_lowercase().cmp(&b.word.to_lowercase()))
                .then(a.word.cmp(&b.word))
        });
        // Case-insensitive dedupe: keep the first (best) spelling.
        let mut seen: HashMap<String, ()> = HashMap::new();
        let mut out: Vec<Candidate> = Vec::new();
        for c in scored {
            if seen.insert(c.word.to_lowercase(), ()).is_some() {
                continue;
            }
            out.push(c);
            if out.len() >= limit {
                break;
            }
        }
        out
    }
}

// h-02b: helper for add_text (cfg(test)) only.
#[cfg(test)]
fn distance_for(in_current: bool, caret_line: Option<usize>, line_idx: usize) -> Option<usize> {
    match (in_current, caret_line) {
        (true, Some(cl)) => Some(line_idx.abs_diff(cl)),
        _ => None,
    }
}

fn starts_with_case_sensitive(word: &str, prefix: &str) -> bool {
    word.chars().zip(prefix.chars()).all(|(w, p)| w == p)
        && word.chars().count() > prefix.chars().count()
}

/// Should the UI offer the popup for this caret context? One gate for the
/// ed-19b wiring: a long-enough prefix, a single caret, an editable buffer,
/// and no active selection (ed-19a gates plus the caret-state preconditions).
pub fn should_offer(prefix: &str, single_caret: bool, editable: bool, no_selection: bool) -> bool {
    single_caret && editable && no_selection && should_show(prefix)
}

/// Move the highlighted popup row Up (`down == false`) / Down (`down == true`),
/// wrapping around the ends (Sublime-style). Empty lists stay at 0.
pub fn move_selection(len: usize, selected: usize, down: bool) -> usize {
    if len == 0 {
        return 0;
    }
    let selected = selected.min(len - 1);
    if down {
        (selected + 1) % len
    } else if selected == 0 {
        len - 1
    } else {
        selected - 1
    }
}

/// One ranked completion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub word: String,
    pub score: i64,
    /// True when the caret prefix matches the word's own casing.
    pub case_exact: bool,
}

impl Candidate {
    /// Part to append after the caret's prefix, or None when the casing
    /// differs and the UI must replace the whole prefix with `word`.
    pub fn suffix_for(&self, prefix: &str) -> Option<&str> {
        if self.case_exact {
            Some(&self.word[prefix.len()..])
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dict_from(items: &[(&str, u32)]) -> Dictionary {
        let mut d = Dictionary::new();
        for (w, n) in items {
            for _ in 0..*n {
                d.add_word(w, false, None);
            }
        }
        d
    }

    fn words(cands: &[Candidate]) -> Vec<&str> {
        cands.iter().map(|c| c.word.as_str()).collect()
    }

    #[test]
    fn prefix_at_line_extracts_the_word_before_the_caret() {
        assert_eq!(prefix_at_line("sublime_text here", 7), "sublime");
        assert_eq!(prefix_at_line("sublime_text here", 4), "subl");
        assert_eq!(prefix_at_line("sublime_text", 8), "sublime_");
        assert_eq!(prefix_at_line("sublime_text", 12), "sublime_text");
        // caret after a non-word char, or at line start: no prefix
        assert_eq!(prefix_at_line("foo bar", 4), "");
        assert_eq!(prefix_at_line("foo bar", 3), "foo");
        assert_eq!(prefix_at_line("foo bar", 0), "");
        assert_eq!(prefix_at_line("", 0), "");
        // underscores belong to words; CJK too
        assert_eq!(prefix_at_line("new_name = 1", 8), "new_name");
        assert_eq!(prefix_at_line("한글단어 일부", 4), "한글단어");
        // col past end is clamped by callers; take() handles it
        assert_eq!(prefix_at_line("abc", 10), "abc");
    }

    #[test]
    fn should_show_requires_a_minimal_prefix() {
        assert!(!should_show(""));
        assert!(!should_show("a"));
        assert!(should_show("ab"));
        assert!(should_show("한글"));
    }

    #[test]
    fn add_text_tokenizes_and_filters() {
        let mut d = Dictionary::new();
        d.add_text("foo foobar bar-bar f o x_", true, Some(0));
        let r1 = d.rank("f", 9);
        assert_eq!(words(&r1), vec!["foo", "foobar"]);
        // single chars and the 1-char halves of "bar-bar" exist but "x_" is 2 chars
        let r2 = d.rank("ba", 9);
        assert_eq!(words(&r2), vec!["bar"]);
        let r3 = d.rank("x", 9);
        assert_eq!(words(&r3), vec!["x_"]);
        // a too-long token never enters
        let mut d2 = Dictionary::new();
        d2.add_text(&"z".repeat(MAX_WORD_LEN + 1), false, None);
        d2.add_text(&"y".repeat(MAX_WORD_LEN), false, None);
        assert_eq!(d2.len(), 1);
    }

    #[test]
    fn scan_cap_stops_adding_more_words() {
        let mut d = Dictionary::with_cap(3);
        d.add_text("alpha beta gamma delta epsilon zeta", false, None);
        assert_eq!(d.len(), 3);
        let r1 = d.rank("al", 9);
        assert_eq!(words(&r1), vec!["alpha"]);
        assert!(words(&d.rank("ze", 9)).is_empty());
    }

    #[test]
    fn exact_case_prefix_outranks_case_insensitive() {
        let d = dict_from(&[("Sublime", 3), ("sublimer", 1)]);
        assert_eq!(words(&d.rank("sub", 9)), vec!["sublimer", "Sublime"]);
        // exact-case match still requires being longer than the prefix
        let d2 = dict_from(&[("sub", 5), ("submit", 1)]);
        assert_eq!(words(&d2.rank("sub", 9)), vec!["submit"]);
    }

    #[test]
    fn frequency_beats_source_but_not_the_prefix_case() {
        let mut d = Dictionary::new();
        for _ in 0..60 {
            d.add_word("otherword", false, None); // far buffer, very frequent
        }
        for _ in 0..60 {
            d.add_word("currentord", true, Some(3)); // caret buffer, very frequent
        }
        assert_eq!(words(&d.rank("cur", 9)), vec!["currentord"]);
        assert_eq!(words(&d.rank("oth", 9)), vec!["otherword"]);
        // capped frequency: 50 and 500 occurrences rank the same
        let mut d2 = Dictionary::new();
        for _ in 0..50 {
            d2.add_word("fifty", false, None);
        }
        for _ in 0..500 {
            d2.add_word("fivehundred", false, None);
        }
        // same score -> shorter word first ("fifty" is shorter)
        assert_eq!(words(&d2.rank("f", 9)), vec!["fifty", "fivehundred"]);
    }

    #[test]
    fn current_buffer_and_recency_prefer_nearby_words() {
        // same word spelled in both buffers counts as one entry
        let mut d = Dictionary::new();
        d.add_word("shared", false, None);
        d.add_word("shared", true, Some(2));
        d.add_word("other", false, None);
        let ranked = d.rank("s", 9);
        assert_eq!(words(&ranked), vec!["shared"]);
        assert!(ranked[0].score > d.rank("o", 9)[0].score);

        // nearer caret-buffer word beats a farther one at equal frequency
        let mut d2 = Dictionary::new();
        d2.add_word("nearword", true, Some(3));
        d2.add_word("nextword", true, Some(500));
        let r = d2.rank("ne", 9);
        assert_eq!(words(&r), vec!["nearword", "nextword"]);

        // distance outside the window gets no recency, only the buffer bonus
        let mut d3 = Dictionary::new();
        d3.add_word("awayy", true, Some(1000));
        d3.add_word("plain", false, None);
        let a = d3.rank("a", 9)[0].score;
        let p = d3.rank("p", 9)[0].score;
        assert_eq!(a - p, CURRENT_BUFFER_BONUS);
    }

    #[test]
    fn ties_broken_by_length_then_alphabet() {
        let d = dict_from(&[("complete", 1), ("completion", 1), ("compiler", 1)]);
        let r1 = d.rank("comple", 9);
        assert_eq!(words(&r1), vec!["complete", "completion"]);
        let r2 = d.rank("comp", 9);
        assert_eq!(words(&r2), vec!["compiler", "complete", "completion"]);
    }

    #[test]
    fn case_variants_collapse_to_the_best_spelling() {
        let mut d = Dictionary::new();
        d.add_word("Sublime", false, None);
        d.add_word("sublime", false, None);
        d.add_word("SUBLIME", false, None);
        let ranked = d.rank("sub", 9);
        assert_eq!(words(&ranked), vec!["sublime"]);
        let ranked2 = d.rank("Sub", 9);
        assert_eq!(words(&ranked2), vec!["Sublime"]);
    }

    #[test]
    fn candidate_list_is_capped_and_suffixes_apply() {
        let d = dict_from(&[("aa1", 1), ("aa2", 1), ("aa3", 1), ("aa4", 1)]);
        let ranked = d.rank("aa", 2);
        assert_eq!(words(&ranked), vec!["aa1", "aa2"]);

        let c = &ranked[0];
        assert!(c.case_exact);
        assert_eq!(c.suffix_for("aa"), Some("1"));
        let mixed = dict_from(&[("Sublimer", 1)]).rank("sub", 9);
        assert_eq!(mixed[0].suffix_for("sub"), None);
    }

    #[test]
    fn should_offer_gates_the_ui_context() {
        assert!(should_offer("su", true, true, true));
        // every caret/editability gate closes the popup regardless of prefix
        assert!(!should_offer("su", false, true, true)); // multi-caret
        assert!(!should_offer("su", true, false, true)); // read-only preview
        assert!(!should_offer("su", true, true, false)); // active selection
        // short prefix alone is not enough
        assert!(!should_offer("s", true, true, true));
        assert!(!should_offer("", true, true, true));
    }

    #[test]
    fn move_selection_wraps_both_ways() {
        assert_eq!(move_selection(3, 0, true), 1);
        assert_eq!(move_selection(3, 1, true), 2);
        assert_eq!(move_selection(3, 2, true), 0); // wrap down
        assert_eq!(move_selection(3, 0, false), 2); // wrap up
        assert_eq!(move_selection(3, 2, false), 1);
        // single row and stale/empty selections are safe
        assert_eq!(move_selection(1, 0, true), 0);
        assert_eq!(move_selection(1, 5, false), 0);
        assert_eq!(move_selection(0, 0, true), 0);
        assert_eq!(move_selection(4, 9, true), 0); // clamped then moves
    }

    #[test]
    fn empty_prefix_yields_nothing() {
        let d = dict_from(&[("word", 4)]);
        assert!(d.rank("", 9).is_empty());
        let r = d.rank("ord", 9);
        assert!(r.is_empty()); // must be a prefix, not a substring
    }
}
