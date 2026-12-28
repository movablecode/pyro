//! In-app Console log ring buffer (STDOUT / STDERR / INFO) for Windows GUI, Linux & macOS.
//!
//! Never swallows real terminal stdout/stderr: callers mirror output to both the
//! process stream and this bounded ring buffer so `Tools > Console` always shows
//! logs captured from application startup onward.

use std::collections::VecDeque;
use std::io::Write;
use std::path::Path;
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

fn global_log() -> &'static Mutex<ConsoleLog> {
    static LOG: OnceLock<Mutex<ConsoleLog>> = OnceLock::new();
    LOG.get_or_init(|| Mutex::new(ConsoleLog::new(MAX_CONSOLE_LINES)))
}

/// Mirror a stdout message to the real stdout stream AND the in-app ring buffer.
pub fn log_stdout(msg: impl AsRef<str>) {
    let s = msg.as_ref();
    let _ = writeln!(std::io::stdout(), "{s}");
    if let Ok(mut guard) = global_log().lock() {
        guard.push(LogStream::Stdout, s);
    }
}

/// Mirror a stderr message to the real stderr stream AND the in-app ring buffer.
pub fn log_stderr(msg: impl AsRef<str>) {
    let s = msg.as_ref();
    let _ = writeln!(std::io::stderr(), "{s}");
    if let Ok(mut guard) = global_log().lock() {
        guard.push(LogStream::Stderr, s);
    }
}

/// Record an informational startup/diagnostic message in the ring buffer.
pub fn log_info(msg: impl AsRef<str>) {
    let s = msg.as_ref();
    if let Ok(mut guard) = global_log().lock() {
        guard.push(LogStream::Info, s);
    }
}

pub fn format_all() -> String {
    global_log()
        .lock()
        .map(|g| g.format_all())
        .unwrap_or_default()
}

pub fn clear() {
    if let Ok(mut g) = global_log().lock() {
        g.clear();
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
