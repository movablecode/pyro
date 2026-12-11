// ssh-09a: local port forwarding (-L) - pure forward-spec model.
// ssh-09b: remote port forwarding (-R) shares the grammar; ForwardTable
// rows carry their flag so one table per session tracks both kinds.
//
// Pyro drives porting through the system OpenSSH client, so a forward is
// baked into the spawned `ssh -L [bind:]port:host:port` at connect time.
// This module owns the grammar (parse/validate/serialize) and the per-session
// forward table with start/stop; the runtime side (SshManager) only feeds it
// to build_ssh_command and answers queries. No sockets, no network, no
// processes in here: everything is unit-testable.
//
// Stop semantics (documented in docs/manual/ssh/terminal.md): the listener
// belongs to the running ssh process. `stop` on a live session marks the
// forward inactive so the NEXT connect of the same session omits it; it does
// not kill the current process' listener. `start` re-arms a stopped forward.

use std::fmt;

/// One `-L [bind_address:]port:host:hostport` specification, parsed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalForward {
    /// Bind address of the local listener; `None` = ssh default (localhost).
    pub bind: Option<String>,
    /// Local port to listen on (1-65535).
    pub listen_port: u16,
    /// Where successful connections are relayed to.
    pub target_host: String,
    pub target_port: u16,
}

fn parse_port(s: &str, what: &str) -> Result<u16, String> {
    if s.is_empty() {
        return Err(format!("{what} is empty"));
    }
    let p: u16 = s
        .parse()
        .map_err(|_| format!("{what} {s:?} is not a number or out of range"))?;
    if p == 0 {
        return Err(format!("{what} must be 1-65535"));
    }
    Ok(p)
}

fn check_host(s: &str, what: &str) -> Result<String, String> {
    let h = s.trim();
    if h.is_empty() {
        return Err(format!("{what} is empty"));
    }
    if h.chars().any(|c| c.is_whitespace()) {
        return Err(format!("{what} {h:?} contains whitespace"));
    }
    if h.len() > 253 {
        return Err(format!("{what} is too long"));
    }
    Ok(h.to_string())
}

/// Canonical `[bind:]port:host:port` argument text (shared by -L and -R).
fn spec_text(bind: &Option<String>, listen_port: u16, target_host: &str, target_port: u16) -> String {
    let listen = match bind {
        Some(b) if b.contains(':') => format!("[{b}]:{listen_port}"),
        Some(b) => format!("{b}:{listen_port}"),
        None => listen_port.to_string(),
    };
    format!("{listen}:{target_host}:{target_port}")
}

impl LocalForward {
    /// Parse one OpenSSH `-L` spec. Accepted shapes:
    /// `8080:db.example.com:3306`, `localhost:8080:db:3306`,
    /// `[::1]:8080:db:3306` (bracketed IPv6 bind; re-bracketed on serialize).
    pub fn parse(spec: &str) -> Result<Self, String> {
        let s = spec.trim();
        if s.is_empty() {
            return Err("forward spec is empty".to_string());
        }
        // Optional bracketed IPv6 bind first, then the plain split.
        let (bind, rest) = if let Some(rest) = s.strip_prefix('[') {
            let close = rest.find(']').ok_or("unterminated [ in forward spec")?;
            let bind = check_host(&rest[..close], "bind address")?;
            if !bind.contains(':') {
                return Err(format!(
                    "bind address {bind:?} in brackets is not an IPv6 literal (no colon)"
                ));
            }
            let rest = rest[close + 1..]
                .strip_prefix(':')
                .ok_or("expected : after [bind] in forward spec")?;
            (Some(bind), rest)
        } else {
            (None, s)
        };

        let parts: Vec<&str> = rest.split(':').collect();
        let (bind, listen, host, tport) = match parts.len() {
            3 => (bind, parts[0], parts[1], parts[2]),
            4 => {
                if bind.is_some() {
                    return Err("forward spec has two bind addresses".to_string());
                }
                (Some(parts[0].to_string()), parts[1], parts[2], parts[3])
            }
            n => {
                return Err(format!(
                    "expected [bind:]port:host:port, got {n} colon-separated parts"
                ))
            }
        };
        Ok(Self {
            bind,
            listen_port: parse_port(listen, "listen port")?,
            target_host: check_host(host, "target host")?,
            target_port: parse_port(tport, "target port")?,
        })
    }

    /// Canonical `ssh -L` argument text.
    pub fn to_arg(&self) -> String {
        spec_text(&self.bind, self.listen_port, &self.target_host, self.target_port)
    }

    /// `["-L", arg]` pair for the ssh command line.
    pub fn ssh_args(&self) -> [String; 2] {
        ["-L".to_string(), self.to_arg()]
    }
}

