use crate::ssh::{SshConnectOpts, SshEvent, SshManager};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferProtocol {
    Sftp,
    Ftp,
}

impl TransferProtocol {
    pub fn from_str(s: &str) -> Self {
        if s.eq_ignore_ascii_case("ftp") {
            Self::Ftp
        } else {
            Self::Sftp
        }
    }
}

#[derive(Clone, Debug)]
pub struct TransferConnectOpts {
    pub protocol: TransferProtocol,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub identity_file: Option<String>,
}

#[derive(Clone, Debug)]
pub struct RemoteEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub perms: String,
    /// Best-effort modification time (unix epoch seconds, UTC day/hour as listed).
    pub mtime: Option<u64>,
}

#[derive(Clone, Debug)]
pub enum TransferEvent {
    Connected { id: usize, cwd: String },
    DirListed { id: usize, path: String, entries: Vec<RemoteEntry> },
    TransferDone { id: usize, op: String, path: String, bytes: u64 },
    OpOk { id: usize, op: String, detail: String },
    Error { id: usize, op: String, message: String },
    Closed { id: usize },
}

enum WorkerCmd {
    ListDir { path: String },
    Get { remote: String, local: String, resume_from: Option<u64> },
    Put { local: String, remote: String, resume_from: Option<u64> },
    Mkdir { path: String },
    Remove { path: String, is_dir: bool },
    Rename { from: String, to: String },
    Chmod { path: String, mode: u32 },
    Close,
}

struct SessionHandle {
    target: String,
    cmd_tx: mpsc::Sender<WorkerCmd>,
}

pub struct TransferManager {
    next_id: usize,
    sessions: HashMap<usize, SessionHandle>,
    ev_tx: mpsc::Sender<TransferEvent>,
    ev_rx: mpsc::Receiver<TransferEvent>,
    wake_cb: Option<Arc<dyn Fn() + Send + Sync>>,
    wake_pending: Arc<AtomicBool>,
}

