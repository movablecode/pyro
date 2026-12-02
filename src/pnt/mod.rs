pub mod bus;
pub mod value;

use crate::lua_vm::register_moonscript_on;
use mlua::prelude::*;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::task::LocalSet;
use value::NetValue;

const MAX_UI_QUEUE: usize = 16_384;
const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Packet framing strategy handled in Rust before dispatching to PNT LuaJIT VM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FramingMode {
    Raw,
    Line,
    LengthU16,
    LengthU32,
}

impl FramingMode {
    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "line" | "lines" => Self::Line,
            "u16" | "length_u16" => Self::LengthU16,
            "u32" | "length_u32" => Self::LengthU32,
            _ => Self::Raw,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PntAuditStats {
    pub ledger_plugins: usize,
    pub ledger_conns: usize,
    pub handlers_count: usize,
    pub writers_count: usize,
    pub registry_int_keys: usize,
    pub plugin_envs_count: usize,
}

pub(crate) const SHARED_GLOBALS_RO_LUA: &str = r#"
do
    local function make_ro(tbl, name)
        if type(tbl) ~= "table" then return tbl end
        local proxies = {}
        return setmetatable({}, {
            __index = function(_, k)
                local v = tbl[k]
                if type(v) == "table" and name == "pyro" then
                    if not proxies[k] then
                        proxies[k] = make_ro(v, name .. "." .. tostring(k))
                    end
                    return proxies[k]
                end
                return v
            end,
            __newindex = function(_, k)
                error("attempt to modify read-only shared global '" .. name .. "." .. tostring(k) .. "'", 2)
            end,
            __metatable = false,
        })
    end

    local ro_subtables = {}
    for _, k in ipairs({"pyro", "string", "table", "math", "bit", "jit", "coroutine", "os", "io", "debug"}) do
        if type(_G[k]) == "table" then
            ro_subtables[k] = make_ro(_G[k], k)
        end
    end

    local shared_ro = setmetatable({}, {
        __index = function(_, k)
            if ro_subtables[k] ~= nil then
                return ro_subtables[k]
            end
            return _G[k]
        end,
        __newindex = function(_, k)
            error("attempt to modify read-only shared global '" .. tostring(k) .. "'", 2)
        end,
        __metatable = false,
    })

    __pyro_shared_ro = shared_ro
    function __pyro_new_plugin_env()
        return setmetatable({}, { __index = shared_ro })
    end
end
"#;

pub(crate) fn count_lua_registry_int_keys(lua: &Lua) -> usize {
    lua.load(
        r#"
        local r = debug.getregistry()
        local n = 0
        for k, _ in pairs(r) do
            if type(k) == "number" then n = n + 1 end
        end
        return n
        "#,
    )
    .eval::<usize>()
    .unwrap_or(0)
}

pub enum PntCommand {
    Connect {
        conn_id: u64,
        plugin_id: String,
        host: String,
        port: u16,
        framing: FramingMode,
        script: Option<String>,
        is_moon: bool,
        config: NetValue,
    },
    LoadPlugin {
        plugin_id: String,
        dir: std::path::PathBuf,
        entry_path: std::path::PathBuf,
        is_moon: bool,
        ack: Option<std::sync::mpsc::SyncSender<Result<(), String>>>,
    },
    Send {
        conn_id: u64,
        data: Vec<u8>,
    },
    Close {
        conn_id: u64,
    },
    #[allow(dead_code)]
    ReleaseAll {
        plugin_id: String,
        ack: Option<std::sync::mpsc::SyncSender<()>>,
    },
    #[allow(dead_code)]
    InspectStats {
        reply: std::sync::mpsc::SyncSender<PntAuditStats>,
    },
    Shutdown,
}

pub type WakeCallback = Arc<dyn Fn() + Send + Sync>;

/// Handle to the lazily-spawned Pyro Network Thread (PNT).
pub struct PntHandle {
    cmd_tx: UnboundedSender<PntCommand>,
    ui_queue: Arc<Mutex<VecDeque<(String, NetValue)>>>,
    wake_pending: Arc<AtomicBool>,
    wake_cb: WakeCallback,
    join: Option<JoinHandle<()>>,
}

impl PntHandle {
    fn spawn(wake_cb: WakeCallback) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let ui_queue = Arc::new(Mutex::new(VecDeque::new()));
        let wake_pending = Arc::new(AtomicBool::new(false));

        let q_c = ui_queue.clone();
        let wp_c = wake_pending.clone();
        let wc_c = wake_cb.clone();
        let tx_c = cmd_tx.clone();

