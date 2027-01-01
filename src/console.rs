//! In-app Console log ring buffer (STDOUT / STDERR / INFO) for Windows GUI, Linux & macOS.
//!
//! Never swallows real terminal stdout/stderr: callers mirror output to both the
//! process stream and this bounded ring buffer so `Tools > Console` always shows
//! logs captured from application startup onward.

use std::collections::VecDeque;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAX_CONSOLE_LINES: usize = 2000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogStream {
    Stdout,
    Stderr,
    Info,
}

impl LogStream {
    pub fn tag(self) -> &'static str {
        match self {
            LogStream::Stdout => "STDOUT",
            LogStream::Stderr => "STDERR",
            LogStream::Info => "INFO",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsoleEntry {
    pub seq: u64,
    pub timestamp: String,
    pub stream: LogStream,
    pub text: String,
}

impl ConsoleEntry {
    pub fn format_line(&self) -> String {
        format!("[{}] [{}] {}", self.timestamp, self.stream.tag(), self.text)
    }
}

pub struct ConsoleLog {
    entries: VecDeque<ConsoleEntry>,
    next_seq: u64,
    cap: usize,
}

impl ConsoleLog {
    pub fn new(cap: usize) -> Self {
        Self {
            entries: VecDeque::with_capacity(cap.min(256)),
            next_seq: 1,
            cap: cap.max(1),
        }
    }

    pub fn push(&mut self, stream: LogStream, text: impl Into<String>) {
        let raw = text.into();
        let ts = format_utc_hms(SystemTime::now());
        if raw.is_empty() {
            self.push_single(ts, stream, String::new());
            return;
        }
        for line in raw.split('\n') {
            let trimmed = line.strip_suffix('\r').unwrap_or(line);
            self.push_single(ts.clone(), stream, trimmed.to_string());
        }
    }

    fn push_single(&mut self, timestamp: String, stream: LogStream, text: String) {
        if self.entries.len() >= self.cap {
            self.entries.pop_front();
        }
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        self.entries.push_back(ConsoleEntry {
            seq,
            timestamp,
            stream,
            text,
        });
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn latest_seq(&self) -> u64 {
        self.entries.back().map(|e| e.seq).unwrap_or(0)
    }

    pub fn entries_since(&self, after_seq: u64) -> Vec<ConsoleEntry> {
        self.entries
            .iter()
            .filter(|e| e.seq > after_seq)
            .cloned()
            .collect()
    }

    pub fn snapshot(&self) -> Vec<ConsoleEntry> {
        self.entries.iter().cloned().collect()
    }

    pub fn format_all(&self) -> String {
        if self.entries.is_empty() {
            return "(Console is empty — stdout/stderr/Lua print/plugin errors appear here)\n"
                .to_string();
        }
        let mut out = String::new();
        for e in &self.entries {
            out.push_str(&e.format_line());
            out.push('\n');
        }
        out
    }

    #[cfg(test)]
    pub fn save_to_file(&self, path: &Path) -> Result<usize, String> {
        let content = self.format_all();
        std::fs::write(path, content.as_bytes()).map_err(|e| e.to_string())?;
        Ok(self.entries.len())
    }
}

fn format_utc_hms(now: SystemTime) -> String {
    let secs = now
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let day_secs = secs % 86_400;
    let h = day_secs / 3_600;
    let m = (day_secs % 3_600) / 60;
    let s = day_secs % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

static LATEST_SEQ: AtomicU64 = AtomicU64::new(0);

fn global_log() -> &'static Mutex<ConsoleLog> {
    static LOG: OnceLock<Mutex<ConsoleLog>> = OnceLock::new();
    LOG.get_or_init(|| Mutex::new(ConsoleLog::new(MAX_CONSOLE_LINES)))
}

fn push_global(stream: LogStream, msg: &str) {
    if let Ok(mut guard) = global_log().lock() {
        guard.push(stream, msg);
        LATEST_SEQ.store(guard.latest_seq(), Ordering::Release);
    }
}

/// Mirror a stdout message to the real stdout stream AND the in-app ring buffer.
pub fn log_stdout(msg: impl AsRef<str>) {
    let s = msg.as_ref();
    let _ = writeln!(std::io::stdout(), "{s}");
    push_global(LogStream::Stdout, s);
}

/// Mirror a stderr message to the real stderr stream AND the in-app ring buffer.
pub fn log_stderr(msg: impl AsRef<str>) {
    let s = msg.as_ref();
    let _ = writeln!(std::io::stderr(), "{s}");
    push_global(LogStream::Stderr, s);
}

/// Record a diagnostic message in the ring buffer without echoing to process stdout/stderr.
pub fn log_stream_no_echo(stream: LogStream, msg: impl AsRef<str>) {
    push_global(stream, msg.as_ref());
}

/// Record an informational startup/diagnostic message in the ring buffer.
pub fn log_info(msg: impl AsRef<str>) {
    push_global(LogStream::Info, msg.as_ref());
}

/// Monotonic sequence number of the newest entry (lock-free fast path for 60fps loops).
#[inline]
pub fn latest_seq() -> u64 {
    LATEST_SEQ.load(Ordering::Acquire)
}

#[allow(dead_code)]
pub fn entries_since(after_seq: u64) -> Vec<ConsoleEntry> {
    global_log()
        .lock()
        .map(|g| g.entries_since(after_seq))
        .unwrap_or_default()
}

pub fn format_all() -> String {
    global_log()
        .lock()
        .map(|g| g.format_all())
        .unwrap_or_default()
}

/// Format only entries strictly newer than `after_seq` (`0` = all entries).
pub fn format_since(after_seq: u64) -> String {
    if after_seq == 0 {
        return format_all();
    }
    let entries = entries_since(after_seq);
    if entries.is_empty() {
        return "(Waiting for output — stdout/stderr/diag logs for this session appear here)\n"
            .to_string();
    }
    let mut out = String::new();
    for e in &entries {
        out.push_str(&e.format_line());
        out.push('\n');
    }
    out
}

/// Format only entries strictly newer than `after_seq` for append-only tailing.
/// Returns an empty string when there are no new entries (no placeholder text).
pub fn format_append_since(after_seq: u64) -> String {
    let entries = entries_since(after_seq);
    if entries.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(entries.len() * 64);
    for e in &entries {
        out.push_str(&e.format_line());
        out.push('\n');
    }
    out
}

pub fn clear() {
    if let Ok(mut g) = global_log().lock() {
        g.clear();
        LATEST_SEQ.store(0, Ordering::Release);
    }
}

#[allow(dead_code)]
pub fn snapshot() -> Vec<ConsoleEntry> {
    global_log()
        .lock()
        .map(|g| g.snapshot())
        .unwrap_or_default()
}

pub fn save_to_file(path: &Path) -> Result<usize, String> {
    let (content, count) = {
        let g = global_log()
            .lock()
            .map_err(|_| "console lock poisoned".to_string())?;
        (g.format_all(), g.entries.len())
    };
    std::fs::write(path, content.as_bytes()).map_err(|e| e.to_string())?;
    Ok(count)
}

#[cfg(test)]
pub fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    static TEST_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    TEST_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_buffer_caps_and_formats() {
        let mut log = ConsoleLog::new(3);
        assert!(log.is_empty());
        log.push(LogStream::Stdout, "one");
        log.push(LogStream::Stderr, "two\nthree");
        log.push(LogStream::Info, "four");
        assert_eq!(log.len(), 3);
        let snap = log.snapshot();
        let texts: Vec<&str> = snap.iter().map(|e| e.text.as_str()).collect();
        assert_eq!(texts, vec!["two", "three", "four"]);
        let rendered = log.format_all();
        assert!(rendered.contains("[STDERR] two"));
        assert!(rendered.contains("[INFO] four"));
        log.clear();
        assert!(log.is_empty());
    }

    #[test]
    fn latest_seq_and_entries_since_track_updates() {
        let mut log = ConsoleLog::new(4);
        assert_eq!(log.latest_seq(), 0);
        log.push(LogStream::Stdout, "a");
        let s1 = log.latest_seq();
        assert!(s1 >= 1);
        log.push(LogStream::Stderr, "b");
        log.push(LogStream::Info, "c");
        let tail = log.entries_since(s1);
        assert_eq!(tail.len(), 2);
        assert_eq!(tail[0].text, "b");
        assert_eq!(tail[1].text, "c");
        assert!(log.entries_since(log.latest_seq()).is_empty());
    }

    #[test]
    fn global_log_no_echo_advances_latest_seq() {
        let _g = test_lock();
        let before = latest_seq();
        log_stream_no_echo(LogStream::Stderr, "diag-test-line");
        let after = latest_seq();
        assert!(after > before);
        let new_entries = entries_since(before);
        assert!(new_entries.iter().any(|e| e.text == "diag-test-line" && e.stream == LogStream::Stderr));
    }

    #[test]
    fn format_since_filters_by_start_seq() {
        let _g = test_lock();
        log_stream_no_echo(LogStream::Info, "before-game");
        let start = latest_seq();
        assert!(format_since(start).contains("Waiting for output"));
        log_stream_no_echo(LogStream::Stdout, "during-game");
        let out = format_since(start);
        assert!(!out.contains("before-game"));
        assert!(out.contains("during-game"));
        let all = format_since(0);
        assert!(all.contains("before-game"));
        assert!(all.contains("during-game"));
    }

    #[test]
    fn save_to_file_roundtrips() {
        let mut log = ConsoleLog::new(8);
        log.push(LogStream::Stderr, "boom traceback");
        let p = std::env::temp_dir().join(format!("pyro_console_test_{}.log", std::process::id()));
        let n = log.save_to_file(&p).unwrap();
        assert_eq!(n, 1);
        let body = std::fs::read_to_string(&p).unwrap();
        assert!(body.contains("[STDERR] boom traceback"));
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn global_log_captures_stderr_and_stdout() {
        let _guard = test_lock();
        clear();
        log_stdout("hello_out");
        log_stderr("hello_err");
        let all = format_all();
        assert!(all.contains("[STDOUT] hello_out"));
        assert!(all.contains("[STDERR] hello_err"));
    }
}
