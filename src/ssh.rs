use std::collections::HashMap;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};

use crate::portforward::{ForwardTable, LocalForward, RemoteForward};

#[derive(Clone, Debug)]
pub struct SshConnectOpts {
    pub host: String,
    pub port: u16,
    pub user: Option<String>,
    pub identity_file: Option<String>,
    pub cols: u16,
    pub rows: u16,
    pub extra_args: Vec<String>,
    pub program: Option<String>,
    /// ssh-09a: local port forwards (-L) baked into the ssh command.
    pub forwards: Vec<LocalForward>,
    /// ssh-09b: remote port forwards (-R) baked into the ssh command.
    pub remote_forwards: Vec<RemoteForward>,
}

impl Default for SshConnectOpts {
    fn default() -> Self {
        Self {
            host: String::new(),
            port: 22,
            user: None,
            identity_file: None,
            cols: 80,
            rows: 24,
            extra_args: Vec::new(),
            program: None,
            forwards: Vec::new(),
            remote_forwards: Vec::new(),
        }
    }
}

#[derive(Clone, Debug)]
pub enum SshEvent {
    Connected { id: usize },
    Data { id: usize, bytes: Vec<u8> },
    Closed { id: usize, reason: String },
    /// ssh-04b: result of a pre-dial host key probe (ssh-keyscan).
    ProbeResult {
        id: usize,
        key: Option<(String, String)>,
        error: Option<String>,
    },
}

struct SshSessionHandle {
    target: String,
    backend: Arc<Mutex<PtyBackend>>,
    closed: Arc<AtomicBool>,
    /// ssh-09a: this session's -L forwards with start/stop state.
    forwards: ForwardTable,
}

pub struct SshManager {
    next_id: usize,
    sessions: HashMap<usize, SshSessionHandle>,
    tx: mpsc::Sender<SshEvent>,
    rx: mpsc::Receiver<SshEvent>,
    wake_cb: Option<Arc<dyn Fn() + Send + Sync>>,
    wake_pending: Arc<AtomicBool>,
}

impl SshManager {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            next_id: 1,
            sessions: HashMap::new(),
            tx,
            rx,
            wake_cb: None,
            wake_pending: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn set_wake_callback(&mut self, cb: Arc<dyn Fn() + Send + Sync>) {
        self.wake_cb = Some(cb);
    }

    fn signal_wake(wake_cb: &Option<Arc<dyn Fn() + Send + Sync>>, wake_pending: &Arc<AtomicBool>) {
        if !wake_pending.swap(true, Ordering::SeqCst) {
            if let Some(cb) = wake_cb {
                cb();
            }
        }
    }

    pub fn connect(&mut self, opts: SshConnectOpts) -> Result<usize, String> {
        let id = self.next_id;
        self.next_id += 1;

        let target = if let Some(prog) = &opts.program {
            prog.clone()
        } else if let Some(u) = &opts.user {
            if u.trim().is_empty() {
                format!("{}:{}", opts.host, opts.port)
            } else {
                format!("{}@{}:{}", u, opts.host, opts.port)
            }
        } else {
            format!("{}:{}", opts.host, opts.port)
        };

        let (program, args) = build_ssh_command(&opts);
        let backend = PtyBackend::spawn(&program, &args, opts.cols.max(10), opts.rows.max(2))?;
        let backend_arc = Arc::new(Mutex::new(backend));
        let closed = Arc::new(AtomicBool::new(false));

        let tx = self.tx.clone();
        let wake_cb = self.wake_cb.clone();
        let wake_pending = self.wake_pending.clone();
        let backend_reader = Arc::clone(&backend_arc);
        let closed_reader = Arc::clone(&closed);

        let _ = tx.send(SshEvent::Connected { id });
        Self::signal_wake(&wake_cb, &wake_pending);

        std::thread::Builder::new()
            .name(format!("pyro-ssh-{id}"))
            .spawn(move || {
                pty_read_loop(id, backend_reader, closed_reader, tx, wake_cb, wake_pending);
            })
            .map_err(|e| format!("Failed to spawn SSH reader thread: {e}"))?;

        let mut forward_table = ForwardTable::from_active(opts.forwards.clone());
        forward_table.extend_remote(&opts.remote_forwards);
        self.sessions.insert(
            id,
            SshSessionHandle {
                target,
                backend: backend_arc,
                closed,
                forwards: forward_table,
            },
        );
        Ok(id)
    }

    /// ssh-09a: this session's forwards as (canonical spec, active) rows.
    // h-02b: plain-row variant proved in cfg(test); the live TUI uses list_forwards_flagged.
    #[cfg(test)]
    pub fn list_forwards(&self, id: usize) -> Option<Vec<(String, bool)>> {
        self.sessions.get(&id).map(|h| h.forwards.rows())
    }

    /// ssh-09b: rows with the kind: ("L"|"R", canonical spec, active).
    pub fn list_forwards_flagged(&self, id: usize) -> Option<Vec<(String, String, bool)>> {
        self.sessions.get(&id).map(|h| h.forwards.rows_flagged())
    }

    /// ssh-09a: start (active=true) / stop (active=false) one forward of a
    /// live session. The running ssh process keeps its listener either way;
    /// the state decides what the session's NEXT connect carries.
    pub fn set_forward_active(&mut self, id: usize, spec: &str, active: bool) -> Result<(), String> {
        let h = self
            .sessions
            .get_mut(&id)
            .ok_or_else(|| format!("no such ssh session: {id}"))?;
        if active {
            h.forwards.start(spec)
        } else {
            h.forwards.stop(spec)
        }
    }

