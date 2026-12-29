use mlua::prelude::*;
use std::cell::Cell;
use std::collections::HashMap;
use std::path::Path;

const MAX_MANIFEST_INSTRUCTIONS: usize = 500_000;
const HOOK_STEP_INSTRUCTIONS: u32 = 2_000;
const MAX_MANIFEST_MEMORY_BYTES: usize = 1024 * 1024; // 1 MiB

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActivationSpec {
    pub on_command: Vec<String>,
    pub on_key: Vec<String>,
    pub on_filetype: Vec<String>,
    pub on_event: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ManifestCommand {
    pub id: String,
    pub desc: String,
    pub default_key: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluginOrigin {
    Builtin,
    Installed,
    Local,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ManifestPermissions {
    pub net: bool,
    pub ffi: bool,
    pub fs: bool,
    pub process: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum BusVisibility {
    #[default]
    Public,
    Restricted,
    Private,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BusSpec {
    pub publish: Vec<String>,
    pub exports: HashMap<String, BusVisibility>,
    pub subscribe: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BusGrant {
    pub subscriber: String,
    pub topic_pattern: String,
    pub publisher: String,
    pub granted_at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginManifest {
    pub name: String,
    pub version: String,
    pub description: String,
    pub author: String,
    pub min_pyro: Option<String>,
    pub max_pyro: Option<String>,
    pub entry: String,
    pub pnt_entry: Option<String>,
    pub vm: String,
    pub activation: ActivationSpec,
    pub commands: Vec<ManifestCommand>,
    pub themes: Vec<String>,
    pub syntax: Vec<String>,
    pub dependencies: HashMap<String, String>,
    pub permissions: ManifestPermissions,
    pub bus: BusSpec,
    pub standalone: bool,
}

/// Simple `MAJOR.MINOR.PATCH` semver tuple (ignores pre-release/build suffix after `-`/`+`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl SemVer {
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim().trim_start_matches('v').trim_start_matches('V');
        let core = s.split(&['-', '+'][..]).next()?.trim();
        let mut it = core.split('.');
        let major = it.next()?.parse::<u64>().ok()?;
        let minor = it.next().map(|x| x.parse::<u64>().ok()).unwrap_or(Some(0))?;
        let patch = it.next().map(|x| x.parse::<u64>().ok()).unwrap_or(Some(0))?;
        if it.next().is_some() {
            return None;
        }
        Some(Self { major, minor, patch })
    }
}

/// Evaluate whether `actual` satisfies a semver constraint string (`*`, `>=`, `>`, `<=`, `<`, `=`, `^`, `~`, bare version, or comma-separated AND clauses).
pub fn version_satisfies(actual: &str, requirement: &str) -> Result<bool, String> {
    let req = requirement.trim();
    if req.is_empty() || req == "*" {
        return Ok(true);
    }
    let ver = SemVer::parse(actual)
        .ok_or_else(|| format!("invalid actual version: {actual:?}"))?;
    for part in req.split(',') {
        let clause = part.trim();
        if clause.is_empty() || clause == "*" {
            continue;
        }
        let ok = if let Some(rest) = clause.strip_prefix(">=") {
            ver >= SemVer::parse(rest).ok_or_else(|| format!("invalid semver clause: {clause:?}"))?
        } else if let Some(rest) = clause.strip_prefix("<=") {
            ver <= SemVer::parse(rest).ok_or_else(|| format!("invalid semver clause: {clause:?}"))?
        } else if let Some(rest) = clause.strip_prefix('>') {
            ver > SemVer::parse(rest).ok_or_else(|| format!("invalid semver clause: {clause:?}"))?
        } else if let Some(rest) = clause.strip_prefix('<') {
            ver < SemVer::parse(rest).ok_or_else(|| format!("invalid semver clause: {clause:?}"))?
        } else if let Some(rest) = clause.strip_prefix('=') {
            ver == SemVer::parse(rest).ok_or_else(|| format!("invalid semver clause: {clause:?}"))?
        } else if let Some(rest) = clause.strip_prefix('^') {
            let min = SemVer::parse(rest).ok_or_else(|| format!("invalid semver clause: {clause:?}"))?;
            let upper = if min.major > 0 {
                SemVer { major: min.major + 1, minor: 0, patch: 0 }
            } else if min.minor > 0 {
                SemVer { major: 0, minor: min.minor + 1, patch: 0 }
            } else {
                SemVer { major: 0, minor: 0, patch: min.patch + 1 }
            };
            ver >= min && ver < upper
        } else if let Some(rest) = clause.strip_prefix('~') {
            let min = SemVer::parse(rest).ok_or_else(|| format!("invalid semver clause: {clause:?}"))?;
            let upper = SemVer { major: min.major, minor: min.minor + 1, patch: 0 };
            ver >= min && ver < upper
        } else {
            ver == SemVer::parse(clause).ok_or_else(|| format!("invalid semver clause: {clause:?}"))?
        };
        if !ok {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Check all `manifest.dependencies` against `installed` (`name -> version`).
/// Returns human-readable mismatch warnings (empty vec = all satisfied).
pub fn check_dependencies(
    manifest: &PluginManifest,
    installed: &HashMap<String, String>,
) -> Vec<String> {
    let mut warnings = Vec::new();
    let mut names: Vec<&String> = manifest.dependencies.keys().collect();
    names.sort();
    for dep in names {
        let req = &manifest.dependencies[dep];
        match installed.get(dep) {
            None => warnings.push(format!(
                "plugin '{}' missing dependency '{}' ({})",
                manifest.name, dep, req
            )),
            Some(actual) => match version_satisfies(actual, req) {
                Ok(true) => {}
                Ok(false) => warnings.push(format!(
                    "plugin '{}' requires '{}' {} (found {})",
                    manifest.name, dep, req, actual
                )),
                Err(e) => warnings.push(format!(
                    "plugin '{}' invalid dependency spec for '{}': {}",
                    manifest.name, dep, e
                )),
            },
        }
    }
    warnings
}

impl Default for PluginManifest {
    fn default() -> Self {
        Self {
            name: String::new(),
            version: "0.1.0".into(),
            description: String::new(),
            author: String::new(),
            min_pyro: None,
            max_pyro: None,
            entry: "init.moon".into(),
            pnt_entry: None,
            vm: "main".into(),
            activation: ActivationSpec::default(),
            commands: Vec::new(),
            themes: Vec::new(),
            syntax: Vec::new(),
            dependencies: HashMap::new(),
            permissions: ManifestPermissions::default(),
            bus: BusSpec::default(),
            standalone: false,
        }
    }
}

/// Compiles MoonScript manifest source to Lua source without executing it.
fn compile_moon_to_lua(compiler_lua: &Lua, moon_src: &str) -> Result<String, String> {
    let compile_fn: LuaFunction = if let Ok(f) = compiler_lua
        .globals()
        .get::<LuaFunction>("__pyro_moon_to_lua")
    {
        f
    } else {
        let f: LuaFunction = compiler_lua
            .load(
                r#"
                local ms = require("moonscript.base")
                return function(src)
                    local code, err = ms.to_lua(src)
                    if not code then return nil, tostring(err) end
                    return code, nil
                end
                "#,
            )
            .eval()
            .map_err(|e| format!("MoonScript compiler init failed: {e}"))?;
        let _ = compiler_lua.globals().set("__pyro_moon_to_lua", f.clone());
        f
    };

    let (code_opt, err_opt): (Option<String>, Option<String>) = compile_fn
        .call(moon_src)
        .map_err(|e| format!("MoonScript manifest compile error: {e}"))?;
    match code_opt {
        Some(code) => Ok(code),
        None => Err(err_opt.unwrap_or_else(|| "MoonScript manifest syntax error".into())),
    }
}

pub fn with_sandboxed_moon_table<T, F>(
    compiler_lua: &Lua,
    chunk_name: &str,
    moon_src: &str,
    f: F,
) -> Result<T, String>
where
    F: FnOnce(&LuaTable) -> Result<T, String>,
{
    let lua_code = compile_moon_to_lua(compiler_lua, moon_src)?;

    let sandbox = Lua::new_with(mlua::StdLib::NONE, mlua::LuaOptions::default())
        .map_err(|e| format!("Failed to create manifest sandbox: {e}"))?;
    let _ = sandbox.set_memory_limit(MAX_MANIFEST_MEMORY_BYTES);

    let max_ticks = MAX_MANIFEST_INSTRUCTIONS / (HOOK_STEP_INSTRUCTIONS as usize);
    let ticks = Cell::new(0_usize);
    sandbox.set_hook(
        mlua::HookTriggers::new().every_nth_instruction(HOOK_STEP_INSTRUCTIONS),
        move |lua, _| {
            let next = ticks.get() + 1;
            ticks.set(next);
            if next > max_ticks {
                return Err(mlua::Error::RuntimeError(
                    "manifest instruction limit exceeded".into(),
                ));
            }
            if lua.used_memory() > MAX_MANIFEST_MEMORY_BYTES {
                return Err(mlua::Error::MemoryError(
                    "manifest memory limit exceeded".into(),
                ));
            }
            Ok(mlua::VmState::Continue)
        },
    );

    let empty_env = sandbox
        .create_table()
        .map_err(|e| format!("Sandbox env creation failed: {e}"))?;
    let val: LuaValue = sandbox
        .load(&lua_code)
        .set_name(chunk_name)
        .set_environment(empty_env)
        .eval()
        .map_err(|e| format!("Manifest sandbox evaluation failed: {e}"))?;

    let tbl = match val {
        LuaValue::Table(t) => t,
        _ => return Err(format!("{chunk_name} must return a table")),
    };

    f(&tbl)
}

/// Evaluates `pyro-plugin.moon` inside an unprivileged sandbox:
/// - `StdLib::NONE` + empty `_ENV` (blocks `require`, `io`, `os`, `ffi`, `load`, `dofile`, `loadfile`, `debug`, `pyro`)
/// - Instruction count limit (`MAX_MANIFEST_INSTRUCTIONS`) to reject infinite loops
/// - Memory limit (`MAX_MANIFEST_MEMORY_BYTES`) to reject huge table allocations
pub fn parse_plugin_manifest_str(compiler_lua: &Lua, moon_src: &str) -> Result<PluginManifest, String> {
    with_sandboxed_moon_table(compiler_lua, "@pyro-plugin.moon", moon_src, extract_manifest_from_table)
}

pub fn permission_approvals_path(plugins_root: &Path) -> std::path::PathBuf {
    plugins_root.join("local").join("permission_approvals.moon")
}

pub fn load_permission_approvals(
    compiler_lua: &Lua,
    plugins_root: &Path,
) -> HashMap<String, ManifestPermissions> {
    let path = permission_approvals_path(plugins_root);
    let Ok(src) = std::fs::read_to_string(&path) else {
        return HashMap::new();
    };
    with_sandboxed_moon_table(compiler_lua, "@permission_approvals.moon", &src, |tbl| {
        let mut out = HashMap::new();
        for pair in tbl.pairs::<String, LuaTable>() {
            if let Ok((plugin_id, perms_tbl)) = pair {
                let perms = ManifestPermissions {
                    net: perms_tbl.get::<bool>("net").unwrap_or(false),
                    ffi: perms_tbl.get::<bool>("ffi").unwrap_or(false),
                    fs: perms_tbl.get::<bool>("fs").unwrap_or(false),
                    process: perms_tbl.get::<bool>("process").unwrap_or(false),
                };
                out.insert(plugin_id, perms);
            }
        }
        Ok(out)
    })
    .unwrap_or_default()
}

pub fn save_permission_approvals(
    plugins_root: &Path,
    approvals: &HashMap<String, ManifestPermissions>,
) -> Result<(), String> {
    let path = permission_approvals_path(plugins_root);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut keys: Vec<&String> = approvals.keys().collect();
    keys.sort();
    let mut out = String::from("-- Managed by pyro (high-risk plugin permission approvals)\n{\n");
    for k in keys {
        let p = &approvals[k];
        let esc = k.replace('\\', "\\\\").replace('"', "\\\"");
        out.push_str(&format!(
            "  [\"{esc}\"]: {{ ffi: {}, process: {}, net: {}, fs: {} }}\n",
            p.ffi, p.process, p.net, p.fs
        ));
    }
    out.push_str("}\n");
    std::fs::write(&path, out).map_err(|e| e.to_string())
}

pub fn parse_plugin_manifest_moon(compiler_lua: &Lua, path: &Path) -> Result<PluginManifest, String> {
    let src = std::fs::read_to_string(path)
        .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    parse_plugin_manifest_str(compiler_lua, &src)
}

fn read_str_list(tbl: &LuaTable, key: &str) -> Result<Vec<String>, String> {
    let Ok(val) = tbl.get::<LuaValue>(key) else {
        return Ok(Vec::new());
    };
    match val {
        LuaValue::Nil => Ok(Vec::new()),
        LuaValue::Table(arr) => {
            let mut out = Vec::new();
            for pair in arr.sequence_values::<LuaValue>() {
                match pair.map_err(|e| e.to_string())? {
                    LuaValue::String(s) => out.push(s.to_str().map_err(|e| e.to_string())?.to_string()),
                    _ => return Err(format!("Manifest field '{key}' must contain only strings")),
                }
            }
            Ok(out)
        }
        _ => Err(format!("Manifest field '{key}' must be a list of strings")),
    }
}

fn read_opt_string(tbl: &LuaTable, key: &str) -> Result<Option<String>, String> {
    match tbl.get::<LuaValue>(key).map_err(|e| e.to_string())? {
        LuaValue::Nil => Ok(None),
        LuaValue::String(s) => {
            let st = s.to_str().map_err(|e| e.to_string())?.trim().to_string();
            if st.is_empty() {
                Ok(None)
            } else {
                Ok(Some(st))
            }
        }
        _ => Err(format!("Manifest field '{key}' must be a string")),
    }
}

fn extract_manifest_from_table(tbl: &LuaTable) -> Result<PluginManifest, String> {
    let mut m = PluginManifest::default();
    let name = read_opt_string(tbl, "name")?
        .ok_or_else(|| "Manifest missing required 'name' string".to_string())?;
    m.name = name;
    if let Some(v) = read_opt_string(tbl, "version")? {
        m.version = v;
    }
    if let Some(d) = read_opt_string(tbl, "description")? {
        m.description = d;
    }
    if let Some(a) = read_opt_string(tbl, "author")? {
        m.author = a;
    }
    m.min_pyro = read_opt_string(tbl, "min_pyro")?;
    m.max_pyro = read_opt_string(tbl, "max_pyro")?;
    if let Some(e) = read_opt_string(tbl, "entry")? {
        m.entry = e;
    }
    m.pnt_entry = read_opt_string(tbl, "pnt_entry")?;
    if let Some(vm) = read_opt_string(tbl, "vm")? {
        match vm.as_str() {
            "main" | "pnt" | "both" => m.vm = vm,
            _ => return Err(format!("Invalid manifest 'vm' value '{vm}'")),
        }
    }

    if let Ok(LuaValue::Table(act)) = tbl.get::<LuaValue>("activation") {
        m.activation.on_command = read_str_list(&act, "on_command")?;
        m.activation.on_key = read_str_list(&act, "on_key")?;
        m.activation.on_filetype = read_str_list(&act, "on_filetype")?;
        m.activation.on_event = read_str_list(&act, "on_event")?;
    }

    if let Ok(LuaValue::Table(cmds)) = tbl.get::<LuaValue>("commands") {
        for item in cmds.sequence_values::<LuaValue>() {
            let LuaValue::Table(ct) = item.map_err(|e| e.to_string())? else {
                return Err("Manifest 'commands' entries must be tables".into());
            };
            let id = read_opt_string(&ct, "id")?
                .ok_or_else(|| "Manifest command missing 'id'".to_string())?;
            let desc = read_opt_string(&ct, "desc")?.unwrap_or_default();
            let default_key = read_opt_string(&ct, "default_key")?;
            m.commands.push(ManifestCommand {
                id,
                desc,
                default_key,
            });
        }
    }

    m.themes = read_str_list(tbl, "themes")?;
    m.syntax = read_str_list(tbl, "syntax")?;

    if let Ok(LuaValue::Table(deps)) = tbl.get::<LuaValue>("dependencies") {
        for pair in deps.pairs::<LuaValue, LuaValue>() {
            let (k, v) = pair.map_err(|e| e.to_string())?;
            let (LuaValue::String(ks), LuaValue::String(vs)) = (k, v) else {
                return Err("Manifest 'dependencies' must map string -> string".into());
            };
            m.dependencies.insert(
                ks.to_str().map_err(|e| e.to_string())?.to_string(),
                vs.to_str().map_err(|e| e.to_string())?.to_string(),
            );
        }
    }

    if let Ok(LuaValue::Table(perms)) = tbl.get::<LuaValue>("permissions") {
        m.permissions.net = perms.get::<bool>("net").unwrap_or(false);
        m.permissions.ffi = perms.get::<bool>("ffi").unwrap_or(false);
        m.permissions.fs = perms.get::<bool>("fs").unwrap_or(false);
        m.permissions.process = perms.get::<bool>("process").unwrap_or(false);
    }

    if let Ok(LuaValue::Table(bus)) = tbl.get::<LuaValue>("bus") {
        m.bus.publish = read_str_list(&bus, "publish")?;
        m.bus.subscribe = read_str_list(&bus, "subscribe")?;
        if let Ok(LuaValue::Table(exports)) = bus.get::<LuaValue>("exports") {
            for pair in exports.pairs::<LuaValue, LuaValue>() {
                let (k, v) = pair.map_err(|e| e.to_string())?;
                let (LuaValue::String(ks), LuaValue::String(vs)) = (k, v) else {
                    return Err("Manifest 'bus.exports' must map string -> visibility string".into());
                };
                let pat = ks.to_str().map_err(|e| e.to_string())?.to_string();
                let vis_s = vs.to_str().map_err(|e| e.to_string())?;
                let vis = match vis_s.as_ref() {
                    "public" => BusVisibility::Public,
                    "restricted" => BusVisibility::Restricted,
                    "private" => BusVisibility::Private,
                    other => {
                        return Err(format!(
                            "Invalid bus.exports visibility '{other}' for '{pat}'"
                        ))
                    }
                };
                m.bus.exports.insert(pat, vis);
            }
        }
    }

    m.standalone = match tbl.get::<LuaValue>("standalone").map_err(|e| e.to_string())? {
        LuaValue::Nil => false,
        LuaValue::Boolean(b) => b,
        _ => return Err("Manifest field 'standalone' must be a boolean".into()),
    };

    Ok(m)
}

pub fn bus_grants_path(plugins_root: &Path) -> std::path::PathBuf {
    plugins_root.join("local").join("grants.moon")
}

pub fn load_bus_grants(compiler_lua: &Lua, plugins_root: &Path) -> Vec<BusGrant> {
    let path = bus_grants_path(plugins_root);
    let Ok(src) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    with_sandboxed_moon_table(compiler_lua, "@grants.moon", &src, |tbl| {
        let mut out = Vec::new();
        for item in tbl.sequence_values::<LuaTable>() {
            if let Ok(gt) = item {
                let subscriber = gt.get::<String>("subscriber").unwrap_or_default();
                let topic_pattern = gt.get::<String>("topic_pattern").unwrap_or_default();
                let publisher = gt.get::<String>("publisher").unwrap_or_default();
                let granted_at = gt.get::<u64>("granted_at").unwrap_or(0);
                if !subscriber.is_empty() && !topic_pattern.is_empty() && !publisher.is_empty() {
                    out.push(BusGrant {
                        subscriber,
                        topic_pattern,
                        publisher,
                        granted_at,
                    });
                }
            }
        }
        Ok(out)
    })
    .unwrap_or_default()
}

pub fn save_bus_grants(plugins_root: &Path, grants: &[BusGrant]) -> Result<(), String> {
    let path = bus_grants_path(plugins_root);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let mut out = String::from("-- Managed by pyro (bus subscription grants)\n{\n");
    for g in grants {
        out.push_str(&format!(
            "  {{ subscriber: \"{}\", topic_pattern: \"{}\", publisher: \"{}\", granted_at: {} }}\n",
            esc(&g.subscriber),
            esc(&g.topic_pattern),
            esc(&g.publisher),
            g.granted_at
        ));
    }
    out.push_str("}\n");
    std::fs::write(&path, out).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lua_vm::register_moonscript_on;

    fn make_compiler_lua() -> Lua {
        let lua = unsafe { Lua::unsafe_new() };
        register_moonscript_on(&lua).unwrap();
        lua
    }

    #[test]
    fn test_manifest_sandbox_valid_parse() {
        let compiler = make_compiler_lua();
        let src = r#"
        {
          name: "bloomberg_lite"
          version: "0.3.0"
          description: "Market terminal"
          min_pyro: "0.5.70"
          entry: "init.moon"
          vm: "both"
          activation: {
            on_command: {"bloomberg:open"}
            on_key: {"Ctrl+Alt+B"}
          }
          commands: {
            { id: "bloomberg:open", desc: "Open Market Terminal", default_key: "Ctrl+Alt+B" }
          }
          permissions: {
            net: true
            ffi: false
          }
        }
        "#;
        let m = parse_plugin_manifest_str(&compiler, src).unwrap();
        assert_eq!(m.name, "bloomberg_lite");
        assert_eq!(m.version, "0.3.0");
        assert_eq!(m.vm, "both");
        assert_eq!(m.activation.on_command, vec!["bloomberg:open"]);
        assert_eq!(m.commands.len(), 1);
        assert_eq!(m.commands[0].default_key.as_deref(), Some("Ctrl+Alt+B"));
        assert!(m.permissions.net);
        assert!(!m.permissions.ffi);
        assert!(!m.standalone);
    }

    #[test]
    fn test_manifest_standalone_flag() {
        let compiler = make_compiler_lua();

        let default_m = parse_plugin_manifest_str(&compiler, "{ name: 'a' }").unwrap();
        assert!(!default_m.standalone);

        let true_m = parse_plugin_manifest_str(&compiler, "{ name: 'b', standalone: true }").unwrap();
        assert!(true_m.standalone);

        let false_m = parse_plugin_manifest_str(&compiler, "{ name: 'c', standalone: false }").unwrap();
        assert!(!false_m.standalone);

        assert!(parse_plugin_manifest_str(&compiler, "{ name: 'd', standalone: 'yes' }").is_err());
    }

    #[test]
    fn test_manifest_sandbox_rejects_infinite_loop_huge_table_and_forbidden_apis() {
        let compiler = make_compiler_lua();

        // 1. Infinite loop
        let inf_loop = "x = 0\nwhile true\n  x += 1\n{ name: 'evil' }";
        assert!(parse_plugin_manifest_str(&compiler, inf_loop).is_err());

        // 2. Huge table / memory bomb
        let mem_bomb = "t = {}\nfor i = 1, 500000\n  t[i] = 'payload_' .. i .. '_padding_0123456789abcdef'\n{ name: 'bomb' }";
        assert!(parse_plugin_manifest_str(&compiler, mem_bomb).is_err());

        // 3. Forbidden APIs
        for snippet in [
            "ffi = require('ffi')\n{ name: 'bad' }",
            "os.execute('echo hi')\n{ name: 'bad' }",
            "io.open('/etc/passwd', 'r')\n{ name: 'bad' }",
            "f = load('return 1')\n{ name: 'bad' }",
            "dofile('x.lua')\n{ name: 'bad' }",
            "debug.getregistry()\n{ name: 'bad' }",
            "pyro.command('x', (-> nil), 'bad')\n{ name: 'bad' }",
        ] {
            assert!(
                parse_plugin_manifest_str(&compiler, snippet).is_err(),
                "expected forbidden API manifest to fail: {snippet}"
            );
        }
    }

    #[test]
    fn test_semver_version_satisfies_and_check_dependencies() {
        assert!(version_satisfies("0.9.7", "*").unwrap());
        assert!(version_satisfies("0.9.7", ">=0.9.6").unwrap());
        assert!(!version_satisfies("0.9.5", ">=0.9.6").unwrap());
        assert!(version_satisfies("0.9.7", "^0.9.0").unwrap());
        assert!(!version_satisfies("0.10.0", "^0.9.0").unwrap());
        assert!(version_satisfies("1.4.2", "^1.2.0").unwrap());
        assert!(!version_satisfies("2.0.0", "^1.2.0").unwrap());
        assert!(version_satisfies("0.9.9", "~0.9.1").unwrap());
        assert!(!version_satisfies("0.10.0", "~0.9.1").unwrap());
        assert!(version_satisfies("0.9.7", ">=0.9.0, <1.0.0").unwrap());
        assert!(!version_satisfies("1.0.0", ">=0.9.0, <1.0.0").unwrap());
        assert!(version_satisfies("v0.9.7-rc1", "=0.9.7").unwrap());
        assert!(version_satisfies("0.9.7", "bad").is_err());

        let mut m = PluginManifest::default();
        m.name = "adm".into();
        m.dependencies.insert("core_ui".into(), ">=1.0.0".into());
        m.dependencies.insert("missing_pkg".into(), "^0.2.0".into());
        let mut installed = HashMap::new();
        installed.insert("core_ui".into(), "0.9.0".into());
        let warns = check_dependencies(&m, &installed);
        assert_eq!(warns.len(), 2);
        assert!(warns.iter().any(|w| w.contains("core_ui")));
        assert!(warns.iter().any(|w| w.contains("missing_pkg")));

        installed.insert("core_ui".into(), "1.2.0".into());
        installed.insert("missing_pkg".into(), "0.2.5".into());
        assert!(check_dependencies(&m, &installed).is_empty());
    }
}
