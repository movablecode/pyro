//! ssh-04a: the pure SSH host-key layer (known_hosts store + fingerprints +
//! trust decisions). No network, no process spawning, no global state: the
//! dialer (ssh-04b) probes the peer key, asks this module what to do, and only
//! then hands the connection to the system `ssh`.
//!
//! Wire format is OpenSSH's `~/.ssh/known_hosts`:
//! `[marker ]<host-list> <key-type> <base64 key> [comment]` where the host list
//! is a comma-separated set of patterns (`[host]:port` when port != 22,
//! `*`/`?` globs, `!host` exclusions) and markers are `@cert-authority` /
//! `@revoked`. Fingerprints use OpenSSH's `SHA256:<unpadded base64>` form.

use std::io;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// Port a pattern without an explicit `:port` applies to (OpenSSH rule).
pub const DEFAULT_SSH_PORT: u16 = 22;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Marker {
    None,
    /// CA-issued host certificates: not usable as a plain host key here.
    CertAuthority,
    /// The key is explicitly revoked: never trust it, even if it matches.
    Revoked,
}

impl Marker {
    fn prefix(self) -> &'static str {
        match self {
            Marker::None => "",
            Marker::CertAuthority => "@cert-authority ",
            Marker::Revoked => "@revoked ",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostEntry {
    pub marker: Marker,
    /// Raw patterns as written (may hold globs, `!` exclusions, `[h]:p` forms).
    pub patterns: Vec<String>,
    pub key_type: String,
    pub key_b64: String,
}

impl HostEntry {
    /// Does this line cover `host:port`? A `!pattern` that matches excludes the
    /// whole line (OpenSSH rule); otherwise at least one plain pattern must hit.
    pub fn matches(&self, host: &str, port: u16) -> bool {
        let host = host.to_ascii_lowercase();
        let mut hit = false;
        for p in &self.patterns {
            if let Some(neg) = p.strip_prefix('!') {
                if pattern_covers(neg, &host, port) {
                    return false;
                }
            } else if pattern_covers(p, &host, port) {
                hit = true;
            }
        }
        hit
    }

    pub fn fingerprint(&self) -> Option<String> {
        fingerprint(&self.key_type, &self.key_b64)
    }

    /// Canonical one-line form (no comment); patterns keep their original order.
    pub fn to_line(&self) -> String {
        format!(
            "{}{} {} {}",
            self.marker.prefix(),
            self.patterns.join(","),
            self.key_type,
            self.key_b64
        )
    }
}

/// Parse one known_hosts line. `None` for blanks, comments and anything
/// malformed - a broken line must never widen trust.
pub fn parse_line(line: &str) -> Option<HostEntry> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let mut fields = trimmed.split_ascii_whitespace();
    let mut marker = Marker::None;
    let mut first = fields.next()?;
    if first.starts_with('@') {
        marker = match first {
            "@cert-authority" => Marker::CertAuthority,
            "@revoked" => Marker::Revoked,
            _ => return None, // unknown marker: not understood, so not trusted
        };
        first = fields.next()?;
    }
    let key_type = fields.next()?;
    let key_b64 = fields.next()?;

    if first.is_empty() || !valid_key_type(key_type) {
        return None;
    }
    if b64_decode(key_b64).map(|b| b.is_empty()).unwrap_or(true) {
        return None;
    }
    let patterns: Vec<String> = first.split(',').map(|p| p.to_ascii_lowercase()).collect();
    if patterns.iter().any(|p| !valid_pattern(p)) {
        return None;
    }
    Some(HostEntry {
        marker,
        patterns,
        key_type: key_type.to_string(),
        key_b64: key_b64.to_string(),
    })
}

pub fn parse_file(text: &str) -> Vec<HostEntry> {
    text.lines().filter_map(parse_line).collect()
}

/// Canonical host pattern for a fresh entry (brackets + port only when needed).
pub fn canonical_pattern(host: &str, port: u16) -> String {
    let host = host.trim().to_ascii_lowercase();
    if port == DEFAULT_SSH_PORT {
        host
    } else {
        format!("[{host}]:{port}")
    }
}

/// Shape of an SSH wire key-type name (`ssh-ed25519`, `ecdsa-sha2-...`, ...).
pub fn valid_key_type(t: &str) -> bool {
    !t.is_empty()
        && t.contains('-')
        && t.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'@' | b'_'))
}