    /// ssh-04b: probe the peer's host key BEFORE dialing, using ssh-keyscan
    /// on a worker thread (never blocks the UI). Delivers
    /// `SshEvent::ProbeResult` with the preferred key or an error string.
    /// Returns the probe id (shares the session id counter, so ids never
    /// collide with live sessions).
    pub fn probe_host_key(&mut self, host: &str, port: u16) -> Result<usize, String> {
        let host = host.trim().to_string();
        if host.is_empty() {
            return Err("probe_host_key: host is empty".to_string());
        }
        let id = self.next_id;
        self.next_id += 1;
        let tx = self.tx.clone();
        let wake_cb = self.wake_cb.clone();
        let wake_pending = self.wake_pending.clone();
        std::thread::Builder::new()
            .name(format!("pyro-hostkey-{id}"))
            .spawn(move || {
                let (key, error) = match run_keyscan(&host, port) {
                    Ok(k) => (Some((k.key_type, k.key_b64)), None),
                    Err(e) => (None, Some(e)),
                };
                let _ = tx.send(SshEvent::ProbeResult { id, key, error });
                SshManager::signal_wake(&wake_cb, &wake_pending);
            })
            .map_err(|e| format!("Failed to spawn host key probe: {e}"))?;
        Ok(id)
    }

    pub fn send(&self, id: usize, bytes: &[u8]) -> Result<(), String> {
        let sess = self
            .sessions
            .get(&id)
            .ok_or_else(|| format!("Unknown SSH session {id}"))?;
        let mut guard = sess.backend.lock().map_err(|_| "PTY lock poisoned".to_string())?;
        guard.write_all(bytes)
    }

    pub fn resize(&self, id: usize, cols: u16, rows: u16) -> Result<(), String> {
        let sess = self
            .sessions
            .get(&id)
            .ok_or_else(|| format!("Unknown SSH session {id}"))?;
        let mut guard = sess.backend.lock().map_err(|_| "PTY lock poisoned".to_string())?;
        guard.resize(cols.max(10), rows.max(2))
    }

    pub fn close(&mut self, id: usize) -> bool {
        if let Some(sess) = self.sessions.remove(&id) {
            sess.closed.store(true, Ordering::SeqCst);
            if let Ok(mut guard) = sess.backend.lock() {
                guard.kill();
            }
            true
        } else {
            false
        }
    }

    pub fn list(&self) -> Vec<(usize, String)> {
        let mut out: Vec<(usize, String)> = self
            .sessions
            .iter()
            .map(|(&id, s)| (id, s.target.clone()))
            .collect();
        out.sort_by_key(|(id, _)| *id);
        out
    }

    pub fn drain_events(&mut self) -> Vec<SshEvent> {
        self.wake_pending.store(false, Ordering::SeqCst);
        let mut out = Vec::new();
        while let Ok(ev) = self.rx.try_recv() {
            if let SshEvent::Closed { id, .. } = &ev {
                self.sessions.remove(id);
            }
            out.push(ev);
        }
        out
    }
}

fn build_ssh_command(opts: &SshConnectOpts) -> (String, Vec<String>) {
    if let Some(prog) = &opts.program {
        // Program override is the test/embedded escape hatch: the caller
        // owns the whole command line, so forwards are NOT injected here
        // (the session's forward table still reflects them for the UI).
        return (prog.clone(), opts.extra_args.clone());
    }
    let mut args = vec![
        "-tt".to_string(),
        "-o".to_string(),
        "ConnectTimeout=10".to_string(),
        "-o".to_string(),
        "ServerAliveInterval=30".to_string(),
        "-o".to_string(),
        "ServerAliveCountMax=3".to_string(),
    ];
    if opts.port != 22 && opts.port != 0 {
        args.push("-p".to_string());
        args.push(opts.port.to_string());
    }
    if let Some(id_file) = &opts.identity_file {
        let trimmed = id_file.trim();
        if !trimmed.is_empty() {
            args.push("-i".to_string());
            args.push(trimmed.to_string());
        }
    }
    // ssh-09a: -L flags before the destination, in list order.
    for f in &opts.forwards {
        args.extend(f.ssh_args());
    }
    // ssh-09b: then -R flags, in list order (locals first, both pre-dest).
    for f in &opts.remote_forwards {
        args.extend(f.ssh_args());
    }
    for extra in &opts.extra_args {
        args.push(extra.clone());
    }
    let dest = match &opts.user {
        Some(u) if !u.trim().is_empty() => format!("{}@{}", u.trim(), opts.host.trim()),
        _ => opts.host.trim().to_string(),
    };
    args.push(dest);
    ("ssh".to_string(), args)
}

// ---------------------------------------------------------------------------
// ssh-04b: pre-dial host key probe (ssh-keyscan bridge).
// The pure parts (command builder + output parser + key picker) are unit
// tested without network; only run_keyscan spawns the helper process.
// ---------------------------------------------------------------------------

/// ssh-keyscan per-connection timeout, seconds. Below ssh's own ConnectTimeout
/// so a dead host fails the probe long before a dial would time out.
pub const KEYSCAN_TIMEOUT_SECS: u16 = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerKey {
    pub key_type: String,
    pub key_b64: String,
}

pub fn build_keyscan_command(host: &str, port: u16) -> (String, Vec<String>) {
    let mut args = vec![
        "-T".to_string(),
        KEYSCAN_TIMEOUT_SECS.to_string(),
    ];
    if port != 22 && port != 0 {
        args.push("-p".to_string());
        args.push(port.to_string());
    }
    args.push(host.trim().to_string());
    ("ssh-keyscan".to_string(), args)
}

/// Parse ssh-keyscan stdout. Accepted: `hostkey keytype base64` lines (the
/// host field is ignored — we know what we probed). Skipped: comments (`#`),
/// blanks, `@cert-authority`/`@revoked` marker lines (the trust check compares
/// PLAIN keys against known_hosts), and any line whose keytype/base64 shape is
/// not a real host key. Order is preserved (picker decides preference).
pub fn parse_keyscan_output(text: &str) -> Vec<PeerKey> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 3 || fields[0].starts_with('@') {
            continue;
        }
        let key_type = fields[1];
        if !crate::hostkey::valid_key_type(key_type)
            || !(key_type.contains("ed25519")
                || key_type.contains("ecdsa")
                || key_type.contains("rsa")
                || key_type.contains("dss"))
        {
            continue;
        }
        let key_b64 = fields[2];
        if key_b64.len() < 32
            || !key_b64
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
        {
            continue;
        }
        out.push(PeerKey {
            key_type: key_type.to_string(),
            key_b64: key_b64.to_string(),
        });
    }
    out
}