        let join = std::thread::Builder::new()
            .name("pyro-pnt".into())
            .spawn(move || {
                run_pnt_thread(cmd_rx, tx_c, q_c, wp_c, wc_c);
            })
            .expect("failed to spawn pyro-pnt thread");

        Self {
            cmd_tx,
            ui_queue,
            wake_pending,
            wake_cb,
            join: Some(join),
        }
    }

    pub fn send_cmd(&self, cmd: PntCommand) {
        let _ = self.cmd_tx.send(cmd);
    }

    pub fn publish_from_ui(&self, topic: String, val: NetValue) {
        push_ui_event(&self.ui_queue, &self.wake_pending, &self.wake_cb, topic, val);
    }

    pub fn drain_ui_events(&self) -> Vec<(String, NetValue)> {
        self.wake_pending.store(false, Ordering::Release);
        let mut q = self.ui_queue.lock().unwrap();
        q.drain(..).collect()
    }
}

impl Drop for PntHandle {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(PntCommand::Shutdown);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

/// On-Demand Lazy PNT Manager: holds `None` until `pyro.net.*` or `pyro.bus.*` is first invoked.
pub struct PntManager {
    handle: Option<PntHandle>,
    next_conn_id: u64,
    wake_cb: WakeCallback,
}

impl PntManager {
    pub fn new(wake_cb: WakeCallback) -> Self {
        Self {
            handle: None,
            next_conn_id: 1,
            wake_cb,
        }
    }

    pub fn set_wake_callback(&mut self, wake_cb: WakeCallback) {
        self.wake_cb = wake_cb.clone();
        if let Some(h) = &mut self.handle {
            h.wake_cb = wake_cb;
        }
    }

    /// Returns `true` only if a plugin has already triggered PNT lazy initialization.
    pub fn is_active(&self) -> bool {
        self.handle.is_some()
    }

    /// Lazily spawns the PNT OS thread, `tokio` `current_thread` runtime, and PNT LuaJIT VM.
    pub fn ensure_pnt(&mut self) -> &PntHandle {
        if self.handle.is_none() {
            self.handle = Some(PntHandle::spawn(self.wake_cb.clone()));
        }
        self.handle.as_ref().unwrap()
    }

    pub fn alloc_conn_id(&mut self) -> u64 {
        let id = self.next_conn_id;
        self.next_conn_id += 1;
        id
    }

    #[allow(dead_code)]
    pub fn release_plugin_sync(&self, plugin_id: &str) {
        if let Some(h) = &self.handle {
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            h.send_cmd(PntCommand::ReleaseAll {
                plugin_id: plugin_id.to_string(),
                ack: Some(tx),
            });
            let _ = rx.recv();
        }
    }

    #[allow(dead_code)]
    pub fn inspect_stats(&self) -> PntAuditStats {
        if let Some(h) = &self.handle {
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            h.send_cmd(PntCommand::InspectStats { reply: tx });
            rx.recv().unwrap_or_default()
        } else {
            PntAuditStats::default()
        }
    }

    pub fn drain_ui_events(&self) -> Vec<(String, NetValue)> {
        match &self.handle {
            Some(h) => h.drain_ui_events(),
            None => Vec::new(),
        }
    }
}

fn push_ui_event(
    ui_queue: &Arc<Mutex<VecDeque<(String, NetValue)>>>,
    wake_pending: &Arc<AtomicBool>,
    wake_cb: &WakeCallback,
    topic: String,
    val: NetValue,
) {
    {
        let mut q = ui_queue.lock().unwrap();
        if q.len() >= MAX_UI_QUEUE {
            q.pop_front();
        }
        q.push_back((topic, val));
    }
    if wake_pending
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        wake_cb();
    }
}

#[derive(Default)]
struct Ledger {
    conns: HashSet<u64>,
}

struct ConnCallbacks {
    plugin_id: String,
    on_connect: Option<LuaRegistryKey>,
    on_receive: Option<LuaRegistryKey>,
    on_close: Option<LuaRegistryKey>,
    config: LuaRegistryKey,
    abort: Option<tokio::task::AbortHandle>,
}

fn ledger_insert_conn(ledgers: &Rc<RefCell<HashMap<String, Ledger>>>, plugin_id: &str, conn_id: u64) {
    ledgers
        .borrow_mut()
        .entry(plugin_id.to_string())
        .or_default()
        .conns
        .insert(conn_id);
}

