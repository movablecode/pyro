pub mod bus;
pub mod value;

use crate::config::PntBudgetConfig;
use crate::lua_vm::register_moonscript_on;
use mlua::prelude::*;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
#[cfg(test)]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::task::LocalSet;
use value::NetValue;

const MAX_UI_QUEUE: usize = 16_384;
const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
const MAX_CONN_SEND_MSGS: usize = 4_096;
const MAX_CONN_SEND_BYTES: usize = 4 * 1024 * 1024;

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

pub trait PntClock: Send + Sync {
    fn now_us(&self) -> u64;
}

pub struct RealClock {
    start: Instant,
}

impl RealClock {
    pub fn new() -> Self {
        Self {
            start: Instant::now(),
        }
    }
}

impl PntClock for RealClock {
    fn now_us(&self) -> u64 {
        self.start.elapsed().as_micros() as u64
    }
}

#[cfg(test)]
pub struct MockClock {
    now_us: AtomicU64,
}

#[cfg(test)]
impl MockClock {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            now_us: AtomicU64::new(0),
        })
    }

    pub fn advance_us(&self, delta_us: u64) {
        self.now_us.fetch_add(delta_us, Ordering::SeqCst);
    }

    pub fn advance_ms(&self, delta_ms: u64) {
        self.advance_us(delta_ms * 1_000);
    }

    pub fn advance_s(&self, delta_s: u64) {
        self.advance_us(delta_s * 1_000_000);
    }
}