fn valid_pattern(p: &str) -> bool {
    let body = p.strip_prefix('!').unwrap_or(p);
    if body.is_empty() || body.contains(',') {
        return false;
    }
    if let Some(rest) = body.strip_prefix('[') {
        // [addr] or [addr]:port - anything else with a bracket is a typo.
        match rest.rsplit_once(']') {
            Some((name, suffix)) => {
                !name.is_empty()
                    && !name.contains('[')
                    && (suffix.is_empty()
                        || (suffix.starts_with(':') && suffix[1..].parse::<u16>().is_ok()))
            }
            None => false,
        }
    } else {
        // A bare pattern never carries a port (that needs brackets).
        !body.contains(':')
    }
}

/// Does one pattern (no `!`) cover `host:port`? Caller passes a lowercased host.
fn pattern_covers(pattern: &str, host: &str, port: u16) -> bool {
    let (name, pat_port) = split_pattern(pattern);
    match pat_port {
        // A port-less pattern only ever applies to the default port.
        None if port != DEFAULT_SSH_PORT => return false,
        Some(p) if p != port => return false,
        _ => {}
    }
    glob_match(&name, host)
}

fn split_pattern(pattern: &str) -> (String, Option<u16>) {
    if let Some(rest) = pattern.strip_prefix('[') {
        if let Some((name, suffix)) = rest.rsplit_once(']') {
            let port = suffix
                .strip_prefix(':')
                .and_then(|p| p.parse::<u16>().ok());
            return (name.to_string(), port);
        }
    }
    if let Some((name, port)) = pattern.rsplit_once(':') {
        if let Ok(p) = port.parse::<u16>() {
            return (name.to_string(), Some(p));
        }
    }
    (pattern.to_string(), None)
}

/// Case-insensitive glob with `*` and `?` only (OpenSSH's known_hosts set).
fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.to_ascii_lowercase().chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star, mut mark) = (usize::MAX, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi].eq_ignore_ascii_case(&t[ti])) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = pi;
            mark = ti;
            pi += 1;
        } else if star != usize::MAX {
            pi = star + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    p[pi.min(p.len())..].iter().all(|c| *c == '*')
}

/// OpenSSH-style `SHA256:<unpadded base64>` over the wire-format key blob.
pub fn fingerprint(key_type: &str, key_b64: &str) -> Option<String> {
    if !valid_key_type(key_type) {
        return None;
    }
    let blob = b64_decode(key_b64).filter(|b| !b.is_empty())?;
    let digest = Sha256::digest(&blob);
    Some(format!("SHA256:{}", b64_encode(&digest).trim_end_matches('=')))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Nothing recorded for this host: ask once, then remember.
    Unknown,
    /// A recorded key matches: connect.
    Trusted,
    /// The host is known but presented a different key: hard warning.
    Changed {
        stored_type: String,
        stored_fp: String,
        got_type: String,
        got_fp: String,
    },
    /// The presented key is explicitly revoked for this host.
    Revoked {
        key_type: String,
        fp: String,
    },
    /// Only `@cert-authority` lines cover this host: no plain key to compare.
    NoPlainKey {
        got_type: String,
        got_fp: String,
    },
}