/// Preference order, matching modern OpenSSH's own algorithm preference:
/// Ed25519 first, ECDSA next, RSA last. Unknown-but-valid types keep their
/// scan order behind the known ones.
pub fn pick_host_key(keys: &[PeerKey]) -> Option<&PeerKey> {
    let rank = |t: &str| -> u8 {
        if t.contains("ed25519") {
            0
        } else if t.contains("ecdsa") {
            1
        } else if t.contains("rsa") || t.contains("dss") {
            2
        } else {
            3
        }
    };
    keys.iter().min_by_key(|k| rank(&k.key_type))
}

/// Blocking: run ssh-keyscan and return the preferred peer key. Call from a
/// worker thread only (SshManager::probe_host_key does).
pub fn run_keyscan(host: &str, port: u16) -> Result<PeerKey, String> {
    let (program, args) = build_keyscan_command(host, port);
    let output = std::process::Command::new(&program)
        .args(&args)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|_| format!("{program} not found - install the OpenSSH client suite"))?;
    let keys = parse_keyscan_output(&String::from_utf8_lossy(&output.stdout));
    pick_host_key(&keys).cloned().ok_or_else(|| {
        format!(
            "no host key from {} (unreachable, refused, or offline?){}",
            if port == 0 || port == 22 {
                host.to_string()
            } else {
                format!("{host}:{port}")
            },
            if output.status.success() {
                String::new()
            } else {
                format!(" [{program} exit {}]", output.status)
            }
        )
    })
}

#[cfg(unix)]
mod unix_pty {
    use super::*;
    use std::ffi::{CStr, CString};
    use std::fs::File;
    use std::os::fd::{FromRawFd, RawFd};
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command};

    #[cfg(target_os = "linux")]
    const O_RDWR_NOCTTY: i32 = 2 | 0x100;
    #[cfg(target_os = "macos")]
    const O_RDWR_NOCTTY: i32 = 2 | 0x20000;
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    const O_RDWR_NOCTTY: i32 = 2;

    #[cfg(target_os = "linux")]
    const TIOCSWINSZ: LibcUlong = 0x5414;
    #[cfg(target_os = "macos")]
    const TIOCSWINSZ: LibcUlong = 0x80087467;

    #[cfg(target_os = "linux")]
    const TIOCSCTTY: LibcUlong = 0x540E;
    #[cfg(target_os = "macos")]
    const TIOCSCTTY: LibcUlong = 0x20007461;

    type LibcUlong = std::ffi::c_ulong;

    #[repr(C)]
    struct WinSize {
        ws_row: u16,
        ws_col: u16,
        ws_xpixel: u16,
        ws_ypixel: u16,
    }

    extern "C" {
        fn posix_openpt(flags: i32) -> i32;
        fn grantpt(fd: i32) -> i32;
        fn unlockpt(fd: i32) -> i32;
        fn ptsname(fd: i32) -> *const std::ffi::c_char;
        fn open(path: *const std::ffi::c_char, oflag: i32, ...) -> i32;
        fn close(fd: i32) -> i32;
        fn dup2(oldfd: i32, newfd: i32) -> i32;
        fn setsid() -> i32;
        fn ioctl(fd: i32, req: LibcUlong, ...) -> i32;
        fn read(fd: i32, buf: *mut std::ffi::c_void, count: usize) -> isize;
        fn poll(fds: *mut PollFd, nfds: usize, timeout: i32) -> i32;
    }

    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }

    pub struct PtyBackend {
        master_fd: RawFd,
        writer: File,
        child: Child,
    }

    impl PtyBackend {
        pub fn spawn(program: &str, args: &[String], cols: u16, rows: u16) -> Result<Self, String> {
            unsafe {
                let master = posix_openpt(O_RDWR_NOCTTY);
                if master < 0 {
                    return Err("posix_openpt failed".into());
                }
                if grantpt(master) != 0 || unlockpt(master) != 0 {
                    close(master);
                    return Err("grantpt/unlockpt failed".into());
                }
                let name_ptr = ptsname(master);
                if name_ptr.is_null() {
                    close(master);
                    return Err("ptsname failed".into());
                }
                let slave_name = CStr::from_ptr(name_ptr).to_owned();
                let ws = WinSize {
                    ws_row: rows,
                    ws_col: cols,
                    ws_xpixel: 0,
                    ws_ypixel: 0,
                };
                let _ = ioctl(master, TIOCSWINSZ, &ws);

                let slave_cstr = CString::new(slave_name.as_bytes())
                    .map_err(|_| "invalid slave pty path".to_string())?;
                let slave = open(slave_cstr.as_ptr(), 2);
                if slave < 0 {
                    close(master);
                    return Err("failed to open slave pty".into());
                }

                let mut cmd = Command::new(program);
                cmd.args(args);
                cmd.env("TERM", "xterm-256color");
                cmd.pre_exec(move || {
                    if setsid() < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    let _ = ioctl(slave, TIOCSCTTY, 0 as std::ffi::c_int);
                    dup2(slave, 0);
                    dup2(slave, 1);
                    dup2(slave, 2);
                    if slave > 2 {
                        close(slave);
                    }
                    if master > 2 {
                        close(master);
                    }
                    Ok(())
                });

                let child = cmd.spawn().map_err(|e| {
                    close(slave);
                    close(master);
                    format!("Failed to spawn '{program}': {e}")
                })?;
                close(slave);

                let writer = File::from_raw_fd(master);
                Ok(Self {
                    master_fd: master,
                    writer,
                    child,
                })
            }
        }

        pub fn master_fd(&self) -> RawFd {
            self.master_fd
        }

        pub fn write_all(&mut self, bytes: &[u8]) -> Result<(), String> {
            self.writer
                .write_all(bytes)
                .and_then(|_| self.writer.flush())
                .map_err(|e| format!("PTY write failed: {e}"))
        }

        pub fn resize(&mut self, cols: u16, rows: u16) -> Result<(), String> {
            let ws = WinSize {
                ws_row: rows,
                ws_col: cols,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            let rc = unsafe { ioctl(self.master_fd, TIOCSWINSZ, &ws) };
            if rc == 0 {
                Ok(())
            } else {
                Err("TIOCSWINSZ failed".into())
            }
        }

        pub fn kill(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }

        pub fn try_wait_reason(&mut self) -> Option<String> {
            match self.child.try_wait() {
                Ok(Some(status)) => Some(format!("exited ({status})")),
                Ok(None) => None,
                Err(e) => Some(format!("wait error: {e}")),
            }
        }
    }

    pub fn pty_read_loop(
        id: usize,
        backend: Arc<Mutex<PtyBackend>>,
        closed: Arc<AtomicBool>,
        tx: mpsc::Sender<SshEvent>,
        wake_cb: Option<Arc<dyn Fn() + Send + Sync>>,
        wake_pending: Arc<AtomicBool>,
    ) {
        let fd = {
            let Ok(g) = backend.lock() else {
                return;
            };
            g.master_fd()
        };
        let mut buf = [0u8; 4096];
        let mut reason = "closed".to_string();
        loop {
            if closed.load(Ordering::SeqCst) {
                break;
            }
            let mut pfd = PollFd {
                fd,
                events: 0x0001, // POLLIN
                revents: 0,
            };
            let pr = unsafe { poll(&mut pfd, 1, 100) };
            if pr > 0 && (pfd.revents & (0x0001 | 0x0010)) != 0 {
                let n = unsafe { read(fd, buf.as_mut_ptr() as *mut std::ffi::c_void, buf.len()) };
                if n > 0 {
                    let _ = tx.send(SshEvent::Data {
                        id,
                        bytes: buf[..n as usize].to_vec(),
                    });
                    SshManager::signal_wake(&wake_cb, &wake_pending);
                    continue;
                } else {
                    break;
                }
            }
            if let Ok(mut g) = backend.lock() {
                if let Some(r) = g.try_wait_reason() {
                    reason = r;
                    break;
                }
            }
        }
        if let Ok(mut g) = backend.lock() {
            if let Some(r) = g.try_wait_reason() {
                reason = r;
            } else if !closed.load(Ordering::SeqCst) {
                g.kill();
            }
        }
        let _ = tx.send(SshEvent::Closed { id, reason });
        SshManager::signal_wake(&wake_cb, &wake_pending);
    }
}