fn ledger_remove_conn(ledgers: &Rc<RefCell<HashMap<String, Ledger>>>, plugin_id: &str, conn_id: u64) {
    let mut map = ledgers.borrow_mut();
    if let Some(ledger) = map.get_mut(plugin_id) {
        ledger.conns.remove(&conn_id);
        if ledger.conns.is_empty() {
            map.remove(plugin_id);
        }
    }
}

fn get_or_create_pnt_env(
    lua: &Lua,
    plugin_envs: &Rc<RefCell<HashMap<String, LuaRegistryKey>>>,
    plugin_id: &str,
) -> LuaResult<LuaTable> {
    if let Some(key) = plugin_envs.borrow().get(plugin_id) {
        if let Ok(tbl) = lua.registry_value::<LuaTable>(key) {
            return Ok(tbl);
        }
    }
    let make_fn: LuaFunction = lua.globals().get("__pyro_new_plugin_env")?;
    let env: LuaTable = make_fn.call(())?;
    let key = lua.create_registry_value(&env)?;
    plugin_envs.borrow_mut().insert(plugin_id.to_string(), key);
    Ok(env)
}

pub(crate) fn load_scoped_module_in_env(
    lua: &Lua,
    plugin_id: &str,
    plugin_dir: &std::path::Path,
    mod_name: &str,
    env: &LuaTable,
) -> LuaResult<Option<LuaValue>> {
    let pkg: LuaTable = lua.globals().get("package")?;
    let loaded: LuaTable = pkg.get("loaded")?;
    let cache_key = format!("{plugin_id}::{mod_name}");
    if let Ok(existing) = loaded.get::<LuaValue>(cache_key.as_str()) {
        if !existing.is_nil() {
            return Ok(Some(existing));
        }
    }

    let rel = mod_name.replace('.', "/");
    let candidates = [
        (plugin_dir.join(format!("{rel}.moon")), true),
        (plugin_dir.join(format!("{rel}/init.moon")), true),
        (plugin_dir.join(format!("lib/{rel}.moon")), true),
        (plugin_dir.join(format!("{rel}.lua")), false),
        (plugin_dir.join(format!("{rel}/init.lua")), false),
        (plugin_dir.join(format!("lib/{rel}.lua")), false),
    ];

    for (cand, is_moon) in candidates {
        if !cand.is_file() {
            continue;
        }
        let src = std::fs::read_to_string(&cand)
            .map_err(|e| LuaError::RuntimeError(format!("Failed to read {}: {e}", cand.display())))?;
        let chunk_name = format!("@{}", cand.display());
        let val: LuaValue = if is_moon {
            let ms: LuaTable = lua.load("return require('moonscript.base')").eval()?;
            let loadstring: LuaFunction = ms.get("loadstring")?;
            let (fn_opt, err_opt): (Option<LuaFunction>, Option<String>) =
                loadstring.call((src, chunk_name))?;
            let func = fn_opt.ok_or_else(|| {
                LuaError::RuntimeError(err_opt.unwrap_or_else(|| "MoonScript compile error".into()))
            })?;
            func.set_environment(env.clone())?;
            func.call(())?
        } else {
            lua.load(&src)
                .set_name(&chunk_name)
                .set_environment(env.clone())
                .eval()?
        };
        let stored = if val.is_nil() {
            LuaValue::Boolean(true)
        } else {
            val
        };
        loaded.set(cache_key, stored.clone())?;
        return Ok(Some(stored));
    }

    Ok(None)
}

pub(crate) fn install_scoped_require(
    lua: &Lua,
    plugin_id: &str,
    plugin_dir: &std::path::Path,
    env: &LuaTable,
) -> LuaResult<()> {
    let pid = plugin_id.to_string();
    let dir = plugin_dir.to_path_buf();
    let env_c = env.clone();
    let req_fn = lua.create_function(move |lua, mod_name: String| {
        if let Some(v) = load_scoped_module_in_env(lua, &pid, &dir, &mod_name, &env_c)? {
            return Ok(v);
        }
        let global_req: LuaFunction = lua.globals().get("require")?;
        global_req.call::<LuaValue>(mod_name)
    })?;
    env.set("require", req_fn)
}

pub(crate) fn clear_scoped_package_loaded(lua: &Lua, plugin_id: &str) {
    let prefix = format!("{plugin_id}::");
    if let Ok(pkg) = lua.globals().get::<LuaTable>("package") {
        if let Ok(loaded) = pkg.get::<LuaTable>("loaded") {
            let mut to_remove = Vec::new();
            for pair in loaded.pairs::<LuaValue, LuaValue>() {
                if let Ok((LuaValue::String(k), _)) = pair {
                    if let Ok(ks) = k.to_str() {
                        if ks.starts_with(&prefix) {
                            to_remove.push(ks.to_string());
                        }
                    }
                }
            }
            for k in to_remove {
                let _ = loaded.set(k, LuaValue::Nil);
            }
        }
    }
}