impl TransferManager {
    pub fn new() -> Self {
        let (ev_tx, ev_rx) = mpsc::channel();
        Self {
            next_id: 1,
            sessions: HashMap::new(),
            ev_tx,
            ev_rx,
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

    pub fn connect(&mut self, opts: TransferConnectOpts) -> Result<usize, String> {
        if opts.host.trim().is_empty() {
            return Err("Host is required".into());
        }
        let id = self.next_id;
        self.next_id += 1;
        let port = if opts.port == 0 {
            match opts.protocol {
                TransferProtocol::Sftp => 22,
                TransferProtocol::Ftp => 21,
            }
        } else {
            opts.port
        };
        let target = format!(
            "{}://{}@{}:{}",
            match opts.protocol {
                TransferProtocol::Sftp => "sftp",
                TransferProtocol::Ftp => "ftp",
            },
            if opts.user.is_empty() { "anonymous" } else { &opts.user },
            opts.host,
            port
        );

        let (cmd_tx, cmd_rx) = mpsc::channel();
        let ev_tx = self.ev_tx.clone();
        let wake_cb = self.wake_cb.clone();
        let wake_pending = self.wake_pending.clone();
        let mut opts_fixed = opts;
        opts_fixed.port = port;

        std::thread::Builder::new()
            .name(format!("pyro-xfer-{id}"))
            .spawn(move || {
                worker_loop(id, opts_fixed, cmd_rx, ev_tx, wake_cb, wake_pending);
            })
            .map_err(|e| format!("Failed to spawn transfer worker: {e}"))?;

        self.sessions.insert(id, SessionHandle { target, cmd_tx });
        Ok(id)
    }

    pub fn list_dir(&self, id: usize, path: String) -> Result<(), String> {
        self.send_cmd(id, WorkerCmd::ListDir { path })
    }

    pub fn get(&self, id: usize, remote: String, local: String, resume_from: Option<u64>) -> Result<(), String> {
        self.send_cmd(id, WorkerCmd::Get { remote, local, resume_from })
    }

    pub fn put(&self, id: usize, local: String, remote: String, resume_from: Option<u64>) -> Result<(), String> {
        self.send_cmd(id, WorkerCmd::Put { local, remote, resume_from })
    }

    pub fn mkdir(&self, id: usize, path: String) -> Result<(), String> {
        self.send_cmd(id, WorkerCmd::Mkdir { path })
    }

    pub fn remove(&self, id: usize, path: String, is_dir: bool) -> Result<(), String> {
        self.send_cmd(id, WorkerCmd::Remove { path, is_dir })
    }

    pub fn rename(&self, id: usize, from: String, to: String) -> Result<(), String> {
        self.send_cmd(id, WorkerCmd::Rename { from, to })
    }

    pub fn chmod(&self, id: usize, path: String, mode: u32) -> Result<(), String> {
        self.send_cmd(id, WorkerCmd::Chmod { path, mode })
    }

    pub fn close(&mut self, id: usize) -> bool {
        if let Some(sess) = self.sessions.remove(&id) {
            let _ = sess.cmd_tx.send(WorkerCmd::Close);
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

    pub fn drain_events(&mut self) -> Vec<TransferEvent> {
        self.wake_pending.store(false, Ordering::SeqCst);
        let mut out = Vec::new();
        while let Ok(ev) = self.ev_rx.try_recv() {
            if let TransferEvent::Closed { id } = &ev {
                self.sessions.remove(id);
            }
            out.push(ev);
        }
        out
    }

    fn send_cmd(&self, id: usize, cmd: WorkerCmd) -> Result<(), String> {
        let sess = self
            .sessions
            .get(&id)
            .ok_or_else(|| format!("Unknown transfer session {id}"))?;
        sess.cmd_tx
            .send(cmd)
            .map_err(|_| "Transfer session closed".to_string())
    }
}

fn worker_loop(
    id: usize,
    opts: TransferConnectOpts,
    cmd_rx: mpsc::Receiver<WorkerCmd>,
    ev_tx: mpsc::Sender<TransferEvent>,
    wake_cb: Option<Arc<dyn Fn() + Send + Sync>>,
    wake_pending: Arc<AtomicBool>,
) {
    let emit = |ev: TransferEvent| {
        let _ = ev_tx.send(ev);
        TransferManager::signal_wake(&wake_cb, &wake_pending);
    };

    match opts.protocol {
        TransferProtocol::Ftp => {
            let mut client = match FtpClient::connect(&opts) {
                Ok(c) => c,
                Err(e) => {
                    emit(TransferEvent::Error {
                        id,
                        op: "connect".into(),
                        message: e,
                    });
                    emit(TransferEvent::Closed { id });
                    return;
                }
            };
            let cwd = client.pwd().unwrap_or_else(|_| "/".into());
            emit(TransferEvent::Connected { id, cwd });
            while let Ok(cmd) = cmd_rx.recv() {
                match cmd {
                    WorkerCmd::ListDir { path } => match client.list_dir(&path) {
                        Ok((resolved, entries)) => emit(TransferEvent::DirListed {
                            id,
                            path: resolved,
                            entries,
                        }),
                        Err(e) => emit(TransferEvent::Error {
                            id,
                            op: "list".into(),
                            message: e,
                        }),
                    },
                    WorkerCmd::Get { remote, local, resume_from } => match client.retr(&remote, Path::new(&local), resume_from) {
                        Ok(bytes) => emit(TransferEvent::TransferDone {
                            id,
                            op: "get".into(),
                            path: local,
                            bytes,
                        }),
                        Err(e) => emit(TransferEvent::Error {
                            id,
                            op: "get".into(),
                            message: e,
                        }),
                    },
                    WorkerCmd::Put { local, remote, resume_from } => match client.stor(Path::new(&local), &remote, resume_from) {
                        Ok(bytes) => emit(TransferEvent::TransferDone {
                            id,
                            op: "put".into(),
                            path: remote,
                            bytes,
                        }),
                        Err(e) => emit(TransferEvent::Error {
                            id,
                            op: "put".into(),
                            message: e,
                        }),
                    },
                    WorkerCmd::Mkdir { path } => match client.simple_cmd(&format!("MKD {path}")) {
                        Ok(_) => emit(TransferEvent::OpOk {
                            id,
                            op: "mkdir".into(),
                            detail: path,
                        }),
                        Err(e) => emit(TransferEvent::Error {
                            id,
                            op: "mkdir".into(),
                            message: e,
                        }),
                    },
                    WorkerCmd::Remove { path, is_dir } => {
                        let cmd_s = if is_dir {
                            format!("RMD {path}")
                        } else {
                            format!("DELE {path}")
                        };
                        match client.simple_cmd(&cmd_s) {
                            Ok(_) => emit(TransferEvent::OpOk {
                                id,
                                op: "remove".into(),
                                detail: path,
                            }),
                            Err(e) => emit(TransferEvent::Error {
                                id,
                                op: "remove".into(),
                                message: e,
                            }),
                        }
                    }
                    WorkerCmd::Rename { from, to } => match client.rename(&from, &to) {
                        Ok(_) => emit(TransferEvent::OpOk {
                            id,
                            op: "rename".into(),
                            detail: to,
                        }),
                        Err(e) => emit(TransferEvent::Error {
                            id,
                            op: "rename".into(),
                            message: e,
                        }),
                    },
                    WorkerCmd::Chmod { path, mode } => match client.simple_cmd(&format_chmod_ftp(mode, &path)) {
                        Ok(_) => emit(TransferEvent::OpOk {
                            id,
                            op: "chmod".into(),
                            detail: path,
                        }),
                        Err(e) => emit(TransferEvent::Error {
                            id,
                            op: "chmod".into(),
                            message: e,
                        }),
                    },
                    WorkerCmd::Close => break,
                }
            }
            let _ = client.simple_cmd("QUIT");
            emit(TransferEvent::Closed { id });
        }
        TransferProtocol::Sftp => {
            let mut sftp = match SftpPtyClient::connect(&opts) {
                Ok(c) => c,
                Err(e) => {
                    emit(TransferEvent::Error {
                        id,
                        op: "connect".into(),
                        message: e,
                    });
                    emit(TransferEvent::Closed { id });
                    return;
                }
            };
            let cwd = sftp.pwd().unwrap_or_else(|_| "/".into());
            emit(TransferEvent::Connected { id, cwd });
            while let Ok(cmd) = cmd_rx.recv() {
                match cmd {
                    WorkerCmd::ListDir { path } => match sftp.list_dir(&path) {
                        Ok((resolved, entries)) => emit(TransferEvent::DirListed {
                            id,
                            path: resolved,
                            entries,
                        }),
                        Err(e) => emit(TransferEvent::Error {
                            id,
                            op: "list".into(),
                            message: e,
                        }),
                    },
                    WorkerCmd::Get { remote, local, resume_from } => match sftp.get(&remote, Path::new(&local), resume_from) {
                        Ok(bytes) => emit(TransferEvent::TransferDone {
                            id,
                            op: "get".into(),
                            path: local,
                            bytes,
                        }),
                        Err(e) => emit(TransferEvent::Error {
                            id,
                            op: "get".into(),
                            message: e,
                        }),
                    },
                    WorkerCmd::Put { local, remote, resume_from } => match sftp.put(Path::new(&local), &remote, resume_from) {
                        Ok(bytes) => emit(TransferEvent::TransferDone {
                            id,
                            op: "put".into(),
                            path: remote,
                            bytes,
                        }),
                        Err(e) => emit(TransferEvent::Error {
                            id,
                            op: "put".into(),
                            message: e,
                        }),
                    },
                    WorkerCmd::Mkdir { path } => match sftp.run_cmd_checked(&format!("mkdir \"{}\"", escape_sftp(&path))) {
                        Ok(_) => emit(TransferEvent::OpOk {
                            id,
                            op: "mkdir".into(),
                            detail: path,
                        }),
                        Err(e) => emit(TransferEvent::Error {
                            id,
                            op: "mkdir".into(),
                            message: e,
                        }),
                    },
                    WorkerCmd::Remove { path, is_dir } => {
                        let c = if is_dir {
                            format!("rmdir \"{}\"", escape_sftp(&path))
                        } else {
                            format!("rm \"{}\"", escape_sftp(&path))
                        };
                        match sftp.run_cmd_checked(&c) {
                            Ok(_) => emit(TransferEvent::OpOk {
                                id,
                                op: "remove".into(),
                                detail: path,
                            }),
                            Err(e) => emit(TransferEvent::Error {
                                id,
                                op: "remove".into(),
                                message: e,
                            }),
                        }
                    }
                    WorkerCmd::Rename { from, to } => {
                        let c = format!("rename \"{}\" \"{}\"", escape_sftp(&from), escape_sftp(&to));
                        match sftp.run_cmd_checked(&c) {
                            Ok(_) => emit(TransferEvent::OpOk {
                                id,
                                op: "rename".into(),
                                detail: to,
                            }),
                            Err(e) => emit(TransferEvent::Error {
                                id,
                                op: "rename".into(),
                                message: e,
                            }),
                        }
                    }
                    WorkerCmd::Chmod { path, mode } => match sftp.run_cmd_checked(&format_chmod_sftp(mode, &path)) {
                        Ok(_) => emit(TransferEvent::OpOk {
                            id,
                            op: "chmod".into(),
                            detail: path,
                        }),
                        Err(e) => emit(TransferEvent::Error {
                            id,
                            op: "chmod".into(),
                            message: e,
                        }),
                    },
                    WorkerCmd::Close => break,
                }
            }
            sftp.close();
            emit(TransferEvent::Closed { id });
        }
    }
}

fn escape_sftp(s: &str) -> String {
    s.replace('"', "\\\"")
}

fn format_chmod_sftp(mode: u32, path: &str) -> String {
    format!("chmod {:o} \"{}\"", mode, escape_sftp(path))
}

fn format_chmod_ftp(mode: u32, path: &str) -> String {
    format!("SITE CHMOD {:03o} {}", mode, path)
}

struct SftpPtyClient {
    mgr: SshManager,
    id: usize,
}

impl SftpPtyClient {
    fn connect(opts: &TransferConnectOpts) -> Result<Self, String> {
        let bin = resolve_sftp_bin();
        let mut args = vec![
            "-P".to_string(),
            opts.port.to_string(),
            "-o".to_string(),
            "StrictHostKeyChecking=accept-new".to_string(),
        ];
        if let Some(id_file) = &opts.identity_file {
            if !id_file.trim().is_empty() {
                args.push("-i".to_string());
                args.push(id_file.trim().to_string());
            }
        }
        let dest = if opts.user.trim().is_empty() {
            opts.host.trim().to_string()
        } else {
            format!("{}@{}", opts.user.trim(), opts.host.trim())
        };
        args.push(dest);

        let mut mgr = SshManager::new();
        let id = mgr.connect(SshConnectOpts {
            program: Some(bin.to_string()),
            extra_args: args,
            cols: 160,
            rows: 40,
            ..Default::default()
        })?;

        let mut client = Self { mgr, id };
        client.wait_for_prompt(&opts.password, Duration::from_secs(12))?;
        Ok(client)
    }

    fn wait_for_prompt(&mut self, password: &str, timeout: Duration) -> Result<String, String> {
        let start = Instant::now();
        let mut acc = String::new();
        let mut sent_pw = false;
        while start.elapsed() < timeout {
            for ev in self.mgr.drain_events() {
                match ev {
                    SshEvent::Data { id, bytes } if id == self.id => {
                        acc.push_str(&String::from_utf8_lossy(&bytes));
                        let clean = strip_ansi(&acc);
                        let trimmed = clean.trim_end();
                        if trimmed.ends_with("sftp>") {
                            return Ok(clean);
                        }
                        if !sent_pw
                            && !password.is_empty()
                            && trimmed.len() >= 9
                            && trimmed.as_bytes()[trimmed.len() - 9..].eq_ignore_ascii_case(b"password:")
                        {
                            sent_pw = true;
                            let _ = self.mgr.send(self.id, format!("{password}\r").as_bytes());
                        }
                    }
                    SshEvent::Closed { id, reason } if id == self.id => {
                        let clean = strip_ansi(&acc);
                        return Err(if clean.trim().is_empty() {
                            format!("sftp closed ({reason})")
                        } else {
                            clean.trim().to_string()
                        });
                    }
                    _ => {}
                }
            }
            std::thread::sleep(Duration::from_millis(12));
        }
        Err("Timed out waiting for sftp> prompt".into())
    }

    fn run_cmd(&mut self, command: &str) -> Result<String, String> {
        self.mgr.send(self.id, format!("{command}\r").as_bytes())?;
        self.wait_for_prompt("", Duration::from_secs(30))
    }

    fn run_cmd_checked(&mut self, command: &str) -> Result<String, String> {
        let out = self.run_cmd(command)?;
        check_sftp_output_err(&out)?;
        Ok(out)
    }

    fn pwd(&mut self) -> Result<String, String> {
        let out = self.run_cmd("pwd")?;
        for line in out.lines() {
            let t = line.trim();
            if let Some(rest) = t.strip_prefix("Remote working directory:") {
                return Ok(rest.trim().to_string());
            }
        }
        Ok("/".into())
    }

    fn list_dir(&mut self, path: &str) -> Result<(String, Vec<RemoteEntry>), String> {
        if !path.trim().is_empty() {
            self.run_cmd_checked(&format!("cd \"{}\"", escape_sftp(path.trim())))?;
        }
        let resolved = self.pwd().unwrap_or_else(|_| path.to_string());
        let out = self.run_cmd("ls -la")?;
        let mut entries = Vec::new();
        for line in out.lines() {
            let t = line.trim();
            if t.starts_with("sftp>") || t.is_empty() {
                continue;
            }
            if let Some(entry) = parse_unix_ls_line(t) {
                if entry.name != "." && entry.name != ".." {
                    entries.push(entry);
                }
            }
        }
        sort_remote_entries(&mut entries);
        Ok((resolved, entries))
    }

    fn get(&mut self, remote: &str, local: &Path, resume_from: Option<u64>) -> Result<u64, String> {
        if let Some(parent) = local.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let local_s = local.to_string_lossy().replace('\\', "/");
        // sftp(1) reget appends to the existing local partial when one exists.
        let verb = if resume_from.unwrap_or(0) > 0 { "reget" } else { "get" };
        self.run_cmd_checked(&format!("{verb} \"{}\" \"{}\"", escape_sftp(remote), escape_sftp(&local_s)))?;
        Ok(std::fs::metadata(local).map(|m| m.len()).unwrap_or(0))
    }

    fn put(&mut self, local: &Path, remote: &str, resume_from: Option<u64>) -> Result<u64, String> {
        let sz = std::fs::metadata(local).map(|m| m.len()).unwrap_or(0);
        let local_s = local.to_string_lossy().replace('\\', "/");
        // reput resumes an upload from the partially existing remote file.
        let verb = if resume_from.unwrap_or(0) > 0 { "reput" } else { "put" };
        self.run_cmd_checked(&format!("{verb} \"{}\" \"{}\"", escape_sftp(&local_s), escape_sftp(remote)))?;
        Ok(sz)
    }

    fn close(&mut self) {
        let _ = self.mgr.send(self.id, b"bye\r");
        self.mgr.close(self.id);
    }
}

fn sort_remote_entries(entries: &mut [RemoteEntry]) {
    entries.sort_by_cached_key(|e| (!e.is_dir, e.name.to_lowercase()));
}

fn strip_ansi(s: &str) -> String {
    let bytes = s.as_bytes();
    if !bytes.contains(&0x1b) && !bytes.contains(&b'\r') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            i += 1;
            if i < bytes.len() && bytes[i] == b'[' {
                i += 1;
                while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                    i += 1;
                }
                i += 1;
            } else if i < bytes.len() && bytes[i] == b']' {
                i += 1;
                while i < bytes.len() && bytes[i] != 0x07 {
                    i += 1;
                }
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'\r' {
            i += 1;
            continue;
        }
        let rest = &s[i..];
        if let Some(ch) = rest.chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn check_sftp_output_err(out: &str) -> Result<(), String> {
    for line in out.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with("sftp>") {
            continue;
        }
        let low = t.to_ascii_lowercase();
        if low.starts_with("couldn't ")
            || low.contains("permission denied")
            || low.contains("no such file or directory")
            || low.ends_with("not found")
            || low.ends_with(": failure")
            || low == "failure"
            || low.starts_with("cannot ")
        {
            return Err(t.to_string());
        }
    }
    Ok(())
}

fn resolve_sftp_bin() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        let sys = r"C:\Windows\System32\OpenSSH\sftp.exe";
        if Path::new(sys).exists() {
            return sys;
        }
        return "sftp.exe";
    }
    #[cfg(not(target_os = "windows"))]
    {
        "sftp"
    }
}

struct FtpClient {
    ctrl: TcpStream,
    buf: Vec<u8>,
}

impl FtpClient {
    fn connect(opts: &TransferConnectOpts) -> Result<Self, String> {
        let addr_str = format!("{}:{}", opts.host.trim(), opts.port);
        let addr = addr_str
            .to_socket_addrs()
            .map_err(|e| format!("DNS error: {e}"))?
            .next()
            .ok_or_else(|| "No address resolved".to_string())?;
        let ctrl = TcpStream::connect_timeout(&addr, Duration::from_secs(8))
            .map_err(|e| format!("FTP connect failed: {e}"))?;
        let _ = ctrl.set_read_timeout(Some(Duration::from_secs(10)));
        let _ = ctrl.set_write_timeout(Some(Duration::from_secs(10)));

        let mut client = Self {
            ctrl,
            buf: Vec::new(),
        };
        let (code, msg) = client.read_reply()?;
        if code >= 400 {
            return Err(format!("FTP greeting error {code}: {msg}"));
        }
        let user = if opts.user.trim().is_empty() { "anonymous" } else { opts.user.trim() };
        let (uc, um) = client.cmd(&format!("USER {user}"))?;
        if uc == 331 {
            let pass = if opts.password.is_empty() { "pyro@" } else { &opts.password };
            let (pc, pm) = client.cmd(&format!("PASS {pass}"))?;
            if pc >= 400 {
                return Err(format!("FTP login failed ({pc}): {pm}"));
            }
        } else if uc >= 400 {
            return Err(format!("FTP USER failed ({uc}): {um}"));
        }
        let _ = client.cmd("TYPE I");
        let _ = client.cmd("OPTS UTF8 ON");
        Ok(client)
    }

    fn read_line(&mut self) -> Result<String, String> {
        loop {
            if let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
                let line = String::from_utf8_lossy(&self.buf[..pos])
                    .trim_end_matches('\r')
                    .to_string();
                self.buf.drain(..=pos);
                return Ok(line);
            }
            let mut tmp = [0u8; 1024];
            let n = self.ctrl.read(&mut tmp).map_err(|e| format!("FTP read error: {e}"))?;
            if n == 0 {
                return Err("FTP control connection closed".into());
            }
            self.buf.extend_from_slice(&tmp[..n]);
        }
    }

    fn read_reply(&mut self) -> Result<(u16, String), String> {
        let first = self.read_line()?;
        if first.len() < 3 {
            return Err(format!("Invalid FTP reply: {first}"));
        }
        let code: u16 = first[..3].parse().unwrap_or(500);
        if first.as_bytes().get(3) == Some(&b'-') {
            let prefix = format!("{code:03} ");
            let mut full = first;
            loop {
                let line = self.read_line()?;
                full.push('\n');
                full.push_str(&line);
                if line.starts_with(&prefix) {
                    break;
                }
            }
            Ok((code, full))
        } else {
            Ok((code, first))
        }
    }

    fn cmd(&mut self, line: &str) -> Result<(u16, String), String> {
        self.ctrl
            .write_all(format!("{line}\r\n").as_bytes())
            .map_err(|e| format!("FTP write error: {e}"))?;
        self.read_reply()
    }

    fn simple_cmd(&mut self, line: &str) -> Result<String, String> {
        let (code, msg) = self.cmd(line)?;
        if code >= 400 {
            Err(format!("FTP error {code}: {msg}"))
        } else {
            Ok(msg)
        }
    }

    fn pwd(&mut self) -> Result<String, String> {
        let msg = self.simple_cmd("PWD")?;
        if let (Some(s), Some(e)) = (msg.find('"'), msg.rfind('"')) {
            if e > s {
                return Ok(msg[s + 1..e].to_string());
            }
        }
        Ok("/".into())
    }

    fn pasv(&mut self) -> Result<TcpStream, String> {
        let msg = self.simple_cmd("PASV")?;
        let s = msg.find('(').ok_or_else(|| format!("Invalid PASV: {msg}"))?;
        let e = msg[s..].find(')').ok_or_else(|| format!("Invalid PASV: {msg}"))? + s;
        let nums: Vec<u16> = msg[s + 1..e]
            .split(',')
            .filter_map(|p| p.trim().parse().ok())
            .collect();
        if nums.len() != 6 {
            return Err(format!("Invalid PASV tuple: {msg}"));
        }
        let ip = format!("{}.{}.{}.{}", nums[0], nums[1], nums[2], nums[3]);
        let port = (nums[4] << 8) | nums[5];
        let addr = format!("{ip}:{port}")
            .to_socket_addrs()
            .map_err(|e| format!("PASV addr error: {e}"))?
            .next()
            .ok_or_else(|| "PASV addr empty".to_string())?;
        TcpStream::connect_timeout(&addr, Duration::from_secs(8))
            .map_err(|e| format!("PASV connect failed: {e}"))
    }

    fn list_dir(&mut self, path: &str) -> Result<(String, Vec<RemoteEntry>), String> {
        if !path.trim().is_empty() {
            self.simple_cmd(&format!("CWD {}", path.trim()))?;
        }
        let cwd = self.pwd()?;
        let mut data = self.pasv()?;
        let (code, msg) = self.cmd("LIST")?;
        if code >= 400 {
            return Err(format!("FTP LIST failed {code}: {msg}"));
        }
        let mut raw = String::new();
        let _ = data.read_to_string(&mut raw);
        drop(data);
        let _ = self.read_reply();

        let mut entries = Vec::new();
        for line in raw.lines() {
            if let Some(entry) = parse_unix_ls_line(line.trim()) {
                if entry.name != "." && entry.name != ".." {
                    entries.push(entry);
                }
            }
        }
        sort_remote_entries(&mut entries);
        Ok((cwd, entries))
    }

    fn retr(&mut self, remote: &str, local: &Path, resume_from: Option<u64>) -> Result<u64, String> {
        use std::io::{Seek, SeekFrom};
        if let Some(parent) = local.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let offset = resume_from.unwrap_or(0);
        let mut data = self.pasv()?;
        if offset > 0 {
            let (code, msg) = self.cmd(&format!("REST {offset}"))?;
            if code != 350 {
                return Err(format!("FTP resume refused {code}: {msg}"));
            }
        }
        let (code, msg) = self.cmd(&format!("RETR {remote}"))?;
        if code >= 400 {
            return Err(format!("FTP RETR failed {code}: {msg}"));
        }
        let mut f = if offset > 0 {
            // Keep the first `offset` bytes of the partial copy, drop any stale
            // tail beyond it, then append the remainder the server sends.
            let f = std::fs::OpenOptions::new()
                .create(true)
                // Explicit: never truncate - the partial copy's first
                // `offset` bytes are the resume point.
                .truncate(false)
                .write(true)
                .open(local)
                .map_err(|e| format!("Local open for resume failed: {e}"))?;
            f.set_len(offset).map_err(|e| format!("Local trim failed: {e}"))?;
            f
        } else {
            std::fs::File::create(local).map_err(|e| format!("Local create failed: {e}"))?
        };
        if offset > 0 {
            f.seek(SeekFrom::Start(offset)).map_err(|e| format!("Local seek failed: {e}"))?;
        }
        let bytes = std::io::copy(&mut data, &mut f).map_err(|e| format!("Download copy failed: {e}"))?;
        drop(data);
        // The transfer only counts once the server confirms it on the control
        // channel. A server that dies before the 226 is a mid-transfer cut:
        // report the error so the partial copy can be resumed (m2-06).
        let (code, msg) = self.read_reply().map_err(|e| format!("Download cut: {e}"))?;
        if code >= 400 {
            return Err(format!("FTP download failed {code}: {msg}"));
        }
        Ok(bytes)
    }

    fn stor(&mut self, local: &Path, remote: &str, resume_from: Option<u64>) -> Result<u64, String> {
        use std::io::{Seek, SeekFrom};
        let offset = resume_from.unwrap_or(0);
        let mut f = std::fs::File::open(local).map_err(|e| format!("Local open failed: {e}"))?;
        if offset > 0 {
            f.seek(SeekFrom::Start(offset)).map_err(|e| format!("Local seek failed: {e}"))?;
        }
        let mut data = self.pasv()?;
        if offset > 0 {
            let (code, msg) = self.cmd(&format!("REST {offset}"))?;
            if code != 350 {
                return Err(format!("FTP resume refused {code}: {msg}"));
            }
        }
        let (code, msg) = self.cmd(&format!("STOR {remote}"))?;
        if code >= 400 {
            return Err(format!("FTP STOR failed {code}: {msg}"));
        }
        let bytes = std::io::copy(&mut f, &mut data).map_err(|e| format!("Upload cut: copy failed: {e}"))?;
        drop(data);
        // Same as retr: an upload is only done when the 226 arrives (m2-06).
        let (code, msg) = self.read_reply().map_err(|e| format!("Upload cut: {e}"))?;
        if code >= 400 {
            return Err(format!("FTP upload failed {code}: {msg}"));
        }
        Ok(bytes)
    }

    fn rename(&mut self, from: &str, to: &str) -> Result<(), String> {
        self.simple_cmd(&format!("RNFR {from}"))?;
        self.simple_cmd(&format!("RNTO {to}"))?;
        Ok(())
    }
}

pub fn parse_unix_ls_line(line: &str) -> Option<RemoteEntry> {
    if line.is_empty() || line.starts_with("total ") {
        return None;
    }
    let mut parts = line.split_whitespace();
    let perms = parts.next()?.to_string();
    let first = perms.as_bytes().first().copied()?;
    if !matches!(first, b'd' | b'-' | b'l') {
        if first.is_ascii_digit() && (perms.contains('-') || perms.contains('/')) {
            return parse_dos_dir_line(line);
        }
        return None;
    }
    let is_dir = first == b'd' || first == b'l';
    let _links = parts.next()?;
    let _owner = parts.next()?;
    let _group = parts.next()?;
    let size: u64 = parts.next()?.parse().unwrap_or(0);
    let mon = parts.next()?;
    let day = parts.next()?;
    let time_or_year = parts.next()?;
    let mtime = parse_ls_mtime(mon, day, time_or_year, current_year());
    let idx = (time_or_year.as_ptr() as usize - line.as_ptr() as usize) + time_or_year.len();
    let name_raw = line[idx..].trim_start();
    let name = name_raw
        .split(" -> ")
        .next()
        .unwrap_or(name_raw)
        .to_string();
    if name.is_empty() {
        return None;
    }
    Some(RemoteEntry {
        name,
        is_dir,
        size,
        perms,
        mtime,
    })
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Days since the unix epoch for a proleptic-Gregorian date (Howard Hinnant's
/// days_from_civil; deterministic and pure).
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn current_year() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| {
            let z = d.as_secs() as i64 / 86_400 + 719_468;
            let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
            let doe = z - era * 146_097;
            let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
            let y = yoe + era * 400;
            let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
            let mp = (5 * doy + 2) / 153;
            let m = if mp < 10 { mp + 3 } else { mp - 9 };
            if m <= 2 { y + 1 } else { y }
        })
        .unwrap_or(2026)
}

/// unix `ls -l` `Mon DD HH:MM` / `Mon DD YYYY` timestamp -> epoch seconds (UTC).
/// `now_year` keeps this pure/testable: recent timestamps in ls show time, not year.
pub fn parse_ls_mtime(mon: &str, day: &str, time_or_year: &str, now_year: i64) -> Option<u64> {
    let mi = MONTHS
        .iter()
        .position(|m| m.eq_ignore_ascii_case(mon))?;
    let d: i64 = day.parse().ok()?;
    if !(1..=31).contains(&d) {
        return None;
    }
    let (y, secs_of_day) = if time_or_year.len() == 4
        && time_or_year.bytes().all(|b| b.is_ascii_digit())
    {
        (time_or_year.parse::<i64>().ok()?, 0u64)
    } else if let Some((h, m)) = time_or_year.split_once(':') {
        let h: i64 = h.parse().ok()?;
        let m: i64 = m.parse().ok()?;
        if h > 23 || m > 59 {
            return None;
        }
        (now_year, (h * 3600 + m * 60) as u64)
    } else {
        return None;
    };
    let days = days_from_civil(y, mi as i64 + 1, d);
    if days < 0 {
        return None;
    }
    Some(days as u64 * 86_400 + secs_of_day)
}

/// IIS/DOS FTP listing `MM-DD-YY  HH:MMAM|PM` -> epoch seconds (UTC).
pub fn parse_dos_mtime(date: &str, time: &str) -> Option<u64> {
    let mut p = date.split('-');
    let m: i64 = p.next()?.parse().ok()?;
    let d: i64 = p.next()?.parse().ok()?;
    let yy: i64 = p.next()?.parse().ok()?;
    let y = if yy >= 70 { 1900 + yy } else { 2000 + yy };
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let upper = time.to_ascii_uppercase();
    let (hm, pm) = if let Some(rest) = upper.strip_suffix("PM") {
        (rest, true)
    } else if let Some(rest) = upper.strip_suffix("AM") {
        (rest, false)
    } else {
        (upper.as_str(), false)
    };
    let mut it = hm.split(':');
    let h: i64 = it.next()?.parse().ok()?;
    let mi: i64 = it.next().unwrap_or("0").parse().ok()?;
    let h24 = if pm && h < 12 {
        h + 12
    } else if !pm && h == 12 {
        0
    } else {
        h
    };
    if h24 > 23 || mi > 59 {
        return None;
    }
    let days = days_from_civil(y, m, d);
    if days < 0 {
        return None;
    }
    Some(days as u64 * 86_400 + (h24 * 3600 + mi * 60) as u64)
}

fn parse_dos_dir_line(line: &str) -> Option<RemoteEntry> {
    let mut parts = line.split_whitespace();
    let date = parts.next()?;
    let time = parts.next()?;
    let mtime = parse_dos_mtime(date, time);
    let size_or_dir = parts.next()?;
    let (is_dir, size, perms) = if size_or_dir.eq_ignore_ascii_case("<DIR>") {
        (true, 0, "drwxr-xr-x".to_string())
    } else if let Ok(sz) = size_or_dir.parse::<u64>() {
        (false, sz, "-rw-r--r--".to_string())
    } else {
        return None;
    };
    let idx = (size_or_dir.as_ptr() as usize - line.as_ptr() as usize) + size_or_dir.len();
    let name = line[idx..].trim_start().to_string();
    if name.is_empty() {
        return None;
    }
    Some(RemoteEntry {
        name,
        is_dir,
        size,
        perms,
        mtime,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn test_parse_ls_mtime_pure() {
        // Year form: 2024-12-02 00:00 UTC.
        assert_eq!(parse_ls_mtime("Dec", "2", "2024", 2026), Some(1_733_097_600));
        // Time form uses the supplied current year: 2026-12-02 06:00 UTC.
        assert_eq!(parse_ls_mtime("Dec", "2", "06:00", 2026), Some(1_796_191_200));
        // Case-insensitive month, zero-padded day.
        assert_eq!(parse_ls_mtime("dec", "02", "06:00", 2026), Some(1_796_191_200));
        // Epoch floor and rejects.
        assert_eq!(parse_ls_mtime("Jan", "1", "1970", 2026), Some(0));
        assert_eq!(parse_ls_mtime("Foo", "2", "2024", 2026), None);
        assert_eq!(parse_ls_mtime("Dec", "32", "2024", 2026), None);
        assert_eq!(parse_ls_mtime("Dec", "2", "25:61", 2026), None);
        assert_eq!(parse_ls_mtime("Dec", "2", "soon", 2026), None);
    }

    #[test]
    fn test_days_from_civil_known_dates() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 1, 1), 10_957);
        assert_eq!(days_from_civil(2024, 12, 2), 20_059);
        assert_eq!(days_from_civil(2026, 12, 2), 20_789);
    }