#[cfg(windows)]
mod win_pty {
    use super::*;
    use std::ffi::c_void;
    use std::fs::File;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{FromRawHandle, RawHandle};
    use std::ptr::{null, null_mut};

    type HANDLE = *mut c_void;
    type HPCON = *mut c_void;
    type HRESULT = i32;
    type BOOL = i32;
    type DWORD = u32;

    const PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE: usize = 0x00020016;
    const EXTENDED_STARTUPINFO_PRESENT: DWORD = 0x00080000;
    const STARTF_USESTDHANDLES: DWORD = 0x00000100;
    const STILL_ACTIVE: DWORD = 259;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct COORD {
        x: i16,
        y: i16,
    }

    #[repr(C)]
    struct STARTUPINFOW {
        cb: DWORD,
        lp_reserved: *mut u16,
        lp_desktop: *mut u16,
        lp_title: *mut u16,
        dw_x: DWORD,
        dw_y: DWORD,
        dw_x_size: DWORD,
        dw_y_size: DWORD,
        dw_x_count_chars: DWORD,
        dw_y_count_chars: DWORD,
        dw_fill_attribute: DWORD,
        dw_flags: DWORD,
        w_show_window: u16,
        cb_reserved2: u16,
        lp_reserved2: *mut u8,
        h_std_input: HANDLE,
        h_std_output: HANDLE,
        h_std_error: HANDLE,
    }

    #[repr(C)]
    struct STARTUPINFOEXW {
        startup_info: STARTUPINFOW,
        lp_attribute_list: *mut c_void,
    }

    #[repr(C)]
    struct PROCESS_INFORMATION {
        h_process: HANDLE,
        h_thread: HANDLE,
        dw_process_id: DWORD,
        dw_thread_id: DWORD,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreatePipe(
            h_read_pipe: *mut HANDLE,
            h_write_pipe: *mut HANDLE,
            lp_pipe_attributes: *const c_void,
            n_size: DWORD,
        ) -> BOOL;
        fn CreatePseudoConsole(
            size: COORD,
            h_input: HANDLE,
            h_output: HANDLE,
            dw_flags: DWORD,
            ph_pc: *mut HPCON,
        ) -> HRESULT;
        fn ResizePseudoConsole(h_pc: HPCON, size: COORD) -> HRESULT;
        fn ClosePseudoConsole(h_pc: HPCON);
        fn InitializeProcThreadAttributeList(
            lp_attribute_list: *mut c_void,
            dw_attribute_count: DWORD,
            dw_flags: DWORD,
            lp_size: *mut usize,
        ) -> BOOL;
        fn UpdateProcThreadAttribute(
            lp_attribute_list: *mut c_void,
            dw_flags: DWORD,
            attribute: usize,
            lp_value: *mut c_void,
            cb_size: usize,
            lp_previous_value: *mut c_void,
            lp_return_size: *mut usize,
        ) -> BOOL;
        fn DeleteProcThreadAttributeList(lp_attribute_list: *mut c_void);
        fn CreateProcessW(
            lp_application_name: *const u16,
            lp_command_line: *mut u16,
            lp_process_attributes: *const c_void,
            lp_thread_attributes: *const c_void,
            b_inherit_handles: BOOL,
            dw_creation_flags: DWORD,
            lp_environment: *const c_void,
            lp_current_directory: *const u16,
            lp_startup_info: *mut STARTUPINFOW,
            lp_process_information: *mut PROCESS_INFORMATION,
        ) -> BOOL;
        fn ReadFile(
            h_file: HANDLE,
            lp_buffer: *mut u8,
            n_number_of_bytes_to_read: DWORD,
            lp_number_of_bytes_read: *mut DWORD,
            lp_overlapped: *mut c_void,
        ) -> BOOL;
        fn PeekNamedPipe(
            h_named_pipe: HANDLE,
            lp_buffer: *mut c_void,
            n_buffer_size: DWORD,
            lp_bytes_read: *mut DWORD,
            lp_total_bytes_avail: *mut DWORD,
            lp_bytes_left_this_message: *mut DWORD,
        ) -> BOOL;
        fn WaitForSingleObject(h_handle: HANDLE, dw_milliseconds: DWORD) -> DWORD;
        fn TerminateProcess(h_process: HANDLE, u_exit_code: u32) -> BOOL;
        fn GetExitCodeProcess(h_process: HANDLE, lp_exit_code: *mut DWORD) -> BOOL;
        fn CloseHandle(h_object: HANDLE) -> BOOL;
    }