fn release_all_for_plugin(
    plugin_id: &str,
    ledgers: &Rc<RefCell<HashMap<String, Ledger>>>,
    writers: &Rc<RefCell<HashMap<u64, UnboundedSender<Vec<u8>>>>>,
    handlers: &Rc<RefCell<HashMap<u64, ConnCallbacks>>>,
    plugin_envs: &Rc<RefCell<HashMap<String, LuaRegistryKey>>>,
    deactivate_hooks: &Rc<RefCell<HashMap<String, LuaRegistryKey>>>,
    lua: &Lua,
) {
    if let Some(hook_key) = deactivate_hooks.borrow_mut().remove(plugin_id) {
        if let Ok(f) = lua.registry_value::<LuaFunction>(&hook_key) {
            invoke_pnt_callback(plugin_id, "on_deactivate", &f, ());
        }
        let _ = lua.remove_registry_value(hook_key);
    }
    let conns: Vec<u64> = {
        let mut map = ledgers.borrow_mut();
        map.remove(plugin_id)
            .map(|l| l.conns.into_iter().collect())
            .unwrap_or_default()
    };
    for conn_id in conns {
        writers.borrow_mut().remove(&conn_id);
        if let Some(cb) = handlers.borrow_mut().remove(&conn_id) {
            if let Some(abort) = cb.abort {
                abort.abort();
            }
            if let Some(k) = cb.on_connect {
                let _ = lua.remove_registry_value(k);
            }
            if let Some(k) = cb.on_receive {
                let _ = lua.remove_registry_value(k);
            }
            if let Some(k) = cb.on_close {
                let _ = lua.remove_registry_value(k);
            }
            let _ = lua.remove_registry_value(cb.config);
        }
    }
    if let Some(env_key) = plugin_envs.borrow_mut().remove(plugin_id) {
        let _ = lua.remove_registry_value(env_key);
    }
    clear_scoped_package_loaded(lua, plugin_id);
    lua.expire_registry_values();
}