/// The whole trust question, given the file's entries and a probed peer key.
/// Order of precedence: revoked key -> matching key -> any other recorded key
/// (mismatch) -> unknown (OpenSSH's own rule that one match accepts).
pub fn verify(entries: &[HostEntry], host: &str, port: u16, key_type: &str, key_b64: &str) -> Decision {
    let got_fp = fingerprint(key_type, key_b64).unwrap_or_default();
    let covering: Vec<&HostEntry> = entries.iter().filter(|e| e.matches(host, port)).collect();
    let plain: Vec<&HostEntry> = covering
        .iter()
        .copied()
        .filter(|e| e.marker != Marker::CertAuthority)
        .collect();
    let same = |e: &HostEntry| e.key_type == key_type && e.key_b64 == key_b64;

    if let Some(e) = plain
        .iter()
        .copied()
        .find(|e| e.marker == Marker::Revoked && same(e))
    {
        return Decision::Revoked {
            key_type: e.key_type.clone(),
            fp: got_fp.clone(),
        };
    }
    if plain
        .iter()
        .copied()
        .any(|e| e.marker == Marker::None && same(e))
    {
        return Decision::Trusted;
    }
    if let Some(e) = plain.first() {
        return Decision::Changed {
            stored_type: e.key_type.clone(),
            stored_fp: e.fingerprint().unwrap_or_default(),
            got_type: key_type.to_string(),
            got_fp: got_fp.clone(),
        };
    }
    if !covering.is_empty() {
        return Decision::NoPlainKey {
            got_type: key_type.to_string(),
            got_fp: got_fp.clone(),
        };
    }
    Decision::Unknown
}

/// The file on disk. `load`/`save` are the only IO here; everything else is pure.
#[derive(Debug, Clone)]
pub struct KnownHosts {
    pub path: PathBuf,
    pub entries: Vec<HostEntry>,
}

impl KnownHosts {
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
            entries: Vec::new(),
        }
    }

    /// Where pyro keeps it: `<config dir>/known_hosts`.
    pub fn default_path(config_dir: &Path) -> PathBuf {
        config_dir.join("known_hosts")
    }

    /// A missing file is an empty store (first run), not an error. Lines that
    /// fail to parse are dropped, so a hand-edit typo can never widen trust.
    pub fn load(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        match std::fs::read_to_string(&path) {
            Ok(text) => Ok(Self {
                path,
                entries: parse_file(&text),
            }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::new(path)),
            Err(e) => Err(e),
        }
    }

    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for e in &self.entries {
            out.push_str(&e.to_line());
            out.push('\n');
        }
        out
    }

    /// Write via a sibling temp file + rename, so a crash cannot truncate the
    /// one record of which hosts you already trusted.
    pub fn save(&self) -> io::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("tmp");
        std::fs::write(&tmp, self.to_text())?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    pub fn lookup(&self, host: &str, port: u16) -> Vec<&HostEntry> {
        self.entries
            .iter()
            .filter(|e| e.matches(host, port))
            .collect()
    }

    pub fn verify(&self, host: &str, port: u16, key_type: &str, key_b64: &str) -> Decision {
        verify(&self.entries, host, port, key_type, key_b64)
    }

    /// Record an accepted key, replacing any earlier entry that is exactly this
    /// host + key type (a re-keyed server must not keep two live records).
    pub fn accept(&mut self, host: &str, port: u16, key_type: &str, key_b64: &str) {
        let pattern = canonical_pattern(host, port);
        self.entries.retain(|e| {
            !(e.patterns.len() == 1
                && e.patterns[0] == pattern
                && e.key_type == key_type
                && e.marker == Marker::None)
        });
        self.entries.push(HostEntry {
            marker: Marker::None,
            patterns: vec![pattern],
            key_type: key_type.to_string(),
            key_b64: key_b64.to_string(),
        });
    }

    pub fn remove(&mut self, host: &str, port: u16) -> usize {
        let before = self.entries.len();
        self.entries.retain(|e| !e.matches(host, port));
        before - self.entries.len()
    }
}