    pub struct PtyBackend {
        hpc: HPCON,
        writer: File,
        out_read: HANDLE,
        h_process: HANDLE,
    }

    unsafe impl Send for PtyBackend {}

    impl PtyBackend {
        pub fn spawn(program: &str, args: &[String], cols: u16, rows: u16) -> Result<Self, String> {
            unsafe {
                let mut in_read: HANDLE = null_mut();
                let mut in_write: HANDLE = null_mut();
                let mut out_read: HANDLE = null_mut();
                let mut out_write: HANDLE = null_mut();
                if CreatePipe(&mut in_read, &mut in_write, null(), 0) == 0
                    || CreatePipe(&mut out_read, &mut out_write, null(), 0) == 0
                {
                    return Err("CreatePipe failed".into());
                }

                let mut hpc: HPCON = null_mut();
                let hr = CreatePseudoConsole(
                    COORD {
                        x: cols as i16,
                        y: rows as i16,
                    },
                    in_read,
                    out_write,
                    0,
                    &mut hpc,
                );
                CloseHandle(in_read);
                CloseHandle(out_write);
                if hr != 0 || hpc.is_null() {
                    CloseHandle(in_write);
                    CloseHandle(out_read);
                    return Err(format!("CreatePseudoConsole failed: 0x{hr:08x}"));
                }

                let mut attr_size: usize = 0;
                InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut attr_size);
                let word_len = (attr_size + std::mem::size_of::<usize>() - 1) / std::mem::size_of::<usize>();
                let mut attr_buf = vec![0_usize; word_len.max(1)];
                if InitializeProcThreadAttributeList(
                    attr_buf.as_mut_ptr() as *mut c_void,
                    1,
                    0,
                    &mut attr_size,
                ) == 0
                {
                    ClosePseudoConsole(hpc);
                    CloseHandle(in_write);
                    CloseHandle(out_read);
                    return Err("InitializeProcThreadAttributeList failed".into());
                }
                if UpdateProcThreadAttribute(
                    attr_buf.as_mut_ptr() as *mut c_void,
                    0,
                    PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
                    hpc as *mut c_void,
                    std::mem::size_of::<HPCON>(),
                    null_mut(),
                    null_mut(),
                ) == 0
                {
                    DeleteProcThreadAttributeList(attr_buf.as_mut_ptr() as *mut c_void);
                    ClosePseudoConsole(hpc);
                    CloseHandle(in_write);
                    CloseHandle(out_read);
                    return Err("UpdateProcThreadAttribute failed".into());
                }

                let mut cmd_parts = vec![quote_win_arg(program)];
                for a in args {
                    cmd_parts.push(quote_win_arg(a));
                }
                let cmd_str = cmd_parts.join(" ");
                let mut cmd_wide: Vec<u16> = std::ffi::OsStr::new(&cmd_str)
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect();

                let mut si: STARTUPINFOEXW = std::mem::zeroed();
                si.startup_info.cb = std::mem::size_of::<STARTUPINFOEXW>() as DWORD;
                // Force STARTF_USESTDHANDLES with null std handles so a child launched
                // from a parent with redirected stdio (e.g. cargo test / CI runners)
                // does not inherit the parent's redirected handles and instead binds
                // strictly to ConPTY via PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE.
                si.startup_info.dw_flags = STARTF_USESTDHANDLES;
                si.lp_attribute_list = attr_buf.as_mut_ptr() as *mut c_void;
                let mut pi: PROCESS_INFORMATION = std::mem::zeroed();

                let mut ok = CreateProcessW(
                    null(),
                    cmd_wide.as_mut_ptr(),
                    null(),
                    null(),
                    0,
                    EXTENDED_STARTUPINFO_PRESENT,
                    null(),
                    null(),
                    &mut si.startup_info,
                    &mut pi,
                );
                if ok == 0 && program == "ssh" {
                    let fallback = r"C:\Windows\System32\OpenSSH\ssh.exe";
                    if std::path::Path::new(fallback).exists() {
                        let mut fb_parts = vec![quote_win_arg(fallback)];
                        for a in args {
                            fb_parts.push(quote_win_arg(a));
                        }
                        let fb_str = fb_parts.join(" ");
                        let mut fb_wide: Vec<u16> = std::ffi::OsStr::new(&fb_str)
                            .encode_wide()
                            .chain(std::iter::once(0))
                            .collect();
                        ok = CreateProcessW(
                            null(),
                            fb_wide.as_mut_ptr(),
                            null(),
                            null(),
                            0,
                            EXTENDED_STARTUPINFO_PRESENT,
                            null(),
                            null(),
                            &mut si.startup_info,
                            &mut pi,
                        );
                    }
                }
                DeleteProcThreadAttributeList(attr_buf.as_mut_ptr() as *mut c_void);
                if ok == 0 {
                    ClosePseudoConsole(hpc);
                    CloseHandle(in_write);
                    CloseHandle(out_read);
                    return Err(format!("Failed to launch '{program}' via ConPTY"));
                }
                CloseHandle(pi.h_thread);

                let writer = File::from_raw_handle(in_write as RawHandle);
                Ok(Self {
                    hpc,
                    writer,
                    out_read,
                    h_process: pi.h_process,
                })
            }
        }