    #[test]
    fn test_parse_dos_mtime() {
        // 2026-12-02 09:30 UTC.
        assert_eq!(parse_dos_mtime("12-02-26", "09:30AM"), Some(1_796_203_800));
        // PM handling: +12h.
        assert_eq!(parse_dos_mtime("12-02-26", "09:30PM"), Some(1_796_247_000));
        // 12AM -> midnight; 2-digit 99 -> 1999.
        assert_eq!(parse_dos_mtime("12-31-99", "12:00AM"), Some(946_598_400));
        assert_eq!(parse_dos_mtime("13-01-26", "09:30AM"), None);
        assert_eq!(parse_dos_mtime("12-32-26", "09:30AM"), None);
    }

    #[test]
    fn test_unix_and_dos_line_mtime_plumbing() {
        let e = parse_unix_ls_line("-rw-r--r-- 1 u g 5 Jan 15 2020 f.txt").unwrap();
        assert_eq!(e.mtime, Some(1_579_046_400)); // 2020-01-15 00:00 UTC
        let d = parse_unix_ls_line("12-02-26  09:30AM       <DIR>          Windows Folder").unwrap();
        assert_eq!(d.mtime, Some(1_796_203_800));
        let t = parse_unix_ls_line("-rw-r--r-- 1 smlee users 12345 Dec  2 06:00 app.log").unwrap();
        assert!(t.mtime.is_some(), "time-form ls lines still yield a sortable mtime");
    }