/// First-connect prompt: shows WHAT you are trusting, default answer is No.
pub fn first_connect_text(host: &str, port: u16, key_type: &str, fp: &str) -> String {
    format!(
        "Host key for {} is not in your known_hosts file.\n  Type: {key_type}   Fingerprint: {fp}\n  Trust this key and connect? [y/N] ",
        canonical_pattern(host, port)
    )
}

/// Key-changed prompt: a real warning, and NO answer short of typing `yes`
/// overrides it (a stray Enter must never walk you into a MITM).
pub fn changed_key_text(d: &Decision) -> String {
    match d {
        Decision::Changed {
            stored_type,
            stored_fp,
            got_type,
            got_fp,
        } => format!(
            "WARNING: host key MISMATCH - possible man-in-the-middle attack.\n  known:    {stored_type} {stored_fp}\n  received: {got_type} {got_fp}\n  If the server was NOT re-keyed, disconnect and check with its admin.\n  Refusing to connect. Type YES to override this once: "
        ),
        Decision::Revoked { key_type, fp } => format!(
            "WARNING: host key REVOKED.\n  received: {key_type} {fp}\n  Refusing to connect. Type YES to override this once: "
        ),
        _ => String::new(),
    }
}

/// First-connect answer: `y`/`yes` accept, anything else (Enter included) is No.
pub fn accepts_answer(answer: &str) -> bool {
    matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// Mismatch override: only the full word `yes` (never a bare `y`).
pub fn override_answer(answer: &str) -> bool {
    answer.trim().eq_ignore_ascii_case("yes")
}

fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let chars: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if chars.is_empty() || chars.len() % 4 == 1 {
        return None;
    }
    let val = |b: u8| -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(chars.len() / 4 * 3);
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    for &c in &chars {
        if c == b'=' {
            break; // trailing padding only
        }
        acc = (acc << 6) | u32::from(val(c)?);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn b64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let mut n: u32 = 0;
        for (i, b) in chunk.iter().enumerate() {
            n |= u32::from(*b) << (16 - 8 * i);
        }
        let pad = 3 - chunk.len();
        for i in 0..4 - pad {
            out.push(B64[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const ED25519_B64: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIJ8k1r7Zlbr1cF3jJ3pk0ZbGjVInaG/J9Uc8oWsYbLpn";
    const OTHER_B64: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIOrW8cGcZThk2YXxWqm2eZ1r7Zlbr1cF3jJ3pk0ZbGjV";

    #[test]
    fn parses_lines_and_rejects_malformed_ones() {
        let ok = parse_line("git.example.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJ8k1r7Zlbr1cF3jJ3pk0ZbGjVInaG/J9Uc8oWsYbLpn comment here").unwrap();
        assert_eq!(ok.marker, Marker::None);
        assert_eq!(ok.patterns, vec!["git.example.com".to_string()]);
        assert_eq!(ok.key_type, "ssh-ed25519");

        let list = parse_line("a.example.com,b.example.com,[10.0.0.9]:2222 ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJ8k1r7Zlbr1cF3jJ3pk0ZbGjVInaG/J9Uc8oWsYbLpn").unwrap();
        assert_eq!(list.patterns.len(), 3);
        assert_eq!(list.patterns[2], "[10.0.0.9]:2222");

        let revoked = parse_line("@revoked host.example ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJ8k1r7Zlbr1cF3jJ3pk0ZbGjVInaG/J9Uc8oWsYbLpn").unwrap();
        assert_eq!(revoked.marker, Marker::Revoked);
        let ca = parse_line("@cert-authority *.example ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJ8k1r7Zlbr1cF3jJ3pk0ZbGjVInaG/J9Uc8oWsYbLpn").unwrap();
        assert_eq!(ca.marker, Marker::CertAuthority);
        assert_eq!(
            parse_line(&format!("@revoked a ssh-ed25519 {ED25519_B64}"))
                .unwrap()
                .patterns[0],
            "a"
        );

        // blanks, comments and every malformed shape are not trustable input
        for bad in [
            "",
            "   ",
            "# managed elsewhere",
            "host.example",
            "host.example ssh-ed25519",
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJ8k1r7Zlbr1cF3jJ3pk0ZbGjVInaG/J9Uc8oWsYbLpn",
            "@unknown-marker host ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJ8k1r7Zlbr1cF3jJ3pk0ZbGjVInaG/J9Uc8oWsYbLpn",
            "host.example not_a_keytype AAAAC3NzaC1lZDI1NTE5AAAAIJ8k1r7Zlbr1cF3jJ3pk0ZbGjVInaG/J9Uc8oWsYbLpn",
            "host.example ssh-ed25519 not-base64!!!",
            "host.example ssh-ed25519 ====",
            ", ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJ8k1r7Zlbr1cF3jJ3pk0ZbGjVInaG/J9Uc8oWsYbLpn",
            "[unbalanced:2222 ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJ8k1r7Zlbr1cF3jJ3pk0ZbGjVInaG/J9Uc8oWsYbLpn",
            "[host]:99999 ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJ8k1r7Zlbr1cF3jJ3pk0ZbGjVInaG/J9Uc8oWsYbLpn",
        ] {
            assert_eq!(parse_line(bad), None, "must reject: {bad:?}");
        }
        assert_eq!(parse_file(&format!("# c\nhost ssh-ed25519 {ED25519_B64}\n\nbroken\n")).len(), 1);
    }

    #[test]
    fn patterns_match_host_and_port_like_openssh() {
        let e = parse_line(&format!("a.example.com,b.example ssh-ed25519 {ED25519_B64}")).unwrap();
        assert!(e.matches("a.example.com", 22));
        assert!(e.matches("A.EXAMPLE.COM", 22), "host names are case-insensitive");
        assert!(e.matches("b.example", 22));
        assert!(!e.matches("c.example", 22));
        assert!(!e.matches("a.example.com", 2222), "a port-less line is port 22 only");

        let p = parse_line(&format!("[10.0.0.9]:2222 ssh-ed25519 {ED25519_B64}")).unwrap();
        assert!(p.matches("10.0.0.9", 2222));
        assert!(!p.matches("10.0.0.9", 22), "explicit port never matches 22");

        let g = parse_line(&format!("*.lab ssh-ed25519 {ED25519_B64}")).unwrap();
        assert!(g.matches("one.lab", 22));
        assert!(!g.matches("one.laboratory", 22));
        let q = parse_line(&format!("host?.lab ssh-ed25519 {ED25519_B64}")).unwrap();
        assert!(q.matches("host1.lab", 22));
        assert!(!q.matches("host12.lab", 22));

        let neg = parse_line(&format!("*.lab,!secret.lab ssh-ed25519 {ED25519_B64}")).unwrap();
        assert!(neg.matches("one.lab", 22));
        assert!(!neg.matches("secret.lab", 22), "!pattern excludes the line");
        assert_eq!(canonical_pattern("Host.Example", 22), "host.example");
        assert_eq!(canonical_pattern("host.example", 2222), "[host.example]:2222");
    }

    #[test]
    fn fingerprints_are_openssh_sha256_and_survive_a_round_trip() {
        // Independent golden vector: sha256 over the wire blob, base64, padding
        // stripped (computed with Python's hashlib, not this code).
        assert_eq!(
            fingerprint("ssh-ed25519", ED25519_B64).as_deref(),
            Some("SHA256:EJ8DV+kPuAI/FxbvUGK+OaXQJSVXoaxkNcsER2WZres")
        );
        // Padding in the source must not change the digest.
        assert_eq!(
            fingerprint("ssh-ed25519", &format!("{ED25519_B64}==")),
            fingerprint("ssh-ed25519", ED25519_B64)
        );
        assert_ne!(
            fingerprint("ssh-ed25519", OTHER_B64),
            fingerprint("ssh-ed25519", ED25519_B64)
        );
        assert_eq!(fingerprint("bogus", ED25519_B64), None);
        assert_eq!(fingerprint("ssh-ed25519", "!!!!"), None);

        // Serialize -> parse keeps the identity of a line.
        let mut s = KnownHosts::new("/tmp/unused");
        s.accept("Host.Example", 22, "ssh-ed25519", ED25519_B64);
        s.accept("10.0.0.9", 2222, "ssh-ed25519", OTHER_B64);
        let text = s.to_text();
        assert!(text.starts_with("host.example "), "{text}");
        assert!(text.contains(&format!("[10.0.0.9]:2222 ssh-ed25519 {OTHER_B64}\n")), "{text}");
        let back = parse_file(&text);
        assert_eq!(back.len(), 2);
        assert_eq!(back, s.entries);
        assert_eq!(back[0].fingerprint(), s.entries[0].fingerprint());
    }

    #[test]
    fn store_loads_saves_and_replaces_one_host_one_key() {
        let dir = std::env::temp_dir().join(format!("pyro_hk_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = KnownHosts::default_path(&dir);
        assert_eq!(path.file_name().unwrap(), "known_hosts");

        // First run: no file at all.
        let mut store = KnownHosts::load(&path).expect("missing file is an empty store");
        assert!(store.entries.is_empty());

        store.accept("a.example", 22, "ssh-ed25519", ED25519_B64);
        store.accept("a.example", 22, "ssh-ed25519", OTHER_B64); // re-keyed
        store.accept("b.example", 2222, "ssh-ed25519", ED25519_B64);
        store.save().unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        assert_eq!(lines.len(), 2, "re-key replaces: {text}");
        assert_eq!(parse_file(&text).len(), 2, "{text}");
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("a.example ") && l.contains(OTHER_B64)),
            "a.example must hold only the NEW key: {text}"
        );
        assert!(
            !lines
                .iter()
                .any(|l| l.starts_with("a.example ") && l.contains(ED25519_B64)),
            "the superseded key must be gone: {text}"
        );
        assert!(std::fs::read_dir(&dir).unwrap().all(|e| !e
            .unwrap()
            .path()
            .to_string_lossy()
            .ends_with(".tmp")), "temp file renamed away");

        let reloaded = KnownHosts::load(&path).unwrap();
        assert_eq!(reloaded.entries, store.entries);
        assert_eq!(reloaded.lookup("a.example", 22).len(), 1);
        assert_eq!(reloaded.lookup("a.example", 2222).len(), 0);
        assert_eq!(reloaded.lookup("b.example", 2222).len(), 1);

        // A hand-edited junk line survives on disk but earns no trust.
        std::fs::write(&path, format!("# note\ngarbage line\nhost ssh-ed25519 {ED25519_B64}\n")).unwrap();
        let mut hand = KnownHosts::load(&path).unwrap();
        assert_eq!(hand.entries.len(), 1);
        assert_eq!(hand.remove("host", 22), 1);
        assert!(hand.entries.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn verify_decides_unknown_trusted_changed_and_revoked() {
        let mut store = KnownHosts::new("/tmp/unused");
        assert_eq!(
            store.verify("a.example", 22, "ssh-ed25519", ED25519_B64),
            Decision::Unknown
        );

        store.accept("a.example", 22, "ssh-ed25519", ED25519_B64);
        assert_eq!(
            store.verify("a.example", 22, "ssh-ed25519", ED25519_B64),
            Decision::Trusted
        );
        // Same host, different key: the hard-warning branch.
        let changed = store.verify("a.example", 22, "ssh-ed25519", OTHER_B64);
        assert_eq!(
            changed,
            Decision::Changed {
                stored_type: "ssh-ed25519".into(),
                stored_fp: "SHA256:EJ8DV+kPuAI/FxbvUGK+OaXQJSVXoaxkNcsER2WZres".into(),
                got_type: "ssh-ed25519".into(),
                got_fp: fingerprint("ssh-ed25519", OTHER_B64).unwrap(),
            }
        );
        // One recorded key matching wins over another line that does not.
        store.entries.push(HostEntry {
            marker: Marker::None,
            patterns: vec!["a.example".into()],
            key_type: "ssh-rsa".into(),
            key_b64: OTHER_B64.into(),
        });
        assert_eq!(
            store.verify("a.example", 22, "ssh-ed25519", ED25519_B64),
            Decision::Trusted
        );

        let mut rev = KnownHosts::new("/tmp/unused");
        rev.entries.push(HostEntry {
            marker: Marker::Revoked,
            patterns: vec!["a.example".into()],
            key_type: "ssh-ed25519".into(),
            key_b64: ED25519_B64.into(),
        });
        assert_eq!(
            rev.verify("a.example", 22, "ssh-ed25519", ED25519_B64),
            Decision::Revoked {
                key_type: "ssh-ed25519".into(),
                fp: "SHA256:EJ8DV+kPuAI/FxbvUGK+OaXQJSVXoaxkNcsER2WZres".into(),
            }
        );

        let mut ca = KnownHosts::new("/tmp/unused");
        ca.entries.push(HostEntry {
            marker: Marker::CertAuthority,
            patterns: vec!["a.example".into()],
            key_type: "ssh-ed25519".into(),
            key_b64: ED25519_B64.into(),
        });
        // A CA line is not a host key: never report Trusted from it.
        assert_eq!(
            ca.verify("a.example", 22, "ssh-ed25519", ED25519_B64),
            Decision::NoPlainKey {
                got_type: "ssh-ed25519".into(),
                got_fp: "SHA256:EJ8DV+kPuAI/FxbvUGK+OaXQJSVXoaxkNcsER2WZres".into(),
            }
        );
    }

    #[test]
    fn prompts_show_the_fingerprint_and_refuse_by_default() {
        let fp = "SHA256:EJ8DV+kPuAI/FxbvUGK+OaXQJSVXoaxkNcsER2WZres";
        let first = first_connect_text("a.example", 2222, "ssh-ed25519", fp);
        assert!(first.contains("[a.example]:2222"), "{first}");
        assert!(first.contains("ssh-ed25519") && first.contains(fp));
        assert!(first.contains("[y/N]"), "default must be No: {first}");

        let changed = changed_key_text(&Decision::Changed {
            stored_type: "ssh-ed25519".into(),
            stored_fp: fp.into(),
            got_type: "ssh-rsa".into(),
            got_fp: "SHA256:zzz".into(),
        });
        assert!(changed.contains("MISMATCH") && changed.contains(fp) && changed.contains("SHA256:zzz"));
        assert!(changed.contains("Type YES"), "{changed}");
        assert!(changed_key_text(&Decision::Changed {
            stored_type: String::new(),
            stored_fp: String::new(),
            got_type: String::new(),
            got_fp: String::new(),
        }) != changed_key_text(&Decision::Trusted));
        assert_eq!(
            changed_key_text(&Decision::Revoked {
                key_type: "ssh-ed25519".into(),
                fp: fp.into()
            }),
            changed_key_text(&Decision::Revoked {
                key_type: "ssh-ed25519".into(),
                fp: fp.into()
            })
        );
        assert_eq!(changed_key_text(&Decision::Trusted), "");

        assert!(accepts_answer("y") && accepts_answer(" Y ") && accepts_answer("YES"));
        assert!(!accepts_answer(""), "Enter alone is No");
        assert!(!accepts_answer("n"));
        assert!(!accepts_answer("maybe"));

        // The mismatch override needs the full word, never a bare y.
        assert!(override_answer("yes") && override_answer(" YES "));
        assert!(!override_answer("y"), "a stray key must not accept a MITM warning");
        assert!(!override_answer(""));
    }
}