fn run_pnt_thread(
    mut cmd_rx: UnboundedReceiver<PntCommand>,
    cmd_tx: UnboundedSender<PntCommand>,
    ui_queue: Arc<Mutex<VecDeque<(String, NetValue)>>>,
    wake_pending: Arc<AtomicBool>,
    wake_cb: WakeCallback,
) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("failed to create tokio current_thread runtime for PNT");

    let lua = unsafe { Lua::unsafe_new() };
    let _ = register_moonscript_on(&lua);
    let _ = lua
        .load(
            r#"
            local ok, ffi = pcall(require, "ffi")
            if ok then __FFI = ffi end
            pyro = pyro or {}
            pyro.net = pyro.net or {}
            pyro.bus = pyro.bus or {}
            "#,
        )
        .exec();

    // Register PNT-side `pyro.bus.publish(topic, val)` and `pyro.net.send/close`
    let q_c = ui_queue.clone();
    let wp_c = wake_pending.clone();
    let wc_c = wake_cb.clone();
    if let Ok(pyro_tbl) = lua.globals().get::<LuaTable>("pyro") {
        if let Ok(bus_tbl) = pyro_tbl.get::<LuaTable>("bus") {
            let _ = bus_tbl.set(
                "publish",
                lua.create_function(move |_, (topic, val): (String, LuaValue)| {
                    let nv = NetValue::from_lua(val)?;
                    push_ui_event(&q_c, &wp_c, &wc_c, topic, nv);
                    Ok(())
                })
                .unwrap(),
            );
        }
        if let Ok(net_tbl) = pyro_tbl.get::<LuaTable>("net") {
            let tx_s = cmd_tx.clone();
            let _ = net_tbl.set(
                "send",
                lua.create_function(move |_, (conn_id, data): (u64, LuaString)| {
                    let _ = tx_s.send(PntCommand::Send {
                        conn_id,
                        data: data.as_bytes().to_vec(),
                    });
                    Ok(true)
                })
                .unwrap(),
            );
            let tx_c = cmd_tx.clone();
            let _ = net_tbl.set(
                "close",
                lua.create_function(move |_, conn_id: u64| {
                    let _ = tx_c.send(PntCommand::Close { conn_id });
                    Ok(true)
                })
                .unwrap(),
            );
        }
    }

    let _ = lua.load(SHARED_GLOBALS_RO_LUA).exec();

    let lua_rc = Rc::new(lua);
    let ledgers: Rc<RefCell<HashMap<String, Ledger>>> = Rc::new(RefCell::new(HashMap::new()));
    let writers: Rc<RefCell<HashMap<u64, UnboundedSender<Vec<u8>>>>> =
        Rc::new(RefCell::new(HashMap::new()));
    let handlers: Rc<RefCell<HashMap<u64, ConnCallbacks>>> =
        Rc::new(RefCell::new(HashMap::new()));
    let plugin_envs: Rc<RefCell<HashMap<String, LuaRegistryKey>>> =
        Rc::new(RefCell::new(HashMap::new()));
    let deactivate_hooks: Rc<RefCell<HashMap<String, LuaRegistryKey>>> =
        Rc::new(RefCell::new(HashMap::new()));

    let local = LocalSet::new();
    local.block_on(&rt, async move {
        while let Some(cmd) = cmd_rx.recv().await {
            match cmd {
                PntCommand::Shutdown => {
                    #[cfg(debug_assertions)]
                    {
                        let remaining = ledgers.borrow();
                        for (pid, l) in remaining.iter() {
                            if !l.conns.is_empty() {
                                eprintln!(
                                    "[pnt-leak-audit] plugin '{pid}' still holds {} open connections at shutdown",
                                    l.conns.len()
                                );
                            }
                        }
                    }
                    break;
                }
                PntCommand::InspectStats { reply } => {
                    lua_rc.expire_registry_values();
                    let l_map = ledgers.borrow();
                    let ledger_plugins = l_map.len();
                    let ledger_conns = l_map.values().map(|l| l.conns.len()).sum();
                    let stats = PntAuditStats {
                        ledger_plugins,
                        ledger_conns,
                        handlers_count: handlers.borrow().len(),
                        writers_count: writers.borrow().len(),
                        registry_int_keys: count_lua_registry_int_keys(&lua_rc),
                        plugin_envs_count: plugin_envs.borrow().len(),
                    };
                    let _ = reply.send(stats);
                }
                PntCommand::ReleaseAll { plugin_id, ack } => {
                    release_all_for_plugin(
                        &plugin_id,
                        &ledgers,
                        &writers,
                        &handlers,
                        &plugin_envs,
                        &deactivate_hooks,
                        &lua_rc,
                    );
                    if let Some(tx) = ack {
                        let _ = tx.send(());
                    }
                }
                PntCommand::LoadPlugin {
                    plugin_id,
                    dir,
                    entry_path,
                    is_moon,
                    ack,
                } => {
                    let res = (|| -> Result<(), String> {
                        let env = get_or_create_pnt_env(&lua_rc, &plugin_envs, &plugin_id)
                            .map_err(|e| e.to_string())?;
                        install_scoped_require(&lua_rc, &plugin_id, &dir, &env)
                            .map_err(|e| e.to_string())?;
                        let src = std::fs::read_to_string(&entry_path).map_err(|e| e.to_string())?;
                        let chunk_name = format!("@{}", entry_path.display());
                        let ret_val: LuaValue = if is_moon {
                            let ms: LuaTable = lua_rc
                                .load("return require('moonscript.base')")
                                .eval()
                                .map_err(|e| e.to_string())?;
                            let loadstring: LuaFunction =
                                ms.get("loadstring").map_err(|e| e.to_string())?;
                            let (fn_opt, err_opt): (Option<LuaFunction>, Option<String>) =
                                loadstring.call((src, chunk_name)).map_err(|e| e.to_string())?;
                            let func = fn_opt.ok_or_else(|| {
                                err_opt.unwrap_or_else(|| "MoonScript compile error".into())
                            })?;
                            func.set_environment(env.clone())
                                .map_err(|e| e.to_string())?;
                            func.call(()).map_err(|e| e.to_string())?
                        } else {
                            lua_rc
                                .load(&src)
                                .set_name(&chunk_name)
                                .set_environment(env.clone())
                                .eval()
                                .map_err(|e| e.to_string())?
                        };
                        let hook_fn: Option<LuaFunction> = match ret_val {
                            LuaValue::Table(tbl) => tbl.get::<LuaFunction>("on_deactivate").ok(),
                            _ => None,
                        }
                        .or_else(|| env.get::<LuaFunction>("on_deactivate").ok());
                        if let Some(f) = hook_fn {
                            if let Ok(key) = lua_rc.create_registry_value(f) {
                                deactivate_hooks.borrow_mut().insert(plugin_id.clone(), key);
                            }
                        }
                        Ok(())
                    })();
                    if let Err(ref e) = res {
                        eprintln!("[pyro-plugin:{plugin_id}] PNT LoadPlugin error:\n{e}");
                    }
                    if let Some(tx) = ack {
                        let _ = tx.send(res);
                    }
                }
                PntCommand::Send { conn_id, data } => {
                    if let Some(w) = writers.borrow().get(&conn_id) {
                        let _ = w.send(data);
                    }
                }
                PntCommand::Close { conn_id } => {
                    writers.borrow_mut().remove(&conn_id);
                }
                PntCommand::Connect {
                    conn_id,
                    plugin_id,
                    host,
                    port,
                    framing,
                    script,
                    is_moon,
                    config,
                } => {
                    ledger_insert_conn(&ledgers, &plugin_id, conn_id);
                    if let Some(src) = script {
                        let env_res = get_or_create_pnt_env(&lua_rc, &plugin_envs, &plugin_id);
                        match env_res.and_then(|env| {
                            compile_conn_handler(&lua_rc, &plugin_id, &src, is_moon, &config, env)
                        }) {
                            Ok(cb) => {
                                handlers.borrow_mut().insert(conn_id, cb);
                            }
                            Err(err) => {
                                log_plugin_error(&plugin_id, "compile_handler", &err);
                                if let Ok(cfg_key) = config.to_lua(&lua_rc).and_then(|v| lua_rc.create_registry_value(v)) {
                                    handlers.borrow_mut().insert(
                                        conn_id,
                                        ConnCallbacks {
                                            plugin_id: plugin_id.clone(),
                                            on_connect: None,
                                            on_receive: None,
                                            on_close: None,
                                            config: cfg_key,
                                            abort: None,
                                        },
                                    );
                                }
                            }
                        }
                    } else if let Ok(cfg_key) = config.to_lua(&lua_rc).and_then(|v| lua_rc.create_registry_value(v)) {
                        handlers.borrow_mut().insert(
                            conn_id,
                            ConnCallbacks {
                                plugin_id: plugin_id.clone(),
                                on_connect: None,
                                on_receive: None,
                                on_close: None,
                                config: cfg_key,
                                abort: None,
                            },
                        );
                    }

                    let ledgers_c = ledgers.clone();
                    let writers_c = writers.clone();
                    let handlers_c = handlers.clone();
                    let lua_c = lua_rc.clone();
                    let q_c = ui_queue.clone();
                    let wp_c = wake_pending.clone();
                    let wc_c = wake_cb.clone();
                    let pid_c = plugin_id.clone();

                    let task = tokio::task::spawn_local(async move {
                        let addr = format!("{host}:{port}");
                        match TcpStream::connect(&addr).await {
                            Ok(stream) => {
                                let (read_half, mut write_half) = stream.into_split();
                                let (w_tx, mut w_rx) = mpsc::unbounded_channel::<Vec<u8>>();
                                writers_c.borrow_mut().insert(conn_id, w_tx);

                                tokio::task::spawn_local(async move {
                                    while let Some(bytes) = w_rx.recv().await {
                                        if write_half.write_all(&bytes).await.is_err() {
                                            break;
                                        }
                                    }
                                });

                                call_on_connect(&lua_c, &handlers_c, conn_id, &q_c, &wp_c, &wc_c);

                                let close_reason = read_framed_loop(
                                    read_half,
                                    framing,
                                    conn_id,
                                    &lua_c,
                                    &handlers_c,
                                    &q_c,
                                    &wp_c,
                                    &wc_c,
                                )
                                .await;

                                writers_c.borrow_mut().remove(&conn_id);
                                call_on_close(
                                    &lua_c,
                                    &handlers_c,
                                    conn_id,
                                    &close_reason,
                                    &q_c,
                                    &wp_c,
                                    &wc_c,
                                );
                                handlers_c.borrow_mut().remove(&conn_id);
                                ledger_remove_conn(&ledgers_c, &pid_c, conn_id);
                            }
                            Err(e) => {
                                call_on_close(
                                    &lua_c,
                                    &handlers_c,
                                    conn_id,
                                    &e.to_string(),
                                    &q_c,
                                    &wp_c,
                                    &wc_c,
                                );
                                handlers_c.borrow_mut().remove(&conn_id);
                                ledger_remove_conn(&ledgers_c, &pid_c, conn_id);
                            }
                        }
                    });
                    if let Some(cb) = handlers.borrow_mut().get_mut(&conn_id) {
                        cb.abort = Some(task.abort_handle());
                    }
                }
            }
        }
    });
}