        pub fn write_all(&mut self, bytes: &[u8]) -> Result<(), String> {
            self.writer
                .write_all(bytes)
                .and_then(|_| self.writer.flush())
                .map_err(|e| format!("ConPTY write failed: {e}"))
        }

        pub fn resize(&mut self, cols: u16, rows: u16) -> Result<(), String> {
            let hr = unsafe {
                ResizePseudoConsole(
                    self.hpc,
                    COORD {
                        x: cols as i16,
                        y: rows as i16,
                    },
                )
            };
            if hr == 0 {
                Ok(())
            } else {
                Err(format!("ResizePseudoConsole failed: 0x{hr:08x}"))
            }
        }

        pub fn close_pty_console(&mut self) {
            unsafe {
                if !self.hpc.is_null() {
                    ClosePseudoConsole(self.hpc);
                    self.hpc = null_mut();
                }
            }
        }

        pub fn kill(&mut self) {
            unsafe {
                if !self.h_process.is_null() {
                    TerminateProcess(self.h_process, 1);
                    CloseHandle(self.h_process);
                    self.h_process = null_mut();
                }
                if !self.hpc.is_null() {
                    ClosePseudoConsole(self.hpc);
                    self.hpc = null_mut();
                }
                if !self.out_read.is_null() {
                    CloseHandle(self.out_read);
                    self.out_read = null_mut();
                }
            }
        }

        pub fn exit_reason(&self) -> String {
            let mut code: DWORD = 0;
            unsafe {
                if !self.h_process.is_null() && GetExitCodeProcess(self.h_process, &mut code) != 0 {
                    if code == STILL_ACTIVE {
                        return "closed".into();
                    }
                    return format!("exited ({code})");
                }
            }
            "closed".into()
        }
    }

    fn quote_win_arg(arg: &str) -> String {
        if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
            return arg.to_string();
        }
        let escaped = arg.replace('"', "\\\"");
        format!("\"{escaped}\"")
    }

    pub fn pty_read_loop(
        id: usize,
        backend: Arc<Mutex<PtyBackend>>,
        closed: Arc<AtomicBool>,
        tx: mpsc::Sender<SshEvent>,
        wake_cb: Option<Arc<dyn Fn() + Send + Sync>>,
        wake_pending: Arc<AtomicBool>,
    ) {
        let (out_read, h_process) = {
            let Ok(g) = backend.lock() else {
                return;
            };
            (g.out_read, g.h_process)
        };
        let mut buf = [0u8; 4096];
        loop {
            if closed.load(Ordering::SeqCst) {
                break;
            }
            let mut avail: DWORD = 0;
            let peek_ok = unsafe {
                PeekNamedPipe(out_read, null_mut(), 0, null_mut(), &mut avail, null_mut())
            };
            if peek_ok == 0 {
                break;
            }
            if avail > 0 {
                let mut read_bytes: DWORD = 0;
                let to_read = (avail as usize).min(buf.len()) as DWORD;
                let ok = unsafe {
                    ReadFile(
                        out_read,
                        buf.as_mut_ptr(),
                        to_read,
                        &mut read_bytes,
                        null_mut(),
                    )
                };
                if ok == 0 || read_bytes == 0 {
                    break;
                }
                let _ = tx.send(SshEvent::Data {
                    id,
                    bytes: buf[..read_bytes as usize].to_vec(),
                });
                SshManager::signal_wake(&wake_cb, &wake_pending);
                continue;
            }
            let wait_res = unsafe { WaitForSingleObject(h_process, 20) };
            if wait_res == 0 {
                // Child exited: close the pseudoconsole first so conhost.exe flushes
                // all remaining VT output and closes out_write (EOF on out_read).
                if let Ok(mut g) = backend.lock() {
                    g.close_pty_console();
                }
                loop {
                    let mut read_bytes: DWORD = 0;
                    let rok = unsafe {
                        ReadFile(
                            out_read,
                            buf.as_mut_ptr(),
                            buf.len() as DWORD,
                            &mut read_bytes,
                            null_mut(),
                        )
                    };
                    if rok == 0 || read_bytes == 0 {
                        break;
                    }
                    let _ = tx.send(SshEvent::Data {
                        id,
                        bytes: buf[..read_bytes as usize].to_vec(),
                    });
                    SshManager::signal_wake(&wake_cb, &wake_pending);
                }
                break;
            }
        }
        let reason = backend
            .lock()
            .map(|mut g| {
                let r = g.exit_reason();
                g.kill();
                r
            })
            .unwrap_or_else(|_| "closed".into());
        let _ = tx.send(SshEvent::Closed { id, reason });
        SshManager::signal_wake(&wake_cb, &wake_pending);
    }
}