impl fmt::Display for LocalForward {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_arg())
    }
}

/// Parse a list of specs (plugin `local_forwards = {...}`). Rejects the
/// whole list on any invalid or duplicated spec: a session must never get
/// half its forwards.
pub fn parse_specs(list: &[String]) -> Result<Vec<LocalForward>, String> {
    let mut out: Vec<LocalForward> = Vec::with_capacity(list.len());
    for raw in list {
        let f = LocalForward::parse(raw).map_err(|e| format!("invalid forward {raw:?}: {e}"))?;
        if out.iter().any(|x| x.to_arg() == f.to_arg()) {
            return Err(format!("duplicate forward {:?}", f.to_arg()));
        }
        out.push(f);
    }
    Ok(out)
}

/// One `-R [bind_address:]port:host:hostport` specification, parsed
/// (ssh-09b). Identical grammar to `-L`: the LISTEN port lives on the SSH
/// server and the target is reached FROM there, so the same string means a
/// different thing — the two kinds are separate forwards and both may use
/// the same text without clashing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteForward {
    /// Bind address of the remote listener; `None` = ssh default on the server.
    pub bind: Option<String>,
    /// Port the SERVER listens on (1-65535).
    pub listen_port: u16,
    /// Where successful server-side connections are relayed to.
    pub target_host: String,
    pub target_port: u16,
}

impl RemoteForward {
    /// Parse one OpenSSH `-R` spec (same shapes as [`LocalForward::parse`]).
    pub fn parse(spec: &str) -> Result<Self, String> {
        let l = LocalForward::parse(spec)?;
        Ok(Self {
            bind: l.bind,
            listen_port: l.listen_port,
            target_host: l.target_host,
            target_port: l.target_port,
        })
    }

    /// Canonical `ssh -R` argument text.
    pub fn to_arg(&self) -> String {
        spec_text(&self.bind, self.listen_port, &self.target_host, self.target_port)
    }

    /// `["-R", arg]` pair for the ssh command line.
    pub fn ssh_args(&self) -> [String; 2] {
        ["-R".to_string(), self.to_arg()]
    }
}

impl fmt::Display for RemoteForward {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_arg())
    }
}

/// Parse a list of `-R` specs (plugin `remote_forwards = {...}`). Same
/// all-or-nothing + dedup semantics as [`parse_specs`]; an `-L` and an `-R`
/// carrying the same text are DIFFERENT forwards and never collide here.
pub fn parse_remote_specs(list: &[String]) -> Result<Vec<RemoteForward>, String> {
    let mut out: Vec<RemoteForward> = Vec::with_capacity(list.len());
    for raw in list {
        let f =
            RemoteForward::parse(raw).map_err(|e| format!("invalid remote forward {raw:?}: {e}"))?;
        if out.iter().any(|x| x.to_arg() == f.to_arg()) {
            return Err(format!("duplicate remote forward {:?}", f.to_arg()));
        }
        out.push(f);
    }
    Ok(out)
}

/// One row of a session's forward table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForwardEntry {
    pub spec: String,
    pub active: bool,
    /// `'L'` (local, ssh-09a) or `'R'` (remote, ssh-09b).
    pub flag: char,
}

/// Per-session registry: the forwards a session carries plus their
/// active/stopped state (stop/start take effect at the next connect of the
/// session, see module docs). Pure data; SshManager owns one per session.
#[derive(Clone, Debug, Default)]
pub struct ForwardTable {
    entries: Vec<ForwardEntry>,
}

impl ForwardTable {
    /// A table with every forward active (fresh connect).
    pub fn from_active(list: Vec<LocalForward>) -> Self {
        Self {
            entries: list
                .into_iter()
                .map(|f| ForwardEntry { spec: f.to_arg(), active: true, flag: 'L' })
                .collect(),
        }
    }

    /// ssh-09b: append remote (-R) forwards, all active, after the locals
    /// (rows and active_args keep insertion order: -L list, then -R list).
    pub fn extend_remote(&mut self, list: &[RemoteForward]) {
        for f in list {
            self.entries.push(ForwardEntry { spec: f.to_arg(), active: true, flag: 'R' });
        }
    }

    /// Rows in insertion order: (canonical spec, active).
    // h-02b: ForwardTable inspection API — exercised in cfg(test); the live
    // ssh flow reads the table through SshManager::list_forwards_flagged.
    #[cfg(test)]
    pub fn rows(&self) -> Vec<(String, bool)> {
        self.entries.iter().map(|e| (e.spec.clone(), e.active)).collect()
    }