fn log_plugin_error(plugin_id: &str, hook: &str, err: &LuaError) {
    eprintln!("[pyro-plugin:{plugin_id}] {hook} error:\n{err}");
}

fn invoke_pnt_callback<A: IntoLuaMulti>(
    plugin_id: &str,
    hook: &str,
    f: &LuaFunction,
    args: A,
) -> bool {
    match f.call::<()>(args) {
        Ok(()) => true,
        Err(err) => {
            log_plugin_error(plugin_id, hook, &err);
            false
        }
    }
}

fn compile_conn_handler(
    lua: &Lua,
    plugin_id: &str,
    src: &str,
    is_moon: bool,
    config: &NetValue,
    env: LuaTable,
) -> LuaResult<ConnCallbacks> {
    let chunk_val: LuaValue = if is_moon {
        let fn_compile: LuaFunction = lua
            .load(
                r#"
                local ms = require("moonscript.base")
                return function(src, name, env)
                    local fn, err = ms.loadstring(src, name)
                    if not fn then error(err) end
                    setfenv(fn, env)
                    return fn()
                end
                "#,
            )
            .eval()?;
        fn_compile.call((src, format!("@{plugin_id}/pnt_handler.moon"), env))?
    } else {
        lua.load(src)
            .set_name(format!("@{plugin_id}/pnt_handler.lua"))
            .set_environment(env)
            .eval()?
    };

    let mut on_connect = None;
    let mut on_receive = None;
    let mut on_close = None;
    if let LuaValue::Table(tbl) = chunk_val {
        if let Ok(f) = tbl.get::<LuaFunction>("on_connect") {
            on_connect = Some(lua.create_registry_value(f)?);
        }
        if let Ok(f) = tbl.get::<LuaFunction>("on_receive") {
            on_receive = Some(lua.create_registry_value(f)?);
        }
        if let Ok(f) = tbl.get::<LuaFunction>("on_close") {
            on_close = Some(lua.create_registry_value(f)?);
        }
    }
    let cfg_v = config.to_lua(lua)?;
    let cfg_key = lua.create_registry_value(cfg_v)?;
    Ok(ConnCallbacks {
        plugin_id: plugin_id.to_string(),
        on_connect,
        on_receive,
        on_close,
        config: cfg_key,
        abort: None,
    })
}

