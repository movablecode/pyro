//! Cross-platform "Last Instance" forwarding over localhost TCP.
//!
//! Running Pyro instances register `(pid, port, last_active_ms)` in
//! `<config_dir>/instances.tsv`. When a new process is started with a file
//! argument (e.g. OS file association / explorer double-click), it forwards
//! `OPEN\t<path>\n` to the most-recently-active live instance and exits. If no
//! live instance answers (or any I/O fails), startup proceeds normally
//! (fail-open per `docs/PYRO_ROBUSTNESS.md`).

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const CONNECT_TIMEOUT: Duration = Duration::from_millis(300);
const IO_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceEntry {
    pub pid: u32,
    pub port: u16,
    pub last_active_ms: u64,
}

pub fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn registry_path() -> PathBuf {
    crate::config::cache_dir_path().join("instances.tsv")
}

pub fn parse_registry(text: &str) -> Vec<InstanceEntry> {
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut cols = trimmed.split('\t');
        let (Some(p), Some(port), Some(ts)) = (cols.next(), cols.next(), cols.next()) else {
            continue;
        };
        if let (Ok(pid), Ok(port), Ok(last_active_ms)) =
            (p.parse::<u32>(), port.parse::<u16>(), ts.parse::<u64>())
        {
            if pid > 0 && port > 0 {
                out.push(InstanceEntry {
                    pid,
                    port,
                    last_active_ms,
                });
            }
        }
    }
    out
}

pub fn format_registry(entries: &[InstanceEntry]) -> String {
    let mut s = String::new();
    for e in entries {
        s.push_str(&format!("{}\t{}\t{}\n", e.pid, e.port, e.last_active_ms));
    }
    s
}

pub fn sort_by_last_active_desc(entries: &mut [InstanceEntry]) {
    entries.sort_by(|a, b| b.last_active_ms.cmp(&a.last_active_ms).then(b.pid.cmp(&a.pid)));
}

pub fn format_open_cmd(path: &Path) -> String {
    format!("OPEN\t{}\n", path.to_string_lossy().replace(['\n', '\r'], ""))
}

pub fn parse_open_cmd(line: &str) -> Option<PathBuf> {
    let rest = line.trim_end_matches(['\r', '\n']).strip_prefix("OPEN\t")?;
    if rest.is_empty() {
        return None;
    }
    Some(PathBuf::from(rest))
}

fn read_registry(path: &Path) -> Vec<InstanceEntry> {
    std::fs::read_to_string(path)
        .map(|t| parse_registry(&t))
        .unwrap_or_default()
}

fn write_registry_atomic(path: &Path, entries: &[InstanceEntry]) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = path.with_extension(format!("tsv.{}.tmp", std::process::id()));
    if std::fs::write(&tmp, format_registry(entries)).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}

pub fn register_instance(path: &Path, pid: u32, port: u16, now_ms: u64) {
    let mut entries = read_registry(path);
    entries.retain(|e| e.pid != pid);
    entries.push(InstanceEntry {
        pid,
        port,
        last_active_ms: now_ms,
    });
    sort_by_last_active_desc(&mut entries);
    write_registry_atomic(path, &entries);
}

pub fn touch_instance(path: &Path, pid: u32, now_ms: u64) {
    let mut entries = read_registry(path);
    let mut changed = false;
    for e in &mut entries {
        if e.pid == pid {
            e.last_active_ms = now_ms;
            changed = true;
        }
    }
    if changed {
        sort_by_last_active_desc(&mut entries);
        write_registry_atomic(path, &entries);
    }
}

pub fn unregister_instance(path: &Path, pid: u32) {
    let mut entries = read_registry(path);
    let before = entries.len();
    entries.retain(|e| e.pid != pid);
    if entries.len() != before {
        write_registry_atomic(path, &entries);
    }
}

