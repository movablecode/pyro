// term-01: Local terminal profiles.
//
// Pure-ish detection core for local shells (bash / zsh / pwsh / cmd): the
// filesystem and environment are INJECTED, so unit tests run identically on
// every platform with a fake probe. The Lua face (pyro.term_profiles.*)
// wraps these with the real process environment; `open` (defined Lua-side)
// launches a detected profile in a new terminal tab by feeding program+args
// into the existing PTY connect path, exactly like the SSH plugin does for
// remote shells.

use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalProfile {
    /// Stable short id used by pyro.term_profiles.open(): "bash", "zsh",
    /// "pwsh", "cmd". One row per id (first candidate path wins).
    pub id: String,
    /// Display name for tab titles / menus.
    pub name: String,
    /// Absolute path to the executable.
    pub program: String,
    /// Fixed launch args (login/interactive conventions).
    pub args: Vec<String>,
}

/// Candidate paths per shell, in preference order. Absolute paths only;
/// PATH-scanned hits are appended after these.
const BASH_CANDIDATES: &[&str] = &[
    "/bin/bash",
    "/usr/local/bin/bash",
    "/usr/bin/bash",
    "C:\\Program Files\\Git\\bin\\bash.exe",
    "C:\\Program Files\\Git\\usr\\bin\\bash.exe",
];
const ZSH_CANDIDATES: &[&str] = &[
    "/bin/zsh",
    "/usr/bin/zsh",
    "/usr/local/bin/zsh",
    "/opt/homebrew/bin/zsh",
];
const PWSH_CANDIDATES: &[&str] = &[
    "/usr/bin/pwsh",
    "/usr/local/bin/pwsh",
    "/opt/homebrew/bin/pwsh",
    "/snap/bin/pwsh",
    "C:\\Program Files\\PowerShell\\7\\pwsh.exe",
];
const CMD_CANDIDATES: &[&str] = &["C:\\Windows\\System32\\cmd.exe"];

fn join(dir: &str, name: &str) -> String {
    if dir.ends_with('\\') || dir.ends_with('/') {
        format!("{dir}{name}")
    } else if dir.contains('\\') {
        format!("{dir}\\{name}")
    } else {
        format!("{dir}/{name}")
    }
}

fn is_windows(env: &dyn Fn(&str) -> Option<String>) -> bool {
    env("OS").as_deref() == Some("Windows_NT")
}

/// Resolve an executable through $PATH. Separator follows the platform
/// ($OS): ';' on Windows (paths carry colons), ':' elsewhere. Windows also
/// probes the `.exe` spelling.
fn which(
    name: &str,
    file_exists: &dyn Fn(&str) -> bool,
    env: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    let path = env("PATH")?;
    let sep = if is_windows(env) { ';' } else { ':' };
    let exe_own = format!("{name}.exe");
    let exe_names: Vec<&str> = if is_windows(env) {
        vec![name, exe_own.as_str()]
    } else {
        vec![name]
    };
    for dir in path.split(sep) {
        let dir = dir.trim();
        if dir.is_empty() {
            continue;
        }
        for n in exe_names.iter() {
            let cand = join(dir, n);
            if file_exists(&cand) {
                return Some(cand);
            }
        }
    }
    None
}

fn add_profile(
    out: &mut Vec<TerminalProfile>,
    id: &str,
    name: &str,
    program: Option<String>,
    args: Vec<String>,
) {
    let Some(program) = program.filter(|p| !p.trim().is_empty()) else {
        return;
    };
    // One row per id: the first (highest-preference) path wins, so open(id)
    // is always unambiguous.
    if out.iter().any(|p| p.id == id) {
        return;
    }
    out.push(TerminalProfile {
        id: id.to_string(),
        name: name.to_string(),
        program,
        args,
    });
}