#[cfg(unix)]
use unix_pty::{pty_read_loop, PtyBackend};
#[cfg(windows)]
use win_pty::{pty_read_loop, PtyBackend};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_build_keyscan_command() {
        // ssh-04b: timeout always; -p only for non-default ports.
        let (prog, args) = build_keyscan_command("example.org", 22);
        assert_eq!(prog, "ssh-keyscan");
        assert_eq!(args, vec!["-T", &KEYSCAN_TIMEOUT_SECS.to_string(), "example.org"]);
        let (_, args) = build_keyscan_command(" 10.0.0.5 ", 2222);
        assert_eq!(args, vec!["-T", &KEYSCAN_TIMEOUT_SECS.to_string(), "-p", "2222", "10.0.0.5"]);
        let (_, args) = build_keyscan_command("h", 0);
        assert_eq!(args.last().unwrap(), "h");
        assert!(!args.contains(&"-p".to_string()), "port 0 means 'default', not '-p 0'");
    }

    #[test]
    fn test_parse_keyscan_output_shape() {
        // Fixture captured from ssh-keyscan output shapes (no network here):
        // comments and marker lines skipped, plain keys kept in scan order.
        let ed = "AAAAC3NzaC1lZDI1NTE5AAAAIJZMreE0X9Sg0n1M0VgW8kM0hK2s1x1v7Z3Z0A1kQ9qK";
        let rsa = "AAAAB3NzaC1yc2EAAAADAQABAAABgQDZ8sW1LmN5Y0m0V0hZ0dK0hV2W1x1v7Z3Z0A1kQ9qK8sW1LmN5Y0m0V0hZ0dK0hV2W";
        let text = format!(
            "# 127.0.0.1:2222 SSH-2.0-OpenSSH_9.6p1\n\
             # 127.0.0.1:2222 ssh-rsa does-not-matter-comment-line\n\
             \n\
             [127.0.0.1]:2222 ssh-ed25519 {ed}\n\
             127.0.0.1 ssh-rsa {rsa}\n\
             @cert-authority ca.example ssh-ed25519 {ed}\n\
             @revoked evil.example ssh-rsa {rsa}\n\
             not-a-keyline\n\
             host bogus-type {rsa}\n\
             host ssh-ed25519 short!base64\n"
        );
        let keys = parse_keyscan_output(&text);
        assert_eq!(keys.len(), 2, "comments/blank/markers/malformed lines drop out: {keys:?}");
        assert_eq!(keys[0].key_type, "ssh-ed25519");
        assert_eq!(keys[0].key_b64, ed);
        assert_eq!(keys[1].key_type, "ssh-rsa");
    }

    #[test]
    fn test_pick_host_key_preference() {
        // OpenSSH preference: ed25519 > ecdsa > rsa, and scan order otherwise.
        let k = |t: &str| PeerKey {
            key_type: t.to_string(),
            key_b64: "AAAA".repeat(12),
        };
        let rsa_first = vec![k("ssh-rsa"), k("ecdsa-sha2-nistp256"), k("ssh-ed25519")];
        assert_eq!(pick_host_key(&rsa_first).unwrap().key_type, "ssh-ed25519");
        let ecdsa_only = vec![k("ssh-rsa"), k("ecdsa-sha2-nistp384")];
        assert_eq!(pick_host_key(&ecdsa_only).unwrap().key_type, "ecdsa-sha2-nistp384");
        assert!(pick_host_key(&[]).is_none());
    }

    #[test]
    fn test_probe_host_key_events_on_closed_port() {
        // Loopback to a port no service listens on: ssh-keyscan fails fast,
        // the probe must surface ProbeResult{error} on the event channel
        // (never hang, never panic). Skips cleanly where ssh-keyscan is absent.
        if std::process::Command::new("ssh-keyscan")
            .arg("-V")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_err()
        {
            return;
        }
        let mut mgr = SshManager::new();
        let id = mgr.probe_host_key("127.0.0.1", 1).unwrap();
        // Empty host must be refused synchronously, not probed.
        assert!(mgr.probe_host_key("  ", 22).is_err());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            for ev in mgr.drain_events() {
                if let SshEvent::ProbeResult { id: pid, key, error } = ev {
                    assert_eq!(pid, id);
                    assert!(key.is_none(), "closed port must not yield a key");
                    let e = error.unwrap_or_default();
                    assert!(e.contains("no host key") || e.contains("not found"), "{e}");
                    return;
                }
            }
            assert!(std::time::Instant::now() < deadline, "probe never reported");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    #[test]
    fn test_ssh_pty_echo_and_resize() {
        use std::sync::{Arc, Condvar, Mutex};

        let mut mgr = SshManager::new();
        let wake_pair = Arc::new((Mutex::new(false), Condvar::new()));
        let wake_pair_cb = Arc::clone(&wake_pair);
        mgr.set_wake_callback(Arc::new(move || {
            let (lock, cvar) = &*wake_pair_cb;
            if let Ok(mut notified) = lock.lock() {
                *notified = true;
                cvar.notify_all();
            }
        }));

        #[cfg(unix)]
        let opts = SshConnectOpts {
            program: Some("sh".into()),
            extra_args: vec!["-c".into(), "echo PTY_OK".into()],
            cols: 90,
            rows: 28,
            ..Default::default()
        };
        #[cfg(windows)]
        let opts = SshConnectOpts {
            program: Some("cmd.exe".into()),
            extra_args: vec!["/C".into(), "echo PTY_OK".into()],
            cols: 90,
            rows: 28,
            ..Default::default()
        };

        let id = mgr.connect(opts).expect("PTY spawn should succeed");
        assert!(mgr.resize(id, 100, 32).is_ok());

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        let mut collected = Vec::new();
        let mut saw_connected = false;
        let mut saw_closed = false;
        loop {
            if let Ok(mut notified) = wake_pair.0.lock() {
                *notified = false;
            }
            for ev in mgr.drain_events() {
                match ev {
                    SshEvent::Connected { id: eid } if eid == id => saw_connected = true,
                    SshEvent::Data { id: eid, bytes } if eid == id => collected.extend_from_slice(&bytes),
                    SshEvent::Closed { id: eid, .. } if eid == id => saw_closed = true,
                    _ => {}
                }
            }
            if saw_closed {
                break;
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            let (lock, cvar) = &*wake_pair;
            if let Ok(mut notified) = lock.lock() {
                while !*notified {
                    let (guard, timeout_res) = cvar.wait_timeout(notified, remaining).unwrap();
                    notified = guard;
                    if timeout_res.timed_out() {
                        break;
                    }
                }
            }
        }
        assert!(saw_connected);
        assert!(saw_closed);
        let text = String::from_utf8_lossy(&collected);
        assert!(text.contains("PTY_OK"), "expected PTY_OK in '{text}'");
    }

    #[test]
    fn test_build_ssh_command_options() {
        let (prog, args) = build_ssh_command(&SshConnectOpts {
            host: "192.168.45.62".into(),
            port: 2222,
            user: Some("smlee".into()),
            identity_file: Some("~/.ssh/id_ed25519".into()),
            ..Default::default()
        });
        assert_eq!(prog, "ssh");
        assert!(args.contains(&"-tt".to_string()));
        assert!(args.windows(2).any(|w| w == ["-p", "2222"]));
        assert!(args.windows(2).any(|w| w == ["-i", "~/.ssh/id_ed25519"]));
        assert!(args.contains(&"ConnectTimeout=10".to_string()));
        assert!(args.contains(&"ServerAliveInterval=30".to_string()));
        assert_eq!(args.last().map(String::as_str), Some("smlee@192.168.45.62"));
    }

    // ssh-09a: -L forwards in the command line + per-session start/stop.
    #[test]
    fn test_build_ssh_command_local_forwards() {
        let forwards = crate::portforward::parse_specs(&[
            "8080:db.internal:3306".into(),
            "[::1]:18080:metrics:9090".into(),
        ])
        .unwrap();
        let (_prog, args) = build_ssh_command(&SshConnectOpts {
            host: "gateway".into(),
            forwards,
            extra_args: vec!["-N".into()],
            ..Default::default()
        });
        assert_eq!(args.last().map(String::as_str), Some("gateway"));
        // -L pairs land in list order, always before the destination
        let l = args.iter().position(|a| a == "-L").unwrap();
        assert_eq!(&args[l..l + 2], ["-L", "8080:db.internal:3306"]);
        let l2 = args[l + 2..].iter().position(|a| a == "-L").unwrap() + l + 2;
        assert_eq!(&args[l2..l2 + 2], ["-L", "[::1]:18080:metrics:9090"]);
        assert!(args.windows(2).any(|w| w == ["-N", "gateway"]), "extra still lands before dest: {args:?}");
    }

    // ssh-09b: -R forwards land after the -L list, still before the dest.
    #[test]
    fn test_build_ssh_command_remote_forwards() {
        let opts = SshConnectOpts {
            host: "gateway".into(),
            forwards: crate::portforward::parse_specs(&["8080:db:3306".into()]).unwrap(),
            remote_forwards: crate::portforward::parse_remote_specs(&[
                "2080:api.internal:8080".into(),
                "[::1]:9001:metrics:9090".into(),
            ])
            .unwrap(),
            ..Default::default()
        };
        let (_prog, args) = build_ssh_command(&opts);
        assert_eq!(args.last().map(String::as_str), Some("gateway"));
        let l = args.iter().position(|a| a == "-L").unwrap();
        let r = args.iter().position(|a| a == "-R").unwrap();
        assert!(l < r, "-L list before -R list: {args:?}");
        let r2 = args[r + 2..].iter().position(|a| a == "-R").unwrap() + r + 2;
        assert_eq!(&args[r..r + 2], ["-R", "2080:api.internal:8080"]);
        assert_eq!(&args[r2..r2 + 2], ["-R", "[::1]:9001:metrics:9090"]);
        assert!(args.windows(2).any(|w| w == ["[::1]:9001:metrics:9090", "gateway"]));
    }

    #[test]
    fn test_session_forward_table_start_stop() {
        let mut mgr = SshManager::new();
        let opts = SshConnectOpts {
            program: Some("sh".into()),
            extra_args: vec!["-c".into(), "sleep 5".into()],
            forwards: crate::portforward::parse_specs(&[
                "8080:db:3306".into(),
                "18080:metrics:9090".into(),
            ])
            .unwrap(),
            ..Default::default()
        };
        let id = mgr.connect(opts).expect("PTY spawn");
        assert_eq!(
            mgr.list_forwards(id),
            Some(vec![
                ("8080:db:3306".into(), true),
                ("18080:metrics:9090".into(), true),
            ])
        );
        mgr.set_forward_active(id, "8080:db:3306", false).unwrap();
        assert_eq!(mgr.list_forwards(id).unwrap()[0], ("8080:db:3306".into(), false));
        mgr.set_forward_active(id, "8080:db:3306", true).unwrap();
        assert!(mgr.list_forwards(id).unwrap().iter().all(|(_, a)| *a));
        assert!(mgr.set_forward_active(id, "2222:x:22", false).is_err());
        assert!(mgr.set_forward_active(99999, "8080:db:3306", false).is_err());
        mgr.close(id);
        assert_eq!(mgr.list_forwards(id), None);
    }

    // ssh-09b: one table tracks both kinds; remote rows start/stop too.
    #[test]
    fn test_session_forward_table_remote_rows() {
        let mut mgr = SshManager::new();
        let opts = SshConnectOpts {
            program: Some("sh".into()),
            extra_args: vec!["-c".into(), "sleep 5".into()],
            forwards: crate::portforward::parse_specs(&["8080:db:3306".into()]).unwrap(),
            remote_forwards: crate::portforward::parse_remote_specs(&["2080:api:8080".into()])
                .unwrap(),
            ..Default::default()
        };
        let id = mgr.connect(opts).expect("PTY spawn");
        assert_eq!(
            mgr.list_forwards_flagged(id),
            Some(vec![
                ("L".into(), "8080:db:3306".into(), true),
                ("R".into(), "2080:api:8080".into(), true),
            ])
        );
        mgr.set_forward_active(id, "2080:api:8080", false).unwrap();
        assert!(!mgr.list_forwards(id).unwrap()[1].1);
        mgr.set_forward_active(id, "2080:api:8080", true).unwrap();
        assert!(mgr.list_forwards(id).unwrap().iter().all(|(_, a)| *a));
        mgr.close(id);
        assert_eq!(mgr.list_forwards_flagged(id), None);
    }
}