fn call_on_connect(
    lua: &Lua,
    handlers: &Rc<RefCell<HashMap<u64, ConnCallbacks>>>,
    conn_id: u64,
    ui_queue: &Arc<Mutex<VecDeque<(String, NetValue)>>>,
    wake_pending: &Arc<AtomicBool>,
    wake_cb: &WakeCallback,
) {
    let target = {
        let map = handlers.borrow();
        map.get(&conn_id).and_then(|cb| {
            cb.on_connect.as_ref().and_then(|key| {
                let f = lua.registry_value::<LuaFunction>(key).ok()?;
                let cfg = lua.registry_value::<LuaValue>(&cb.config).ok()?;
                Some((cb.plugin_id.clone(), f, cfg))
            })
        })
    };
    if let Some((plugin_id, f, cfg)) = target {
        invoke_pnt_callback(&plugin_id, "on_connect", &f, (conn_id, cfg));
    } else {
        push_ui_event(
            ui_queue,
            wake_pending,
            wake_cb,
            format!("net.connected.{conn_id}"),
            NetValue::Bool(true),
        );
    }
}

fn call_on_receive(
    lua: &Lua,
    handlers: &Rc<RefCell<HashMap<u64, ConnCallbacks>>>,
    conn_id: u64,
    payload: &[u8],
    ui_queue: &Arc<Mutex<VecDeque<(String, NetValue)>>>,
    wake_pending: &Arc<AtomicBool>,
    wake_cb: &WakeCallback,
) {
    let target = {
        let map = handlers.borrow();
        map.get(&conn_id).and_then(|cb| {
            cb.on_receive.as_ref().and_then(|key| {
                let f = lua.registry_value::<LuaFunction>(key).ok()?;
                let cfg = lua.registry_value::<LuaValue>(&cb.config).ok()?;
                let s = lua.create_string(payload).ok()?;
                Some((cb.plugin_id.clone(), f, s, cfg))
            })
        })
    };
    if let Some((plugin_id, f, s, cfg)) = target {
        invoke_pnt_callback(&plugin_id, "on_receive", &f, (conn_id, s, cfg));
    } else {
        let val = match std::str::from_utf8(payload) {
            Ok(txt) => NetValue::Str(txt.to_owned()),
            Err(_) => NetValue::Bytes(payload.to_vec()),
        };
        push_ui_event(
            ui_queue,
            wake_pending,
            wake_cb,
            format!("net.data.{conn_id}"),
            val,
        );
    }
}