    /// ssh-09b: rows with the kind: ("L"|"R", canonical spec, active).
    pub fn rows_flagged(&self) -> Vec<(String, String, bool)> {
        self.entries
            .iter()
            .map(|e| (e.flag.to_string(), e.spec.clone(), e.active))
            .collect()
    }

    #[cfg(test)] // h-02b: cfg(test) assertion helper (see rows()).
    #[allow(dead_code)] // h-02c2: reserved; no current cfg(test) caller.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn find(&self, spec: &str) -> Result<usize, String> {
        // Accept the raw or canonical spelling of a known spec. The grammar
        // is identical for -L/-R, so one parse yields the canonical text;
        // a same-text L and R pair is ambiguous - deterministic rule: the
        // LOCAL row wins (documented in docs/manual/ssh/terminal.md).
        let canon = LocalForward::parse(spec).map(|f| f.to_arg())?;
        self.entries
            .iter()
            .position(|e| e.spec == canon && e.flag == 'L')
            .or_else(|| self.entries.iter().position(|e| e.spec == canon && e.flag == 'R'))
            .ok_or_else(|| format!("no such forward: {canon}"))
    }

    #[cfg(test)] // h-02b: cfg(test) probe (see rows()).
    pub fn active(&self, spec: &str) -> Result<bool, String> {
        let i = self.find(spec)?;
        Ok(self.entries[i].active)
    }

    /// Mark stopped: next connect omits it. Idempotent.
    pub fn stop(&mut self, spec: &str) -> Result<(), String> {
        let i = self.find(spec)?;
        self.entries[i].active = false;
        Ok(())
    }

    /// Re-arm a stopped forward. Idempotent.
    pub fn start(&mut self, spec: &str) -> Result<(), String> {
        let i = self.find(spec)?;
        self.entries[i].active = true;
        Ok(())
    }

    #[cfg(test)] // h-02b: cfg(test) mutation probe (see rows()).
    pub fn remove(&mut self, spec: &str) -> Result<(), String> {
        let i = self.find(spec)?;
        self.entries.remove(i);
        Ok(())
    }

    /// Active forwards as `["-L", arg, "-R", arg, ...]` (per-row flag,
    /// insertion order).
    #[cfg(test)] // h-02b: sshd-arg builder proved in cfg(test); live forwarding builds args in ssh.rs.
    pub fn active_args(&self) -> Vec<String> {
        let mut out = Vec::new();
        for e in self.entries.iter().filter(|e| e.active) {
            out.push(format!("-{}", e.flag));
            out.push(e.spec.clone());
        }
        out
    }

    #[cfg(test)] // h-02b: cfg(test) assertion helper (see rows()).
    pub fn active_count(&self) -> usize {
        self.entries.iter().filter(|e| e.active).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_canonical_and_serialize() {
        let f = LocalForward::parse("8080:db.example.com:3306").unwrap();
        assert_eq!(f.bind, None);
        assert_eq!(f.listen_port, 8080);
        assert_eq!(f.target_host, "db.example.com");
        assert_eq!(f.target_port, 3306);
        assert_eq!(f.to_arg(), "8080:db.example.com:3306");
        assert_eq!(f.ssh_args(), ["-L".to_string(), "8080:db.example.com:3306".to_string()]);

        let f = LocalForward::parse("localhost:8080:db:3306").unwrap();
        assert_eq!(f.bind.as_deref(), Some("localhost"));
        assert_eq!(f.to_arg(), "localhost:8080:db:3306");

        // brackets accepted, canonical form re-brackets
        let f = LocalForward::parse("[::1]:8080:db:3306").unwrap();
        assert_eq!(f.bind.as_deref(), Some("::1"));
        assert_eq!(f.to_arg(), "[::1]:8080:db:3306");

        // surrounding spaces are trimmed on parse
        let f = LocalForward::parse("  8080:db:3306  ").unwrap();
        assert_eq!(f.to_arg(), "8080:db:3306");
    }

    #[test]
    fn test_parse_rejects_junk() {
        for bad in [
            "",
            "8080",
            "8080:db",
            "8080:db:3306:extra",
            "0:db:3306",
            "8080:db:0",
            "70000:db:3306",
            "abc:db:3306",
            "8080:db:xyz",
            "8080::3306",
            "8080:my db:3306",
            "[::18080:db:3306",
            "[fe80::1]8080:db:3306",
            "[host]:8080:db:3306",
            "[::1]:8080:x:80:9",
        ] {
            assert!(LocalForward::parse(bad).is_err(), "must reject {bad:?}");
        }
    }

    #[test]
    fn test_parse_specs_all_or_nothing_and_dedup() {
        let ok = parse_specs(&["8080:db:3306".into(), "[::1]:18080:metrics:9090".into()]).unwrap();
        assert_eq!(ok.len(), 2);

        let err = parse_specs(&["8080:db:3306".into(), "nope".into()]).unwrap_err();
        assert!(err.contains("nope"), "{err}");

        // same forward written two ways is still a duplicate
        let err =
            parse_specs(&["8080:db:3306".into(), " 8080:db:3306 ".into()]).unwrap_err();
        assert!(err.contains("duplicate"), "{err}");
    }

    #[test]
    fn test_forward_table_start_stop() {
        let list = parse_specs(&["8080:db:3306".into(), "18080:metrics:9090".into()]).unwrap();
        let mut t = ForwardTable::from_active(list);
        assert_eq!(t.active_count(), 2);
        assert_eq!(t.active_args(), vec!["-L", "8080:db:3306", "-L", "18080:metrics:9090"]);

        // stop is idempotent and survives canonical re-spelling
        t.stop("8080:db:3306").unwrap();
        t.stop(" 8080:db:3306 ").unwrap();
        assert_eq!(t.active_count(), 1);
        assert_eq!(t.active_args(), vec!["-L", "18080:metrics:9090"]);
        assert_eq!(t.rows()[0], ("8080:db:3306".to_string(), false));

        t.start("8080:db:3306").unwrap();
        assert_eq!(t.active_count(), 2);

        t.remove("18080:metrics:9090").unwrap();
        assert_eq!(t.rows().len(), 1);
        assert!(t.stop("2222:x:22").is_err());
        assert!(t.active("bogus spec").is_err());
    }

    // ssh-09b: -R specs share the grammar but are their own forwards.
    #[test]
    fn test_remote_forward_parse_and_serialize() {
        let f = RemoteForward::parse("2080:api.internal:8080").unwrap();
        assert_eq!(f.bind, None);
        assert_eq!(f.to_arg(), "2080:api.internal:8080");
        assert_eq!(
            f.ssh_args(),
            ["-R".to_string(), "2080:api.internal:8080".to_string()]
        );

        let f = RemoteForward::parse("localhost:2080:metrics:9090").unwrap();
        assert_eq!(f.bind.as_deref(), Some("localhost"));
        assert_eq!(f.to_arg(), "localhost:2080:metrics:9090");
        let f = RemoteForward::parse("[::1]:2080:metrics:9090").unwrap();
        assert_eq!(f.to_arg(), "[::1]:2080:metrics:9090");

        for bad in ["", "2080", "2080:api", "0:api:80", "70000:api:80", "2080:api:xyz"] {
            assert!(RemoteForward::parse(bad).is_err(), "must reject {bad:?}");
        }

        let err = parse_remote_specs(&["2080:api:8080".into(), " 2080:api:8080 ".into()]).unwrap_err();
        assert!(err.contains("duplicate remote forward"), "{err}");
        let err = parse_remote_specs(&["2080:api:8080".into(), "nope".into()]).unwrap_err();
        assert!(err.contains("invalid remote forward"), "{err}");
    }

    #[test]
    fn test_forward_table_mixed_local_remote() {
        let locals = parse_specs(&["8080:db:3306".into()]).unwrap();
        let remotes = parse_remote_specs(&["2080:api:8080".into()]).unwrap();
        let mut t = ForwardTable::from_active(locals);
        t.extend_remote(&remotes);
        assert_eq!(
            t.rows(),
            vec![
                ("8080:db:3306".to_string(), true),
                ("2080:api:8080".to_string(), true),
            ]
        );
        assert_eq!(t.rows_flagged()[1], ("R".to_string(), "2080:api:8080".to_string(), true));
        assert_eq!(t.active_args(), vec!["-L", "8080:db:3306", "-R", "2080:api:8080"]);

        // remote rows start/stop through the same canonical-spec lookup
        t.stop(" 2080:api:8080 ").unwrap();
        assert_eq!(t.active_args(), vec!["-L", "8080:db:3306"]);
        t.start("2080:api:8080").unwrap();
        assert_eq!(t.active_count(), 2);

        // IDENTICAL text on -L and -R: two rows; the local one wins a plain
        // lookup (deterministic documented tie-break), the -R stays live.
        let mut m = ForwardTable::from_active(parse_specs(&["9000:x:9".into()]).unwrap());
        m.extend_remote(&parse_remote_specs(&["9000:x:9".into()]).unwrap());
        assert_eq!(m.rows_flagged().len(), 2);
        m.stop("9000:x:9").unwrap();
        assert_eq!(m.active_args(), vec!["-R", "9000:x:9"]);
    }
}