#[cfg(test)]
impl PntClock for MockClock {
    fn now_us(&self) -> u64 {
        self.now_us.load(Ordering::SeqCst)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluginState {
    Active,
    Warned,
    Suspended,
}

impl PluginState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Active => "Active",
            Self::Warned => "Warned",
            Self::Suspended => "Suspended",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StrikeKind {
    Error,
    Slow,
    Hard,
    #[allow(dead_code)]
    Backpressure,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginStatsSnapshot {
    pub plugin_id: String,
    pub state: PluginState,
    pub conns: usize,
    pub calls: u64,
    pub total_us: u64,
    pub max_us: u64,
    pub strikes_in_window: usize,
    pub hard_exceeded: usize,
    pub errors: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PntAlert {
    pub plugin_id: String,
    pub state: PluginState,
    pub message: String,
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
        -- luaL_ref's freelist head is registry[0] (FREELIST_REF in the pinned
        -- vendored LuaJIT). luaL_unref leaves each released slot holding the
        -- id of the next free slot (an integer), so a raw numeric-key scan
        -- would count retained free-list chain slots as if they were live
        -- references. Walk the exact chain and discount only those slots
        -- plus the head; every other numeric key -- including live
        -- integer-valued refs -- still counts as a live ref.
        local head = 0
        local chain = {}
        chain[head] = true
        local k = r[head]
        while type(k) == "number" and k ~= 0 and not chain[k] do
            chain[k] = true
            k = r[k]
        end
        local n = 0
        for key, _ in pairs(r) do
            if type(key) == "number" and not chain[key] then n = n + 1 end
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
        origin: crate::plugin_manifest::PluginOrigin,
        permissions: crate::plugin_manifest::ManifestPermissions,
        ack: Option<std::sync::mpsc::SyncSender<Result<(), String>>>,
    },
    Send {
        conn_id: u64,
        data: Vec<u8>,
        reply: Option<std::sync::mpsc::SyncSender<bool>>,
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
    QueryPluginStats {
        reply: std::sync::mpsc::SyncSender<Vec<PluginStatsSnapshot>>,
    },
    ResumePlugin {
        plugin_id: String,
        ack: Option<std::sync::mpsc::SyncSender<bool>>,
    },
    RecordStrike {
        plugin_id: String,
        kind: StrikeKind,
        reason: String,
    },
    Shutdown,
}

#[derive(Clone, Debug)]
pub struct UiBusEvent {
    pub topic: String,
    pub publisher_id: String,
    pub conn_owner: Option<String>,
    pub val: NetValue,
}

pub type WakeCallback = Arc<dyn Fn() + Send + Sync>;

/// h-02c3c1: the owned bus/thread-runtime halves the h-02c2 note said had
/// "no smaller cohesive struct" — the exact trio is held by `PntHandle`,
/// cloned into `PntCtx`, and was fed position-by-position to `push_ui_event`.
/// One cloneable bundle now.
#[derive(Clone)]
struct UiNotifier {
    ui_queue: Arc<Mutex<VecDeque<UiBusEvent>>>,
    wake_pending: Arc<AtomicBool>,
    wake_cb: WakeCallback,
}

/// One UI-bus event en route to the UI queue (the payload half of the
/// h-02c2 split; [`UiNotifier`] carries the runtime half).
struct UiBusMessage {
    topic: String,
    publisher_id: String,
    conn_owner: Option<String>,
    val: NetValue,
    coalesce: bool,
}

impl UiNotifier {
    fn wake(&self) {
        if self
            .wake_pending
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            (self.wake_cb)();
        }
    }

    fn push_ui_event(&self, msg: UiBusMessage) {
        let UiBusMessage {
            topic,
            publisher_id,
            conn_owner,
            val,
            coalesce,
        } = msg;
        {
            let mut q = self.ui_queue.lock().unwrap();
            let slot = if coalesce {
                q.iter_mut()
                    .rfind(|ev| ev.topic == topic && ev.publisher_id == publisher_id)
            } else {
                None
            };
            if let Some(slot) = slot {
                slot.val = val;
            } else {
                if q.len() >= MAX_UI_QUEUE {
                    q.pop_front();
                }
                q.push_back(UiBusEvent {
                    topic,
                    publisher_id,
                    conn_owner,
                    val,
                });
            }
        }
        self.wake();
    }
}

/// Handle to the lazily-spawned Pyro Network Thread (PNT).
pub struct PntHandle {
    cmd_tx: UnboundedSender<PntCommand>,
    ui: UiNotifier,
    alert_queue: Arc<Mutex<VecDeque<PntAlert>>>,
    join: Option<JoinHandle<()>>,
}

impl PntHandle {
    fn spawn(wake_cb: WakeCallback, budget: PntBudgetConfig, clock: Arc<dyn PntClock>) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let ui = UiNotifier {
            ui_queue: Arc::new(Mutex::new(VecDeque::new())),
            wake_pending: Arc::new(AtomicBool::new(false)),
            wake_cb,
        };
        let alert_queue = Arc::new(Mutex::new(VecDeque::new()));

        let tx_c = cmd_tx.clone();
        let thread_ui = ui.clone();
        let thread_alerts = alert_queue.clone();
        let join = std::thread::Builder::new()
            .name("pyro-pnt".into())
            .spawn(move || {
                run_pnt_thread(cmd_rx, tx_c, thread_ui, thread_alerts, budget, clock);
            })
            .expect("failed to spawn pyro-pnt thread");

        Self {
            cmd_tx,
            ui,
            alert_queue,
            join: Some(join),
        }
    }

    pub fn send_cmd(&self, cmd: PntCommand) {
        let _ = self.cmd_tx.send(cmd);
    }

    pub fn publish_from_ui(
        &self,
        topic: String,
        publisher_id: String,
        val: NetValue,
        coalesce: bool,
    ) {
        self.ui.push_ui_event(UiBusMessage {
            topic,
            publisher_id,
            conn_owner: None,
            val,
            coalesce,
        });
    }

    pub fn drain_ui_events(&self) -> Vec<UiBusEvent> {
        self.ui.wake_pending.store(false, Ordering::Release);
        let mut q = self.ui.ui_queue.lock().unwrap();
        q.drain(..).collect()
    }

    pub fn drain_alerts(&self) -> Vec<PntAlert> {
        let mut q = self.alert_queue.lock().unwrap();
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
    budget: PntBudgetConfig,
    clock: Arc<dyn PntClock>,
}

impl PntManager {
    #[allow(dead_code)]
    pub fn new(wake_cb: WakeCallback) -> Self {
        Self::new_with_clock_and_budget(
            wake_cb,
            Arc::new(RealClock::new()),
            PntBudgetConfig::default(),
        )
    }

    pub fn new_with_clock_and_budget(
        wake_cb: WakeCallback,
        clock: Arc<dyn PntClock>,
        budget: PntBudgetConfig,
    ) -> Self {
        Self {
            handle: None,
            next_conn_id: 1,
            wake_cb,
            budget,
            clock,
        }
    }

    pub fn set_budget(&mut self, budget: PntBudgetConfig) {
        self.budget = budget;
    }

    pub fn set_wake_callback(&mut self, wake_cb: WakeCallback) {
        self.wake_cb = wake_cb.clone();
        if let Some(h) = &mut self.handle {
            h.ui.wake_cb = wake_cb;
        }
    }

    /// Returns `true` only if a plugin has already triggered PNT lazy initialization.
    pub fn is_active(&self) -> bool {
        self.handle.is_some()
    }

    /// Lazily spawns the PNT OS thread, `tokio` `current_thread` runtime, and PNT LuaJIT VM.
    pub fn ensure_pnt(&mut self) -> &PntHandle {
        if self.handle.is_none() {
            self.handle = Some(PntHandle::spawn(
                self.wake_cb.clone(),
                self.budget.clone(),
                Arc::clone(&self.clock),
            ));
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

    pub fn query_plugin_stats(&self) -> Vec<PluginStatsSnapshot> {
        if let Some(h) = &self.handle {
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            h.send_cmd(PntCommand::QueryPluginStats { reply: tx });
            rx.recv().unwrap_or_default()
        } else {
            Vec::new()
        }
    }

    pub fn resume_plugin(&self, plugin_id: &str) -> bool {
        if let Some(h) = &self.handle {
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            h.send_cmd(PntCommand::ResumePlugin {
                plugin_id: plugin_id.to_string(),
                ack: Some(tx),
            });
            rx.recv().unwrap_or(false)
        } else {
            false
        }
    }

    pub fn drain_ui_events(&self) -> Vec<UiBusEvent> {
        match &self.handle {
            Some(h) => h.drain_ui_events(),
            None => Vec::new(),
        }
    }

    pub fn record_strike(&mut self, plugin_id: &str, kind: StrikeKind, reason: &str) {
        self.ensure_pnt().send_cmd(PntCommand::RecordStrike {
            plugin_id: plugin_id.to_string(),
            kind,
            reason: reason.to_string(),
        });
    }

    pub fn drain_alerts(&self) -> Vec<PntAlert> {
        match &self.handle {
            Some(h) => h.drain_alerts(),
            None => Vec::new(),
        }
    }
}

struct Ledger {
    conns: HashSet<u64>,
    state: PluginState,
    calls: u64,
    total_us: u64,
    max_us: u64,
    errors: u64,
    hard_exceeded: usize,
    strike_times_us: VecDeque<u64>,
}

impl Default for Ledger {
    fn default() -> Self {
        Self {
            conns: HashSet::new(),
            state: PluginState::Active,
            calls: 0,
            total_us: 0,
            max_us: 0,
            errors: 0,
            hard_exceeded: 0,
            strike_times_us: VecDeque::new(),
        }
    }
}

struct ConnWriter {
    tx: mpsc::Sender<Vec<u8>>,
    queued_bytes: Arc<AtomicUsize>,
    plugin_id: String,
}

struct PntCtx {
    lua: Rc<Lua>,
    ledgers: Rc<RefCell<HashMap<String, Ledger>>>,
    writers: Rc<RefCell<HashMap<u64, ConnWriter>>>,
    handlers: Rc<RefCell<HashMap<u64, ConnCallbacks>>>,
    plugin_envs: Rc<RefCell<HashMap<String, LuaRegistryKey>>>,
    deactivate_hooks: Rc<RefCell<HashMap<String, LuaRegistryKey>>>,
    budget: PntBudgetConfig,
    clock: Arc<dyn PntClock>,
    alert_queue: Arc<Mutex<VecDeque<PntAlert>>>,
    ui: UiNotifier,
}

impl PntCtx {
    fn push_alert(&self, plugin_id: &str, state: PluginState, message: String) {
        {
            let mut q = self.alert_queue.lock().unwrap();
            if q.len() >= 128 {
                q.pop_front();
            }
            q.push_back(PntAlert {
                plugin_id: plugin_id.to_string(),
                state,
                message,
            });
        }
        self.ui.wake();
    }

    fn is_suspended(&self, plugin_id: &str) -> bool {
        self.ledgers
            .borrow()
            .get(plugin_id)
            .is_some_and(|l| l.state == PluginState::Suspended)
    }

    fn record_strike(&self, plugin_id: &str, kind: StrikeKind) {
        let now_us = self.clock.now_us();
        let window_us = self.budget.window_s.saturating_mul(1_000_000);
        let mut should_suspend = false;
        let mut alert_msg: Option<(PluginState, String)> = None;

        {
            let mut map = self.ledgers.borrow_mut();
            let ledger = map.entry(plugin_id.to_string()).or_default();
            if ledger.state == PluginState::Suspended {
                return;
            }
            if kind == StrikeKind::Error {
                ledger.errors += 1;
            }
            if kind == StrikeKind::Hard {
                ledger.hard_exceeded += 1;
            }
            ledger.strike_times_us.push_back(now_us);
            while let Some(&front) = ledger.strike_times_us.front() {
                if now_us.saturating_sub(front) > window_us {
                    ledger.strike_times_us.pop_front();
                } else {
                    break;
                }
            }
            let count = ledger.strike_times_us.len();
            if count >= self.budget.suspend || ledger.hard_exceeded >= 3 {
                ledger.state = PluginState::Suspended;
                should_suspend = true;
                alert_msg = Some((
                    PluginState::Suspended,
                    format!(
                        "PNT plugin '{plugin_id}' suspended (strikes={count}, hard={})",
                        ledger.hard_exceeded
                    ),
                ));
            } else if ledger.state == PluginState::Active && count >= self.budget.warn {
                ledger.state = PluginState::Warned;
                alert_msg = Some((
                    PluginState::Warned,
                    format!(
                        "PNT plugin '{plugin_id}' warned (strikes={count} in {}s)",
                        self.budget.window_s
                    ),
                ));
            }
        }

        if let Some((st, msg)) = alert_msg {
            self.push_alert(plugin_id, st, msg);
        }
        if should_suspend {
            self.release_all_for_plugin(plugin_id, true);
        }
    }
}

struct ConnCallbacks {
    plugin_id: String,
    on_connect: Option<LuaRegistryKey>,
    on_receive: Option<LuaRegistryKey>,
    on_close: Option<LuaRegistryKey>,
    config: LuaRegistryKey,
    abort: Option<tokio::task::AbortHandle>,
}

fn ledger_insert_conn(
    ledgers: &Rc<RefCell<HashMap<String, Ledger>>>,
    plugin_id: &str,
    conn_id: u64,
) {
    ledgers
        .borrow_mut()
        .entry(plugin_id.to_string())
        .or_default()
        .conns
        .insert(conn_id);
}

fn ledger_remove_conn(
    ledgers: &Rc<RefCell<HashMap<String, Ledger>>>,
    plugin_id: &str,
    conn_id: u64,
) {
    let mut map = ledgers.borrow_mut();
    if let Some(ledger) = map.get_mut(plugin_id) {
        ledger.conns.remove(&conn_id);
        if ledger.conns.is_empty() && ledger.state == PluginState::Active && ledger.calls == 0 {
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

fn moonscript_loadstring(lua: &Lua) -> LuaResult<LuaFunction> {
    if let Ok(pkg) = lua.globals().get::<LuaTable>("package") {
        if let Ok(loaded) = pkg.get::<LuaTable>("loaded") {
            if let Ok(ms) = loaded.get::<LuaTable>("moonscript.base") {
                return ms.get("loadstring");
            }
        }
    }
    let req: LuaFunction = lua.globals().get("require")?;
    let ms: LuaTable = req.call("moonscript.base")?;
    ms.get("loadstring")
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
        let src = std::fs::read_to_string(&cand).map_err(|e| {
            LuaError::RuntimeError(format!("Failed to read {}: {e}", cand.display()))
        })?;
        let chunk_name = format!("@{}", cand.display());
        let val: LuaValue = if is_moon {
            let loadstring = moonscript_loadstring(lua)?;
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
    allow_ffi: bool,
) -> LuaResult<()> {
    let pid = plugin_id.to_string();
    let dir = plugin_dir.to_path_buf();
    let env_c = env.clone();
    let req_fn = lua.create_function(move |lua, mod_name: String| {
        if !allow_ffi && (mod_name == "ffi" || mod_name.starts_with("ffi.")) {
            eprintln!(
                "[pyro-plugin:{pid}] permission denied: require('{mod_name}') requires permissions.ffi = true"
            );
            return Err(mlua::Error::RuntimeError(format!(
                "permission denied: plugin '{pid}' does not declare permissions.ffi"
            )));
        }
        if let Some(v) = load_scoped_module_in_env(lua, &pid, &dir, &mod_name, &env_c)? {
            return Ok(v);
        }
        let global_req: LuaFunction = lua.globals().get("require")?;
        global_req.call::<LuaValue>(mod_name)
    })?;
    env.set("require", req_fn)
}

pub(crate) fn apply_plugin_permissions(
    lua: &Lua,
    plugin_id: &str,
    env: &LuaTable,
    origin: crate::plugin_manifest::PluginOrigin,
    perms: &crate::plugin_manifest::ManifestPermissions,
) -> LuaResult<()> {
    if origin != crate::plugin_manifest::PluginOrigin::Installed {
        return Ok(());
    }
    if !perms.process {
        let setup: LuaFunction = if let Ok(f) = lua
            .globals()
            .get::<LuaFunction>("__pyro_apply_process_gate")
        {
            f
        } else {
            let gate_lua = r#"
            return function(env, pid)
                local function make_gated(orig, tbl_name, blocked_key)
                    if type(orig) ~= "table" then return nil end
                    return setmetatable({}, {
                        __index = function(_, k)
                            if k == blocked_key then
                                return function(...)
                                    error("permission denied: plugin '" .. pid .. "' does not declare permissions.process (" .. tbl_name .. "." .. blocked_key .. ")", 2)
                                end
                            end
                            return orig[k]
                        end,
                        __newindex = function(_, k)
                            error("attempt to modify read-only shared global '" .. tbl_name .. "." .. tostring(k) .. "'", 2)
                        end,
                        __metatable = false,
                    })
                end
                env.os = make_gated(_G.os, "os", "execute")
                env.io = make_gated(_G.io, "io", "popen")
            end
            "#;
            let f: LuaFunction = lua.load(gate_lua).eval()?;
            let _ = lua.globals().set("__pyro_apply_process_gate", f.clone());
            f
        };
        setup.call::<()>((env.clone(), plugin_id.to_string()))?;
    }
    Ok(())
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

fn remove_conn_handler(
    lua: &Lua,
    handlers: &Rc<RefCell<HashMap<u64, ConnCallbacks>>>,
    conn_id: u64,
    abort_task: bool,
) {
    if let Some(cb) = handlers.borrow_mut().remove(&conn_id) {
        if abort_task {
            if let Some(abort) = cb.abort {
                abort.abort();
            }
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

// h-02c3c1: became a `PntCtx` method - every argument except `plugin_id`
// and the keep-ledger flag was a field the context already owns.
impl PntCtx {
    fn release_all_for_plugin(&self, plugin_id: &str, keep_suspended_ledger: bool) {
        let lua = &*self.lua;
        if let Some(hook_key) = self.deactivate_hooks.borrow_mut().remove(plugin_id) {
            if let Ok(f) = lua.registry_value::<LuaFunction>(&hook_key) {
                if let Err(err) = f.call::<()>(()) {
                    log_plugin_error(plugin_id, "on_deactivate", &err);
                }
            }
            let _ = lua.remove_registry_value(hook_key);
        }
        let conns: Vec<u64> = {
            let mut map = self.ledgers.borrow_mut();
            if keep_suspended_ledger {
                map.get_mut(plugin_id)
                    .map(|l| l.conns.drain().collect())
                    .unwrap_or_default()
            } else {
                map.remove(plugin_id)
                    .map(|l| l.conns.into_iter().collect())
                    .unwrap_or_default()
            }
        };
        for conn_id in conns {
            self.writers.borrow_mut().remove(&conn_id);
            remove_conn_handler(lua, &self.handlers, conn_id, true);
        }
        if let Some(env_key) = self.plugin_envs.borrow_mut().remove(plugin_id) {
            let _ = lua.remove_registry_value(env_key);
        }
        clear_scoped_package_loaded(lua, plugin_id);
        lua.expire_registry_values();
    }
}

fn try_send_conn_bytes(ctx: &PntCtx, conn_id: u64, data: Vec<u8>) -> bool {
    let data_len = data.len();
    let strike_pid: Option<String> = {
        let map = ctx.writers.borrow();
        let Some(w) = map.get(&conn_id) else {
            return false;
        };
        let cur = w.queued_bytes.load(Ordering::SeqCst);
        if cur.saturating_add(data_len) > MAX_CONN_SEND_BYTES {
            Some(w.plugin_id.clone())
        } else {
            match w.tx.try_send(data) {
                Ok(()) => {
                    w.queued_bytes.fetch_add(data_len, Ordering::SeqCst);
                    return true;
                }
                Err(_) => Some(w.plugin_id.clone()),
            }
        }
    };
    if let Some(pid) = strike_pid {
        ctx.record_strike(&pid, StrikeKind::Backpressure);
    }
    false
}

fn run_pnt_thread(
    mut cmd_rx: UnboundedReceiver<PntCommand>,
    cmd_tx: UnboundedSender<PntCommand>,
    ui: UiNotifier,
    alert_queue: Arc<Mutex<VecDeque<PntAlert>>>,
    budget: PntBudgetConfig,
    clock: Arc<dyn PntClock>,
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

    let lua_rc = Rc::new(lua);
    let ledgers: Rc<RefCell<HashMap<String, Ledger>>> = Rc::new(RefCell::new(HashMap::new()));
    let writers: Rc<RefCell<HashMap<u64, ConnWriter>>> = Rc::new(RefCell::new(HashMap::new()));
    let handlers: Rc<RefCell<HashMap<u64, ConnCallbacks>>> = Rc::new(RefCell::new(HashMap::new()));
    let plugin_envs: Rc<RefCell<HashMap<String, LuaRegistryKey>>> =
        Rc::new(RefCell::new(HashMap::new()));
    let deactivate_hooks: Rc<RefCell<HashMap<String, LuaRegistryKey>>> =
        Rc::new(RefCell::new(HashMap::new()));

    let ctx = Rc::new(PntCtx {
        lua: lua_rc.clone(),
        ledgers: ledgers.clone(),
        writers: writers.clone(),
        handlers: handlers.clone(),
        plugin_envs: plugin_envs.clone(),
        deactivate_hooks: deactivate_hooks.clone(),
        budget,
        clock,
        alert_queue,
        ui: ui.clone(),
    });

    // Register PNT-side `pyro.bus.publish(topic, val, opts)` and `pyro.net.send/close`
    if let Ok(pyro_tbl) = lua_rc.globals().get::<LuaTable>("pyro") {
        if let Ok(bus_tbl) = pyro_tbl.get::<LuaTable>("bus") {
            let ui_c = ui.clone();
            let ctx_b = ctx.clone();
            let _ = bus_tbl.set(
                "publish",
                lua_rc
                    .create_function(
                        move |lua, (topic, val, opts): (String, LuaValue, Option<LuaTable>)| {
                            let publisher_id = lua
                                .globals()
                                .get::<LuaTable>("pyro")
                                .ok()
                                .and_then(|p| p.get::<Option<String>>("_current_plugin").ok().flatten())
                                .filter(|s| !s.is_empty())
                                .unwrap_or_else(|| "user".to_string());
                            if (topic.starts_with("pyro.") || topic.starts_with("net."))
                                && publisher_id != "core"
                                && publisher_id != "user"
                            {
                                eprintln!(
                                    "[pyro-plugin:{publisher_id}] reserved bus prefix publish denied: '{topic}'"
                                );
                                ctx_b.record_strike(&publisher_id, StrikeKind::Error);
                                return Ok(());
                            }
                            let coalesce = opts
                                .as_ref()
                                .and_then(|t| t.get::<bool>("coalesce").ok())
                                .unwrap_or(false);
                            let nv = NetValue::from_lua(val)?;
                            ui_c.push_ui_event(UiBusMessage {
                                topic,
                                publisher_id,
                                conn_owner: None,
                                val: nv,
                                coalesce,
                            });
                            Ok(())
                        },
                    )
                    .unwrap(),
            );
        }
        if let Ok(net_tbl) = pyro_tbl.get::<LuaTable>("net") {
            let ctx_s = ctx.clone();
            let _ = net_tbl.set(
                "send",
                lua_rc
                    .create_function(move |_, (conn_id, data): (u64, LuaString)| {
                        Ok(try_send_conn_bytes(
                            &ctx_s,
                            conn_id,
                            data.as_bytes().to_vec(),
                        ))
                    })
                    .unwrap(),
            );
            let tx_c = cmd_tx.clone();
            let _ = net_tbl.set(
                "close",
                lua_rc
                    .create_function(move |_, conn_id: u64| {
                        let _ = tx_c.send(PntCommand::Close { conn_id });
                        Ok(true)
                    })
                    .unwrap(),
            );
        }
    }

    let _ = lua_rc.load(SHARED_GLOBALS_RO_LUA).exec();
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
                PntCommand::QueryPluginStats { reply } => {
                    let now_us = ctx.clock.now_us();
                    let window_us = ctx.budget.window_s.saturating_mul(1_000_000);
                    let mut out = Vec::new();
                    let mut map = ledgers.borrow_mut();
                    for (pid, l) in map.iter_mut() {
                        while let Some(&front) = l.strike_times_us.front() {
                            if now_us.saturating_sub(front) > window_us {
                                l.strike_times_us.pop_front();
                            } else {
                                break;
                            }
                        }
                        out.push(PluginStatsSnapshot {
                            plugin_id: pid.clone(),
                            state: l.state,
                            conns: l.conns.len(),
                            calls: l.calls,
                            total_us: l.total_us,
                            max_us: l.max_us,
                            strikes_in_window: l.strike_times_us.len(),
                            hard_exceeded: l.hard_exceeded,
                            errors: l.errors,
                        });
                    }
                    out.sort_by(|a, b| a.plugin_id.cmp(&b.plugin_id));
                    let _ = reply.send(out);
                }
                PntCommand::ResumePlugin { plugin_id, ack } => {
                    let mut resumed = false;
                    if let Some(l) = ledgers.borrow_mut().get_mut(&plugin_id) {
                        if l.state != PluginState::Active {
                            l.state = PluginState::Active;
                            l.hard_exceeded = 0;
                            l.strike_times_us.clear();
                            resumed = true;
                        }
                    }
                    if let Some(tx) = ack {
                        let _ = tx.send(resumed);
                    }
                }
                PntCommand::RecordStrike {
                    plugin_id,
                    kind,
                    reason,
                } => {
                    eprintln!("[pyro-plugin:{plugin_id}] bus policy strike: {reason}");
                    ctx.record_strike(&plugin_id, kind);
                }
                PntCommand::ReleaseAll { plugin_id, ack } => {
                    ctx.release_all_for_plugin(&plugin_id, false);
                    if let Some(tx) = ack {
                        let _ = tx.send(());
                    }
                }
                PntCommand::LoadPlugin {
                    plugin_id,
                    dir,
                    entry_path,
                    is_moon,
                    origin,
                    permissions,
                    ack,
                } => {
                    let res = (|| -> Result<(), String> {
                        let env = get_or_create_pnt_env(&lua_rc, &plugin_envs, &plugin_id)
                            .map_err(|e| e.to_string())?;
                        let allow_ffi = origin != crate::plugin_manifest::PluginOrigin::Installed
                            || permissions.ffi;
                        install_scoped_require(&lua_rc, &plugin_id, &dir, &env, allow_ffi)
                            .map_err(|e| e.to_string())?;
                        apply_plugin_permissions(&lua_rc, &plugin_id, &env, origin, &permissions)
                            .map_err(|e| e.to_string())?;
                        let pyro_tbl = lua_rc.globals().get::<LuaTable>("pyro").ok();
                        if let Some(ref p) = pyro_tbl {
                            let _ = p.set("_current_plugin", plugin_id.clone());
                        }
                        let src = std::fs::read_to_string(&entry_path).map_err(|e| e.to_string())?;
                        let chunk_name = format!("@{}", entry_path.display());
                        let eval_res: Result<LuaValue, String> = if is_moon {
                            let loadstring =
                                moonscript_loadstring(&lua_rc).map_err(|e| e.to_string())?;
                            let (fn_opt, err_opt): (Option<LuaFunction>, Option<String>) =
                                loadstring.call((src, chunk_name)).map_err(|e| e.to_string())?;
                            let func = fn_opt.ok_or_else(|| {
                                err_opt.unwrap_or_else(|| "MoonScript compile error".into())
                            })?;
                            func.set_environment(env.clone())
                                .map_err(|e| e.to_string())?;
                            func.call(()).map_err(|e| e.to_string())
                        } else {
                            lua_rc
                                .load(&src)
                                .set_name(&chunk_name)
                                .set_environment(env.clone())
                                .eval()
                                .map_err(|e| e.to_string())
                        };
                        if let Some(ref p) = pyro_tbl {
                            let _ = p.set("_current_plugin", LuaValue::Nil);
                        }
                        let ret_val = eval_res?;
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
                PntCommand::Send { conn_id, data, reply } => {
                    let ok = try_send_conn_bytes(&ctx, conn_id, data);
                    if let Some(tx) = reply {
                        let _ = tx.send(ok);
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

                    let ctx_c = ctx.clone();
                    let pid_c = plugin_id.clone();

                    let task = tokio::task::spawn_local(async move {
                        let addr = format!("{host}:{port}");
                        match TcpStream::connect(&addr).await {
                            Ok(stream) => {
                                let (read_half, mut write_half) = stream.into_split();
                                let (w_tx, mut w_rx) = mpsc::channel::<Vec<u8>>(MAX_CONN_SEND_MSGS);
                                let queued_bytes = Arc::new(AtomicUsize::new(0));
                                ctx_c.writers.borrow_mut().insert(
                                    conn_id,
                                    ConnWriter {
                                        tx: w_tx,
                                        queued_bytes: Arc::clone(&queued_bytes),
                                        plugin_id: pid_c.clone(),
                                    },
                                );

                                tokio::task::spawn_local(async move {
                                    while let Some(bytes) = w_rx.recv().await {
                                        queued_bytes.fetch_sub(bytes.len(), Ordering::SeqCst);
                                        if write_half.write_all(&bytes).await.is_err() {
                                            break;
                                        }
                                    }
                                });

                                call_on_connect(&ctx_c, conn_id);

                                let close_reason =
                                    read_framed_loop(read_half, framing, conn_id, &ctx_c).await;

                                ctx_c.writers.borrow_mut().remove(&conn_id);
                                call_on_close(&ctx_c, conn_id, &close_reason);
                                remove_conn_handler(&ctx_c.lua, &ctx_c.handlers, conn_id, false);
                                ctx_c.lua.expire_registry_values();
                                ledger_remove_conn(&ctx_c.ledgers, &pid_c, conn_id);
                            }
                            Err(e) => {
                                call_on_close(&ctx_c, conn_id, &e.to_string());
                                remove_conn_handler(&ctx_c.lua, &ctx_c.handlers, conn_id, false);
                                ctx_c.lua.expire_registry_values();
                                ledger_remove_conn(&ctx_c.ledgers, &pid_c, conn_id);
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
    ctx: &PntCtx,
    plugin_id: &str,
    hook: &str,
    f: &LuaFunction,
    args: A,
) -> bool {
    if ctx.is_suspended(plugin_id) {
        return false;
    }
    let pyro_tbl = ctx.lua.globals().get::<LuaTable>("pyro").ok();
    let prev_pid = pyro_tbl
        .as_ref()
        .and_then(|p| p.get::<LuaValue>("_current_plugin").ok());
    if let Some(ref p) = pyro_tbl {
        let _ = p.set("_current_plugin", plugin_id);
    }
    let t0 = ctx.clock.now_us();
    let res = f.call::<()>(args);
    let dt_us = ctx.clock.now_us().saturating_sub(t0);
    if let (Some(ref p), Some(prev)) = (&pyro_tbl, prev_pid) {
        let _ = p.set("_current_plugin", prev);
    }

    {
        let mut map = ctx.ledgers.borrow_mut();
        let l = map.entry(plugin_id.to_string()).or_default();
        l.calls += 1;
        l.total_us += dt_us;
        if dt_us > l.max_us {
            l.max_us = dt_us;
        }
    }

    let ok = match res {
        Ok(()) => true,
        Err(err) => {
            log_plugin_error(plugin_id, hook, &err);
            ctx.record_strike(plugin_id, StrikeKind::Error);
            false
        }
    };

    let hard_us = ctx.budget.hard_ms.saturating_mul(1_000);
    let soft_us = ctx.budget.soft_ms.saturating_mul(1_000);
    if dt_us >= hard_us {
        ctx.record_strike(plugin_id, StrikeKind::Hard);
    } else if dt_us > soft_us {
        ctx.record_strike(plugin_id, StrikeKind::Slow);
    }
    ok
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
        let loadstring = moonscript_loadstring(lua)?;
        let (fn_opt, err_opt): (Option<LuaFunction>, Option<String>) =
            loadstring.call((src, format!("@{plugin_id}/pnt_handler.moon")))?;
        let func = fn_opt.ok_or_else(|| {
            LuaError::RuntimeError(err_opt.unwrap_or_else(|| "MoonScript compile error".into()))
        })?;
        func.set_environment(env)?;
        func.call(())?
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

fn call_on_connect(ctx: &PntCtx, conn_id: u64) {
    let target = {
        let map = ctx.handlers.borrow();
        map.get(&conn_id).and_then(|cb| {
            cb.on_connect.as_ref().and_then(|key| {
                let f = ctx.lua.registry_value::<LuaFunction>(key).ok()?;
                let cfg = ctx.lua.registry_value::<LuaValue>(&cb.config).ok()?;
                Some((cb.plugin_id.clone(), f, cfg))
            })
        })
    };
    if let Some((plugin_id, f, cfg)) = target {
        invoke_pnt_callback(ctx, &plugin_id, "on_connect", &f, (conn_id, cfg));
    } else {
        let conn_owner = ctx
            .handlers
            .borrow()
            .get(&conn_id)
            .map(|cb| cb.plugin_id.clone());
        ctx.ui.push_ui_event(UiBusMessage {
            topic: format!("net.connected.{conn_id}"),
            publisher_id: "core".to_string(),
            conn_owner,
            val: NetValue::Bool(true),
            coalesce: false,
        });
    }
}

fn call_on_receive(ctx: &PntCtx, conn_id: u64, payload: &[u8]) {
    let target = {
        let map = ctx.handlers.borrow();
        map.get(&conn_id).and_then(|cb| {
            cb.on_receive.as_ref().and_then(|key| {
                let f = ctx.lua.registry_value::<LuaFunction>(key).ok()?;
                let cfg = ctx.lua.registry_value::<LuaValue>(&cb.config).ok()?;
                let s = ctx.lua.create_string(payload).ok()?;
                Some((cb.plugin_id.clone(), f, s, cfg))
            })
        })
    };
    if let Some((plugin_id, f, s, cfg)) = target {
        invoke_pnt_callback(ctx, &plugin_id, "on_receive", &f, (conn_id, s, cfg));
    } else {
        let conn_owner = ctx
            .handlers
            .borrow()
            .get(&conn_id)
            .map(|cb| cb.plugin_id.clone());
        let val = match std::str::from_utf8(payload) {
            Ok(txt) => NetValue::Str(txt.to_owned()),
            Err(_) => NetValue::Bytes(payload.to_vec()),
        };
        ctx.ui.push_ui_event(UiBusMessage {
            topic: format!("net.data.{conn_id}"),
            publisher_id: "core".to_string(),
            conn_owner,
            val,
            coalesce: false,
        });
    }
}

fn call_on_close(ctx: &PntCtx, conn_id: u64, reason: &str) {
    let target = {
        let map = ctx.handlers.borrow();
        map.get(&conn_id).and_then(|cb| {
            cb.on_close.as_ref().and_then(|key| {
                let f = ctx.lua.registry_value::<LuaFunction>(key).ok()?;
                let cfg = ctx.lua.registry_value::<LuaValue>(&cb.config).ok()?;
                Some((cb.plugin_id.clone(), f, cfg))
            })
        })
    };
    if let Some((plugin_id, f, cfg)) = target {
        invoke_pnt_callback(ctx, &plugin_id, "on_close", &f, (conn_id, reason, cfg));
    } else {
        let conn_owner = ctx
            .handlers
            .borrow()
            .get(&conn_id)
            .map(|cb| cb.plugin_id.clone());
        ctx.ui.push_ui_event(UiBusMessage {
            topic: format!("net.closed.{conn_id}"),
            publisher_id: "core".to_string(),
            conn_owner,
            val: NetValue::Str(reason.to_owned()),
            coalesce: false,
        });
    }
}

async fn read_framed_loop(
    read_half: tokio::net::tcp::OwnedReadHalf,
    framing: FramingMode,
    conn_id: u64,
    ctx: &PntCtx,
) -> String {
    match framing {
        FramingMode::Raw => {
            let mut reader = read_half;
            let mut buf = [0u8; 8192];
            loop {
                match reader.read(&mut buf).await {
                    Ok(0) => return "eof".into(),
                    Ok(n) => call_on_receive(ctx, conn_id, &buf[..n]),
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
                        call_on_receive(ctx, conn_id, &line);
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
                call_on_receive(ctx, conn_id, &payload);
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
                call_on_receive(ctx, conn_id, &payload);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Counts raw numeric registry keys (no free-list discounting); used by
    // tests to show that released ref slots remain retained in the registry.
    fn count_lua_registry_int_keys_raw(lua: &Lua) -> usize {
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

    #[test]
    fn test_pnt_budget_strikes_warn_suspend_resume_with_mock_clock() {
        let clock = MockClock::new();
        let budget = PntBudgetConfig {
            soft_ms: 5,
            hard_ms: 250,
            window_s: 10,
            warn: 2,
            suspend: 4,
        };
        let lua = Rc::new(unsafe { Lua::unsafe_new() });
        let _ = lua.load(SHARED_GLOBALS_RO_LUA).exec();
        let ctx = Rc::new(PntCtx {
            lua: lua.clone(),
            ledgers: Rc::new(RefCell::new(HashMap::new())),
            writers: Rc::new(RefCell::new(HashMap::new())),
            handlers: Rc::new(RefCell::new(HashMap::new())),
            plugin_envs: Rc::new(RefCell::new(HashMap::new())),
            deactivate_hooks: Rc::new(RefCell::new(HashMap::new())),
            budget,
            clock: clock.clone(),
            alert_queue: Arc::new(Mutex::new(VecDeque::new())),
            ui: UiNotifier {
                ui_queue: Arc::new(Mutex::new(VecDeque::new())),
                wake_pending: Arc::new(AtomicBool::new(false)),
                wake_cb: Arc::new(|| {}),
            },
        });

        let clock_c = clock.clone();
        let slow_fn = lua
            .create_function(move |_, ms: u64| {
                clock_c.advance_ms(ms);
                Ok(())
            })
            .unwrap();

        // 1. Two slow calls (6ms > soft_ms=5) -> Active -> Warned
        assert!(invoke_pnt_callback(
            &ctx,
            "plug_a",
            "on_receive",
            &slow_fn,
            6_u64
        ));
        assert_eq!(ctx.ledgers.borrow()["plug_a"].state, PluginState::Active);
        assert!(invoke_pnt_callback(
            &ctx,
            "plug_a",
            "on_receive",
            &slow_fn,
            6_u64
        ));
        assert_eq!(ctx.ledgers.borrow()["plug_a"].state, PluginState::Warned);
        assert_eq!(ctx.alert_queue.lock().unwrap().len(), 1);

        // 2. Advance MockClock past window_s (11s) -> strikes expire; 1 slow call stays Warned (count=1)
        clock.advance_s(11);
        assert!(invoke_pnt_callback(
            &ctx,
            "plug_a",
            "on_receive",
            &slow_fn,
            6_u64
        ));
        assert_eq!(ctx.ledgers.borrow()["plug_a"].strike_times_us.len(), 1);
        assert_eq!(ctx.ledgers.borrow()["plug_a"].state, PluginState::Warned);

        // 3. Three more slow calls in window (total 4 == suspend) -> Suspended + release_all + blocked
        assert!(invoke_pnt_callback(
            &ctx,
            "plug_a",
            "on_receive",
            &slow_fn,
            6_u64
        ));
        assert!(invoke_pnt_callback(
            &ctx,
            "plug_a",
            "on_receive",
            &slow_fn,
            6_u64
        ));
        assert!(invoke_pnt_callback(
            &ctx,
            "plug_a",
            "on_receive",
            &slow_fn,
            6_u64
        ));
        assert_eq!(ctx.ledgers.borrow()["plug_a"].state, PluginState::Suspended);
        assert_eq!(ctx.ledgers.borrow()["plug_a"].calls, 6);

        // Subsequent invoke while Suspended must NOT execute Lua or increment calls
        assert!(!invoke_pnt_callback(
            &ctx,
            "plug_a",
            "on_receive",
            &slow_fn,
            6_u64
        ));
        assert_eq!(ctx.ledgers.borrow()["plug_a"].calls, 6);

        // 4. Hard budget (250ms x 3) on plug_b -> Suspended even if suspend=100
        for _ in 0..3 {
            invoke_pnt_callback(&ctx, "plug_b", "on_receive", &slow_fn, 250_u64);
        }
        assert_eq!(ctx.ledgers.borrow()["plug_b"].state, PluginState::Suspended);
        assert_eq!(ctx.ledgers.borrow()["plug_b"].hard_exceeded, 3);
    }

    #[test]
    fn test_pnt_manager_resume_suspended_plugin_with_mock_clock() {
        let clock = MockClock::new();
        let budget = PntBudgetConfig {
            soft_ms: 5,
            hard_ms: 250,
            window_s: 10,
            warn: 1,
            suspend: 2,
        };
        let mut mgr = PntManager::new_with_clock_and_budget(Arc::new(|| {}), clock, budget);
        let cid = mgr.alloc_conn_id();
        let h = mgr.ensure_pnt();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (done_tx, done_rx) = std::sync::mpsc::sync_channel::<()>(1);
        let server = std::thread::spawn(move || {
            use std::io::Write;
            if let Ok((mut s, _)) = listener.accept() {
                let _ = s.write_all(b"line1\nline2\nline3\n");
                let _ = done_rx.recv();
            }
        });

        h.send_cmd(PntCommand::Connect {
            conn_id: cid,
            plugin_id: "err_plug".into(),
            host: "127.0.0.1".into(),
            port,
            framing: FramingMode::Line,
            script: Some(
                "return { on_connect = function() error('c1') end, on_receive = function() error('r1') end }".into(),
            ),
            is_moon: false,
            config: NetValue::Nil,
        });

        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let stats = mgr.query_plugin_stats();
            if stats
                .iter()
                .any(|s| s.plugin_id == "err_plug" && s.state == PluginState::Suspended)
            {
                break;
            }
            if Instant::now() > deadline {
                panic!("err_plug did not transition to Suspended: {stats:?}");
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        let alerts = mgr.drain_alerts();
        assert!(alerts
            .iter()
            .any(|a| a.plugin_id == "err_plug" && a.state == PluginState::Suspended));
        assert!(mgr.resume_plugin("err_plug"));
        let _ = done_tx.send(());
        let stats_after = mgr.query_plugin_stats();
        assert_eq!(
            stats_after
                .iter()
                .find(|s| s.plugin_id == "err_plug")
                .unwrap()
                .state,
            PluginState::Active
        );
        let _ = server.join();
    }

    #[test]
    fn test_pnt_send_channel_backpressure_returns_false_and_strikes() {
        let clock = MockClock::new();
        let budget = PntBudgetConfig {
            soft_ms: 5,
            hard_ms: 250,
            window_s: 10,
            warn: 1,
            suspend: 3,
        };
        let lua = Rc::new(unsafe { Lua::unsafe_new() });
        let _ = lua.load(SHARED_GLOBALS_RO_LUA).exec();
        let ctx = Rc::new(PntCtx {
            lua,
            ledgers: Rc::new(RefCell::new(HashMap::new())),
            writers: Rc::new(RefCell::new(HashMap::new())),
            handlers: Rc::new(RefCell::new(HashMap::new())),
            plugin_envs: Rc::new(RefCell::new(HashMap::new())),
            deactivate_hooks: Rc::new(RefCell::new(HashMap::new())),
            budget,
            clock,
            alert_queue: Arc::new(Mutex::new(VecDeque::new())),
            ui: UiNotifier {
                ui_queue: Arc::new(Mutex::new(VecDeque::new())),
                wake_pending: Arc::new(AtomicBool::new(false)),
                wake_cb: Arc::new(|| {}),
            },
        });

        let (tx, _rx) = mpsc::channel::<Vec<u8>>(MAX_CONN_SEND_MSGS);
        let queued = Arc::new(AtomicUsize::new(0));
        ctx.writers.borrow_mut().insert(
            1,
            ConnWriter {
                tx,
                queued_bytes: queued,
                plugin_id: "bp_plug".into(),
            },
        );
        ctx.ledgers
            .borrow_mut()
            .entry("bp_plug".into())
            .or_default()
            .conns
            .insert(1);

        // Exceed 4 MiB byte cap -> returns false and records Backpressure strike
        let chunk = vec![b'x'; 1024 * 1024];
        for _ in 0..4 {
            assert!(try_send_conn_bytes(&ctx, 1, chunk.clone()));
        }
        assert!(!try_send_conn_bytes(&ctx, 1, vec![b'y'; 1]));
        assert_eq!(ctx.ledgers.borrow()["bp_plug"].state, PluginState::Warned);
        assert_eq!(ctx.ledgers.borrow()["bp_plug"].strike_times_us.len(), 1);

        // Two more backpressure strikes -> Suspended (total 3 == suspend)
        assert!(!try_send_conn_bytes(&ctx, 1, vec![b'y'; 1]));
        assert!(!try_send_conn_bytes(&ctx, 1, vec![b'y'; 1]));
        assert_eq!(
            ctx.ledgers.borrow()["bp_plug"].state,
            PluginState::Suspended
        );
    }

    #[test]
    fn test_natural_tcp_close_and_connect_error_zero_registry_leak() {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let _ = s.write_all(b"hi\n");
            }
        });

        let mut mgr = PntManager::new(Arc::new(|| {}));
        let h = mgr.ensure_pnt();

        let script = r#"
        return {
            on_connect = function() end,
            on_receive = function() end,
            on_close = function()
                pyro.bus.publish("test.tcp_closed", true)
            end,
        }
        "#;

        let unbound_port = {
            let tmp_l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            tmp_l.local_addr().unwrap().port()
        };

        // Helper: run one EOF + one connect-error connection and wait for both to close naturally
        let run_pair = |tag: &str, base_id: u64| {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let a = l.local_addr().unwrap();
            let srv = std::thread::spawn(move || {
                if let Ok((mut s, _)) = l.accept() {
                    let _ = s.write_all(b"hi\n");
                }
            });
            h.send_cmd(PntCommand::Connect {
                conn_id: base_id,
                plugin_id: tag.into(),
                host: a.ip().to_string(),
                port: a.port(),
                framing: FramingMode::Line,
                script: Some(script.into()),
                is_moon: false,
                config: NetValue::Nil,
            });
            let _ = srv.join();
            h.send_cmd(PntCommand::Connect {
                conn_id: base_id + 1,
                plugin_id: tag.into(),
                host: "127.0.0.1".into(),
                port: unbound_port,
                framing: FramingMode::Line,
                script: Some(script.into()),
                is_moon: false,
                config: NetValue::Nil,
            });
            let mut closed = 0usize;
            while closed < 2 {
                closed += h
                    .drain_ui_events()
                    .iter()
                    .filter(|e| e.topic == "test.tcp_closed")
                    .count();
                if closed < 2 {
                    std::thread::yield_now();
                }
            }
            // Wait until async tasks finish natural cleanup BEFORE ReleaseAll
            loop {
                let (tx, rx) = std::sync::mpsc::sync_channel(1);
                h.send_cmd(PntCommand::InspectStats { reply: tx });
                let st = rx.recv().unwrap();
                if st.handlers_count == 0 && st.writers_count == 0 && st.ledger_conns == 0 {
                    break;
                }
                std::thread::yield_now();
            }
            let (tx_r, rx_r) = std::sync::mpsc::sync_channel(1);
            h.send_cmd(PntCommand::ReleaseAll {
                plugin_id: tag.into(),
                ack: Some(tx_r),
            });
            rx_r.recv().unwrap();
        };

        // 1. Warmup pairs (including steady-state luaL_ref high-water mark) + measure baseline
        run_pair("tcp_leak_test", 100);
        for i in 0..5_u64 {
            run_pair("tcp_leak_test", 150 + i * 2);
        }
        let (tx0, rx0) = std::sync::mpsc::sync_channel(1);
        h.send_cmd(PntCommand::InspectStats { reply: tx0 });
        let base = rx0.recv().unwrap();
        assert_eq!(base.handlers_count, 0);
        assert_eq!(base.writers_count, 0);
        assert_eq!(base.ledger_plugins, 0);

        // 2. Run 10 more pairs (20 connections) -> must leak 0 registry keys
        for i in 0..10_u64 {
            run_pair("tcp_leak_test", 200 + i * 2);
        }

        let (tx1, rx1) = std::sync::mpsc::sync_channel(1);
        h.send_cmd(PntCommand::InspectStats { reply: tx1 });
        let after = rx1.recv().unwrap();
        assert_eq!(after.handlers_count, 0);
        assert_eq!(after.writers_count, 0);
        assert_eq!(after.ledger_plugins, 0);
        assert_eq!(after.registry_int_keys, base.registry_int_keys);
        let _ = addr;
        let _ = server;
    }

    #[test]
    fn test_push_ui_event_bounded_cap_and_coalesce() {
        use std::collections::VecDeque;
        use std::sync::atomic::AtomicUsize;

        let wake_calls = Arc::new(AtomicUsize::new(0));
        let ui = UiNotifier {
            ui_queue: Arc::new(Mutex::new(VecDeque::new())),
            wake_pending: Arc::new(AtomicBool::new(false)),
            wake_cb: {
                let wake_calls_c = Arc::clone(&wake_calls);
                Arc::new(move || {
                    wake_calls_c.fetch_add(1, Ordering::Relaxed);
                }) as Arc<dyn Fn() + Send + Sync>
            },
        };

        for i in 0..(MAX_UI_QUEUE + 5) {
            ui.push_ui_event(UiBusMessage {
                topic: format!("topic.{i}"),
                publisher_id: "pub".into(),
                conn_owner: None,
                val: NetValue::Int(i as i64),
                coalesce: false,
            });
        }
        assert_eq!(wake_calls.load(Ordering::Relaxed), 1);

        {
            let q = ui.ui_queue.lock().unwrap();
            assert_eq!(q.len(), MAX_UI_QUEUE);
            assert_eq!(q.front().unwrap().topic, "topic.5");
            assert_eq!(
                q.back().unwrap().topic,
                format!("topic.{}", MAX_UI_QUEUE + 4)
            );
        }

        // Coalesce updates existing slot in-place without evicting or growing
        ui.push_ui_event(UiBusMessage {
            topic: "topic.5".into(),
            publisher_id: "pub".into(),
            conn_owner: None,
            val: NetValue::Int(999_999),
            coalesce: true,
        });
        let q = ui.ui_queue.lock().unwrap();
        assert_eq!(q.len(), MAX_UI_QUEUE);
        assert!(matches!(q.front().unwrap().val, NetValue::Int(999_999)));
    }

    #[test]
    fn test_compile_conn_handler_moonscript_uses_loadstring() {
        let lua = Lua::new();
        register_moonscript_on(&lua).unwrap();
        let env = lua.create_table().unwrap();
        env.set("tag", "moon_env").unwrap();
        let mt = lua.create_table().unwrap();
        mt.set("__index", lua.globals()).unwrap();
        let _ = env.set_metatable(Some(mt));

        let src = r#"
{
  on_connect: (conn, cfg) -> tag .. ":" .. cfg.host
  on_receive: (conn, data) -> data
}
"#;
        let cbs = compile_conn_handler(
            &lua,
            "moon_test",
            src,
            true,
            &NetValue::Map(vec![("host".into(), NetValue::Str("127.0.0.1".into()))]),
            env,
        )
        .unwrap();
        assert!(cbs.on_connect.is_some());
        assert!(cbs.on_receive.is_some());
        assert!(cbs.on_close.is_none());

        let on_conn: LuaFunction = lua
            .registry_value(cbs.on_connect.as_ref().unwrap())
            .unwrap();
        let cfg_v: LuaValue = lua.registry_value(&cbs.config).unwrap();
        let out: String = on_conn.call((LuaValue::Nil, cfg_v)).unwrap();
        assert_eq!(out, "moon_env:127.0.0.1");
    }

    fn int_ref(lua: &Lua, n: mlua::Integer) -> mlua::RegistryKey {
        // Live ref whose registry slot value is an integer - the exact shape
        // a chain-blind discounting scheme would mistake for a free-list slot.
        lua.create_registry_value(mlua::Value::Integer(n)).unwrap()
    }

    #[test]
    fn test_registry_int_keys_metric_tracks_live_refs_not_free_list_slots() {
        // Deterministic guard for the v0.5.106 macOS-arm64 CI failure: the
        // registry metric must discount ONLY luaL_unref free-list chain slots
        // while still counting every live ref - including live refs whose
        // value is an integer - so real leaks still fail the PNT leak tests.
        let lua = unsafe { Lua::unsafe_new() }; // PNT builds with debug lib enabled
        let base = count_lua_registry_int_keys(&lua);
        let base_raw = count_lua_registry_int_keys_raw(&lua);

        // Live refs to *integer* values must count as live (the old metric
        // counted them for the wrong reason, but a chain-blind discounting
        // scheme that filtered numeric values would silently miss these).
        let k1 = int_ref(&lua, 7);
        let k2 = int_ref(&lua, 8);
        let k3 = int_ref(&lua, 9);
        assert_eq!(count_lua_registry_int_keys(&lua), base + 3);
        assert_eq!(count_lua_registry_int_keys_raw(&lua), base_raw + 3);

        // Dropping + expiring returns the metric to baseline, while the raw
        // numeric-key count proves the released slots stay retained in the
        // registry table as integer-valued free-list chain slots. This is
        // exactly what made the ARM64 leak test see phantom +keys.
        drop((k1, k2, k3));
        lua.expire_registry_values();
        assert_eq!(count_lua_registry_int_keys(&lua), base);
        assert_eq!(
            count_lua_registry_int_keys_raw(&lua),
            base_raw + 3,
            "released ref slots must remain retained as raw numeric keys"
        );

        // Slot reuse keeps live accounting exact.
        let k4 = int_ref(&lua, 11);
        assert_eq!(count_lua_registry_int_keys(&lua), base + 1);
        drop(k4);
        lua.expire_registry_values();
        assert_eq!(count_lua_registry_int_keys(&lua), base);

        // A genuinely leaked live ref is still detected through the metric.
        let leaked = int_ref(&lua, 13);
        let leaked_raw = lua
            .create_registry_value(lua.create_string("s").unwrap())
            .unwrap();
        assert_eq!(count_lua_registry_int_keys(&lua), base + 2);
        drop((leaked, leaked_raw));
        // Not expired -> metric must NOT drop back to baseline.
        assert_eq!(count_lua_registry_int_keys(&lua), base + 2);
    }
}