    #[test]
    fn test_parse_unix_ls_line() {
        let dir = parse_unix_ls_line("drwxr-xr-x 2 smlee users 4096 Dec  2 06:00 my folder").unwrap();
        assert!(dir.is_dir);
        assert_eq!(dir.name, "my folder");
        assert_eq!(dir.size, 4096);

        let file = parse_unix_ls_line("-rw-r--r-- 1 smlee users 12345 Dec  2 06:00 app.log").unwrap();
        assert!(!file.is_dir);
        assert_eq!(file.name, "app.log");
        assert_eq!(file.size, 12345);

        let same_year_as_size = parse_unix_ls_line("-rw-r--r-- 1 2026 users 2026 Dec  2 2026 report 2026.txt").unwrap();
        assert!(!same_year_as_size.is_dir);
        assert_eq!(same_year_as_size.name, "report 2026.txt");
        assert_eq!(same_year_as_size.size, 2026);

        let dos_dir = parse_unix_ls_line("12-02-26  09:30AM       <DIR>          Windows Folder").unwrap();
        assert!(dos_dir.is_dir);
        assert_eq!(dos_dir.name, "Windows Folder");

        let dos_file = parse_unix_ls_line("12-02-26  09:30AM                 1234 hello world.txt").unwrap();
        assert!(!dos_file.is_dir);
        assert_eq!(dos_file.size, 1234);
        assert_eq!(dos_file.name, "hello world.txt");
    }