/// Detect the installed local terminal profiles in a stable order:
/// bash, zsh, pwsh, cmd. `file_exists` = "is this a file?", `env` =
/// environment lookup - both injected for deterministic tests.
pub fn detect(
    file_exists: &dyn Fn(&str) -> bool,
    env: &dyn Fn(&str) -> Option<String>,
) -> Vec<TerminalProfile> {
    let mut out = Vec::new();
    let first_hit = |cands: &[&str], out_id: &str| -> Option<String> {
        let _ = out_id;
        cands
            .iter()
            .find(|c| file_exists(c))
            .map(|c| (*c).to_string())
    };

    // bash / zsh: fixed locations first, PATH last.
    let prog = first_hit(BASH_CANDIDATES, "bash").or_else(|| which("bash", file_exists, env));
    add_profile(&mut out, "bash", "Bash", prog, Vec::new());
    let prog = first_hit(ZSH_CANDIDATES, "zsh").or_else(|| which("zsh", file_exists, env));
    add_profile(&mut out, "zsh", "Zsh", prog, Vec::new());

    // pwsh: fixed locations (incl. the default Windows install dir), then PATH.
    let prog = first_hit(PWSH_CANDIDATES, "pwsh").or_else(|| which("pwsh", file_exists, env));
    add_profile(&mut out, "pwsh", "PowerShell 7", prog, Vec::new());

    // cmd: %COMSPEC% is authoritative when set, else the standard path.
    let prog = env("COMSPEC")
        .filter(|c| file_exists(c))
        .or_else(|| first_hit(CMD_CANDIDATES, "cmd"));
    add_profile(&mut out, "cmd", "Command Prompt", prog, Vec::new());

    out
}

fn basename(p: &str) -> &str {
    p.rsplit(['/', '\\']).next().unwrap_or(p)
}

fn program_matches(profile: &TerminalProfile, want: &str) -> bool {
    let want = want.trim();
    if want.is_empty() {
        return false;
    }
    profile.program == want || basename(&profile.program) == basename(want)
}

/// Pick the profile a new terminal tab should use:
/// 1. $SHELL exactly or by basename (login shell wins on unix),
/// 2. on Windows: pwsh, then cmd,
/// 3. otherwise the first detected profile.
///     (%COMSPEC% is NOT an override: Windows always sets it, so honoring
///     it would out-rank the pwsh preference for every user.)
///
/// None only when nothing was detected.
pub fn pick_default<'a>(
    profiles: &'a [TerminalProfile],
    env: &dyn Fn(&str) -> Option<String>,
) -> Option<&'a TerminalProfile> {
    if profiles.is_empty() {
        return None;
    }
    if let Some(shell) = env("SHELL") {
        if let Some(p) = profiles.iter().find(|p| program_matches(p, &shell)) {
            return Some(p);
        }
    }
    if is_windows(env) {
        for id in ["pwsh", "cmd"] {
            if let Some(p) = profiles.iter().find(|p| p.id == id) {
                return Some(p);
            }
        }
    }
    profiles.first()
}

/// Detect with the real process environment.
pub fn detect_real() -> Vec<TerminalProfile> {
    detect(
        &|p| Path::new(p).is_file(),
        &|k| std::env::var(k).ok(),
    )
}

/// Default with the real process environment.
pub fn pick_default_real(profiles: &[TerminalProfile]) -> Option<&TerminalProfile> {
    pick_default(profiles, &|k| std::env::var(k).ok())
}

/// One profile as the Lua table pyro.term_profiles.* hands out.
pub fn profile_to_lua(
    lua: &mlua::Lua,
    p: &TerminalProfile,
) -> mlua::Result<mlua::Table> {
    let row = lua.create_table()?;
    row.set("id", p.id.as_str())?;
    row.set("name", p.name.as_str())?;
    row.set("program", p.program.as_str())?;
    let args = lua.create_table()?;
    for (i, a) in p.args.iter().enumerate() {
        args.set(i + 1, a.as_str())?;
    }
    row.set("args", args)?;
    Ok(row)
}

