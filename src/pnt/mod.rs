pub mod bus;
pub mod value;

use crate::lua_vm::register_moonscript_on;
use mlua::prelude::*;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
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

pub enum PntCommand {
    Connect {
        conn_id: u64,
        host: String,
        port: u16,
        framing: FramingMode,
        script: Option<String>,
        is_moon: bool,
        config: NetValue,
    },
    Send {
        conn_id: u64,
        data: Vec<u8>,
    },
    Close {
        conn_id: u64,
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

struct ConnCallbacks {
    on_connect: Option<LuaRegistryKey>,
    on_receive: Option<LuaRegistryKey>,
    on_close: Option<LuaRegistryKey>,
    config: LuaRegistryKey,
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

    let lua_rc = Rc::new(lua);
    let writers: Rc<RefCell<HashMap<u64, UnboundedSender<Vec<u8>>>>> =
        Rc::new(RefCell::new(HashMap::new()));
    let handlers: Rc<RefCell<HashMap<u64, ConnCallbacks>>> =
        Rc::new(RefCell::new(HashMap::new()));

    let local = LocalSet::new();
    local.block_on(&rt, async move {
        while let Some(cmd) = cmd_rx.recv().await {
            match cmd {
                PntCommand::Shutdown => break,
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
                    host,
                    port,
                    framing,
                    script,
                    is_moon,
                    config,
                } => {
                    if let Some(src) = script {
                        if let Ok(cb) = compile_conn_handler(&lua_rc, &src, is_moon, &config) {
                            handlers.borrow_mut().insert(conn_id, cb);
                        }
                    }

                    let writers_c = writers.clone();
                    let handlers_c = handlers.clone();
                    let lua_c = lua_rc.clone();
                    let q_c = ui_queue.clone();
                    let wp_c = wake_pending.clone();
                    let wc_c = wake_cb.clone();

                    tokio::task::spawn_local(async move {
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
                            }
                        }
                    });
                }
            }
        }
    });
}

fn compile_conn_handler(
    lua: &Lua,
    src: &str,
    is_moon: bool,
    config: &NetValue,
) -> LuaResult<ConnCallbacks> {
    let chunk_val: LuaValue = if is_moon {
        let fn_compile: LuaFunction = lua
            .load(
                r#"
                local ms = require("moonscript.base")
                return function(src)
                    local fn, err = ms.loadstring(src, "@pnt_handler.moon")
                    if not fn then error(err) end
                    return fn()
                end
                "#,
            )
            .eval()?;
        fn_compile.call(src)?
    } else {
        lua.load(src).set_name("@pnt_handler.lua").eval()?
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
        on_connect,
        on_receive,
        on_close,
        config: cfg_key,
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
    let called = {
        let map = handlers.borrow();
        if let Some(cb) = map.get(&conn_id) {
            if let Some(ref key) = cb.on_connect {
                if let (Ok(f), Ok(cfg)) = (
                    lua.registry_value::<LuaFunction>(key),
                    lua.registry_value::<LuaValue>(&cb.config),
                ) {
                    let _ = f.call::<()>((conn_id, cfg));
                }
                true
            } else {
                false
            }
        } else {
            false
        }
    };
    if !called {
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
    let handled = {
        let map = handlers.borrow();
        if let Some(cb) = map.get(&conn_id) {
            if let Some(ref key) = cb.on_receive {
                if let (Ok(f), Ok(cfg), Ok(s)) = (
                    lua.registry_value::<LuaFunction>(key),
                    lua.registry_value::<LuaValue>(&cb.config),
                    lua.create_string(payload),
                ) {
                    let _ = f.call::<()>((conn_id, s, cfg));
                }
                true
            } else {
                false
            }
        } else {
            false
        }
    };
    if !handled {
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
    let handled = {
        let map = handlers.borrow();
        if let Some(cb) = map.get(&conn_id) {
            if let Some(ref key) = cb.on_close {
                if let (Ok(f), Ok(cfg)) = (
                    lua.registry_value::<LuaFunction>(key),
                    lua.registry_value::<LuaValue>(&cb.config),
                ) {
                    let _ = f.call::<()>((conn_id, reason, cfg));
                }
                true
            } else {
                false
            }
        } else {
            false
        }
    };
    if !handled {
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