    #[test]
    fn test_format_chmod_commands() {
        assert_eq!(format_chmod_sftp(0o644, "/srv/a b.txt"), "chmod 644 \"/srv/a b.txt\"");
        assert_eq!(format_chmod_sftp(0o755, "/a\"b"), "chmod 755 \"/a\\\"b\"");
        assert_eq!(format_chmod_ftp(0o644, "file.txt"), "SITE CHMOD 644 file.txt");
        assert_eq!(format_chmod_ftp(0o64, "x"), "SITE CHMOD 064 x");
    }

    #[test]
    fn test_check_sftp_output_err() {
        assert!(check_sftp_output_err("sftp> mkdir \"test\"\nsftp>").is_ok());
        let err = check_sftp_output_err("sftp> mkdir \"/root/x\"\nCouldn't create directory: Permission denied\nsftp>").unwrap_err();
        assert!(err.contains("Permission denied"));
        let err2 = check_sftp_output_err("sftp> cd \"/missing\"\nCouldn't stat remote file: No such file or directory\nsftp>").unwrap_err();
        assert!(err2.contains("No such file"));
    }

    #[test]
    fn test_strip_ansi_sequences() {
        let raw = "\x1b[32msftp>\x1b[0m \x1b]0;title\x07ok\r\n";
        assert_eq!(strip_ansi(raw), "sftp> ok\n");
        assert_eq!(strip_ansi("plain utf8 한글 ok\n"), "plain utf8 한글 ok\n");
    }