/// The detect() list as a Lua array of profile tables.
pub fn to_lua(
    lua: &mlua::Lua,
    profiles: &[TerminalProfile],
) -> mlua::Result<mlua::Table> {
    let out = lua.create_table()?;
    for (i, p) in profiles.iter().enumerate() {
        out.set(i + 1, profile_to_lua(lua, p)?)?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake {
        files: &'static [&'static str],
        vars: Vec<(String, String)>,
    }
    impl Fake {
        fn new(files: &'static [&'static str], vars: &[(&str, &str)]) -> Fake {
            Fake {
                files,
                vars: vars
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            }
        }
        fn probe(&self) -> impl Fn(&str) -> bool + '_ {
            |p| self.files.contains(&p)
        }
        fn env(&self) -> impl Fn(&str) -> Option<String> + '_ {
            |k| self.vars.iter().find(|(kk, _)| kk == k).map(|(_, v)| v.clone())
        }
    }

    fn ids(profiles: &[TerminalProfile]) -> Vec<&str> {
        profiles.iter().map(|p| p.id.as_str()).collect()
    }

    #[test]
    fn detect_unix_order_dedupe_and_default_follows_shell() {
        // bash lives in TWO probed places -> still exactly one bash row,
        // and the highest-preference path wins.
        let fake = Fake::new(
            &["/bin/bash", "/usr/bin/bash", "/usr/bin/zsh"],
            &[("SHELL", "/usr/bin/zsh")],
        );
        let p = detect(&fake.probe(), &fake.env());
        assert_eq!(ids(&p), ["bash", "zsh"]);
        assert_eq!(p[0].program, "/bin/bash", "first candidate wins");
        assert_eq!(p[0].name, "Bash");
        assert_eq!(pick_default(&p, &fake.env()).unwrap().id, "zsh");
    }

    #[test]
    fn default_shell_basename_match_and_unknown_shell_fallback() {
        let fake = Fake::new(&["/bin/bash", "/bin/zsh"], &[("SHELL", "/bin/zsh")]);
        let p = detect(&fake.probe(), &fake.env());
        assert_eq!(pick_default(&p, &fake.env()).unwrap().id, "zsh", "basename match");

        // $SHELL points at a shell we do not profile (fish): fall back to
        // the first detected profile rather than failing.
        let fake2 = Fake::new(&["/usr/bin/zsh", "/bin/bash"], &[("SHELL", "/usr/local/bin/fish")]);
        let p2 = detect(&fake2.probe(), &fake2.env());
        assert_eq!(ids(&p2), ["bash", "zsh"], "stable order");
        assert_eq!(pick_default(&p2, &fake2.env()).unwrap().id, "bash");

        // No $SHELL at all: also the first.
        let fake3 = Fake::new(&["/bin/bash"], &[]);
        let p3 = detect(&fake3.probe(), &fake3.env());
        assert_eq!(pick_default(&p3, &fake3.env()).unwrap().program, "/bin/bash");
    }

    #[test]
    fn detect_windows_comspec_path_scan_and_pwsh_preference() {
        let fake = Fake::new(
            &[
                "C:\\Windows\\System32\\cmd.exe",
                "C:\\Program Files\\PowerShell\\7\\pwsh.exe",
                "C:\\tools\\bin\\bash.exe",
            ],
            &[
                ("OS", "Windows_NT"),
                ("COMSPEC", "C:\\Windows\\System32\\cmd.exe"),
                ("PATH", "C:\\tools\\bin;C:\\Windows\\System32"),
            ],
        );
        let p = detect(&fake.probe(), &fake.env());
        assert_eq!(ids(&p), ["bash", "pwsh", "cmd"]);
        assert_eq!(p[0].program, "C:\\tools\\bin\\bash.exe", "PATH hit (no unix roots)");
        // Windows default prefers pwsh over cmd even though cmd was found.
        assert_eq!(pick_default(&p, &fake.env()).unwrap().id, "pwsh");

        // pwsh gone: cmd takes over as the default.
        let fake2 = Fake::new(
            &["C:\\Windows\\System32\\cmd.exe"],
            &[("OS", "Windows_NT"), ("COMSPEC", "C:\\Windows\\System32\\cmd.exe")],
        );
        let p2 = detect(&fake2.probe(), &fake2.env());
        assert_eq!(ids(&p2), ["cmd"]);
        assert_eq!(pick_default(&p2, &fake2.env()).unwrap().id, "cmd");

        // COMSPEC pointing somewhere unusual still resolves by basename.
        let fake3 = Fake::new(
            &["D:\\Win\\cmd.exe", "C:\\Windows\\System32\\cmd.exe"],
            &[("OS", "Windows_NT"), ("COMSPEC", "D:\\Win\\cmd.exe")],
        );
        let p3 = detect(&fake3.probe(), &fake3.env());
        assert_eq!(p3[0].program, "D:\\Win\\cmd.exe", "COMSPEC is authoritative");
        assert_eq!(pick_default(&p3, &fake3.env()).unwrap().id, "cmd");
    }

    #[test]
    fn empty_host_detects_nothing_and_default_is_none() {
        let fake = Fake::new(&[], &[]);
        let p = detect(&fake.probe(), &fake.env());
        assert!(p.is_empty());
        assert!(pick_default(&p, &fake.env()).is_none());
    }

    #[test]
    fn path_without_entry_or_colon_dirs_is_tolerated() {
        // Empty PATH segments (leading/trailing/double separators) must not
        // produce a ""-prefixed candidate or crash.
        let fake = Fake::new(
            &["/opt/somewhere/zsh"],
            &[("PATH", ":/opt/somewhere::")],
        );
        let p = detect(&fake.probe(), &fake.env());
        assert_eq!(ids(&p), ["zsh"]);
        assert_eq!(p[0].program, "/opt/somewhere/zsh");
    }
}