/// Forward `target_file` to the most-recently-active live instance (excluding
/// `self_pid`). Prunes unreachable/dead entries. Returns `true` if accepted.
pub fn forward_to_last_instance(path: &Path, target_file: &Path, self_pid: u32) -> bool {
    let mut entries = read_registry(path);
    if entries.is_empty() {
        return false;
    }
    sort_by_last_active_desc(&mut entries);
    let abs = std::fs::canonicalize(target_file).unwrap_or_else(|_| target_file.to_path_buf());
    let cmd = format_open_cmd(&abs);

    let mut dead_pids = Vec::new();
    let mut delivered = false;
    for e in &entries {
        if e.pid == self_pid {
            continue;
        }
        let addr = SocketAddr::from(([127, 0, 0, 1], e.port));
        let Ok(mut stream) = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) else {
            dead_pids.push(e.pid);
            continue;
        };
        let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
        if stream.write_all(cmd.as_bytes()).is_err() {
            dead_pids.push(e.pid);
            continue;
        }
        let mut reply = String::new();
        let mut reader = BufReader::new(stream);
        if reader.read_line(&mut reply).is_ok() && reply.trim() == "OK" {
            delivered = true;
            break;
        }
    }
    if !dead_pids.is_empty() {
        entries.retain(|e| !dead_pids.contains(&e.pid));
        write_registry_atomic(path, &entries);
    }
    delivered
}

/// Start a localhost TCP listener on an ephemeral port and invoke `on_open` for
/// every accepted `OPEN\t<path>\n` line. Returns the bound port, or `None` on failure.
pub fn start_listener<F>(on_open: F) -> Option<u16>
where
    F: Fn(PathBuf) + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").ok()?;
    let port = listener.local_addr().ok()?.port();
    std::thread::Builder::new()
        .name("pyro-instance-ipc".into())
        .spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut stream) = conn else { continue };
                let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
                let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
                let mut line = String::new();
                let mut reader = BufReader::new(match stream.try_clone() {
                    Ok(s) => s,
                    Err(_) => continue,
                });
                if reader.read_line(&mut line).is_ok() {
                    if let Some(p) = parse_open_cmd(&line) {
                        on_open(p);
                        let _ = stream.write_all(b"OK\n");
                    }
                }
            }
        })
        .ok()?;
    Some(port)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_roundtrip_and_sort() {
        let mut entries = vec![
            InstanceEntry { pid: 100, port: 40001, last_active_ms: 1000 },
            InstanceEntry { pid: 200, port: 40002, last_active_ms: 5000 },
            InstanceEntry { pid: 300, port: 40003, last_active_ms: 3000 },
        ];
        sort_by_last_active_desc(&mut entries);
        assert_eq!(entries[0].pid, 200);
        assert_eq!(entries[1].pid, 300);
        assert_eq!(entries[2].pid, 100);

        let text = format_registry(&entries);
        let parsed = parse_registry(&text);
        assert_eq!(parsed, entries);
    }

    #[test]
    fn open_cmd_roundtrip() {
        let p = Path::new("/tmp/sample image.png");
        let cmd = format_open_cmd(p);
        assert_eq!(parse_open_cmd(&cmd), Some(p.to_path_buf()));
        assert_eq!(parse_open_cmd("NOPE\n"), None);
        assert_eq!(parse_open_cmd("OPEN\t\n"), None);
    }

    #[test]
    fn forward_to_live_listener_and_prune_dead() {
        use std::sync::{Arc, Mutex};
        let received = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
        let rec_c = received.clone();
        let port = start_listener(move |p| {
            rec_c.lock().unwrap().push(p);
        })
        .expect("bind listener");

        let dir = std::env::temp_dir().join(format!("pyro_ipc_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let reg = dir.join("instances.tsv");
        // Add a dead entry with a newer timestamp (closed port 1) and our live listener.
        register_instance(&reg, 999991, 1, 9000);
        register_instance(&reg, 999992, port, 5000);

        let target = dir.join("hello.png");
        std::fs::write(&target, b"png").unwrap();

        assert!(forward_to_last_instance(&reg, &target, 1));
        assert_eq!(received.lock().unwrap().len(), 1);
        // Dead entry should have been pruned.
        let remaining = read_registry(&reg);
        assert!(!remaining.iter().any(|e| e.pid == 999991));
        assert!(remaining.iter().any(|e| e.pid == 999992));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