    #[test]
    fn test_ftp_client_pasv_list_and_transfer() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            use std::io::{BufRead, BufReader};
            let (mut s, _) = listener.accept().unwrap();
            let _ = s.write_all(b"220 Mock FTP Ready\r\n");
            let mut reader = BufReader::new(s.try_clone().unwrap());
            let data_listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let dp = data_listener.local_addr().unwrap().port();
            let mut line = String::new();
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                let u = line.trim();
                if u.starts_with("USER") {
                    let _ = s.write_all(b"331 Password required\r\n");
                } else if u.starts_with("PASS") {
                    let _ = s.write_all(b"230 Logged in\r\n");
                } else if u == "TYPE I" {
                    let _ = s.write_all(b"200 Type set to I\r\n");
                } else if u.starts_with("OPTS ") {
                    let _ = s.write_all(b"200 UTF8 OK\r\n");
                } else if u == "PWD" {
                    let _ = s.write_all(b"257 \"/home/smlee\" is current dir\r\n");
                } else if u == "PASV" {
                    let p1 = dp >> 8;
                    let p2 = dp & 0xFF;
                    let _ = s.write_all(format!("227 Entering Passive Mode (127,0,0,1,{p1},{p2})\r\n").as_bytes());
                } else if u == "LIST" {
                    let _ = s.write_all(b"150 Opening data connection\r\n");
                    let (mut ds, _) = data_listener.accept().unwrap();
                    let _ = ds.write_all(b"drwxr-xr-x 2 smlee users 4096 Dec  2 06:00 docs\r\n-rw-r--r-- 1 smlee users 5 Dec  2 06:00 hello.txt\r\n");
                    drop(ds);
                    let _ = s.write_all(b"226 Transfer complete\r\n");
                } else if u == "QUIT" {
                    let _ = s.write_all(b"221 Bye\r\n");
                    return;
                }
            }
        });

        let mut mgr = TransferManager::new();
        let id = mgr
            .connect(TransferConnectOpts {
                protocol: TransferProtocol::Ftp,
                host: "127.0.0.1".into(),
                port,
                user: "smlee".into(),
                password: "pw".into(),
                identity_file: None,
            })
            .unwrap();
        mgr.list_dir(id, "".into()).unwrap();

        let start = std::time::Instant::now();
        let mut saw_list = false;
        while start.elapsed() < std::time::Duration::from_secs(15) {
            for ev in mgr.drain_events() {
                if let TransferEvent::DirListed { path, entries, .. } = ev {
                    assert_eq!(path, "/home/smlee");
                    assert_eq!(entries.len(), 2);
                    assert_eq!(entries[0].name, "docs");
                    assert!(entries[0].is_dir);
                    assert_eq!(entries[1].name, "hello.txt");
                    saw_list = true;
                }
            }
            if saw_list {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(saw_list);
        mgr.close(id);
        let _ = server.join();
    }

    #[test]
    fn test_ftp_full_e2e_mkdir_rename_transfer_remove() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            use std::io::{BufRead, BufReader};
            let (mut s, _) = listener.accept().unwrap();
            let _ = s.write_all(b"220 Mock FTP E2E\r\n");
            let mut reader = BufReader::new(s.try_clone().unwrap());
            let data_listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let dp = data_listener.local_addr().unwrap().port();
            let mut stored = Vec::<u8>::new();
            let mut line = String::new();
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                let u = line.trim();
                if u.starts_with("USER") {
                    let _ = s.write_all(b"331 OK\r\n");
                } else if u.starts_with("PASS") {
                    let _ = s.write_all(b"230 Logged in\r\n");
                } else if u == "TYPE I" {
                    let _ = s.write_all(b"200 I\r\n");
                } else if u.starts_with("OPTS ") {
                    let _ = s.write_all(b"200 UTF8 OK\r\n");
                } else if u == "PWD" {
                    let _ = s.write_all(b"257 \"/\" cwd\r\n");
                } else if u == "PASV" {
                    let p1 = dp >> 8;
                    let p2 = dp & 0xFF;
                    let _ = s.write_all(format!("227 (127,0,0,1,{p1},{p2})\r\n").as_bytes());
                } else if u.starts_with("MKD ") || u.starts_with("RNFR ") || u.starts_with("RNTO ") || u.starts_with("DELE ") || u.starts_with("RMD ") {
                    let _ = s.write_all(b"250 OK\r\n");
                } else if u.starts_with("STOR ") {
                    let _ = s.write_all(b"150 Ready\r\n");
                    let (mut ds, _) = data_listener.accept().unwrap();
                    stored.clear();
                    let _ = ds.read_to_end(&mut stored);
                    let _ = s.write_all(b"226 Stored\r\n");
                } else if u.starts_with("RETR ") {
                    let _ = s.write_all(b"150 Sending\r\n");
                    let (mut ds, _) = data_listener.accept().unwrap();
                    let _ = ds.write_all(&stored);
                    drop(ds);
                    let _ = s.write_all(b"226 Sent\r\n");
                } else if u == "QUIT" {
                    let _ = s.write_all(b"221 Bye\r\n");
                    return;
                }
            }
        });

        let tmp = std::env::temp_dir().join(format!("pyro_ftp_e2e_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        let src_file = tmp.join("up.txt");
        let dst_file = tmp.join("down.txt");
        std::fs::write(&src_file, b"PYRO_FTP_E2E_PAYLOAD").unwrap();

        let mut mgr = TransferManager::new();
        let id = mgr
            .connect(TransferConnectOpts {
                protocol: TransferProtocol::Ftp,
                host: "127.0.0.1".into(),
                port,
                user: "smlee".into(),
                password: "pw".into(),
                identity_file: None,
            })
            .unwrap();
        mgr.mkdir(id, "/sub".to_string()).unwrap();
        mgr.rename(id, "/sub".to_string(), "/sub2".to_string()).unwrap();
        mgr.put(id, src_file.to_string_lossy().into_owned(), "/sub2/up.txt".into(), None).unwrap();
        mgr.get(id, "/sub2/up.txt".into(), dst_file.to_string_lossy().into_owned(), None).unwrap();
        mgr.remove(id, "/sub2/up.txt".into(), false).unwrap();
        mgr.remove(id, "/sub2".into(), true).unwrap();

        let start = Instant::now();
        let mut op_oks = 0usize;
        let mut xfer_done = 0usize;
        while start.elapsed() < Duration::from_secs(15) {
            for ev in mgr.drain_events() {
                match ev {
                    TransferEvent::OpOk { .. } => op_oks += 1,
                    TransferEvent::TransferDone { .. } => xfer_done += 1,
                    TransferEvent::Error { op, message, .. } => panic!("unexpected error {op}: {message}"),
                    _ => {}
                }
            }
            if op_oks >= 4 && xfer_done >= 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(op_oks, 4);
        assert_eq!(xfer_done, 2);
        assert_eq!(std::fs::read(&dst_file).unwrap(), b"PYRO_FTP_E2E_PAYLOAD");

        mgr.close(id);
        let _ = std::fs::remove_dir_all(&tmp);
        let _ = server.join();
    }

    #[test]
    fn test_ftp_resume_offset_e2e() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || -> Vec<u8> {
            use std::io::BufRead;
            let (mut s, _) = listener.accept().unwrap();
            let _ = s.write_all(b"220 Mock FTP Resume\r\n");
            let mut reader = std::io::BufReader::new(s.try_clone().unwrap());
            let data_listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let dp = data_listener.local_addr().unwrap().port();
            let mut remote_file: Vec<u8> = b"AAAABBBBCCCC".to_vec();
            let mut rest: usize = 0;
            let mut line = String::new();
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                let u = line.trim().to_string();
                if u.starts_with("USER") {
                    let _ = s.write_all(b"331 OK\r\n");
                } else if u.starts_with("PASS") {
                    let _ = s.write_all(b"230 OK\r\n");
                } else if u == "TYPE I" {
                    let _ = s.write_all(b"200 I\r\n");
                } else if u.starts_with("OPTS ") {
                    let _ = s.write_all(b"200 UTF8 OK\r\n");
                } else if u == "PWD" {
                    let _ = s.write_all(b"257 \"/\" cwd\r\n");
                } else if u == "PASV" {
                    let p1 = dp >> 8;
                    let p2 = dp & 0xFF;
                    let _ = s.write_all(format!("227 (127,0,0,1,{p1},{p2})\r\n").as_bytes());
                } else if let Some(n) = u.strip_prefix("REST ") {
                    rest = n.trim().parse().unwrap_or(0);
                    let _ = s.write_all(b"350 Restarting\r\n");
                } else if u.starts_with("STOR ") {
                    let _ = s.write_all(b"150 Ready\r\n");
                    let (mut ds, _) = data_listener.accept().unwrap();
                    let mut chunk = Vec::new();
                    let _ = ds.read_to_end(&mut chunk);
                    if remote_file.len() < rest {
                        remote_file.resize(rest, 0);
                    }
                    for (i, b) in chunk.into_iter().enumerate() {
                        let idx = rest + i;
                        if idx < remote_file.len() {
                            remote_file[idx] = b;
                        } else {
                            remote_file.push(b);
                        }
                    }
                    rest = 0;
                    let _ = s.write_all(b"226 Stored\r\n");
                } else if u.starts_with("RETR ") {
                    let _ = s.write_all(b"150 Sending\r\n");
                    let (mut ds, _) = data_listener.accept().unwrap();
                    if rest < remote_file.len() {
                        let _ = ds.write_all(&remote_file[rest..]);
                    }
                    drop(ds);
                    rest = 0;
                    let _ = s.write_all(b"226 Sent\r\n");
                } else if u == "QUIT" {
                    let _ = s.write_all(b"221 Bye\r\n");
                    break;
                }
            }
            remote_file
        });

        let tmp = std::env::temp_dir().join(format!("pyro_ftp_resume_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        let dl = tmp.join("dl.bin");
        let ul = tmp.join("ul.bin");
        // Stale local partial with a tail beyond the resume point, and a full source to upload.
        std::fs::write(&dl, b"ZZZZZZ").unwrap();
        std::fs::write(&ul, b"1234567890").unwrap();

        let mut mgr = TransferManager::new();
        let id = mgr
            .connect(TransferConnectOpts {
                protocol: TransferProtocol::Ftp,
                host: "127.0.0.1".into(),
                port,
                user: "u".into(),
                password: "p".into(),
                identity_file: None,
            })
            .unwrap();
        mgr.get(id, "/big.bin".into(), dl.to_string_lossy().into_owned(), Some(4)).unwrap();
        mgr.put(id, ul.to_string_lossy().into_owned(), "/up.bin".into(), Some(6)).unwrap();

        let start = Instant::now();
        let mut done = 0usize;
        while start.elapsed() < Duration::from_secs(15) {
            for ev in mgr.drain_events() {
                match ev {
                    TransferEvent::TransferDone { .. } => done += 1,
                    TransferEvent::Error { op, message, .. } => panic!("unexpected error {op}: {message}"),
                    _ => {}
                }
            }
            if done >= 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(done, 2, "both resumed transfers should complete");
        // Download: first 4 local bytes kept, stale tail dropped, remainder appended.
        assert_eq!(std::fs::read(&dl).unwrap(), b"ZZZZBBBBCCCC");
        mgr.close(id);
        // Upload: only bytes from offset 6 were streamed; server patched them in place.
        assert_eq!(server.join().unwrap(), b"AAAABB7890CC");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_sort_remote_entries_dirs_first_case_insensitive() {
        let mut empty: Vec<RemoteEntry> = Vec::new();
        sort_remote_entries(&mut empty);
        assert!(empty.is_empty());

        let mk = |name: &str, is_dir: bool| RemoteEntry {
            name: name.to_string(),
            is_dir,
            size: 0,
            perms: String::new(),
            mtime: None,
        };
        let mut entries = vec![
            mk("zeta.rs", false),
            mk("Src", true),
            mk("Alpha.txt", false),
            mk("docs", true),
        ];
        sort_remote_entries(&mut entries);
        let names: Vec<(&str, bool)> = entries.iter().map(|e| (e.name.as_str(), e.is_dir)).collect();
        assert_eq!(
            names,
            vec![("docs", true), ("Src", true), ("Alpha.txt", false), ("zeta.rs", false)]
        );
    }

    // ------------------------------------------------------------------
    // h-04: SSH/SFTP error paths — auth fail, host unreachable, drop
    // mid-transfer. Every failure must surface as ONE clear message with
    // the server's own reason, must not panic, and must return (never
    // hang) well inside the client's own socket timeouts. All mocks are
    // in-process 127.0.0.1 listeners; no network, deterministic.
    // ------------------------------------------------------------------

    fn h04_tmp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("pyro_h04_{}_{}", std::process::id(), name));
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    fn h04_ftp_opts(port: u16) -> TransferConnectOpts {
        TransferConnectOpts {
            protocol: TransferProtocol::Ftp,
            host: "127.0.0.1".into(),
            port,
            user: "smlee".into(),
            password: "pw".into(),
            identity_file: None,
        }
    }

    /// h-04: auth rejection answers with the server's own reason and code,
    /// FtpClient::connect must not hang on it and reports it verbatim.
    #[test]
    fn test_h04_ftp_auth_denied_clear_error() {
        let mock = mock::MockFtp::spawn(&[]);
        mock.edit(|s| s.deny_login = Some((530, "Login incorrect".into())));
        let start = std::time::Instant::now();
        let err = match FtpClient::connect(&h04_ftp_opts(mock.port)) {
            Ok(_) => panic!("auth-denied connect must fail"),
            Err(e) => e,
        };
        assert!(err.contains("FTP login failed (530)"), "got: {err}");
        assert!(err.contains("Login incorrect"), "server reason lost: {err}");
        // connect() returns as soon as PASS is answered — no retry loop,
        // no socket-timeout wait: prove it stayed far below the 10s read timeout.
        assert!(start.elapsed() < std::time::Duration::from_secs(5), "auth deny hung");
    }

    /// h-04: nothing listening -> one connect error naming the cause,
    /// returned in the connection-refused moment, not after a hang.
    #[test]
    fn test_h04_ftp_host_unreachable_clear_and_fast() {
        // Bind then drop to grab a port that is certainly closed.
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        drop(l);
        let start = std::time::Instant::now();
        let err = match FtpClient::connect(&h04_ftp_opts(port)) {
            Ok(_) => panic!("closed port must refuse"),
            Err(e) => e,
        };
        assert!(err.starts_with("FTP connect failed:"), "got: {err}");
        assert!(start.elapsed() < std::time::Duration::from_secs(6), "unreachable hung: {:?}", start.elapsed());
    }

    /// h-04: server refuses at the greeting (421 before any auth) — the
    /// code + reason must reach the caller instead of a prompt timeout.
    #[test]
    fn test_h04_ftp_greeting_error_clear() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let _ = s.write_all(b"421 Service not available, closing store.\r\n");
            // keep the socket alive until the client read it, then drop
            std::thread::sleep(std::time::Duration::from_millis(200));
        });
        let err = match FtpClient::connect(&h04_ftp_opts(port)) {
            Ok(_) => panic!("421 greeting must fail connect"),
            Err(e) => e,
        };
        assert!(err.contains("FTP greeting error 421"), "got: {err}");
        assert!(err.contains("Service not available"), "server reason lost: {err}");
        let _ = server.join();
    }

    /// h-04: control + data die mid-RETR (no 226) -> "Download cut" error,
    /// and the partial local copy survives so sftp-08 resume can pick it up.
    #[test]
    fn test_h04_ftp_retr_cut_reports_download_cut_keeps_partial() {
        let full = b"0123456789AB";
        let mock = mock::MockFtp::spawn(&[("/srv/big.bin", &full[..])]);
        mock.edit(|s| s.cut_retr_after = Some(4));
        let tmp = h04_tmp("retr_cut");
        let dst = tmp.join("big.bin");
        let mut client = FtpClient::connect(&h04_ftp_opts(mock.port)).unwrap();
        let err = client.retr("/srv/big.bin", &dst, None).unwrap_err();
        assert!(err.starts_with("Download cut"), "got: {err}");
        let partial = std::fs::read(&dst).unwrap();
        assert_eq!(partial, b"0123", "partial copy must survive for resume");
        drop(client);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// h-04: control + data die mid-STOR (no 226) -> "Upload cut" error.
    /// Depending on write-buffer timing the copy itself or the missing 226
    /// reports it; both must carry the "Upload cut" prefix, never a panic.
    #[test]
    fn test_h04_ftp_stor_cut_reports_upload_cut() {
        let mock = mock::MockFtp::spawn(&[]);
        mock.edit(|s| s.cut_stor_after = Some(3));
        let tmp = h04_tmp("stor_cut");
        let src = tmp.join("up.bin");
        std::fs::write(&src, b"ABCDEFGH").unwrap();
        let mut client = FtpClient::connect(&h04_ftp_opts(mock.port)).unwrap();
        let err = client.stor(&src, "/srv/up.bin", None).unwrap_err();
        assert!(err.starts_with("Upload cut"), "got: {err}");
        // The mock stored its partial slice before dying — proof the cut
        // is reported, not that nothing was sent.
        assert_eq!(mock.file("/srv/up.bin").as_deref(), Some(&b"ABC"[..]));
        drop(client);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// h-04: worker-thread failures (auth denied, unreachable host) must
    /// land as Error{op:"connect"} + Closed events (the plugin's status
    /// message), prune the session, and never leave send_cmd able to panic
    /// or hang on a dead session.
    #[test]
    fn test_h04_manager_connect_errors_emit_status_and_prune_session() {
        let denied = mock::MockFtp::spawn(&[]);
        denied.edit(|s| s.deny_login = Some((530, "Login incorrect".into())));
        let dead = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };

        let mut mgr = TransferManager::new();
        let a = mgr.connect(h04_ftp_opts(denied.port)).unwrap();
        let b = mgr.connect(h04_ftp_opts(dead)).unwrap();

        let start = std::time::Instant::now();
        let mut err_a = None;
        let mut err_b = None;
        let mut closed = 0usize;
        while start.elapsed() < std::time::Duration::from_secs(15) {
            for ev in mgr.drain_events() {
                match ev {
                    TransferEvent::Error { id, op, message } => {
                        assert_eq!(op, "connect");
                        if id == a {
                            assert!(message.contains("FTP login failed (530)"), "a: {message}");
                            err_a = Some(message);
                        } else {
                            assert!(message.contains("FTP connect failed"), "b: {message}");
                            err_b = Some(message);
                        }
                    }
                    TransferEvent::Closed { id } => {
                        assert!(id == a || id == b);
                        closed += 1;
                    }
                    other => panic!("unexpected event on a failed connect: {other:?}"),
                }
            }
            if err_a.is_some() && err_b.is_some() && closed == 2 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(err_a.is_some() && err_b.is_some(), "no status events after 15s");
        assert_eq!(closed, 2, "sessions must close after a failed connect");
        // Closed prunes the session map; late commands fail with a message.
        assert!(mgr.list().is_empty(), "dead sessions lingered: {:?}", mgr.list());
        let late = mgr.list_dir(a, "/".into()).unwrap_err();
        assert!(late.contains("Unknown transfer session"), "late cmd: {late}");
    }

    /// h-04: the SFTP-via-pty path has no protocol to mock — the ssh/sftp
    /// binary IS the transport. With SshConnectOpts::program as the test
    /// escape hatch, a fake sftp that prints OpenSSH's own auth rejection
    /// and exits must surface that text as the connect error (and return
    /// on the Closed event, not on the 12s prompt timeout).
    #[test]
    fn test_h04_sftp_pty_auth_failure_output_surfaces_no_hang() {
        let mut mgr = SshManager::new();
        #[cfg(windows)]
        let opts = SshConnectOpts {
            program: Some("cmd.exe".into()),
            extra_args: vec!["/C".into(), "echo Permission denied - Authentication failed".into()],
            cols: 80,
            rows: 24,
            ..Default::default()
        };
        #[cfg(not(windows))]
        let opts = SshConnectOpts {
            program: Some("sh".into()),
            extra_args: vec![
                "-c".into(),
                "echo 'Permission denied, please try again.'; echo 'Authentication failed.'; exit 255".into(),
            ],
            cols: 80,
            rows: 24,
            ..Default::default()
        };
        let id = mgr.connect(opts).expect("pty spawn");
        let mut client = SftpPtyClient { mgr, id };
        let start = std::time::Instant::now();
        // Empty password: what wait_for_prompt returns can only be the
        // process output on Closed or the timeout string.
        let err = client.wait_for_prompt("", std::time::Duration::from_secs(10)).unwrap_err();
        assert!(err.contains("Permission denied"), "auth text lost: {err}");
        assert!(err.contains("Authentication failed"), "auth reason lost: {err}");
        assert!(
            start.elapsed() < std::time::Duration::from_secs(9),
            "wait_for_prompt rode the timeout: {:?}",
            start.elapsed()
        );
    }
}

/// Stateful, scriptable in-process FTP mock (127.0.0.1 only, no real network)
/// shared by the m2-06 end-to-end tests: mid-transfer cuts, forced control
/// drops, REST-aware STOR/RETR against an in-memory filesystem.
#[cfg(test)]
pub mod mock {
    use std::collections::BTreeMap;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    pub struct MockState {
        /// Remote filesystem: absolute path -> bytes.
        pub files: BTreeMap<String, Vec<u8>>,
        pub dirs: Vec<String>,
        /// Pending REST offset consumed by the next RETR/STOR.
        pub rest: u64,
        /// Next RETR sends this many bytes, then dies (control + data).
        pub cut_retr_after: Option<usize>,
        /// Next STOR stores this many bytes, then dies (control + data).
        pub cut_stor_after: Option<usize>,
        /// Answer this many more commands, then drop the control connection
        /// without replying (-1 = never).
        pub kill_after_commands: i64,
        /// h-04: answer PASS with this code + message instead of 230
        /// (auth-denied error path), keeping the control channel open.
        pub deny_login: Option<(u16, String)>,
        pub requests: Vec<String>,
        pub connections: usize,
    }

    pub struct MockFtp {
        pub port: u16,
        state: Arc<Mutex<MockState>>,
    }

    impl MockFtp {
        pub fn spawn(files: &[(&str, &[u8])]) -> MockFtp {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let state = Arc::new(Mutex::new(MockState {
                files: files.iter().map(|(p, b)| (p.to_string(), b.to_vec())).collect(),
                kill_after_commands: -1,
                ..Default::default()
            }));
            let srv = state.clone();
            std::thread::spawn(move || loop {
                let (ctrl, _) = match listener.accept() {
                    Ok(v) => v,
                    Err(_) => return,
                };
                let st = srv.clone();
                std::thread::spawn(move || {
                    let _ = control_thread(ctrl, st);
                });
            });
            MockFtp { port, state }
        }

        pub fn edit(&self, f: impl FnOnce(&mut MockState)) {
            f(&mut self.state.lock().unwrap());
        }

        pub fn requests(&self) -> Vec<String> {
            self.state.lock().unwrap().requests.clone()
        }

        pub fn file(&self, path: &str) -> Option<Vec<u8>> {
            self.state.lock().unwrap().files.get(path).cloned()
        }
    }

    fn splice(files: &mut BTreeMap<String, Vec<u8>>, path: &str, off: usize, chunk: &[u8]) {
        let f = files.entry(path.to_string()).or_default();
        if f.len() < off {
            f.resize(off, 0);
        }
        for (i, b) in chunk.iter().enumerate() {
            let idx = off + i;
            if idx < f.len() {
                f[idx] = *b;
            } else {
                f.push(*b);
            }
        }
    }

    fn control_thread(mut ctrl: std::net::TcpStream, state: Arc<Mutex<MockState>>) -> std::io::Result<()> {
        let _ = ctrl.set_read_timeout(Some(std::time::Duration::from_secs(60)));
        state.lock().unwrap().connections += 1;
        let _ = ctrl.write_all(b"220 Mock FTP Loop\r\n");
        let data_listener = TcpListener::bind("127.0.0.1:0")?;
        let dp = data_listener.local_addr()?.port();
        let mut reader = BufReader::new(ctrl.try_clone()?);
        let mut line = String::new();
        let mut rnfr: Option<String> = None;
        loop {
            line.clear();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                return Ok(());
            }
            let cmd = line.trim().to_string();
            {
                let mut g = state.lock().unwrap();
                g.requests.push(cmd.clone());
                if g.kill_after_commands >= 0 {
                    g.kill_after_commands -= 1;
                    if g.kill_after_commands < 0 {
                        return Ok(()); // forced drop: no reply, connection gone
                    }
                }
            }
            let head: String = cmd.chars().take(4).collect::<String>().to_ascii_uppercase();
            let arg = cmd[cmd.len().min(4)..].trim().to_string();
            let mut out: Vec<u8> = Vec::new();
            match head.as_str() {
                "USER" => out.extend_from_slice(b"331 OK\r\n"),
                "PASS" => {
                    let deny = state.lock().unwrap().deny_login.clone();
                    match deny {
                        Some((code, msg)) => {
                            out.extend_from_slice(format!("{code} {msg}\r\n").as_bytes());
                        }
                        None => out.extend_from_slice(b"230 Logged in\r\n"),
                    }
                }
                "TYPE" | "OPTS" | "NOOP" | "CWD" => out.extend_from_slice(b"200 OK\r\n"),
                "PWD" => out.extend_from_slice(b"257 \"/\" cwd\r\n"),
                "QUIT" => {
                    out.extend_from_slice(b"221 Bye\r\n");
                    let _ = ctrl.write_all(&out);
                    return Ok(());
                }
                "MKD" => {
                    state.lock().unwrap().dirs.push(arg.clone());
                    out.extend_from_slice(b"250 MKD ok\r\n");
                }
                "RMD" => {
                    state.lock().unwrap().dirs.retain(|d| d != &arg);
                    out.extend_from_slice(b"250 RMD ok\r\n");
                }
                "DELE" => {
                    state.lock().unwrap().files.remove(&arg);
                    out.extend_from_slice(b"250 DELE ok\r\n");
                }
                "RNFR" => {
                    rnfr = Some(arg.clone());
                    out.extend_from_slice(b"350 RNFR ok\r\n");
                }
                "RNTO" => {
                    if let Some(from) = rnfr.take() {
                        let mut g = state.lock().unwrap();
                        if let Some(b) = g.files.remove(&from) {
                            g.files.insert(arg.clone(), b);
                        }
                    }
                    out.extend_from_slice(b"250 RNTO ok\r\n");
                }
                "PASV" => {
                    let (p1, p2) = (dp >> 8, dp & 0xFF);
                    out.extend_from_slice(format!("227 (127,0,0,1,{p1},{p2})\r\n").as_bytes());
                }
                "REST" => {
                    state.lock().unwrap().rest = arg.parse().unwrap_or(0);
                    out.extend_from_slice(b"350 Restarting\r\n");
                }
                "LIST" => {
                    out.extend_from_slice(b"150 Opening data\r\n");
                    let _ = ctrl.write_all(&out);
                    let (mut ds, _) = data_listener.accept()?;
                    let g = state.lock().unwrap();
                    let mut body = String::new();
                    for d in &g.dirs {
                        if let Some(name) = d.rsplit('/').next() {
                            if !name.is_empty() {
                                body.push_str(&format!("drwxr-xr-x 2 m m 4096 Dec  2 06:00 {name}\n"));
                            }
                        }
                    }
                    for (p, b) in g.files.iter() {
                        if let Some(name) = p.rsplit('/').next() {
                            body.push_str(&format!("-rw-r--r-- 1 m m {} Dec  2 06:00 {name}\n", b.len()));
                        }
                    }
                    drop(g);
                    let _ = ds.write_all(body.as_bytes());
                    drop(ds);
                    let _ = ctrl.write_all(b"226 List done\r\n");
                    continue;
                }
                "RETR" => {
                    let bytes = match state.lock().unwrap().files.get(&arg) {
                        Some(b) => b.clone(),
                        None => {
                            out.extend_from_slice(b"550 No such file\r\n");
                            let _ = ctrl.write_all(&out);
                            continue;
                        }
                    };
                    out.extend_from_slice(b"150 Sending\r\n");
                    let _ = ctrl.write_all(&out);
                    let (mut ds, _) = data_listener.accept()?;
                    let mut g = state.lock().unwrap();
                    if let Some(cut) = g.cut_retr_after.take() {
                        let _ = ds.write_all(&bytes[..cut.min(bytes.len())]);
                        drop(ds);
                        return Ok(()); // die mid-transfer: no 226, control gone
                    }
                    let off = (g.rest as usize).min(bytes.len());
                    g.rest = 0;
                    drop(g);
                    let _ = ds.write_all(&bytes[off..]);
                    drop(ds);
                    let _ = ctrl.write_all(b"226 Sent\r\n");
                    continue;
                }
                "STOR" => {
                    out.extend_from_slice(b"150 Ready\r\n");
                    let _ = ctrl.write_all(&out);
                    let (mut ds, _) = data_listener.accept()?;
                    let cut = state.lock().unwrap().cut_stor_after.take();
                    let mut got: Vec<u8> = Vec::new();
                    let mut buf = [0u8; 4096];
                    loop {
                        if let Some(w) = cut {
                            if got.len() >= w {
                                break;
                            }
                        }
                        match ds.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(k) => {
                                let keep = match cut {
                                    Some(w) => w.saturating_sub(got.len()).min(k),
                                    None => k,
                                };
                                got.extend_from_slice(&buf[..keep]);
                            }
                        }
                    }
                    drop(ds);
                    let mut g = state.lock().unwrap();
                    let off = g.rest as usize;
                    g.rest = 0;
                    splice(&mut g.files, &arg, off, &got);
                    drop(g);
                    if cut.is_some() {
                        return Ok(()); // die mid-transfer after storing the partial
                    }
                    let _ = ctrl.write_all(b"226 Stored\r\n");
                    continue;
                }
                _ => out.extend_from_slice(b"500 Unknown\r\n"),
            }
            let _ = ctrl.write_all(&out);
        }
    }
}