fn call_on_close(
    lua: &Lua,
    handlers: &Rc<RefCell<HashMap<u64, ConnCallbacks>>>,
    conn_id: u64,
    reason: &str,
    ui_queue: &Arc<Mutex<VecDeque<(String, NetValue)>>>,
    wake_pending: &Arc<AtomicBool>,
    wake_cb: &WakeCallback,
) {
    let target = {
        let map = handlers.borrow();
        map.get(&conn_id).and_then(|cb| {
            cb.on_close.as_ref().and_then(|key| {
                let f = lua.registry_value::<LuaFunction>(key).ok()?;
                let cfg = lua.registry_value::<LuaValue>(&cb.config).ok()?;
                Some((cb.plugin_id.clone(), f, cfg))
            })
        })
    };
    if let Some((plugin_id, f, cfg)) = target {
        invoke_pnt_callback(&plugin_id, "on_close", &f, (conn_id, reason, cfg));
    } else {
        push_ui_event(
            ui_queue,
            wake_pending,
            wake_cb,
            format!("net.closed.{conn_id}"),
            NetValue::Str(reason.to_owned()),
        );
    }
}

async fn read_framed_loop(
    read_half: tokio::net::tcp::OwnedReadHalf,
    framing: FramingMode,
    conn_id: u64,
    lua: &Lua,
    handlers: &Rc<RefCell<HashMap<u64, ConnCallbacks>>>,
    ui_queue: &Arc<Mutex<VecDeque<(String, NetValue)>>>,
    wake_pending: &Arc<AtomicBool>,
    wake_cb: &WakeCallback,
) -> String {
    match framing {
        FramingMode::Raw => {
            let mut reader = read_half;
            let mut buf = [0u8; 8192];
            loop {
                match reader.read(&mut buf).await {
                    Ok(0) => return "eof".into(),
                    Ok(n) => call_on_receive(
                        lua,
                        handlers,
                        conn_id,
                        &buf[..n],
                        ui_queue,
                        wake_pending,
                        wake_cb,
                    ),
                    Err(e) => return e.to_string(),
                }
            }
        }
        FramingMode::Line => {
            let mut reader = BufReader::new(read_half);
            let mut line = Vec::new();
            loop {
                line.clear();
                match reader.read_until(b'\n', &mut line).await {
                    Ok(0) => return "eof".into(),
                    Ok(_) => {
                        while line.last().is_some_and(|&b| b == b'\n' || b == b'\r') {
                            line.pop();
                        }
                        call_on_receive(
                            lua,
                            handlers,
                            conn_id,
                            &line,
                            ui_queue,
                            wake_pending,
                            wake_cb,
                        );
                    }
                    Err(e) => return e.to_string(),
                }
            }
        }
        FramingMode::LengthU16 => {
            let mut reader = BufReader::new(read_half);
            loop {
                let mut hdr = [0u8; 2];
                if let Err(e) = reader.read_exact(&mut hdr).await {
                    return e.to_string();
                }
                let len = u16::from_be_bytes(hdr) as usize;
                let mut payload = vec![0u8; len];
                if let Err(e) = reader.read_exact(&mut payload).await {
                    return e.to_string();
                }
                call_on_receive(
                    lua,
                    handlers,
                    conn_id,
                    &payload,
                    ui_queue,
                    wake_pending,
                    wake_cb,
                );
            }
        }
        FramingMode::LengthU32 => {
            let mut reader = BufReader::new(read_half);
            loop {
                let mut hdr = [0u8; 4];
                if let Err(e) = reader.read_exact(&mut hdr).await {
                    return e.to_string();
                }
                let len = u32::from_be_bytes(hdr) as usize;
                if len > MAX_FRAME_BYTES {
                    return format!("frame too large: {len}");
                }
                let mut payload = vec![0u8; len];
                if let Err(e) = reader.read_exact(&mut payload).await {
                    return e.to_string();
                }
                call_on_receive(
                    lua,
                    handlers,
                    conn_id,
                    &payload,
                    ui_queue,
                    wake_pending,
                    wake_cb,
                );
            }
        }
    }
}
