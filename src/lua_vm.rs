use crate::config::{save_settings_file, settings_file_path, ProjectConfig, PyroConfig, SessionState};
use crate::editor::workspace::Workspace;
use crate::pnt::{
    bus::topic_matches, value::NetValue, FramingMode, PntCommand, PntManager, WakeCallback,
};
use crate::sftp::{TransferConnectOpts, TransferEvent, TransferManager, TransferProtocol};
use crate::ssh::{SshConnectOpts, SshEvent, SshManager};
use crate::tui::{parse_tui_kind, PopupTui, TuiKind};
use mlua::{Function, Lua, RegistryKey, Result as LuaResult, String as LuaString, Table, Value as LuaValue};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

extern "C-unwind" {
    fn luaopen_lpeg(L: *mut mlua::lua_State) -> std::os::raw::c_int;
}

const MOONSCRIPT_MODULES: &[(&str, &str)] = &[
    ("moonscript", include_str!("../vendor/moonscript/init.lua")),
    ("moonscript.base", include_str!("../vendor/moonscript/base.lua")),
    ("moonscript.compile", include_str!("../vendor/moonscript/compile.lua")),
    ("moonscript.compile.statement", include_str!("../vendor/moonscript/compile/statement.lua")),
    ("moonscript.compile.value", include_str!("../vendor/moonscript/compile/value.lua")),
    ("moonscript.data", include_str!("../vendor/moonscript/data.lua")),
    ("moonscript.dump", include_str!("../vendor/moonscript/dump.lua")),
    ("moonscript.errors", include_str!("../vendor/moonscript/errors.lua")),
    ("moonscript.line_tables", include_str!("../vendor/moonscript/line_tables.lua")),
    ("moonscript.parse", include_str!("../vendor/moonscript/parse.lua")),
    ("moonscript.parse.errors", include_str!("../vendor/moonscript/parse/errors.lua")),
    ("moonscript.parse.grammar", include_str!("../vendor/moonscript/parse/grammar.lua")),
    ("moonscript.parse.native", include_str!("../vendor/moonscript/parse/slow.lua")),
    ("moonscript.parse.slow", include_str!("../vendor/moonscript/parse/slow.lua")),
    ("moonscript.parse.tree", include_str!("../vendor/moonscript/parse/tree.lua")),
    ("moonscript.transform", include_str!("../vendor/moonscript/transform.lua")),
    ("moonscript.transform.accumulator", include_str!("../vendor/moonscript/transform/accumulator.lua")),
    ("moonscript.transform.class", include_str!("../vendor/moonscript/transform/class.lua")),
    ("moonscript.transform.comprehension", include_str!("../vendor/moonscript/transform/comprehension.lua")),
    ("moonscript.transform.destructure", include_str!("../vendor/moonscript/transform/destructure.lua")),
    ("moonscript.transform.names", include_str!("../vendor/moonscript/transform/names.lua")),
    ("moonscript.transform.statement", include_str!("../vendor/moonscript/transform/statement.lua")),
    ("moonscript.transform.statements", include_str!("../vendor/moonscript/transform/statements.lua")),
    ("moonscript.transform.transformer", include_str!("../vendor/moonscript/transform/transformer.lua")),
    ("moonscript.transform.value", include_str!("../vendor/moonscript/transform/value.lua")),
    ("moonscript.types", include_str!("../vendor/moonscript/types.lua")),
    ("moonscript.util", include_str!("../vendor/moonscript/util.lua")),
    ("moonscript.version", include_str!("../vendor/moonscript/version.lua")),
];

/// Minimum interval accepted by `pyro.tui.set_interval` (milliseconds, ~60 FPS cap).
pub const TUI_TIMER_MIN_INTERVAL_MS: u64 = 16;
/// Maximum interval accepted by `pyro.tui.set_interval` (milliseconds).
pub const TUI_TIMER_MAX_INTERVAL_MS: u64 = 60_000;

/// One repeating main-VM TUI interval timer scheduled by the winit event loop.
/// `due` uses the monotonic clock so wall-clock jumps cannot stall or burst it.
/// `repeating` timers re-arm after firing; one-shots are dropped after one call.
/// `tui_scoped` timers (pyro.tui.set_interval) are released when the TUI closes;
/// app-scoped timers (pyro.timer.*) fire regardless of TUI state.
struct TuiTimer {
    id: u32,
    plugin_id: String,
    interval: Duration,
    due: Instant,
    cb: RegistryKey,
    repeating: bool,
    tui_scoped: bool,
}

/// Callbacks a plugin registers for one **Workarea TUI** tab (tab-filling,
/// `on_resize(cols, rows)`). Created at `pyro.term.create` — the legacy
/// Workarea entry point — or its m2-07 alias `pyro.tui.open { kind = "workarea" }`.
struct WorkareaTuiCallbacks {
    on_input: Option<RegistryKey>,
    on_resize: Option<RegistryKey>,
    on_close: Option<RegistryKey>,
    /// ssh-06: consulted INSTEAD of closing the tab when the app requests a
    /// close (Ctrl+W, tab close button, `File: Close Tab`). A plugin handler
    /// returning true takes over the decision: it must either call
    /// `pyro.term.close` itself (possibly after asking the user) or leave the
    /// tab open. No handler (or a false return) = plain immediate close.
    on_close_request: Option<RegistryKey>,
    /// term-02b2: split-pane terminal tabs. Called `(pane_id, cols, rows)`
    /// when a group chord splits a NEW pane into this tab's grid; the plugin
    /// must launch its shell into `pane_id` and route the pane's input by
    /// that id inside this tab's `on_input` (the app tags every input,
    /// resize, and close event with the SPLIT PANE's session id while the
    /// callbacks stay registered under the tab). Absent = this tab's plugin
    /// cannot split (the chords fall through to the shell).
    on_pane_open: Option<RegistryKey>,
    /// m2-05: audit-table context id this Workarea TUI tab declared at
    /// creation time; F1 shows exactly this context's keys.
    context: Option<String>,
    /// tui-mouse: `pyro.term.on_mouse(id, fn[, { hover = true }])` subscriber.
    /// `None` = this tab receives no mouse events and the app routes nothing for it.
    on_mouse: Option<RegistryKey>,
    /// tui-mouse: opt-in unpressed cursor motion (`move`) and exit (`leave`).
    mouse_hover: bool,
    /// tui-mouse: first `on_mouse` error already surfaced to the user.
    mouse_err_reported: bool,
    /// Structured key callback for Workarea TUI tabs (`pyro.term.on_key`).
    on_key: Option<RegistryKey>,
    key_err_reported: bool,
    /// Owning plugin id captured from `pyro._current_plugin` when this Workarea
    /// TUI tab was created. When the last tab owned by `owner_plugin` closes
    /// (and `keep_alive` is false), the engine deactivates that plugin so the
    /// next command launch starts with fresh module state.
    owner_plugin: Option<String>,
    /// Whether Ctrl+W / tab-close asks the engine's default confirmation modal
    /// when the plugin did not register `on_close_request` (or it returned false).
    /// Defaults to `true`; plugins may opt out with `confirm_close = false`.
    confirm_close: bool,
    /// When `true`, closing the last Workarea TUI tab owned by this plugin does
    /// NOT deactivate the plugin. Defaults to `false`.
    keep_alive: bool,
}

/// g-01: parse one Popup TUI `fg`/`bg` color argument. Backward compat lives
/// here: numbers stay palette indices (every pre-g-01 call passes them), and
/// strings are the `"#rrggbb"` form — exactly what `pyro.tui.rgb` returns.
/// Anything else errors with the accepted spellings instead of painting black.
fn tui_color_arg(v: LuaValue) -> LuaResult<crate::tui::TuiColor> {
    use crate::tui::TuiColor;
    match v {
        LuaValue::Integer(i) => Ok(TuiColor::Palette(i as u8)),
        LuaValue::Number(n) => Ok(TuiColor::Palette(n as u8)),
        LuaValue::String(s) => TuiColor::parse_hex(&s.to_string_lossy())
            .map_err(mlua::Error::RuntimeError),
        other => Err(mlua::Error::RuntimeError(format!(
            "TUI color must be a palette index 0-15 or \"#rrggbb\" (got {})",
            other.type_name()
        ))),
    }
}

/// g-03a/g-04: pixel-layer color argument — the cell-color spellings (palette
/// 0-15, `"#rrggbb"`) plus `"#rrggbbaa"` for per-command alpha; nil defaults
/// to the text palette color (7) so plugins can omit the color of a chart
/// annotation. Palette indices stay opaque.
fn tui_px_color_arg(v: LuaValue) -> LuaResult<crate::tui::TuiColor> {
    match v {
        LuaValue::Nil => Ok(crate::tui::TuiColor::Palette(7)),
        LuaValue::String(s) => crate::tui::TuiColor::parse_hex_px(&s.to_string_lossy())
            .map_err(mlua::Error::RuntimeError),
        v => tui_color_arg(v),
    }
}

/// g-04: where a pixel-layer API table records its commands — the Popup TUI
/// (`pyro.tui.px`) or one Workarea TUI tab (`pyro.term.px(id)`). Both tables
/// are built by the same [`build_px_table`], so they cannot drift.
#[derive(Clone)]
enum PxSink {
    Popup(Rc<RefCell<PopupTui>>),
    Term(Rc<RefCell<Workspace>>, usize),
}

impl PxSink {
    fn with_list<R>(&self, f: impl FnOnce(&mut Vec<crate::tui::PxCommand>) -> R) -> LuaResult<R> {
        match self {
            PxSink::Popup(t) => Ok(f(&mut t.borrow_mut().px_cmds)),
            PxSink::Term(ws, id) => match ws.borrow_mut().terminal_by_id_mut(*id) {
                Some(t) => {
                    t.dirty_gen = t.dirty_gen.wrapping_add(1);
                    Ok(f(&mut t.px_cmds))
                }
                None => Err(mlua::Error::RuntimeError(format!("unknown Workarea TUI id {id}"))),
            },
        }
    }

    fn push(&self, cmd: crate::tui::PxCommand) -> LuaResult<()> {
        self.with_list(|l| crate::tui::px_push(l, cmd))?
            .map_err(|m| mlua::Error::RuntimeError(m.to_string()))
    }

    /// Logical extent of the TUI the commands are relative to.
    fn size_px(&self) -> LuaResult<(f32, f32)> {
        match self {
            PxSink::Popup(t) => Ok(t.borrow().size_px()),
            PxSink::Term(ws, id) => match ws.borrow_mut().terminal_by_id_mut(*id) {
                Some(t) => Ok((
                    t.cols as f32 * crate::tui::PX_CELL_W,
                    t.rows as f32 * crate::tui::PX_CELL_H,
                )),
                None => Err(mlua::Error::RuntimeError(format!("unknown Workarea TUI id {id}"))),
            },
        }
    }
}

/// g-04: polyline vertices from a Lua table — either a flat array
/// `{x1, y1, x2, y2, ...}` (cheapest for 100s of chart points) or an array
/// of `{x, y}` pairs. Anything else is a Lua error naming both spellings.
fn px_points_arg(t: &Table) -> LuaResult<Vec<(f32, f32)>> {
    let bad = || {
        mlua::Error::RuntimeError(
            "TUI px points must be {x1, y1, x2, y2, ...} or {{x, y}, ...} of finite numbers".to_string(),
        )
    };
    let n = t.raw_len();
    if n == 0 {
        return Ok(Vec::new());
    }
    let num = |v: LuaValue| -> Option<f32> {
        match v {
            LuaValue::Integer(i) => Some(i as f32),
            LuaValue::Number(f) => Some(f as f32),
            _ => None,
        }
    };
    let first: LuaValue = t.raw_get(1)?;
    let mut pts = Vec::new();
    match first {
        LuaValue::Table(_) => {
            if n > crate::tui::PX_MAX_POLY_POINTS {
                return Err(bad());
            }
            pts.reserve(n);
            for i in 1..=n {
                let p: Table = match t.raw_get(i)? {
                    LuaValue::Table(p) => p,
                    _ => return Err(bad()),
                };
                let x = num(p.raw_get(1)?).ok_or_else(bad)?;
                let y = num(p.raw_get(2)?).ok_or_else(bad)?;
                pts.push((x, y));
            }
        }
        _ => {
            if n % 2 != 0 || n / 2 > crate::tui::PX_MAX_POLY_POINTS {
                return Err(bad());
            }
            pts.reserve(n / 2);
            let mut i = 1;
            while i < n {
                let x = num(t.raw_get(i)?).ok_or_else(bad)?;
                let y = num(t.raw_get(i + 1)?).ok_or_else(bad)?;
                pts.push((x, y));
                i += 2;
            }
        }
    }
    Ok(pts)
}

/// Authoritative Rust-side active plugin id. Stored in `mlua::Lua` app_data
/// so Lua scripts cannot spoof permissions by writing `pyro._current_plugin`.
#[derive(Clone)]
struct ActivePlugin(Rc<RefCell<Option<String>>>);

fn get_active_plugin(lua: &Lua) -> Option<String> {
    lua.app_data_ref::<ActivePlugin>()
        .and_then(|ap| ap.0.borrow().clone())
}

fn set_active_plugin_raw(lua: &Lua, owner: Option<&str>) -> Option<String> {
    let prev = if let Some(ap) = lua.app_data_ref::<ActivePlugin>() {
        std::mem::replace(&mut *ap.0.borrow_mut(), owner.map(|s| s.to_string()))
    } else {
        None
    };
    // Mirror into `pyro._current_plugin` for read-only Lua compatibility.
    if let Ok(pyro_tbl) = lua.globals().get::<Table>("pyro") {
        let _ = match owner {
            Some(n) => pyro_tbl.set("_current_plugin", n),
            None => pyro_tbl.set("_current_plugin", LuaValue::Nil),
        };
    }
    prev
}

struct PluginScopeGuard<'a> {
    lua: &'a Lua,
    prev: Option<String>,
}

impl Drop for PluginScopeGuard<'_> {
    fn drop(&mut self) {
        let _ = set_active_plugin_raw(self.lua, self.prev.as_deref());
    }
}

fn with_plugin_scope<R>(lua: &Lua, owner: Option<&str>, f: impl FnOnce() -> R) -> R {
    let prev = set_active_plugin_raw(lua, owner);
    let _guard = PluginScopeGuard { lua, prev };
    f()
}

/// Returns `true` when the currently executing plugin (per authoritative Rust
/// `ActivePlugin`, NOT Lua-writable `pyro._current_plugin`) has
/// `permissions.fs = true` in the hidden registry table `"__pyro_fs_plugins"`.
fn current_plugin_has_fs(lua: &Lua) -> bool {
    let Some(pid) = get_active_plugin(lua) else {
        return false;
    };
    if pid.is_empty() {
        return false;
    }
    lua.named_registry_value::<Table>("__pyro_fs_plugins")
        .ok()
        .and_then(|t| t.get::<bool>(pid).ok())
        .unwrap_or(false)
}

/// g-04: `image()` source — a path string (sandboxed + decode-cached) or a
/// handle returned by `load_image`. Plugins with `permissions.fs = true` may
/// read `.png` / `.webp` from arbitrary paths (size/dimension caps still apply).
fn px_image_arg(
    lua: &Lua,
    src: &LuaValue,
) -> LuaResult<Result<std::sync::Arc<crate::pixel_layer::PxImage>, String>> {
    match src {
        LuaValue::String(s) => Ok(crate::pixel_layer::load_image_with_policy(
            &s.to_string_lossy(),
            &crate::pixel_layer::default_image_roots(),
            current_plugin_has_fs(lua),
        )),
        LuaValue::Integer(i) if *i >= 0 => Ok(crate::pixel_layer::handle_get(*i as u32)
            .ok_or_else(|| format!("unknown or freed image handle {i}"))),
        LuaValue::Number(n) if *n >= 0.0 && n.fract() == 0.0 => {
            Ok(crate::pixel_layer::handle_get(*n as u32)
                .ok_or_else(|| format!("unknown or freed image handle {n}")))
        }
        other => Err(mlua::Error::RuntimeError(format!(
            "image source must be a .png path or a load_image() handle (got {})",
            other.type_name()
        ))),
    }
}

/// Build the `px` API table for one sink. Coordinates are LOGICAL px
/// relative to the TUI origin; colors accept palette 0-15, `"#rrggbb"`,
/// `"#rrggbbaa"`, `pyro.tui.rgb()` / `pyro.tui.rgba()` (nil = palette 7).
fn build_px_table(lua: &Lua, sink: PxSink) -> LuaResult<Table> {
    use crate::tui::PxCommand as C;
    let px_tbl = lua.create_table()?;

    let s = sink.clone();
    px_tbl.set(
        "rect",
        lua.create_function(move |_, (x, y, w, h, c): (f64, f64, f64, f64, LuaValue)| {
            let color = tui_px_color_arg(c)?;
            s.push(C::Rect { x: x as f32, y: y as f32, w: w as f32, h: h as f32, color })
        })?,
    )?;
    let s = sink.clone();
    px_tbl.set(
        "fill_rect",
        lua.create_function(move |_, (x, y, w, h, c): (f64, f64, f64, f64, LuaValue)| {
            let color = tui_px_color_arg(c)?;
            s.push(C::FillRect { x: x as f32, y: y as f32, w: w as f32, h: h as f32, color })
        })?,
    )?;
    // line(x1, y1, x2, y2, color [, width]): anti-aliased; width in logical
    // px (omitted/0 = 1 physical px hairline).
    let s = sink.clone();
    px_tbl.set(
        "line",
        lua.create_function(
            move |_, (x1, y1, x2, y2, c, width): (f64, f64, f64, f64, LuaValue, Option<f64>)| {
                let color = tui_px_color_arg(c)?;
                let width = width.unwrap_or(0.0);
                if width > 0.0 {
                    s.push(C::Poly {
                        pts: vec![(x1 as f32, y1 as f32), (x2 as f32, y2 as f32)],
                        closed: false,
                        width: width as f32,
                        color,
                    })
                } else {
                    s.push(C::Line { x1: x1 as f32, y1: y1 as f32, x2: x2 as f32, y2: y2 as f32, color })
                }
            },
        )?,
    )?;
    let s = sink.clone();
    px_tbl.set(
        "circle",
        lua.create_function(move |_, (cx, cy, r, c): (f64, f64, f64, LuaValue)| {
            let color = tui_px_color_arg(c)?;
            s.push(C::Circle { cx: cx as f32, cy: cy as f32, r: r as f32, color })
        })?,
    )?;
    let s = sink.clone();
    px_tbl.set(
        "fill_circle",
        lua.create_function(move |_, (cx, cy, r, c): (f64, f64, f64, LuaValue)| {
            let color = tui_px_color_arg(c)?;
            s.push(C::FillCircle { cx: cx as f32, cy: cy as f32, r: r as f32, color })
        })?,
    )?;
    let s = sink.clone();
    px_tbl.set(
        "text",
        lua.create_function(
            move |_, (x, y, text, size, c): (f64, f64, String, Option<f64>, LuaValue)| {
                let color = tui_px_color_arg(c)?;
                let size = size.unwrap_or(16.0).clamp(1.0, 200.0) as f32;
                s.push(C::Text { x: x as f32, y: y as f32, text, size, color })
            },
        )?,
    )?;
    // round_rect(x, y, w, h, radius, color [, width]): outline drawn INSIDE
    // the rect (CSS border-box); fill_round_rect(x, y, w, h, radius, color).
    let s = sink.clone();
    px_tbl.set(
        "round_rect",
        lua.create_function(
            move |_, (x, y, w, h, r, c, width): (f64, f64, f64, f64, f64, LuaValue, Option<f64>)| {
                let color = tui_px_color_arg(c)?;
                s.push(C::RoundRect {
                    x: x as f32,
                    y: y as f32,
                    w: w as f32,
                    h: h as f32,
                    radius: r as f32,
                    width: width.unwrap_or(0.0).max(0.0) as f32,
                    color,
                })
            },
        )?,
    )?;
    let s = sink.clone();
    px_tbl.set(
        "fill_round_rect",
        lua.create_function(
            move |_, (x, y, w, h, r, c): (f64, f64, f64, f64, f64, LuaValue)| {
                let color = tui_px_color_arg(c)?;
                s.push(C::FillRoundRect {
                    x: x as f32,
                    y: y as f32,
                    w: w as f32,
                    h: h as f32,
                    radius: r as f32,
                    color,
                })
            },
        )?,
    )?;
    // polyline(points, color [, width [, closed]]) / fill_polygon(points, color)
    let s = sink.clone();
    px_tbl.set(
        "polyline",
        lua.create_function(
            move |_, (pts, c, width, closed): (Table, LuaValue, Option<f64>, Option<bool>)| {
                let color = tui_px_color_arg(c)?;
                let pts = px_points_arg(&pts)?;
                s.push(C::Poly {
                    pts,
                    closed: closed.unwrap_or(false),
                    width: width.unwrap_or(0.0).max(0.0) as f32,
                    color,
                })
            },
        )?,
    )?;
    let s = sink.clone();
    px_tbl.set(
        "fill_polygon",
        lua.create_function(move |_, (pts, c): (Table, LuaValue)| {
            let color = tui_px_color_arg(c)?;
            let pts = px_points_arg(&pts)?;
            s.push(C::FillPoly { pts, color })
        })?,
    )?;
    // image(src, x, y [, w [, h [, alpha [, opts]]]]) -> true | false, err
    let s = sink.clone();
    px_tbl.set(
        "image",
        lua.create_function(
            move |lua,
                  (src, x, y, w, h, alpha, opts): (
                LuaValue,
                f64,
                f64,
                Option<f64>,
                Option<f64>,
                Option<f64>,
                Option<Table>,
            )|
                  -> LuaResult<(bool, Option<String>)> {
                let img = match px_image_arg(lua, &src)? {
                    Ok(i) => i,
                    Err(e) => return Ok((false, Some(e))),
                };
                let (iw, ih) = (img.w as f64, img.h as f64);
                let (w, h) = match (w, h) {
                    (None, None) => (iw, ih),
                    (Some(w), None) => (w, w * ih / iw),
                    (None, Some(h)) => (h * iw / ih, h),
                    (Some(w), Some(h)) => (w, h),
                };
                if !(w > 0.0 && h > 0.0) {
                    return Err(mlua::Error::RuntimeError(
                        "image width/height must be > 0".to_string(),
                    ));
                }
                let alpha = alpha.unwrap_or(1.0);
                let mut tint = [1.0_f32, 1.0_f32, 1.0_f32];
                let mut gain = 1.0_f32;
                if let Some(t) = opts {
                    if let Ok(Some(g)) = t.get::<Option<f64>>("gain") {
                        if !g.is_finite() || g < 0.0 {
                            return Err(mlua::Error::RuntimeError(
                                "image opts.gain must be a finite number >= 0".to_string(),
                            ));
                        }
                        gain = g as f32;
                    }
                    if let Ok(Some(hex)) = t.get::<Option<String>>("tint") {
                        let c = crate::tui::TuiColor::parse_hex(&hex)
                            .map_err(mlua::Error::RuntimeError)?;
                        let [r, g, b] = c.rgb();
                        tint = [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0];
                    }
                }
                s.push(C::Image {
                    img: crate::pixel_layer::PxImageRef(img),
                    x: x as f32,
                    y: y as f32,
                    w: w as f32,
                    h: h as f32,
                    alpha: alpha.clamp(0.0, 1.0) as f32,
                    tint,
                    gain,
                })?;
                Ok((true, None))
            },
        )?,
    )?;
    // load_image(path) -> handle, w, h | nil, err   (decoded once, cached)
    px_tbl.set(
        "load_image",
        lua.create_function(|lua, path: String| -> LuaResult<mlua::MultiValue> {
            let fail = |lua: &Lua, e: String| -> LuaResult<mlua::MultiValue> {
                Ok(mlua::MultiValue::from_vec(vec![
                    LuaValue::Nil,
                    LuaValue::String(lua.create_string(&e)?),
                ]))
            };
            let img = match crate::pixel_layer::load_image_with_policy(
                &path,
                &crate::pixel_layer::default_image_roots(),
                current_plugin_has_fs(lua),
            ) {
                Ok(i) => i,
                Err(e) => return fail(lua, e),
            };
            let (w, h) = (img.w as i64, img.h as i64);
            match crate::pixel_layer::handle_new(img) {
                Ok(id) => Ok(mlua::MultiValue::from_vec(vec![
                    LuaValue::Integer(id as i64),
                    LuaValue::Integer(w),
                    LuaValue::Integer(h),
                ])),
                Err(e) => fail(lua, e),
            }
        })?,
    )?;
    px_tbl.set(
        "free_image",
        lua.create_function(|_, id: u32| Ok(crate::pixel_layer::handle_free(id)))?,
    )?;
    // clear(): drop only the pixel list (cells untouched).
    let s = sink.clone();
    px_tbl.set(
        "clear",
        lua.create_function(move |_, ()| s.with_list(|l| l.clear()))?,
    )?;
    // size() -> logical w, h of the TUI the commands are relative to.
    let s = sink;
    px_tbl.set(
        "size",
        lua.create_function(move |_, ()| {
            let (w, h) = s.size_px()?;
            Ok((w, h))
        })?,
    )?;
    Ok(px_tbl)
}

/// Open a **Workarea TUI** tab: parse the shared option table and register the
/// plugin callbacks. One implementation behind both entry points —
/// `pyro.term.create` (the legacy name, kept working) and
/// `pyro.tui.open { kind = "workarea", ... }` (m2-07 alias) — so they cannot
/// drift. Returns the new tab id. `on_resize(cols, rows)` fires through
/// `emit_term_resize` whenever the tab's content area changes.
fn open_workarea_tui(
    lua: &Lua,
    opts: Option<Table>,
    ws_c: &Rc<RefCell<Workspace>>,
    tcb_c: &Rc<RefCell<HashMap<usize, WorkareaTuiCallbacks>>>,
) -> LuaResult<usize> {
    let mut title = "Terminal".to_string();
    let mut cols = 80usize;
    let mut rows = 24usize;
    let owner = current_plugin_id(lua);
    let mut cb = WorkareaTuiCallbacks {
        on_input: None,
        on_resize: None,
        on_close: None,
        on_close_request: None,
        on_pane_open: None,
        context: None,
        on_mouse: None,
        mouse_hover: false,
        mouse_err_reported: false,
        on_key: None,
        key_err_reported: false,
        owner_plugin: if owner.is_empty() { None } else { Some(owner) },
        confirm_close: true,
        keep_alive: false,
    };
    if let Some(t) = opts {
        // m2-07: this entry point IS the Workarea kind; a `kind` here must
        // agree (a caller who writes kind = "popup" here means tui.open).
        if let Ok(s) = t.get::<String>("kind") {
            match parse_tui_kind(Some(&s)) {
                Ok(TuiKind::Workarea) => {}
                _ => {
                    return Err(mlua::Error::RuntimeError(format!(
                        "pyro.term.create: kind must be \"workarea\" (got {s:?}; \"popup\" belongs to pyro.tui.open)"
                    )))
                }
            }
        }
        if let Ok(s) = t.get::<String>("title") {
            if !s.trim().is_empty() {
                title = s;
            }
        }
        if let Ok(c) = t.get::<usize>("cols") {
            cols = c.max(10);
        }
        if let Ok(r) = t.get::<usize>("rows") {
            rows = r.max(4);
        }
        if let Ok(f) = t.get::<Function>("on_input") {
            cb.on_input = Some(lua.create_registry_value(f)?);
        }
        if let Ok(f) = t.get::<Function>("on_resize") {
            cb.on_resize = Some(lua.create_registry_value(f)?);
        }
        if let Ok(f) = t.get::<Function>("on_close") {
            cb.on_close = Some(lua.create_registry_value(f)?);
        }
        if let Ok(f) = t.get::<Function>("on_close_request") {
            cb.on_close_request = Some(lua.create_registry_value(f)?);
        }
        if let Ok(f) = t.get::<Function>("on_pane_open") {
            cb.on_pane_open = Some(lua.create_registry_value(f)?);
        }
        if let Ok(s) = t.get::<String>("context") {
            if !s.trim().is_empty() {
                cb.context = Some(s);
            }
        }
        if let Ok(f) = t.get::<Function>("on_mouse") {
            cb.on_mouse = Some(lua.create_registry_value(f)?);
        }
        if let Ok(f) = t.get::<Function>("on_key") {
            cb.on_key = Some(lua.create_registry_value(f)?);
        }
        if let Ok(Some(b)) = t.get::<Option<bool>>("confirm_close") {
            cb.confirm_close = b;
        }
        if let Ok(Some(b)) = t.get::<Option<bool>>("keep_alive") {
            cb.keep_alive = b;
        }
    }
    let term_id = ws_c.borrow_mut().open_terminal_tab(title, cols, rows);
    tcb_c.borrow_mut().insert(term_id, cb);
    Ok(term_id)
}

struct SshCallbacks {
    on_connect: Option<RegistryKey>,
    on_data: Option<RegistryKey>,
    on_close: Option<RegistryKey>,
}

#[derive(Clone, Debug)]
pub struct PendingPermissionRequest {
    pub plugin_id: String,
    pub version: String,
    pub permissions: crate::plugin_manifest::ManifestPermissions,
    pub deferred_command: Option<String>,
}

struct LazyPluginEntry {
    manifest: crate::plugin_manifest::PluginManifest,
    dir: PathBuf,
    entry_path: PathBuf,
    is_moon: bool,
    origin: crate::plugin_manifest::PluginOrigin,
    activated: bool,
}

/// Embedded LuaJIT VM with FFI, LPeg, and MoonScript 1st-class support.
pub struct LuaVm {
    pub lua: Lua,
    pnt: Rc<RefCell<PntManager>>,
    bus_subs: Rc<RefCell<Vec<(u64, String, String, RegistryKey)>>>,
    next_sub_id: Rc<Cell<u64>>,
    workarea_callbacks: Rc<RefCell<std::collections::HashMap<usize, WorkareaTuiCallbacks>>>,
    term_cursors: Rc<RefCell<std::collections::HashMap<usize, crate::cursor_api::CursorSpec>>>,
    popup_cursors: Rc<RefCell<std::collections::HashMap<usize, crate::cursor_api::CursorSpec>>>,
    cursor_cache: Rc<RefCell<crate::cursor_api::CursorCache>>,
    pending_deactivates: Rc<RefCell<Vec<String>>>,
    ssh_mgr: Rc<RefCell<SshManager>>,
    ssh_callbacks: Rc<RefCell<std::collections::HashMap<usize, SshCallbacks>>>,
    /// One-shot on_end callbacks for `pyro.sound.*` voices, keyed by voice seq.
    sound_callbacks: Rc<RefCell<std::collections::HashMap<u64, (String, RegistryKey)>>>,
    /// ssh-04b: one-shot on_result callbacks for pre-dial host key probes.
    ssh_probe_callbacks: Rc<RefCell<std::collections::HashMap<usize, RegistryKey>>>,
    xfer_mgr: Rc<RefCell<TransferManager>>,
    xfer_callbacks: Rc<RefCell<std::collections::HashMap<usize, RegistryKey>>>,
    lazy_plugins: Rc<RefCell<Vec<LazyPluginEntry>>>,
    compiled_plugin_count: Rc<Cell<usize>>,
    plugin_envs: Rc<RefCell<std::collections::HashMap<String, RegistryKey>>>,
    main_deactivate_hooks: Rc<RefCell<std::collections::HashMap<String, RegistryKey>>>,
    plugins_root: Rc<RefCell<Option<PathBuf>>>,
    permission_approvals: Rc<RefCell<std::collections::HashMap<String, crate::plugin_manifest::ManifestPermissions>>>,
    pending_permission_requests: Rc<RefCell<std::collections::VecDeque<PendingPermissionRequest>>>,
    plugin_permissions: Rc<RefCell<std::collections::HashMap<String, (crate::plugin_manifest::PluginOrigin, crate::plugin_manifest::ManifestPermissions)>>>,
    bus_grants: Rc<RefCell<Vec<crate::plugin_manifest::BusGrant>>>,
    plugin_bus_specs: Rc<RefCell<std::collections::HashMap<String, crate::plugin_manifest::BusSpec>>>,
    tui_timers: Rc<RefCell<Vec<TuiTimer>>>,
    tui_timer_next_id: Rc<Cell<u32>>,
    clipboard: Rc<RefCell<Rc<crate::clipboard::AppClipboard>>>,
    pub game_surface: Rc<RefCell<Option<crate::game::GameSurface>>>,
    pub game_backend_info: Rc<RefCell<crate::game::GameBackendInfo>>,
    pub game_pending_open: Rc<RefCell<Option<crate::game::GameOpenRequest>>>,
    pub game_pending_close: Rc<Cell<bool>>,
    pub game_pending_present: Rc<Cell<bool>>,
    pub game_pending_fullscreen: Rc<Cell<Option<bool>>>,
    pub game_is_fullscreen: Rc<Cell<bool>>,
    pub game_owner_plugin: Rc<RefCell<Option<String>>>,
    pub debug_output_pending_open: Rc<Cell<bool>>,
    pub debug_output_pending_title: Rc<RefCell<Option<String>>>,
    pub console_repl_pending_open: Rc<Cell<bool>>,
    game_sprite_cache: Rc<RefCell<crate::game::sprite::SpriteCache>>,
    game_sprites: Rc<RefCell<std::collections::HashMap<u32, std::sync::Arc<crate::game::sprite::Sprite>>>>,
    game_anims: Rc<RefCell<std::collections::HashMap<u32, crate::game::apng::ApngAnim>>>,
    game_next_sprite: Rc<Cell<u32>>,
    game_fonts: Rc<RefCell<std::collections::HashMap<u32, crate::game::ttf_font::GameFont>>>,
    game_next_font: Rc<Cell<u32>>,
    game_active_font: Rc<Cell<Option<u32>>>,
    game_tilemaps: Rc<RefCell<std::collections::HashMap<u32, crate::game::tilemap::Tilemap>>>,
    game_next_tilemap: Rc<Cell<u32>>,
    pub game_loop: Rc<RefCell<crate::game::loop_state::GameLoop>>,
    game_on_frame: Rc<RefCell<Option<RegistryKey>>>,
    game_on_key: Rc<RefCell<Option<RegistryKey>>>,
    game_on_mouse: Rc<RefCell<Option<RegistryKey>>>,
    game_on_mouse_move: Rc<RefCell<Option<RegistryKey>>>,
    game_on_close: Rc<RefCell<Option<RegistryKey>>>,
    /// Game-window OS cursor spec (set by `pyro.game.set_cursor`).
    pub game_cursor_spec: Rc<RefCell<Option<crate::cursor_api::CursorSpec>>>,
    /// Named system cursor shape for the game window (`pointer`, `text`, ...).
    pub game_cursor_icon: Rc<RefCell<Option<String>>>,
}

fn current_plugin_id(lua: &Lua) -> String {
    get_active_plugin(lua)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "user".to_string())
}

fn lookup_plugin_dir(lazy_plugins: &RefCell<Vec<LazyPluginEntry>>, plugin_id: &str) -> Option<PathBuf> {
    lazy_plugins
        .borrow()
        .iter()
        .find(|e| e.manifest.name == plugin_id)
        .map(|e| e.dir.clone())
}

fn parse_sound_opts(
    opts: Option<Table>,
    default_channel: crate::audio::Channel,
    default_loop: bool,
) -> Result<(crate::audio::PlayOpts, Option<Function>), String> {
    let mut out = crate::audio::PlayOpts {
        volume: 1.0,
        fade_sec: 0.0,
        loop_play: default_loop,
        channel: default_channel,
        ..Default::default()
    };
    let mut on_end: Option<Function> = None;
    let Some(t) = opts else {
        return Ok((out, on_end));
    };
    match t.get::<LuaValue>("volume") {
        Ok(LuaValue::Nil) => {}
        Ok(LuaValue::Number(n)) if n.is_finite() => out.volume = (n as f32).clamp(0.0, 1.0),
        Ok(LuaValue::Integer(i)) => out.volume = (i as f32).clamp(0.0, 1.0),
        Ok(other) => {
            return Err(format!(
                "sound opts.volume must be a finite number (got {})",
                other.type_name()
            ));
        }
        Err(e) => return Err(format!("sound opts.volume error: {e}")),
    }
    match t.get::<LuaValue>("fade") {
        Ok(LuaValue::Nil) => {}
        Ok(LuaValue::Number(n)) if n.is_finite() && n >= 0.0 => out.fade_sec = n as f32,
        Ok(LuaValue::Integer(i)) if i >= 0 => out.fade_sec = i as f32,
        Ok(other) => {
            return Err(format!(
                "sound opts.fade must be a non-negative number (got {})",
                other.type_name()
            ));
        }
        Err(e) => return Err(format!("sound opts.fade error: {e}")),
    }
    match t.get::<LuaValue>("crossfade") {
        Ok(LuaValue::Nil) => {}
        Ok(LuaValue::Number(n)) if n.is_finite() && n >= 0.0 => out.crossfade_sec = n as f32,
        Ok(LuaValue::Integer(i)) if i >= 0 => out.crossfade_sec = i as f32,
        Ok(other) => {
            return Err(format!(
                "sound opts.crossfade must be a non-negative number (got {})",
                other.type_name()
            ));
        }
        Err(e) => return Err(format!("sound opts.crossfade error: {e}")),
    }
    match t.get::<LuaValue>("loop") {
        Ok(LuaValue::Nil) => {}
        Ok(LuaValue::Boolean(b)) => out.loop_play = b,
        Ok(other) => {
            return Err(format!(
                "sound opts.loop must be a boolean (got {})",
                other.type_name()
            ));
        }
        Err(e) => return Err(format!("sound opts.loop error: {e}")),
    }
    match t.get::<LuaValue>("loop_start") {
        Ok(LuaValue::Nil) => {}
        Ok(LuaValue::Number(n)) if n.is_finite() && n >= 0.0 => out.loop_start_sec = Some(n),
        Ok(LuaValue::Integer(i)) if i >= 0 => out.loop_start_sec = Some(i as f64),
        Ok(other) => {
            return Err(format!(
                "sound opts.loop_start must be a non-negative number (got {})",
                other.type_name()
            ));
        }
        Err(e) => return Err(format!("sound opts.loop_start error: {e}")),
    }
    match t.get::<LuaValue>("loop_end") {
        Ok(LuaValue::Nil) => {}
        Ok(LuaValue::Number(n)) if n.is_finite() && n >= 0.0 => out.loop_end_sec = Some(n),
        Ok(LuaValue::Integer(i)) if i >= 0 => out.loop_end_sec = Some(i as f64),
        Ok(other) => {
            return Err(format!(
                "sound opts.loop_end must be a non-negative number (got {})",
                other.type_name()
            ));
        }
        Err(e) => return Err(format!("sound opts.loop_end error: {e}")),
    }
    match t.get::<LuaValue>("stream") {
        Ok(LuaValue::Nil) => {}
        Ok(LuaValue::Boolean(b)) => out.stream = Some(b),
        Ok(other) => {
            return Err(format!(
                "sound opts.stream must be a boolean (got {})",
                other.type_name()
            ));
        }
        Err(e) => return Err(format!("sound opts.stream error: {e}")),
    }
    match t.get::<LuaValue>("on_end") {
        Ok(LuaValue::Nil) => {}
        Ok(LuaValue::Function(f)) => on_end = Some(f),
        Ok(other) => {
            return Err(format!(
                "sound opts.on_end must be a function (got {})",
                other.type_name()
            ));
        }
        Err(e) => return Err(format!("sound opts.on_end error: {e}")),
    }
    match t.get::<LuaValue>("channel") {
        Ok(LuaValue::Nil) => {}
        Ok(LuaValue::String(s)) => {
            let name = s.to_string_lossy();
            out.channel = crate::audio::Channel::parse(&name)
                .ok_or_else(|| format!("unknown sound channel: {name}"))?;
        }
        Ok(other) => {
            return Err(format!(
                "sound opts.channel must be a string (got {})",
                other.type_name()
            ));
        }
        Err(e) => return Err(format!("sound opts.channel error: {e}")),
    }
    Ok((out, on_end))
}

fn invoke_lua_callback<A: mlua::IntoLuaMulti>(
    plugin_id: &str,
    context: &str,
    f: &Function,
    args: A,
) -> bool {
    match f.call::<()>(args) {
        Ok(()) => true,
        Err(err) => {
            crate::console::log_stderr(format!("[pyro-plugin:{plugin_id}] {context} error:\n{err}"));
            false
        }
    }
}

pub(crate) fn register_moonscript_on(lua: &Lua) -> LuaResult<()> {
    let pkg: Table = lua.globals().get("package")?;
    let preload: Table = pkg.get("preload")?;

    // 1. Register native C module `lpeg`
    let lpeg_loader = unsafe { lua.create_c_function(luaopen_lpeg)? };
    preload.set("lpeg", lpeg_loader)?;

    // 2. Register embedded MoonScript Lua modules
    for &(mod_name, src) in MOONSCRIPT_MODULES {
        let chunk = lua.load(src).set_name(mod_name).into_function()?;
        preload.set(mod_name, chunk)?;
    }

    // 3. Initialize MoonScript & install `.moon` searcher into `package.loaders`
    lua.load(
        r#"
        local ms = require("moonscript.base")
        package.moonpath = ""
        table.insert(package.loaders, 2, function(name)
            local rel = name:gsub("%.", "/")
            for entry in package.moonpath:gmatch("[^;]+") do
                local path = entry:gsub("%?", rel)
                local f = io.open(path, "r")
                if f then
                    local src = f:read("*a")
                    f:close()
                    local fn, err = ms.loadstring(src, "@" .. path)
                    if not fn then
                        return "\n\t[moonscript compile error in " .. path .. "]: " .. tostring(err)
                    end
                    return fn
                end
            end
            return nil
        end)
        "#,
    )
    .exec()?;

    Ok(())
}

impl LuaVm {
    pub fn new(
        workspace: Rc<RefCell<Workspace>>,
        config: Rc<RefCell<PyroConfig>>,
        reload_syntax_flag: Rc<Cell<bool>>,
        tui: Rc<RefCell<PopupTui>>,
    ) -> LuaResult<Self> {
        let budget = config.borrow().pnt.clone();
        Self::new_with_clock_and_budget(
            workspace,
            config,
            reload_syntax_flag,
            tui,
            Arc::new(crate::pnt::RealClock::new()),
            budget,
        )
    }

    pub fn new_with_clock_and_budget(
        workspace: Rc<RefCell<Workspace>>,
        config: Rc<RefCell<PyroConfig>>,
        reload_syntax_flag: Rc<Cell<bool>>,
        tui: Rc<RefCell<PopupTui>>,
        clock: Arc<dyn crate::pnt::PntClock>,
        budget: crate::config::PntBudgetConfig,
    ) -> LuaResult<Self> {
        let lua = unsafe { Lua::unsafe_new() };
        lua.set_app_data(ActivePlugin(Rc::new(RefCell::new(None))));
        let has_ffi: bool = lua
            .load("local ok, f = pcall(require, 'ffi'); if ok then __FFI = f end; return ok")
            .eval()?;
        if !has_ffi {
            eprintln!("[pyro] Warning: LuaJIT FFI module could not be loaded.");
        }

        let pnt = Rc::new(RefCell::new(PntManager::new_with_clock_and_budget(
            Arc::new(|| {}),
            clock,
            budget,
        )));
        let bus_subs = Rc::new(RefCell::new(Vec::new()));
        let next_sub_id = Rc::new(Cell::new(1));
        let workarea_callbacks = Rc::new(RefCell::new(std::collections::HashMap::new()));
        let term_cursors = Rc::new(RefCell::new(std::collections::HashMap::new()));
        let popup_cursors = Rc::new(RefCell::new(std::collections::HashMap::new()));
        let cursor_cache = Rc::new(RefCell::new(crate::cursor_api::CursorCache::new()));
        let pending_deactivates = Rc::new(RefCell::new(Vec::new()));
        let ssh_mgr = Rc::new(RefCell::new(SshManager::new()));
        let ssh_callbacks = Rc::new(RefCell::new(std::collections::HashMap::new()));
        let sound_callbacks = Rc::new(RefCell::new(std::collections::HashMap::new()));
        let ssh_probe_callbacks = Rc::new(RefCell::new(std::collections::HashMap::new()));
        let xfer_mgr = Rc::new(RefCell::new(TransferManager::new()));
        let xfer_callbacks = Rc::new(RefCell::new(std::collections::HashMap::new()));
        let lazy_plugins = Rc::new(RefCell::new(Vec::new()));
        let compiled_plugin_count = Rc::new(Cell::new(0));
        let plugin_envs = Rc::new(RefCell::new(std::collections::HashMap::new()));
        let main_deactivate_hooks = Rc::new(RefCell::new(std::collections::HashMap::new()));
        let plugins_root = Rc::new(RefCell::new(None));
        let permission_approvals = Rc::new(RefCell::new(std::collections::HashMap::new()));
        let pending_permission_requests = Rc::new(RefCell::new(std::collections::VecDeque::new()));
        let plugin_permissions = Rc::new(RefCell::new(std::collections::HashMap::new()));
        let bus_grants = Rc::new(RefCell::new(Vec::new()));
        let plugin_bus_specs = Rc::new(RefCell::new(std::collections::HashMap::new()));
        let tui_timers = Rc::new(RefCell::new(Vec::new()));
        let tui_timer_next_id = Rc::new(Cell::new(1));
        let clipboard = Rc::new(RefCell::new(Rc::new(crate::clipboard::AppClipboard::new())));
        let game_surface = Rc::new(RefCell::new(None));
        let game_backend_info = Rc::new(RefCell::new(crate::game::GameBackendInfo::default()));
        let game_pending_open = Rc::new(RefCell::new(None));
        let game_pending_close = Rc::new(Cell::new(false));
        let game_pending_present = Rc::new(Cell::new(false));
        let game_pending_fullscreen = Rc::new(Cell::new(None));
        let game_is_fullscreen = Rc::new(Cell::new(false));
        let game_owner_plugin = Rc::new(RefCell::new(None));
        let debug_output_pending_open = Rc::new(Cell::new(false));
        let debug_output_pending_title = Rc::new(RefCell::new(None));
        let console_repl_pending_open = Rc::new(Cell::new(false));
        let game_sprite_cache = Rc::new(RefCell::new(crate::game::sprite::SpriteCache::new(
            crate::game::sprite::DEFAULT_CACHE_CAP,
        )));
        let game_sprites = Rc::new(RefCell::new(std::collections::HashMap::new()));
        let game_anims = Rc::new(RefCell::new(std::collections::HashMap::new()));
        let game_next_sprite = Rc::new(Cell::new(1));
        let game_fonts = Rc::new(RefCell::new(std::collections::HashMap::new()));
        let game_next_font = Rc::new(Cell::new(1));
        let game_active_font = Rc::new(Cell::new(None));
        let game_tilemaps = Rc::new(RefCell::new(std::collections::HashMap::new()));
        let game_next_tilemap = Rc::new(Cell::new(1));
        let game_loop = Rc::new(RefCell::new(crate::game::loop_state::GameLoop::default()));
        let game_on_frame = Rc::new(RefCell::new(None));
        let game_on_key = Rc::new(RefCell::new(None));
        let game_on_mouse = Rc::new(RefCell::new(None));
        let game_on_mouse_move = Rc::new(RefCell::new(None));
        let game_on_close = Rc::new(RefCell::new(None));
        let game_cursor_spec = Rc::new(RefCell::new(None));
        let game_cursor_icon: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        let vm = Self {
            lua,
            pnt,
            bus_subs,
            next_sub_id,
            workarea_callbacks,
            term_cursors,
            popup_cursors,
            cursor_cache,
            pending_deactivates,
            ssh_mgr,
            ssh_callbacks,
            sound_callbacks,
            ssh_probe_callbacks,
            xfer_mgr,
            xfer_callbacks,
            lazy_plugins,
            compiled_plugin_count,
            plugin_envs,
            main_deactivate_hooks,
            plugins_root,
            permission_approvals,
            pending_permission_requests,
            plugin_permissions,
            bus_grants,
            plugin_bus_specs,
            tui_timers,
            tui_timer_next_id,
            clipboard,
            game_surface,
            game_backend_info,
            game_pending_open,
            game_pending_close,
            game_pending_present,
            game_pending_fullscreen,
            game_is_fullscreen,
            game_owner_plugin,
            debug_output_pending_open,
            debug_output_pending_title,
            console_repl_pending_open,
            game_sprite_cache,
            game_sprites,
            game_anims,
            game_next_sprite,
            game_fonts,
            game_next_font,
            game_active_font,
            game_tilemaps,
            game_next_tilemap,
            game_loop,
            game_on_frame,
            game_on_key,
            game_on_mouse,
            game_on_mouse_move,
            game_on_close,
            game_cursor_spec,
            game_cursor_icon,
        };
        register_moonscript_on(&vm.lua)?;
        // Mirror Lua's global print() to both real stdout and the in-app Console ring buffer.
        let console_print = vm.lua.create_function(|lua, args: mlua::MultiValue| {
            let tostring: Function = lua.globals().get("tostring")?;
            let mut parts = Vec::with_capacity(args.len());
            for v in args {
                let s: String = tostring.call(v)?;
                parts.push(s);
            }
            crate::console::log_stdout(parts.join("\t"));
            Ok(())
        })?;
        vm.lua.globals().set("print", console_print)?;
        vm.register_pyro_api(workspace, config, reload_syntax_flag, tui)?;
        vm.lua.load(crate::pnt::SHARED_GLOBALS_RO_LUA).exec()?;
        Ok(vm)
    }

    pub fn set_clipboard(&self, clipboard: Rc<crate::clipboard::AppClipboard>) {
        *self.clipboard.borrow_mut() = clipboard;
    }

    pub fn dispatch_game_frame(&self, dt_sec: f64) -> bool {
        let cb: Option<Function> = self
            .game_on_frame
            .borrow()
            .as_ref()
            .and_then(|k| self.lua.registry_value::<Function>(k).ok());
        if let Some(f) = cb {
            let owner = self.game_owner_plugin.borrow().clone();
            return with_plugin_scope(&self.lua, owner.as_deref(), || {
                invoke_lua_callback("game", "on_frame", &f, dt_sec)
            });
        }
        false
    }

    pub fn dispatch_game_key(
        &self,
        key: &str,
        ctrl: bool,
        shift: bool,
        alt: bool,
        pressed: bool,
    ) -> bool {
        let cb: Option<Function> = self
            .game_on_key
            .borrow()
            .as_ref()
            .and_then(|k| self.lua.registry_value::<Function>(k).ok());
        let Some(f) = cb else {
            return false;
        };
        let Ok(mods) = self.lua.create_table() else {
            return false;
        };
        let _ = mods.set("ctrl", ctrl);
        let _ = mods.set("shift", shift);
        let _ = mods.set("alt", alt);
        let owner = self.game_owner_plugin.borrow().clone();
        with_plugin_scope(&self.lua, owner.as_deref(), || {
            invoke_lua_callback("game", "on_key", &f, (key.to_string(), mods, pressed))
        })
    }

    pub fn dispatch_game_mouse(&self, x: i32, y: i32, button: &str, pressed: bool) -> bool {
        let cb: Option<Function> = self
            .game_on_mouse
            .borrow()
            .as_ref()
            .and_then(|k| self.lua.registry_value::<Function>(k).ok());
        let Some(f) = cb else {
            return false;
        };
        let owner = self.game_owner_plugin.borrow().clone();
        with_plugin_scope(&self.lua, owner.as_deref(), || {
            invoke_lua_callback("game", "on_mouse", &f, (x, y, button.to_string(), pressed))
        })
    }

    /// Coalesced game-window cursor move/leave: `cb(x, y, inside)`. Logical coords.
    pub fn dispatch_game_mouse_move(&self, x: i32, y: i32, inside: bool) -> bool {
        let cb: Option<Function> = self
            .game_on_mouse_move
            .borrow()
            .as_ref()
            .and_then(|k| self.lua.registry_value::<Function>(k).ok());
        let Some(f) = cb else {
            return false;
        };
        let owner = self.game_owner_plugin.borrow().clone();
        with_plugin_scope(&self.lua, owner.as_deref(), || {
            invoke_lua_callback("game", "on_mouse_move", &f, (x, y, inside))
        })
    }

    pub fn dispatch_game_close(&self) -> bool {
        let owner = self.game_owner_plugin.borrow_mut().take();
        // Consume the registered callback so `on_close` fires at most once
        // even if both `pyro.game.close()` and `CloseRequested` occur.
        let key_opt = self.game_on_close.borrow_mut().take();
        let cb: Option<Function> = key_opt
            .as_ref()
            .and_then(|k| self.lua.registry_value::<Function>(k).ok());
        let Some(f) = cb else {
            return false;
        };
        with_plugin_scope(&self.lua, owner.as_deref(), || {
            invoke_lua_callback("game", "on_close", &f, ())
        })
    }

    pub fn set_pnt_wake_callback(&self, wake_cb: WakeCallback) {
        self.pnt.borrow_mut().set_wake_callback(wake_cb.clone());
        self.ssh_mgr.borrow_mut().set_wake_callback(wake_cb.clone());
        self.xfer_mgr.borrow_mut().set_wake_callback(wake_cb);
    }

    /// Unsplit convenience: `pane_id = cb_id` (see `emit_term_input_as`).
    #[cfg_attr(not(test), allow(dead_code))] // the app routes via *_as; tests + harness use this
    pub fn emit_term_input(&self, term_id: usize, data: &[u8]) {
        self.emit_term_input_as(term_id, term_id, data);
    }

    /// term-02b2: feed stdin to a terminal pane. The callback is registered
    /// under `cb_id` (the TAB's id); the event carries `pane_id` (the focused
    /// split pane's session id, == `cb_id` when unsplit). The plugin routes
    /// `pane_id` to the right PTY; ids beyond its own tab are announced by
    /// `on_pane_open`.
    pub fn emit_term_input_as(&self, cb_id: usize, pane_id: usize, data: &[u8]) {
        let (cb_opt, owner_opt) = {
            let map = self.workarea_callbacks.borrow();
            match map.get(&cb_id) {
                Some(c) => (
                    c.on_input
                        .as_ref()
                        .and_then(|k| self.lua.registry_value::<Function>(k).ok()),
                    c.owner_plugin.clone(),
                ),
                None => (None, None),
            }
        };
        if let Some(f) = cb_opt {
            if let Ok(s) = self.lua.create_string(data) {
                with_plugin_scope(&self.lua, owner_opt.as_deref(), || {
                    if let Err(e) = f.call::<()>((pane_id, s)) {
                        eprintln!("[pyro.term] on_input error: {e}");
                    }
                });
            }
        }
        self.drain_pending_deactivates();
    }

    pub fn emit_term_resize(&self, term_id: usize, cols: usize, rows: usize) {
        self.emit_term_resize_as(term_id, term_id, cols, rows);
    }

    /// term-02b2: `on_resize` under `cb_id` tagged with split pane `pane_id`.
    pub fn emit_term_resize_as(&self, cb_id: usize, pane_id: usize, cols: usize, rows: usize) {
        let (cb_opt, owner_opt) = {
            let map = self.workarea_callbacks.borrow();
            match map.get(&cb_id) {
                Some(c) => (
                    c.on_resize
                        .as_ref()
                        .and_then(|k| self.lua.registry_value::<Function>(k).ok()),
                    c.owner_plugin.clone(),
                ),
                None => (None, None),
            }
        };
        if let Some(f) = cb_opt {
            with_plugin_scope(&self.lua, owner_opt.as_deref(), || {
                if let Err(e) = f.call::<()>((pane_id, cols, rows)) {
                    eprintln!("[pyro.term] on_resize error: {e}");
                }
            });
        }
    }

    pub fn emit_term_close(&self, term_id: usize) {
        let cb = self.workarea_callbacks.borrow_mut().remove(&term_id);
        let owner_opt = cb.as_ref().and_then(|c| c.owner_plugin.clone());
        let deactivate_pid = cb.as_ref().and_then(|c| {
            if c.keep_alive {
                return None;
            }
            c.owner_plugin.clone()
        });
        // Call `on_close` BEFORE deactivating the owning plugin.
        if let Some(key) = cb.and_then(|c| c.on_close) {
            if let Ok(f) = self.lua.registry_value::<Function>(&key) {
                with_plugin_scope(&self.lua, owner_opt.as_deref(), || {
                    if let Err(e) = f.call::<()>(term_id) {
                        eprintln!("[pyro.term] on_close error: {e}");
                    }
                });
            }
        }
        if let Some(pid) = deactivate_pid {
            if !self.has_workarea_tabs_for(&pid) {
                self.deactivate_plugin(&pid);
            }
        }
        self.drain_pending_deactivates();
    }

    /// Evaluates a user-typed Console REPL line in the main Lua VM.
    ///
    /// Tries expression form (`return <code>`) first, then statement form.
    /// Temporarily wraps `_G.print` to capture inline stdout (always restored).
    /// Returns `(captured_print_lines, Ok(optional_formatted_result) | Err(msg))`.
    pub fn eval_console_lua(&self, code: &str) -> (Vec<String>, Result<Option<String>, String>) {
        let lua = &self.lua;
        let globals = lua.globals();
        let captured: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));

        let orig_print: mlua::Value = globals.get("print").unwrap_or(mlua::Value::Nil);
        let tostring_fn: Option<Function> = globals.get("tostring").ok();

        let capture_installed = if let Ok(wrapper) = {
            let cap = captured.clone();
            let orig = orig_print.clone();
            let ts = tostring_fn.clone();
            lua.create_function(move |_, args: mlua::MultiValue| {
                let mut parts = Vec::with_capacity(args.len());
                for v in &args {
                    let s = if let Some(ref f) = ts {
                        f.call::<String>(v.clone()).unwrap_or_else(|_| format!("{v:?}"))
                    } else {
                        format!("{v:?}")
                    };
                    parts.push(s);
                }
                cap.borrow_mut().push(parts.join("\t"));
                if let mlua::Value::Function(ref f) = orig {
                    let _ = f.call::<()>(args);
                }
                Ok(())
            })
        } {
            globals.set("print", wrapper).is_ok()
        } else {
            false
        };

        let expr_src = format!("return {code}");
        let chunk_res = lua
            .load(&expr_src)
            .set_name("console_repl")
            .into_function()
            .or_else(|_| lua.load(code).set_name("console_repl").into_function());

        let eval_res = match chunk_res {
            Err(e) => Err(e.to_string()),
            Ok(func) => match func.call::<mlua::MultiValue>(()) {
                Err(e) => Err(e.to_string()),
                Ok(values) => {
                    if values.is_empty() {
                        Ok(None)
                    } else {
                        let mut parts = Vec::with_capacity(values.len());
                        for v in values {
                            let s = if let Some(ref f) = tostring_fn {
                                f.call::<String>(v.clone()).unwrap_or_else(|_| format!("{v:?}"))
                            } else {
                                format!("{v:?}")
                            };
                            parts.push(s);
                        }
                        Ok(Some(parts.join("\t")))
                    }
                }
            },
        };

        if capture_installed {
            let _ = globals.set("print", orig_print);
        }

        let lines = captured.borrow().clone();
        (lines, eval_res)
    }

    /// Returns true if any live Workarea TUI tab is still owned by `plugin_id`.
    pub fn has_workarea_tabs_for(&self, plugin_id: &str) -> bool {
        self.workarea_callbacks
            .borrow()
            .values()
            .any(|c| c.owner_plugin.as_deref() == Some(plugin_id))
    }

    /// Deactivates plugins queued by `pyro.term.close` when their last Workarea
    /// TUI tab closed. Re-checks live tab ownership so a plugin that reopened a
    /// tab in the same turn is left active.
    pub fn drain_pending_deactivates(&self) {
        let pending: Vec<String> = self.pending_deactivates.borrow_mut().drain(..).collect();
        for pid in pending {
            if !self.has_workarea_tabs_for(&pid) {
                self.deactivate_plugin(&pid);
            }
        }
    }

    /// Returns whether this Workarea TUI tab should show the engine's default
    /// close-confirmation modal when the plugin did not handle `on_close_request`.
    /// Defaults to `true` unless the plugin passed `confirm_close = false`.
    pub fn term_requires_close_confirm(&self, term_id: usize) -> bool {
        self.workarea_callbacks
            .borrow()
            .get(&term_id)
            .map(|c| c.confirm_close)
            .unwrap_or(true)
    }

    /// term-02b2: one split pane died while its tab lives. The tab's
    /// `on_close(pane_id)` kills that pane's PTY; the callback table stays
    /// registered under `cb_id` for the surviving panes.
    pub fn emit_term_pane_close(&self, cb_id: usize, pane_id: usize) {
        let (cb_opt, owner_opt) = {
            let map = self.workarea_callbacks.borrow();
            match map.get(&cb_id) {
                Some(c) => (
                    c.on_close
                        .as_ref()
                        .and_then(|k| self.lua.registry_value::<Function>(k).ok()),
                    c.owner_plugin.clone(),
                ),
                None => (None, None),
            }
        };
        if let Some(f) = cb_opt {
            with_plugin_scope(&self.lua, owner_opt.as_deref(), || {
                if let Err(e) = f.call::<()>(pane_id) {
                    eprintln!("[pyro.term] on_close (pane {pane_id}) error: {e}");
                }
            });
        }
    }

    /// ssh-06: ask a Workarea TUI's plugin whether the app may close the tab
    /// right now. True = the plugin took over (it opens its own confirm
    /// popup, or closed the tab synchronously); the app must NOT close the
    /// tab. False (no handler or a false/errored return) = normal close.
    pub fn emit_term_close_request(&self, term_id: usize) -> bool {
        let (cb_opt, owner_opt) = {
            let map = self.workarea_callbacks.borrow();
            match map.get(&term_id) {
                Some(c) => (
                    c.on_close_request
                        .as_ref()
                        .and_then(|k| self.lua.registry_value::<Function>(k).ok()),
                    c.owner_plugin.clone(),
                ),
                None => (None, None),
            }
        };
        let handled = match cb_opt {
            Some(f) => with_plugin_scope(&self.lua, owner_opt.as_deref(), || {
                match f.call::<bool>(term_id) {
                    Ok(handled) => handled,
                    Err(e) => {
                        eprintln!("[pyro.term] on_close_request error: {e}");
                        false
                    }
                }
            }),
            None => false,
        };
        self.drain_pending_deactivates();
        handled
    }

    /// term-02b2: does this Workarea TUI tab's plugin support split panes
    /// (registered `on_pane_open`)? The app only consumes the split chords
    /// for tabs that answer yes; everything else passes keys to the shell.
    pub fn term_supports_panes(&self, term_id: usize) -> bool {
        self.workarea_callbacks
            .borrow()
            .get(&term_id)
            .and_then(|c| c.on_pane_open.as_ref())
            .is_some()
    }

    /// term-02b2: a group chord split a new pane into the tab owned by
    /// `tab_tid`. Ask its plugin to launch a shell into the pane session
    /// `pane_id` at `cols x rows` (and route input for `pane_id` inside
    /// `on_input`). False = no handler / handler error.
    pub fn emit_term_pane_open(&self, tab_tid: usize, pane_id: usize, cols: usize, rows: usize) -> bool {
        let (cb_opt, owner_opt) = {
            let map = self.workarea_callbacks.borrow();
            match map.get(&tab_tid) {
                Some(c) => (
                    c.on_pane_open
                        .as_ref()
                        .and_then(|k| self.lua.registry_value::<Function>(k).ok()),
                    c.owner_plugin.clone(),
                ),
                None => (None, None),
            }
        };
        match cb_opt {
            Some(f) => with_plugin_scope(&self.lua, owner_opt.as_deref(), || {
                match f.call::<()>((pane_id, cols, rows)) {
                    Ok(()) => true,
                    Err(e) => {
                        eprintln!("[pyro.term] on_pane_open error: {e}");
                        false
                    }
                }
            }),
            None => false,
        }
    }

    pub fn is_pnt_active(&self) -> bool {
        self.pnt.borrow().is_active()
    }

    /// Drains queued PNT/Bus and SSH PTY events and invokes matching UI-thread Lua/MoonScript callbacks.
    pub fn dispatch_pnt_events(&self) -> usize {
        let mut dispatched = 0_usize;

        let ssh_events = self.ssh_mgr.borrow_mut().drain_events();
        for ev in ssh_events {
            match ev {
                SshEvent::Connected { id } => {
                    let cb_opt = self
                        .ssh_callbacks
                        .borrow()
                        .get(&id)
                        .and_then(|c| c.on_connect.as_ref())
                        .and_then(|k| self.lua.registry_value::<Function>(k).ok());
                    if let Some(f) = cb_opt {
                        if let Err(e) = f.call::<()>(id) {
                            eprintln!("[pyro.ssh] on_connect error: {e}");
                        }
                        dispatched += 1;
                    }
                }
                SshEvent::Data { id, bytes } => {
                    let cb_opt = self
                        .ssh_callbacks
                        .borrow()
                        .get(&id)
                        .and_then(|c| c.on_data.as_ref())
                        .and_then(|k| self.lua.registry_value::<Function>(k).ok());
                    if let Some(f) = cb_opt {
                        if let Ok(s) = self.lua.create_string(&bytes) {
                            if let Err(e) = f.call::<()>((id, s)) {
                                eprintln!("[pyro.ssh] on_data error: {e}");
                            }
                            dispatched += 1;
                        }
                    }
                }
                SshEvent::Closed { id, reason } => {
                    let cb_opt = self
                        .ssh_callbacks
                        .borrow_mut()
                        .remove(&id)
                        .and_then(|c| c.on_close)
                        .and_then(|k| self.lua.registry_value::<Function>(&k).ok());
                    if let Some(f) = cb_opt {
                        if let Err(e) = f.call::<()>((id, reason)) {
                            eprintln!("[pyro.ssh] on_close error: {e}");
                        }
                        dispatched += 1;
                    }
                    self.lua.expire_registry_values();
                }
                SshEvent::ProbeResult { id, key, error } => {
                    // ssh-04b: one-shot probe callback on_result(id, ok, info).
                    let cb = self
                        .ssh_probe_callbacks
                        .borrow_mut()
                        .remove(&id)
                        .and_then(|k| self.lua.registry_value::<Function>(&k).ok());
                    if let Some(f) = cb {
                        if let Ok(info) = self.lua.create_table() {
                            let ok = key.is_some();
                            if let Some((key_type, key_b64)) = &key {
                                info.set("key_type", key_type.as_str()).ok();
                                info.set("key_b64", key_b64.as_str()).ok();
                                if let Some(fp) =
                                    crate::hostkey::fingerprint(key_type, key_b64)
                                {
                                    info.set("fingerprint", fp).ok();
                                }
                            } else if let Some(e) = &error {
                                info.set("error", e.as_str()).ok();
                            }
                            if let Err(e) = f.call::<()>((id, ok, info)) {
                                eprintln!("[pyro.ssh] probe on_result error: {e}");
                            }
                            dispatched += 1;
                        }
                    }
                    self.lua.expire_registry_values();
                }
            }
        }

        let xfer_events = self.xfer_mgr.borrow_mut().drain_events();
        for ev in xfer_events {
            let sid = match &ev {
                TransferEvent::Connected { id, .. }
                | TransferEvent::DirListed { id, .. }
                | TransferEvent::TransferDone { id, .. }
                | TransferEvent::OpOk { id, .. }
                | TransferEvent::Error { id, .. }
                | TransferEvent::Closed { id } => *id,
            };
            let is_closed = matches!(ev, TransferEvent::Closed { .. });
            let cb_opt = if is_closed {
                self.xfer_callbacks
                    .borrow_mut()
                    .remove(&sid)
                    .and_then(|k| self.lua.registry_value::<Function>(&k).ok())
            } else {
                self.xfer_callbacks
                    .borrow()
                    .get(&sid)
                    .and_then(|k| self.lua.registry_value::<Function>(k).ok())
            };
            if let Some(f) = cb_opt {
                if let Ok(tbl) = self.lua.create_table() {
                    let _ = tbl.set("id", sid);
                    match ev {
                        TransferEvent::Connected { cwd, .. } => {
                            let _ = tbl.set("type", "connected");
                            let _ = tbl.set("cwd", cwd);
                        }
                        TransferEvent::DirListed { path, entries, .. } => {
                            let _ = tbl.set("type", "dir_listed");
                            let _ = tbl.set("path", path);
                            if let Ok(list) = self.lua.create_table() {
                                for (idx, e) in entries.into_iter().enumerate() {
                                    if let Ok(row) = self.lua.create_table() {
                                        let _ = row.set("name", e.name);
                                        let _ = row.set("is_dir", e.is_dir);
                                        let _ = row.set("size", e.size);
                                        let _ = row.set("perms", e.perms);
                                        let _ = row.set("mtime", e.mtime);
                                        let _ = list.set(idx + 1, row);
                                    }
                                }
                                let _ = tbl.set("entries", list);
                            }
                        }
                        TransferEvent::TransferDone { op, path, bytes, .. } => {
                            let _ = tbl.set("type", "transfer_done");
                            let _ = tbl.set("op", op);
                            let _ = tbl.set("path", path);
                            let _ = tbl.set("bytes", bytes);
                        }
                        TransferEvent::OpOk { op, detail, .. } => {
                            let _ = tbl.set("type", "op_ok");
                            let _ = tbl.set("op", op);
                            let _ = tbl.set("detail", detail);
                        }
                        TransferEvent::Error { op, message, .. } => {
                            let _ = tbl.set("type", "error");
                            let _ = tbl.set("op", op);
                            let _ = tbl.set("message", message);
                        }
                        TransferEvent::Closed { .. } => {
                            let _ = tbl.set("type", "closed");
                        }
                    }
                    if let Err(e) = f.call::<()>(tbl) {
                        eprintln!("[pyro.sftp] on_event error: {e}");
                    }
                    dispatched += 1;
                }
            }
            if is_closed {
                self.lua.expire_registry_values();
            }
        }

        let events = self.pnt.borrow().drain_ui_events();
        if events.is_empty() {
            return dispatched;
        }
        for ev in events {
            let topic = ev.topic;
            let publisher_id = ev.publisher_id;
            let conn_owner = ev.conn_owner;
            let val = ev.val;
            let visibility = self.topic_visibility(&publisher_id, &topic);
            let matching: Vec<(String, Function)> = {
                let subs = self.bus_subs.borrow();
                subs.iter()
                    .filter(|(_, _, pat, _)| topic_matches(pat, &topic))
                    .filter_map(|(_, pid, _, key)| {
                        self.lua
                            .registry_value::<Function>(key)
                            .ok()
                            .map(|f| (pid.clone(), f))
                    })
                    .collect()
            };
            let mut cached_lua_val: Option<LuaValue> = None;
            for (plugin_id, f) in matching {
                if !self.can_deliver_bus_event(
                    &plugin_id,
                    &publisher_id,
                    &topic,
                    visibility,
                    conn_owner.as_deref(),
                ) {
                    self.pnt.borrow_mut().record_strike(
                        &plugin_id,
                        crate::pnt::StrikeKind::Error,
                        &format!("unauthorized bus subscribe on '{topic}' from '{publisher_id}'"),
                    );
                    continue;
                }
                if cached_lua_val.is_none() {
                    if let Ok(v) = val.to_lua(&self.lua) {
                        cached_lua_val = Some(v);
                    }
                }
                if let Some(ref lua_val) = cached_lua_val {
                    invoke_lua_callback(
                        &plugin_id,
                        &format!("pyro.bus('{topic}')"),
                        &f,
                        (topic.as_str(), lua_val.clone()),
                    );
                    dispatched += 1;
                }
            }
        }
        dispatched
    }

    fn topic_visibility(
        &self,
        publisher_id: &str,
        topic: &str,
    ) -> crate::plugin_manifest::BusVisibility {
        let specs = self.plugin_bus_specs.borrow();
        let Some(spec) = specs.get(publisher_id) else {
            return crate::plugin_manifest::BusVisibility::Public;
        };
        let mut best: Option<(usize, crate::plugin_manifest::BusVisibility)> = None;
        for (pat, vis) in &spec.exports {
            if topic_matches(pat, topic) {
                let score = pat.len();
                if best.map_or(true, |(b_score, _)| score > b_score) {
                    best = Some((score, *vis));
                }
            }
        }
        best.map(|(_, v)| v)
            .unwrap_or(crate::plugin_manifest::BusVisibility::Public)
    }

    fn can_deliver_bus_event(
        &self,
        subscriber_id: &str,
        publisher_id: &str,
        topic: &str,
        visibility: crate::plugin_manifest::BusVisibility,
        conn_owner: Option<&str>,
    ) -> bool {
        if subscriber_id == "user" {
            return true;
        }
        if topic.starts_with("net.") {
            return conn_owner == Some(subscriber_id);
        }
        match visibility {
            crate::plugin_manifest::BusVisibility::Public => true,
            crate::plugin_manifest::BusVisibility::Private => subscriber_id == publisher_id,
            crate::plugin_manifest::BusVisibility::Restricted => {
                if subscriber_id == publisher_id {
                    return true;
                }
                let declared = self
                    .plugin_bus_specs
                    .borrow()
                    .get(subscriber_id)
                    .is_some_and(|spec| spec.subscribe.iter().any(|p| topic_matches(p, topic)));
                if !declared {
                    return false;
                }
                self.bus_grants.borrow().iter().any(|g| {
                    g.subscriber == subscriber_id
                        && g.publisher == publisher_id
                        && topic_matches(&g.topic_pattern, topic)
                })
            }
        }
    }

    pub fn list_bus_grants(&self) -> Vec<crate::plugin_manifest::BusGrant> {
        self.bus_grants.borrow().clone()
    }

    #[allow(dead_code)]
    pub fn add_bus_grant(&self, grant: crate::plugin_manifest::BusGrant) -> Result<(), String> {
        let mut grants = self.bus_grants.borrow_mut();
        if !grants.iter().any(|g| {
            g.subscriber == grant.subscriber
                && g.topic_pattern == grant.topic_pattern
                && g.publisher == grant.publisher
        }) {
            grants.push(grant);
        }
        if let Some(root) = self.plugins_root.borrow().as_ref() {
            crate::plugin_manifest::save_bus_grants(root, &grants)?;
        }
        Ok(())
    }

    pub fn revoke_bus_grant(
        &self,
        subscriber: &str,
        topic_pattern: &str,
        publisher: &str,
    ) -> Result<usize, String> {
        {
            let mut grants = self.bus_grants.borrow_mut();
            grants.retain(|g| {
                !(g.subscriber == subscriber
                    && g.topic_pattern == topic_pattern
                    && g.publisher == publisher)
            });
            if let Some(root) = self.plugins_root.borrow().as_ref() {
                crate::plugin_manifest::save_bus_grants(root, &grants)?;
            }
        }
        let mut subs = self.bus_subs.borrow_mut();
        let mut removed = 0usize;
        let mut i = 0;
        while i < subs.len() {
            if subs[i].1 == subscriber
                && (topic_matches(topic_pattern, &subs[i].2)
                    || topic_matches(&subs[i].2, topic_pattern))
            {
                let (_, _, _, key) = subs.swap_remove(i);
                let _ = self.lua.remove_registry_value(key);
                removed += 1;
            } else {
                i += 1;
            }
        }
        Ok(removed)
    }

    /// Deactivates a plugin: invokes Main/PNT `on_deactivate` hooks and releases all PNT, Bus,
    /// `package.loaded`, and `_ENV` resources owned by `plugin_id`.
    #[allow(dead_code)]
    pub fn deactivate_plugin(&self, plugin_id: &str) {
        self.release_plugin(plugin_id);
    }

    /// Releases all PNT connections, bus subscriptions, and `_ENV` tables owned by `plugin_id`.
    #[allow(dead_code)]
    pub fn release_plugin(&self, plugin_id: &str) {
        if let Some(hook_key) = self.main_deactivate_hooks.borrow_mut().remove(plugin_id) {
            if let Ok(f) = self.lua.registry_value::<Function>(&hook_key) {
                invoke_lua_callback(plugin_id, "on_deactivate", &f, ());
            }
            let _ = self.lua.remove_registry_value(hook_key);
        }
        {
            let mut subs = self.bus_subs.borrow_mut();
            let mut idx = 0;
            while idx < subs.len() {
                if subs[idx].1 == plugin_id {
                    let (_, _, _, key) = subs.swap_remove(idx);
                    let _ = self.lua.remove_registry_value(key);
                } else {
                    idx += 1;
                }
            }
        }
        {
            // Release any TUI interval timers registered by this plugin so a
            // reload/deactivation cannot keep a dead plugin's callback ticking.
            let mut timers = self.tui_timers.borrow_mut();
            let mut idx = 0;
            while idx < timers.len() {
                if timers[idx].plugin_id == plugin_id {
                    let t = timers.swap_remove(idx);
                    let _ = self.lua.remove_registry_value(t.cb);
                } else {
                    idx += 1;
                }
            }
        }
        if let Some(env_key) = self.plugin_envs.borrow_mut().remove(plugin_id) {
            let _ = self.lua.remove_registry_value(env_key);
        }
        crate::pnt::clear_scoped_package_loaded(&self.lua, plugin_id);
        for entry in self.lazy_plugins.borrow_mut().iter_mut() {
            if entry.manifest.name == plugin_id {
                entry.activated = false;
            }
        }
        self.lua.expire_registry_values();
        crate::audio::release_plugin(plugin_id);
        if let Some(dir) = lookup_plugin_dir(&self.lazy_plugins, plugin_id) {
            let canon = std::fs::canonicalize(&dir).unwrap_or(dir);
            crate::pixel_layer::release_plugin_root(&canon);
        }
        self.pnt.borrow().release_plugin_sync(plugin_id);
        self.cursor_cache.borrow_mut().evict_plugin(plugin_id);
        let tc_before = self.term_cursors.borrow().len();
        self.term_cursors
            .borrow_mut()
            .retain(|_, spec| spec.owner_plugin() != Some(plugin_id));
        let pc_before = self.popup_cursors.borrow().len();
        self.popup_cursors
            .borrow_mut()
            .retain(|_, spec| spec.owner_plugin() != Some(plugin_id));
        if self.term_cursors.borrow().len() != tc_before
            || self.popup_cursors.borrow().len() != pc_before
        {
            self.cursor_cache.borrow_mut().bump_generation();
        }
    }

    #[allow(dead_code)]
    pub fn main_plugin_envs_count(&self) -> usize {
        self.plugin_envs.borrow().len()
    }

    #[allow(dead_code)]
    pub fn get_or_create_plugin_env(&self, plugin_id: &str) -> LuaResult<Table> {
        if let Some(key) = self.plugin_envs.borrow().get(plugin_id) {
            if let Ok(tbl) = self.lua.registry_value::<Table>(key) {
                return Ok(tbl);
            }
        }
        let make_fn: Function = self.lua.globals().get("__pyro_new_plugin_env")?;
        let env: Table = make_fn.call(())?;
        let key = self.lua.create_registry_value(&env)?;
        self.plugin_envs.borrow_mut().insert(plugin_id.to_string(), key);
        Ok(env)
    }

    #[allow(dead_code)]
    pub fn audit_pnt_and_bus_counts(&self) -> (usize, crate::pnt::PntAuditStats) {
        (self.bus_subs.borrow().len(), self.pnt.borrow().inspect_stats())
    }

    pub fn pnt_plugin_stats(&self) -> Vec<crate::pnt::PluginStatsSnapshot> {
        self.pnt.borrow().query_plugin_stats()
    }

    pub fn resume_pnt_plugin(&self, plugin_id: &str) -> bool {
        self.pnt.borrow().resume_plugin(plugin_id)
    }

    pub fn drain_pnt_alerts(&self) -> Vec<crate::pnt::PntAlert> {
        self.pnt.borrow().drain_alerts()
    }

    pub fn drain_audio_events(&self) {
        let events = crate::audio::drain_events();
        if events.is_empty() {
            return;
        }
        for ev in events {
            let cb_opt = self.sound_callbacks.borrow_mut().remove(&ev.seq);
            let Some((plugin_id, key)) = cb_opt else {
                continue;
            };
            if let Ok(func) = self.lua.registry_value::<Function>(&key) {
                if let Ok(tbl) = self.lua.create_table() {
                    let _ = tbl.set("id", ev.sound_id);
                    let _ = tbl.set("channel", ev.channel.as_str());
                    let _ = tbl.set("reason", ev.reason.as_str());
                    if let Some(err) = ev.error {
                        let _ = tbl.set("error", err);
                    }
                    invoke_lua_callback(&plugin_id, "sound.on_end", &func, tbl);
                }
            }
            let _ = self.lua.remove_registry_value(key);
        }
    }

    pub fn set_pnt_budget(&self, budget: crate::config::PntBudgetConfig) {
        self.pnt.borrow_mut().set_budget(budget);
    }

    fn register_pyro_api(
        &self,
        workspace: Rc<RefCell<Workspace>>,
        config: Rc<RefCell<PyroConfig>>,
        reload_syntax_flag: Rc<Cell<bool>>,
        tui: Rc<RefCell<PopupTui>>,
    ) -> LuaResult<()> {
        let ver = env!("CARGO_PKG_VERSION");
        let setup = format!(
            r#"
            pyro = {{
                version = "{ver}",
                _current_plugin = nil,
                _commands = {{}},
                _command_meta = {{}},
                _bindings = {{}},
                _hooks = {{}},
                _pending_alerts = {{}},
                buffer = {{}},
                workspace = {{}},
                view = {{}},
                theme = {{}},
                term = {{}},
                term_profiles = {{}},
                ssh = {{}},
                hostkey = {{}},
                sftp = {{}},
                tui = {{}},
                timer = {{}},
                fs = {{}},
                net = {{}},
                bus = {{}},
            }}
            local function qualify_cmd(name)
                if pyro._current_plugin and not string.find(name, ":", 1, true) then
                    return pyro._current_plugin .. ":" .. name
                end
                return name
            end
            function pyro.command(name, fn, desc)
                if type(name) ~= "string" then
                    error("pyro.command: expected string for argument #1 (name), got " .. type(name), 2)
                end
                if type(fn) ~= "function" then
                    error("pyro.command: expected function for argument #2 (fn), got " .. type(fn), 2)
                end
                if desc ~= nil and type(desc) ~= "string" then
                    error("pyro.command: expected string or nil for argument #3 (desc), got " .. type(desc), 2)
                end
                local full = qualify_cmd(name)
                pyro._commands[full] = fn
                pyro._command_meta[full] = {{ id = full, desc = desc or "", plugin_id = pyro._current_plugin }}
            end
            function pyro.bind(chord, target)
                if type(target) == "string" then
                    pyro._bindings[string.lower(chord)] = qualify_cmd(target)
                else
                    pyro._bindings[string.lower(chord)] = target
                end
            end
            function pyro.emit(event, ...)
                local list = pyro._hooks[event]
                if list then
                    for _, fn in ipairs(list) do
                        local ok, err = pcall(fn, ...)
                        if not ok then
                            pyro.alert("Plugin Error (" .. tostring(event) .. ")", tostring(err))
                        end
                    end
                end
            end
            function pyro.alert(title, body)
                table.insert(pyro._pending_alerts, {{ title = tostring(title), body = tostring(body) }})
            end
            "#
        );
        self.lua.load(&setup).exec()?;

        let pyro_tbl: Table = self.lua.globals().get("pyro")?;
        let buf_tbl: Table = pyro_tbl.get("buffer")?;
        let ws_tbl: Table = pyro_tbl.get("workspace")?;

        // pyro.insert(text) & pyro.buffer.insert(text)
        let ws_c = workspace.clone();
        let insert_fn = self.lua.create_function(move |_, text: String| {
            if let Some(buf) = ws_c.borrow_mut().lua_text_buffer_mut() {
                buf.insert_str(&text);
            }
            Ok(())
        })?;
        pyro_tbl.set("insert", insert_fn.clone())?;
        // Register pyro.on in Rust so the callback owner is captured from the
        // authoritative Rust ActivePlugin (never Lua-writable _current_plugin).
        pyro_tbl.set(
            "on",
            self.lua.create_function(|lua, (event, f): (String, Function)| {
                let owner = get_active_plugin(lua);
                let pyro_tbl: Table = lua.globals().get("pyro")?;
                let hooks: Table = pyro_tbl.get("_hooks")?;
                let list: Table = match hooks.get::<Option<Table>>(event.as_str())? {
                    Some(t) => t,
                    None => {
                        let t = lua.create_table()?;
                        hooks.set(event.as_str(), t.clone())?;
                        t
                    }
                };
                let key = lua.create_registry_value(f)?;
                let wrapper = lua.create_function(move |lua, args: mlua::MultiValue| {
                    let cb = lua.registry_value::<Function>(&key)?;
                    with_plugin_scope(lua, owner.as_deref(), || cb.call::<()>(args))
                })?;
                let len = list.len()?;
                list.set(len + 1, wrapper)?;
                Ok(())
            })?,
        )?;
        buf_tbl.set("insert", insert_fn.clone())?;
        buf_tbl.set("replace_selection", insert_fn)?;

        // pyro.buffer.get_text()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "get_text",
            self.lua.create_function(move |_, ()| {
                let text = ws_c
                    .borrow()
                    .lua_text_buffer()
                    .map(|b| b.rope.to_string())
                    .unwrap_or_default();
                Ok(text)
            })?,
        )?;

        // pyro.buffer.set_text(text)
        let ws_c = workspace.clone();
        buf_tbl.set(
            "set_text",
            self.lua.create_function(move |_, text: String| {
                if let Some(buf) = ws_c.borrow_mut().lua_text_buffer_mut() {
                    buf.set_text(&text);
                }
                Ok(())
            })?,
        )?;

        // pyro.buffer.get_selection()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "get_selection",
            self.lua.create_function(move |_, ()| {
                let sel = ws_c
                    .borrow()
                    .lua_text_buffer()
                    .and_then(|b| b.selected_text());
                Ok(sel)
            })?,
        )?;

        // pyro.buffer.line_count()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "line_count",
            self.lua.create_function(move |_, ()| {
                let n = ws_c
                    .borrow()
                    .lua_text_buffer()
                    .map(|b| b.rope.len_lines())
                    .unwrap_or(0);
                Ok(n)
            })?,
        )?;

        // pyro.buffer.get_line(1-based line_num)
        let ws_c = workspace.clone();
        buf_tbl.set(
            "get_line",
            self.lua.create_function(move |_, line_num: usize| {
                if line_num == 0 {
                    return Ok(None);
                }
                let res = ws_c
                    .borrow()
                    .lua_text_buffer()
                    .and_then(|b| b.get_line_text(line_num - 1));
                Ok(res)
            })?,
        )?;

        // pyro.buffer.set_line(1-based line_num, text)
        let ws_c = workspace.clone();
        buf_tbl.set(
            "set_line",
            self.lua
                .create_function(move |_, (line_num, text): (usize, String)| {
                    if line_num == 0 {
                        return Ok(false);
                    }
                    let ok = ws_c
                        .borrow_mut()
                        .lua_text_buffer_mut()
                        .map(|b| b.set_line_text(line_num - 1, &text))
                        .unwrap_or(false);
                    Ok(ok)
                })?,
        )?;

        // pyro.buffer.cursor() -> 1-based line, col
        let ws_c = workspace.clone();
        buf_tbl.set(
            "cursor",
            self.lua.create_function(move |_, ()| {
                let (l, c) = ws_c
                    .borrow()
                    .lua_text_buffer()
                    .map(|b| (b.cursor_line + 1, b.cursor_col + 1))
                    .unwrap_or((1, 1));
                Ok((l, c))
            })?,
        )?;

        // pyro.buffer.set_cursor(1-based line, col)
        let ws_c = workspace.clone();
        buf_tbl.set(
            "set_cursor",
            self.lua
                .create_function(move |_, (line, col): (usize, usize)| {
                    if let Some(buf) = ws_c.borrow_mut().lua_text_buffer_mut() {
                        buf.set_cursor_clamped(line.saturating_sub(1), col.saturating_sub(1));
                    }
                    Ok(())
                })?,
        )?;

        // pyro.buffer.path()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "path",
            self.lua.create_function(move |_, ()| {
                let p = ws_c
                    .borrow()
                    .lua_text_buffer()
                    .and_then(|b| b.path.as_ref())
                    .map(|p| p.to_string_lossy().into_owned());
                Ok(p)
            })?,
        )?;

        // pyro.buffer.is_dirty()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "is_dirty",
            self.lua.create_function(move |_, ()| {
                let dirty = ws_c
                    .borrow()
                    .lua_text_buffer()
                    .map(|b| b.dirty)
                    .unwrap_or(false);
                Ok(dirty)
            })?,
        )?;

        // pyro.buffer.save()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "save",
            self.lua.create_function(move |_, ()| {
                let ok = ws_c
                    .borrow_mut()
                    .lua_text_buffer_mut()
                    .map(|b| b.path.is_some() && b.save().is_ok())
                    .unwrap_or(false);
                Ok(ok)
            })?,
        )?;

        // pyro.buffer.undo()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "undo",
            self.lua.create_function(move |_, ()| {
                let ok = ws_c
                    .borrow_mut()
                    .lua_text_buffer_mut()
                    .map(|b| b.undo())
                    .unwrap_or(false);
                Ok(ok)
            })?,
        )?;

        // pyro.buffer.redo()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "redo",
            self.lua.create_function(move |_, ()| {
                let ok = ws_c
                    .borrow_mut()
                    .lua_text_buffer_mut()
                    .map(|b| b.redo())
                    .unwrap_or(false);
                Ok(ok)
            })?,
        )?;

        // pyro.buffer.delete_line()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "delete_line",
            self.lua.create_function(move |_, ()| {
                if let Some(b) = ws_c.borrow_mut().lua_text_buffer_mut() {
                    b.delete_line();
                }
                Ok(())
            })?,
        )?;

        // pyro.buffer.paste_and_indent(text)
        let ws_c = workspace.clone();
        buf_tbl.set(
            "paste_and_indent",
            self.lua.create_function(move |_, text: String| {
                if let Some(b) = ws_c.borrow_mut().lua_text_buffer_mut() {
                    b.paste_and_indent(&text);
                }
                Ok(())
            })?,
        )?;

        // pyro.buffer.duplicate_line()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "duplicate_line",
            self.lua.create_function(move |_, ()| {
                if let Some(b) = ws_c.borrow_mut().lua_text_buffer_mut() {
                    b.duplicate_line();
                }
                Ok(())
            })?,
        )?;

        // pyro.buffer.select_line()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "select_line",
            self.lua.create_function(move |_, ()| {
                if let Some(b) = ws_c.borrow_mut().lua_text_buffer_mut() {
                    b.select_line_extend();
                }
                Ok(())
            })?,
        )?;

        // pyro.buffer.toggle_comment()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "toggle_comment",
            self.lua.create_function(move |_, ()| {
                if let Some(b) = ws_c.borrow_mut().lua_text_buffer_mut() {
                    b.toggle_comment();
                }
                Ok(())
            })?,
        )?;

        // pyro.buffer.indent_lines(tab_size?)
        let ws_c = workspace.clone();
        buf_tbl.set(
            "indent_lines",
            self.lua.create_function(move |_, tab_size: Option<usize>| {
                if let Some(b) = ws_c.borrow_mut().lua_text_buffer_mut() {
                    b.indent_lines(tab_size.unwrap_or(4));
                }
                Ok(())
            })?,
        )?;

        // pyro.buffer.unindent_lines(tab_size?)
        let ws_c = workspace.clone();
        buf_tbl.set(
            "unindent_lines",
            self.lua.create_function(move |_, tab_size: Option<usize>| {
                if let Some(b) = ws_c.borrow_mut().lua_text_buffer_mut() {
                    b.unindent(tab_size.unwrap_or(4));
                }
                Ok(())
            })?,
        )?;

        // pyro.buffer.reindent_lines(tab_size?)
        let ws_c = workspace.clone();
        buf_tbl.set(
            "reindent_lines",
            self.lua.create_function(move |_, tab_size: Option<usize>| {
                let ok = ws_c
                    .borrow_mut()
                    .lua_text_buffer_mut()
                    .map(|b| b.reindent_lines(tab_size.unwrap_or(4)))
                    .unwrap_or(false);
                Ok(ok)
            })?,
        )?;

        // pyro.buffer.move_line_up()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "move_line_up",
            self.lua.create_function(move |_, ()| {
                if let Some(b) = ws_c.borrow_mut().lua_text_buffer_mut() {
                    b.move_lines_vertical(true);
                }
                Ok(())
            })?,
        )?;

        // pyro.buffer.move_line_down()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "move_line_down",
            self.lua.create_function(move |_, ()| {
                if let Some(b) = ws_c.borrow_mut().lua_text_buffer_mut() {
                    b.move_lines_vertical(false);
                }
                Ok(())
            })?,
        )?;

        // pyro.buffer.join_lines()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "join_lines",
            self.lua.create_function(move |_, ()| {
                if let Some(b) = ws_c.borrow_mut().lua_text_buffer_mut() {
                    b.join_lines();
                }
                Ok(())
            })?,
        )?;

        // pyro.buffer.trim_trailing_whitespace()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "trim_trailing_whitespace",
            self.lua.create_function(move |_, ()| {
                let count = ws_c
                    .borrow_mut()
                    .lua_text_buffer_mut()
                    .map(|b| b.trim_trailing_whitespace())
                    .unwrap_or(0);
                Ok(count)
            })?,
        )?;

        // pyro.buffer.jump_to_matching_bracket()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "jump_to_matching_bracket",
            self.lua.create_function(move |_, ()| {
                let ok = ws_c
                    .borrow_mut()
                    .lua_text_buffer_mut()
                    .map(|b| b.jump_to_matching_bracket(false))
                    .unwrap_or(false);
                Ok(ok)
            })?,
        )?;

        // pyro.buffer.select_to_matching_bracket()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "select_to_matching_bracket",
            self.lua.create_function(move |_, ()| {
                let ok = ws_c
                    .borrow_mut()
                    .lua_text_buffer_mut()
                    .map(|b| b.jump_to_matching_bracket(true))
                    .unwrap_or(false);
                Ok(ok)
            })?,
        )?;

        // pyro.buffer.to_uppercase()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "to_uppercase",
            self.lua.create_function(move |_, ()| {
                let ok = ws_c
                    .borrow_mut()
                    .lua_text_buffer_mut()
                    .map(|b| b.transform_selection_case(true))
                    .unwrap_or(false);
                Ok(ok)
            })?,
        )?;

        // pyro.buffer.to_lowercase()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "to_lowercase",
            self.lua.create_function(move |_, ()| {
                let ok = ws_c
                    .borrow_mut()
                    .lua_text_buffer_mut()
                    .map(|b| b.transform_selection_case(false))
                    .unwrap_or(false);
                Ok(ok)
            })?,
        )?;

        // pyro.buffer.sort_lines()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "sort_lines",
            self.lua.create_function(move |_, ()| {
                let ok = ws_c
                    .borrow_mut()
                    .lua_text_buffer_mut()
                    .map(|b| b.sort_lines())
                    .unwrap_or(false);
                Ok(ok)
            })?,
        )?;

        // pyro.buffer.insert_line_below()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "insert_line_below",
            self.lua.create_function(move |_, ()| {
                if let Some(b) = ws_c.borrow_mut().lua_text_buffer_mut() {
                    b.insert_line_below();
                }
                Ok(())
            })?,
        )?;

        // pyro.buffer.insert_line_above()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "insert_line_above",
            self.lua.create_function(move |_, ()| {
                if let Some(b) = ws_c.borrow_mut().lua_text_buffer_mut() {
                    b.insert_line_above();
                }
                Ok(())
            })?,
        )?;

        // pyro.buffer.delete_to_line_start()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "delete_to_line_start",
            self.lua.create_function(move |_, ()| {
                if let Some(b) = ws_c.borrow_mut().lua_text_buffer_mut() {
                    b.delete_to_line_start();
                }
                Ok(())
            })?,
        )?;

        // pyro.buffer.delete_to_line_end()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "delete_to_line_end",
            self.lua.create_function(move |_, ()| {
                if let Some(b) = ws_c.borrow_mut().lua_text_buffer_mut() {
                    b.delete_to_line_end();
                }
                Ok(())
            })?,
        )?;

        // pyro.buffer.cursor_count()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "cursor_count",
            self.lua.create_function(move |_, ()| {
                let count = ws_c
                    .borrow()
                    .lua_text_buffer()
                    .map(|b| b.cursor_count())
                    .unwrap_or(1);
                Ok(count)
            })?,
        )?;

        // pyro.buffer.select_all_occurrences()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "select_all_occurrences",
            self.lua.create_function(move |_, ()| {
                let count = ws_c
                    .borrow_mut()
                    .lua_text_buffer_mut()
                    .map(|b| b.select_all_occurrences())
                    .unwrap_or(0);
                Ok(count)
            })?,
        )?;

        // pyro.buffer.split_selection_into_lines()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "split_selection_into_lines",
            self.lua.create_function(move |_, ()| {
                let count = ws_c
                    .borrow_mut()
                    .lua_text_buffer_mut()
                    .map(|b| b.split_selection_into_lines())
                    .unwrap_or(1);
                Ok(count)
            })?,
        )?;

        for (name, op) in [
            ("sort_lines_case_sensitive", 0u8),
            ("swap_case", 1),
            ("to_snake_case", 2),
            ("to_camel_case", 3),
            ("soft_undo", 4),
            ("soft_redo", 5),
            ("increment_number", 6),
            ("decrement_number", 7),
        ] {
            let ws_c = workspace.clone();
            buf_tbl.set(
                name,
                self.lua.create_function(move |_, ()| {
                    let ok = ws_c
                        .borrow_mut()
                        .lua_text_buffer_mut()
                        .map(|b| match op {
                            0 => b.sort_lines_case_sensitive(),
                            1 => b.swap_case(),
                            2 => b.to_snake_case(),
                            3 => b.to_camel_case(),
                            4 => b.soft_undo(),
                            5 => b.soft_redo(),
                            6 => b.adjust_number_at_cursors(1),
                            _ => b.adjust_number_at_cursors(-1),
                        })
                        .unwrap_or(false);
                    Ok(ok)
                })?,
            )?;
        }

        // pyro.buffer.wrap_lines(width?)
        let ws_c = workspace.clone();
        buf_tbl.set(
            "wrap_lines",
            self.lua.create_function(move |_, width: Option<usize>| {
                let ok = ws_c
                    .borrow_mut()
                    .lua_text_buffer_mut()
                    .map(|b| b.wrap_lines(width.unwrap_or(80)))
                    .unwrap_or(false);
                Ok(ok)
            })?,
        )?;

        // pyro.buffer.toggle_bookmark()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "toggle_bookmark",
            self.lua.create_function(move |_, ()| {
                let added = ws_c
                    .borrow_mut()
                    .lua_text_buffer_mut()
                    .map(|b| b.toggle_bookmark())
                    .unwrap_or(false);
                Ok(added)
            })?,
        )?;

        // pyro.buffer.next_bookmark()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "next_bookmark",
            self.lua.create_function(move |_, ()| {
                let moved = ws_c
                    .borrow_mut()
                    .lua_text_buffer_mut()
                    .map(|b| b.next_bookmark())
                    .unwrap_or(false);
                Ok(moved)
            })?,
        )?;

        // pyro.buffer.prev_bookmark()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "prev_bookmark",
            self.lua.create_function(move |_, ()| {
                let moved = ws_c
                    .borrow_mut()
                    .lua_text_buffer_mut()
                    .map(|b| b.prev_bookmark())
                    .unwrap_or(false);
                Ok(moved)
            })?,
        )?;

        // pyro.buffer.clear_bookmarks()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "clear_bookmarks",
            self.lua.create_function(move |_, ()| {
                let count = ws_c
                    .borrow_mut()
                    .lua_text_buffer_mut()
                    .map(|b| b.clear_bookmarks())
                    .unwrap_or(0);
                Ok(count)
            })?,
        )?;

        // pyro.buffer.expand_selection_to_indentation()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "expand_selection_to_indentation",
            self.lua.create_function(move |_, ()| {
                let ok = ws_c
                    .borrow_mut()
                    .lua_text_buffer_mut()
                    .map(|b| b.expand_selection_to_indentation())
                    .unwrap_or(false);
                Ok(ok)
            })?,
        )?;

        // pyro.buffer.add_cursor_up()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "add_cursor_up",
            self.lua.create_function(move |_, ()| {
                let ok = ws_c
                    .borrow_mut()
                    .lua_text_buffer_mut()
                    .map(|b| b.add_cursor_vertical(-1))
                    .unwrap_or(false);
                Ok(ok)
            })?,
        )?;

        // pyro.buffer.add_cursor_down()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "add_cursor_down",
            self.lua.create_function(move |_, ()| {
                let ok = ws_c
                    .borrow_mut()
                    .lua_text_buffer_mut()
                    .map(|b| b.add_cursor_vertical(1))
                    .unwrap_or(false);
                Ok(ok)
            })?,
        )?;

        // pyro.buffer.transpose()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "transpose",
            self.lua.create_function(move |_, ()| {
                let ok = ws_c
                    .borrow_mut()
                    .lua_text_buffer_mut()
                    .map(|b| b.transpose())
                    .unwrap_or(false);
                Ok(ok)
            })?,
        )?;

        // pyro.buffer.expand_selection()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "expand_selection",
            self.lua.create_function(move |_, ()| {
                let ok = ws_c
                    .borrow_mut()
                    .lua_text_buffer_mut()
                    .map(|b| b.expand_selection())
                    .unwrap_or(false);
                Ok(ok)
            })?,
        )?;

        // pyro.buffer.unique_lines()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "unique_lines",
            self.lua.create_function(move |_, ()| {
                let removed = ws_c
                    .borrow_mut()
                    .lua_text_buffer_mut()
                    .map(|b| b.unique_lines())
                    .unwrap_or(0);
                Ok(removed)
            })?,
        )?;

        // pyro.buffer.reverse_lines()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "reverse_lines",
            self.lua.create_function(move |_, ()| {
                let ok = ws_c
                    .borrow_mut()
                    .lua_text_buffer_mut()
                    .map(|b| b.reverse_lines())
                    .unwrap_or(false);
                Ok(ok)
            })?,
        )?;

        // pyro.buffer.to_title_case()
        let ws_c = workspace.clone();
        buf_tbl.set(
            "to_title_case",
            self.lua.create_function(move |_, ()| {
                let ok = ws_c
                    .borrow_mut()
                    .lua_text_buffer_mut()
                    .map(|b| b.to_title_case())
                    .unwrap_or(false);
                Ok(ok)
            })?,
        )?;

        // pyro.workspace.open(path)
        let ws_c = workspace.clone();
        let lp_c = self.lazy_plugins.clone();
        ws_tbl.set(
            "open",
            self.lua.create_function(move |lua, path: String| {
                let p = PathBuf::from(&path);
                let ext = p
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.to_ascii_lowercase());
                if let Some(ext) = ext {
                    let has_handler = lp_c.borrow().iter().any(|e| {
                        e.manifest
                            .activation
                            .on_filetype
                            .iter()
                            .any(|f| f.eq_ignore_ascii_case(&ext))
                    });
                    if has_handler {
                        if let Ok(pyro_tbl) = lua.globals().get::<Table>("pyro") {
                            if let Ok(emit_fn) = pyro_tbl.get::<Function>("emit") {
                                let _ = emit_fn.call::<()>(("on_filetype", ext.as_str(), path.as_str()));
                            }
                        }
                        return Ok(true);
                    }
                }
                let ok = ws_c.borrow_mut().open_file(p).is_ok();
                Ok(ok)
            })?,
        )?;

        // pyro.workspace.new_tab()
        let ws_c = workspace.clone();
        ws_tbl.set(
            "new_tab",
            self.lua.create_function(move |_, ()| {
                ws_c.borrow_mut().new_tab();
                Ok(())
            })?,
        )?;

        // pyro.workspace.reopen_closed_tab()
        let ws_c = workspace.clone();
        ws_tbl.set(
            "reopen_closed_tab",
            self.lua.create_function(move |_, ()| {
                let reopened = ws_c.borrow_mut().reopen_closed_tab().is_some();
                Ok(reopened)
            })?,
        )?;

        // pyro.workspace.save_all()
        let ws_c = workspace.clone();
        ws_tbl.set(
            "save_all",
            self.lua.create_function(move |_, ()| {
                match ws_c.borrow_mut().save_all() {
                    Ok(n) => Ok(n),
                    Err(e) => Err(mlua::Error::RuntimeError(e)),
                }
            })?,
        )?;

        // pyro.workspace.close_other_tabs()
        let ws_c = workspace.clone();
        ws_tbl.set(
            "close_other_tabs",
            self.lua.create_function(move |_, ()| {
                ws_c.borrow_mut().close_other_tabs();
                Ok(())
            })?,
        )?;

        // pyro.workspace.close_tabs_to_right()
        let ws_c = workspace.clone();
        ws_tbl.set(
            "close_tabs_to_right",
            self.lua.create_function(move |_, ()| {
                let mut ws = ws_c.borrow_mut();
                let idx = ws.active_tab;
                ws.close_tabs_to_right(idx);
                Ok(())
            })?,
        )?;

        // pyro.workspace.close_tab()
        let ws_c = workspace.clone();
        ws_tbl.set(
            "close_tab",
            self.lua.create_function(move |_, ()| {
                ws_c.borrow_mut().close_active_tab();
                Ok(())
            })?,
        )?;

        // pyro.workspace.next_tab() / prev_tab()
        let ws_c = workspace.clone();
        ws_tbl.set(
            "next_tab",
            self.lua.create_function(move |_, ()| {
                ws_c.borrow_mut().next_tab();
                Ok(())
            })?,
        )?;
        let ws_c = workspace.clone();
        ws_tbl.set(
            "prev_tab",
            self.lua.create_function(move |_, ()| {
                ws_c.borrow_mut().prev_tab();
                Ok(())
            })?,
        )?;
        let ws_c = workspace.clone();
        ws_tbl.set(
            "move_tab_left",
            self.lua.create_function(move |_, ()| {
                ws_c.borrow_mut().move_tab_left();
                Ok(())
            })?,
        )?;
        let ws_c = workspace.clone();
        ws_tbl.set(
            "move_tab_right",
            self.lua.create_function(move |_, ()| {
                ws_c.borrow_mut().move_tab_right();
                Ok(())
            })?,
        )?;

        // pyro.workspace.tab_count() / active_tab() / project_root()
        let ws_c = workspace.clone();
        ws_tbl.set(
            "tab_count",
            self.lua.create_function(move |_, ()| Ok(ws_c.borrow().tabs.len()))?,
        )?;
        let ws_c = workspace.clone();
        ws_tbl.set(
            "active_tab",
            self.lua
                .create_function(move |_, ()| Ok(ws_c.borrow().active_tab + 1))?,
        )?;
        let ws_c = workspace.clone();
        ws_tbl.set(
            "project_root",
            self.lua.create_function(move |_, ()| {
                let p = ws_c
                    .borrow()
                    .project_root
                    .as_ref()
                    .map(|d| d.to_string_lossy().into_owned());
                Ok(p)
            })?,
        )?;
        let ws_c = workspace.clone();
        ws_tbl.set(
            "add_folder",
            self.lua.create_function(move |_, path: String| {
                ws_c.borrow_mut().add_folder(PathBuf::from(path));
                Ok(())
            })?,
        )?;
        let ws_c = workspace.clone();
        ws_tbl.set(
            "remove_folder",
            self.lua.create_function(move |_, path: String| {
                ws_c.borrow_mut().remove_folder(Path::new(&path));
                Ok(())
            })?,
        )?;
        let ws_c = workspace.clone();
        ws_tbl.set(
            "folders",
            self.lua.create_function(move |lua, ()| {
                let tbl = lua.create_table()?;
                for (i, f) in ws_c.borrow().project.folders.iter().enumerate() {
                    tbl.set(i + 1, f.to_string_lossy().into_owned())?;
                }
                Ok(tbl)
            })?,
        )?;

        // pyro.view.*
        let view_tbl: Table = pyro_tbl.get("view")?;
        let cfg_c = config.clone();
        view_tbl.set(
            "toggle_line_numbers",
            self.lua.create_function(move |_, ()| {
                let mut cfg = cfg_c.borrow_mut();
                cfg.show_line_numbers = !cfg.show_line_numbers;
                let _ = save_settings_file(&cfg);
                Ok(cfg.show_line_numbers)
            })?,
        )?;
        let cfg_c = config.clone();
        view_tbl.set(
            "set_line_numbers",
            self.lua.create_function(move |_, enabled: bool| {
                let mut cfg = cfg_c.borrow_mut();
                cfg.show_line_numbers = enabled;
                let _ = save_settings_file(&cfg);
                Ok(())
            })?,
        )?;
        let cfg_c = config.clone();
        view_tbl.set(
            "line_numbers",
            self.lua.create_function(move |_, ()| {
                Ok(cfg_c.borrow().show_line_numbers)
            })?,
        )?;
        let rsf = reload_syntax_flag.clone();
        view_tbl.set(
            "reload_syntax",
            self.lua.create_function(move |_, ()| {
                rsf.set(true);
                Ok(())
            })?,
        )?;
        let cfg_c = config.clone();
        view_tbl.set(
            "toggle_menu_bar",
            self.lua.create_function(move |_, ()| {
                let mut cfg = cfg_c.borrow_mut();
                cfg.show_menu_bar = !cfg.show_menu_bar;
                let _ = save_settings_file(&cfg);
                Ok(cfg.show_menu_bar)
            })?,
        )?;
        let cfg_c = config.clone();
        view_tbl.set(
            "set_menu_bar",
            self.lua.create_function(move |_, enabled: bool| {
                let mut cfg = cfg_c.borrow_mut();
                cfg.show_menu_bar = enabled;
                let _ = save_settings_file(&cfg);
                Ok(())
            })?,
        )?;
        let cfg_c = config.clone();
        view_tbl.set(
            "menu_bar",
            self.lua.create_function(move |_, ()| {
                Ok(cfg_c.borrow().show_menu_bar)
            })?,
        )?;

        // pyro.theme.* API
        let theme_tbl: Table = pyro_tbl.get("theme")?;
        theme_tbl.set(
            "list_schemes",
            self.lua.create_function(|lua, ()| {
                let tbl = lua.create_table()?;
                let list = crate::theme::discover_color_schemes(
                    &crate::config::themes_dir_path(),
                    &crate::config::plugins_dir_path(),
                );
                for (i, item) in list.into_iter().enumerate() {
                    tbl.set(i + 1, item.name)?;
                }
                Ok(tbl)
            })?,
        )?;
        theme_tbl.set(
            "list_ui_themes",
            self.lua.create_function(|lua, ()| {
                let tbl = lua.create_table()?;
                let list = crate::theme::discover_ui_themes(
                    &crate::config::themes_dir_path(),
                    &crate::config::plugins_dir_path(),
                );
                for (i, item) in list.into_iter().enumerate() {
                    tbl.set(i + 1, item.name)?;
                }
                Ok(tbl)
            })?,
        )?;
        let cfg_c = config.clone();
        theme_tbl.set(
            "get_color_scheme",
            self.lua.create_function(move |_, ()| Ok(cfg_c.borrow().color_scheme.clone()))?,
        )?;
        let cfg_c = config.clone();
        let rsf = reload_syntax_flag.clone();
        theme_tbl.set(
            "set_color_scheme",
            self.lua.create_function(move |_, name: String| {
                let mut cfg = cfg_c.borrow_mut();
                cfg.color_scheme = name;
                let _ = save_settings_file(&cfg);
                rsf.set(true);
                Ok(())
            })?,
        )?;
        let cfg_c = config.clone();
        theme_tbl.set(
            "get_ui_theme",
            self.lua.create_function(move |_, ()| Ok(cfg_c.borrow().theme.clone()))?,
        )?;
        let cfg_c = config.clone();
        let rsf = reload_syntax_flag.clone();
        theme_tbl.set(
            "set_ui_theme",
            self.lua.create_function(move |_, name: String| {
                let mut cfg = cfg_c.borrow_mut();
                cfg.theme = name;
                let _ = save_settings_file(&cfg);
                rsf.set(true);
                Ok(())
            })?,
        )?;

        // pyro.term.* (VT100/ANSI terminal tab engine; its `create` is the
        // legacy Workarea TUI entry point — alias of
        // `pyro.tui.open { kind = "workarea", ... }`, m2-07).
        let term_tbl: Table = pyro_tbl.get("term")?;
        let ws_c = workspace.clone();
        let tcb_c = self.workarea_callbacks.clone();
        term_tbl.set(
            "create",
            self.lua.create_function(move |lua, opts: Option<Table>| {
                open_workarea_tui(lua, opts, &ws_c, &tcb_c)
            })?,
        )?;
        let ws_c = workspace.clone();
        term_tbl.set(
            "write",
            self.lua.create_function(move |_, (term_id, data): (usize, mlua::String)| {
                if let Some(term) = ws_c.borrow_mut().terminal_by_id_mut(term_id) {
                    term.write_bytes(&data.as_bytes());
                }
                Ok(())
            })?,
        )?;
        // g-04: pyro.term.px(term_id) -> the pixel-layer API table
        // (same functions as pyro.tui.px) bound to one Workarea TUI tab.
        let ws_c = workspace.clone();
        term_tbl.set(
            "px",
            self.lua.create_function(move |lua, term_id: usize| {
                if ws_c.borrow().terminals.iter().all(|t| t.id != term_id) {
                    return Err(mlua::Error::RuntimeError(format!(
                        "pyro.term.px: unknown Workarea TUI id {term_id}"
                    )));
                }
                build_px_table(lua, PxSink::Term(ws_c.clone(), term_id))
            })?,
        )?;
        // Capability flag so plugins can feature-test hover support cleanly.
        term_tbl.set("has_hover", true)?;
        // Capability flag so plugins can feature-test OS custom cursor support cleanly.
        term_tbl.set("has_cursor", true)?;
        let ws_cur = workspace.clone();
        let tc_c = self.term_cursors.clone();
        let lp_c = self.lazy_plugins.clone();
        term_tbl.set(
            "set_cursor",
            self.lua.create_function(
                move |lua, (term_id, spec, opts): (usize, String, Option<Table>)| {
                    if ws_cur.borrow().terminals.iter().all(|t| t.id != term_id) {
                        return Ok((false, Some(format!("unknown Workarea TUI id {term_id}"))));
                    }
                    let plugin_id = current_plugin_id(lua);
                    let mut roots = Vec::new();
                    if let Some(dir) = lookup_plugin_dir(&lp_c, &plugin_id) {
                        roots.push(dir);
                    }
                    let (hot_x, hot_y, size) = match &opts {
                        Some(t) => (
                            t.get::<Option<u16>>("hot_x")?.unwrap_or(0),
                            t.get::<Option<u16>>("hot_y")?.unwrap_or(0),
                            t.get::<Option<u32>>("size")?,
                        ),
                        None => (0, 0, None),
                    };
                    match crate::cursor_api::parse_cursor_spec(
                        &spec,
                        Some(hot_x),
                        Some(hot_y),
                        size,
                        &roots,
                        if plugin_id.is_empty() { None } else { Some(plugin_id) },
                    ) {
                        Ok(crate::cursor_api::CursorSpec::Default) => {
                            tc_c.borrow_mut().remove(&term_id);
                            Ok((true, None))
                        }
                        Ok(parsed) => {
                            tc_c.borrow_mut().insert(term_id, parsed);
                            Ok((true, None))
                        }
                        Err(e) => Ok((false, Some(e))),
                    }
                },
            )?,
        )?;
        // tui-mouse: pyro.term.on_mouse(id, fn|nil[, opts]) -> true. Register/replace
        // or (nil) unsubscribe the mouse callback of one Workarea TUI tab.
        // opts.hover = true opts in to unpressed `move` and `leave` events.
        let ws_c = workspace.clone();
        let tcb_c = self.workarea_callbacks.clone();
        term_tbl.set(
            "on_mouse",
            self.lua.create_function(
                move |lua, (term_id, f, opts): (usize, Option<Function>, Option<Table>)| {
                    if ws_c.borrow().terminals.iter().all(|t| t.id != term_id) {
                        return Err(mlua::Error::RuntimeError(format!(
                            "pyro.term.on_mouse: unknown Workarea TUI id {term_id}"
                        )));
                    }
                    let hover = match &opts {
                        Some(t) => t.get::<Option<bool>>("hover")?.unwrap_or(false),
                        None => false,
                    };
                    let key = match f {
                        Some(f) => Some(lua.create_registry_value(f)?),
                        None => None,
                    };
                    let has_key = key.is_some();
                    let mut map = tcb_c.borrow_mut();
                    let entry = map.entry(term_id).or_insert_with(|| WorkareaTuiCallbacks {
                        on_input: None,
                        on_resize: None,
                        on_close: None,
                        on_close_request: None,
                        on_pane_open: None,
                        context: None,
                        on_mouse: None,
                        mouse_hover: false,
                        mouse_err_reported: false,
                        on_key: None,
                        key_err_reported: false,
                        owner_plugin: None,
                        confirm_close: true,
                        keep_alive: false,
                    });
                    entry.on_mouse = key;
                    entry.mouse_hover = has_key && hover;
                    entry.mouse_err_reported = false;
                    Ok(true)
                },
            )?,
        )?;
        // Structured key callback: pyro.term.on_key(id, fn|nil) -> true.
        // Invoked before terminal byte encoding so Ctrl+0/-/+/9 etc. reach Lua.
        // Returning `true` consumes the key and suppresses byte forwarding.
        let ws_c = workspace.clone();
        let tcb_c = self.workarea_callbacks.clone();
        term_tbl.set(
            "on_key",
            self.lua.create_function(
                move |lua, (term_id, f): (usize, Option<Function>)| {
                    if ws_c.borrow().terminals.iter().all(|t| t.id != term_id) {
                        return Err(mlua::Error::RuntimeError(format!(
                            "pyro.term.on_key: unknown Workarea TUI id {term_id}"
                        )));
                    }
                    let key = match f {
                        Some(f) => Some(lua.create_registry_value(f)?),
                        None => None,
                    };
                    let mut map = tcb_c.borrow_mut();
                    let entry = map.entry(term_id).or_insert_with(|| WorkareaTuiCallbacks {
                        on_input: None,
                        on_resize: None,
                        on_close: None,
                        on_close_request: None,
                        on_pane_open: None,
                        context: None,
                        on_mouse: None,
                        mouse_hover: false,
                        mouse_err_reported: false,
                        on_key: None,
                        key_err_reported: false,
                        owner_plugin: None,
                        confirm_close: true,
                        keep_alive: false,
                    });
                    entry.on_key = key;
                    entry.key_err_reported = false;
                    Ok(true)
                },
            )?,
        )?;
        let ws_c = workspace.clone();
        term_tbl.set(
            "set_title",
            self.lua.create_function(move |_, (term_id, title): (usize, String)| {
                if let Some(term) = ws_c.borrow_mut().terminal_by_id_mut(term_id) {
                    term.title = title;
                    term.dirty_gen = term.dirty_gen.wrapping_add(1);
                }
                Ok(())
            })?,
        )?;
        // ssh-08a: pyro.term.set_encoding(id, "utf-8"|"euc-kr") - per-session
        // charset for incoming bytes. Unknown names raise (plugins surface
        // them in the status bar); unknown ids are a silent no-op like write.
        let ws_c = workspace.clone();
        term_tbl.set(
            "set_encoding",
            self.lua.create_function(move |_, (term_id, name): (usize, String)| {
                let enc = crate::terminal::TermEncoding::parse(&name).ok_or_else(|| {
                    mlua::Error::RuntimeError(format!(
                        "pyro.term.set_encoding: unsupported encoding {name:?} (use \"utf-8\" or \"euc-kr\")"
                    ))
                })?;
                if let Some(term) = ws_c.borrow_mut().terminal_by_id_mut(term_id) {
                    term.set_encoding(enc);
                }
                Ok(())
            })?,
        )?;
        let ws_c = workspace.clone();
        let tcb_c = self.workarea_callbacks.clone();
        let tc_close_c = self.term_cursors.clone();
        let cc_close_c = self.cursor_cache.clone();
        let pde_c = self.pending_deactivates.clone();
        term_tbl.set(
            "close",
            self.lua.create_function(move |_, term_id: usize| {
                let removed = tcb_c.borrow_mut().remove(&term_id);
                if tc_close_c.borrow_mut().remove(&term_id).is_some() {
                    cc_close_c.borrow_mut().bump_generation();
                }
                ws_c.borrow_mut().close_terminal_id(term_id);
                if let Some(cb) = removed {
                    if !cb.keep_alive {
                        if let Some(pid) = cb.owner_plugin {
                            let still_has = tcb_c
                                .borrow()
                                .values()
                                .any(|c| c.owner_plugin.as_deref() == Some(pid.as_str()));
                            if !still_has {
                                let mut q = pde_c.borrow_mut();
                                if !q.iter().any(|x| x == &pid) {
                                    q.push(pid);
                                }
                            }
                        }
                    }
                }
                Ok(())
            })?,
        )?;
        let ws_c = workspace.clone();
        term_tbl.set(
            "list",
            self.lua.create_function(move |lua, ()| {
                let tbl = lua.create_table()?;
                let ws = ws_c.borrow();
                for (i, t) in ws.terminals.iter().enumerate() {
                    let row = lua.create_table()?;
                    row.set("id", t.id)?;
                    row.set("title", t.title.clone())?;
                    row.set("cols", t.cols)?;
                    row.set("rows", t.rows)?;
                    tbl.set(i + 1, row)?;
                }
                Ok(tbl)
            })?,
        )?;
        let ws_c = workspace.clone();
        term_tbl.set(
            "clear",
            self.lua.create_function(move |_, term_id: usize| {
                if let Some(t) = ws_c.borrow_mut().terminal_by_id_mut(term_id) {
                    t.write_bytes(b"\x1b[2J\x1b[H");
                    // g-04: clearing the tab clears its pixel layer too.
                    t.px_cmds.clear();
                }
                Ok(())
            })?,
        )?;
        let cfg_c = config.clone();
        view_tbl.set(
            "toggle_sidebar",
            self.lua.create_function(move |_, ()| {
                let mut cfg = cfg_c.borrow_mut();
                cfg.show_sidebar = !cfg.show_sidebar;
                let _ = save_settings_file(&cfg);
                Ok(cfg.show_sidebar)
            })?,
        )?;
        let cfg_c = config.clone();
        view_tbl.set(
            "set_sidebar",
            self.lua.create_function(move |_, enabled: bool| {
                let mut cfg = cfg_c.borrow_mut();
                cfg.show_sidebar = enabled;
                let _ = save_settings_file(&cfg);
                Ok(())
            })?,
        )?;
        let cfg_c = config.clone();
        view_tbl.set(
            "sidebar",
            self.lua.create_function(move |_, ()| {
                Ok(cfg_c.borrow().show_sidebar)
            })?,
        )?;
        let cfg_c = config.clone();
        view_tbl.set(
            "zoom_in",
            self.lua.create_function(move |_, ()| {
                let mut cfg = cfg_c.borrow_mut();
                cfg.zoom_font(Some(1.0));
                let _ = save_settings_file(&cfg);
                Ok(cfg.font_size)
            })?,
        )?;
        let cfg_c = config.clone();
        view_tbl.set(
            "zoom_out",
            self.lua.create_function(move |_, ()| {
                let mut cfg = cfg_c.borrow_mut();
                cfg.zoom_font(Some(-1.0));
                let _ = save_settings_file(&cfg);
                Ok(cfg.font_size)
            })?,
        )?;
        let cfg_c = config.clone();
        view_tbl.set(
            "zoom_reset",
            self.lua.create_function(move |_, ()| {
                let mut cfg = cfg_c.borrow_mut();
                cfg.zoom_font(None);
                let _ = save_settings_file(&cfg);
                Ok(cfg.font_size)
            })?,
        )?;
        let cfg_c = config;
        view_tbl.set(
            "toggle_word_wrap",
            self.lua.create_function(move |_, ()| {
                let mut cfg = cfg_c.borrow_mut();
                cfg.word_wrap = !cfg.word_wrap;
                let _ = save_settings_file(&cfg);
                Ok(cfg.word_wrap)
            })?,
        )?;

        // --- pyro.tui.* ---
        let tui_tbl: Table = pyro_tbl.get("tui")?;
        let tui_c = tui.clone();
        let timers_c = self.tui_timers.clone();
        // m2-07: `kind = "workarea"` routes through the shared Workarea TUI
        // creator (same table parser as pyro.term.create).
        let ws_wa = workspace.clone();
        let tcb_wa = self.workarea_callbacks.clone();
        tui_tbl.set(
            "open",
            self.lua.create_function(
                move |lua, (opts, cb): (Option<Table>, Option<mlua::Function>)| -> LuaResult<LuaValue> {
                    // m2-07: `kind` selects the TUI kind. Missing kind =
                    // Popup TUI (every pre-m2-07 call), unknown kind = error.
                    let kind_raw = opts.as_ref().and_then(|t| t.get::<String>("kind").ok());
                    match parse_tui_kind(kind_raw.as_deref()) {
                        Ok(TuiKind::Popup) => {}
                        Ok(TuiKind::Workarea) => {
                            let id = open_workarea_tui(lua, opts, &ws_wa, &tcb_wa)?;
                            return Ok(LuaValue::Number(id as f64));
                        }
                        Err(e) => {
                            return Err(mlua::Error::RuntimeError(format!("pyro.tui.open: {e}")))
                        }
                    }
                    let cols = opts
                    .as_ref()
                    .and_then(|t| t.get::<usize>("cols").ok())
                    .unwrap_or(88);
                let rows = opts
                    .as_ref()
                    .and_then(|t| t.get::<usize>("rows").ok())
                    .unwrap_or(26);
                let is_window = opts
                    .as_ref()
                    .and_then(|t| t.get::<bool>("window").ok())
                    .unwrap_or(false);
                let title = opts
                    .as_ref()
                    .and_then(|t| t.get::<String>("title").ok())
                    .unwrap_or_else(|| "pyro TUI".to_string());
                let key = match cb {
                    Some(f) => Some(lua.create_registry_value(f)?),
                    None => opts
                        .as_ref()
                        .and_then(|t| t.get::<mlua::Function>("on_key").ok())
                        .and_then(|f| lua.create_registry_value(f).ok()),
                };
                // Reopen semantics: a fresh TUI session starts with no stale
                // TUI-scoped timers left over from a previously opened (or
                // closed) one. App-scoped pyro.timer.* timers survive: they
                // belong to their plugin (e.g. an SFTP transfer tab), not to
                // whichever TUI window happens to open next.
                let stale: Vec<TuiTimer> = {
                    let mut timers = timers_c.borrow_mut();
                    let mut stale = Vec::new();
                    let mut keep = Vec::new();
                    for t in timers.drain(..) {
                        if t.tui_scoped {
                            stale.push(t);
                        } else {
                            keep.push(t);
                        }
                    }
                    timers.extend(keep);
                    stale
                };
                for t in stale {
                    let _ = lua.remove_registry_value(t.cb);
                }
                tui_c.borrow_mut().open(cols, rows, is_window, title, key);
                tui_c.borrow_mut().owner_plugin = get_active_plugin(lua);
                // tui-mouse: optional subscriber, same options table as on_key.
                tui_c.borrow_mut().on_mouse_cb = opts
                    .as_ref()
                    .and_then(|t| t.get::<mlua::Function>("on_mouse").ok())
                    .and_then(|f| lua.create_registry_value(f).ok());
                // m2-05: remember which audit-table context this popup TUI
                // declared, so F1 shows its keys (set unconditionally: a
                // popup opened without `context` clears any previous owner's).
                tui_c.borrow_mut().context = opts
                    .as_ref()
                    .and_then(|t| t.get::<String>("context").ok())
                    .filter(|s| !s.trim().is_empty());
                    Ok(LuaValue::Nil)
                },
            )?,
        )?;
        let tui_c = tui.clone();
        tui_tbl.set(
            "close",
            self.lua.create_function(move |_, ()| {
                tui_c.borrow_mut().close();
                Ok(())
            })?,
        )?;
        let tui_c = tui.clone();
        tui_tbl.set(
            "size",
            self.lua.create_function(move |_, ()| {
                let t = tui_c.borrow();
                Ok((t.cols, t.rows))
            })?,
        )?;
        // g-03a: logical pixel extent of the TUI plus the cell size, so a
        // plugin can lay the pixel layer out without hardcoding metrics.
        let tui_c = tui.clone();
        tui_tbl.set(
            "size_px",
            self.lua.create_function(move |_, ()| {
                let t = tui_c.borrow();
                let (w, h) = t.size_px();
                Ok((w, h, crate::tui::PX_CELL_W, crate::tui::PX_CELL_H))
            })?,
        )?;
        // g-01: RGB color constructor. It returns the same "#rrggbb" string the
        // color arguments accept, so values round-trip through plain Lua data.
        // Out-of-range numbers clamp (NaN/inf-safe); every channel truncates.
        tui_tbl.set(
            "rgb",
            self.lua.create_function(|_, (r, g, b): (f64, f64, f64)| {
                Ok(format!(
                    "#{:02x}{:02x}{:02x}",
                    crate::tui::TuiColor::clamp_channel(r),
                    crate::tui::TuiColor::clamp_channel(g),
                    crate::tui::TuiColor::clamp_channel(b),
                ))
            })?,
        )?;
        // g-04: RGBA color constructor for the pixel layer: r, g, b clamp to
        // 0-255 like rgb(); alpha is a 0.0-1.0 float (clamped, NaN -> 0).
        // Returns the canonical "#rrggbbaa" string the px calls accept.
        tui_tbl.set(
            "rgba",
            self.lua.create_function(|_, (r, g, b, a): (f64, f64, f64, f64)| {
                Ok(format!(
                    "#{:02x}{:02x}{:02x}{:02x}",
                    crate::tui::TuiColor::clamp_channel(r),
                    crate::tui::TuiColor::clamp_channel(g),
                    crate::tui::TuiColor::clamp_channel(b),
                    crate::tui::TuiColor::alpha_byte(a),
                ))
            })?,
        )?;
        // g-03a/g-04: pyro.tui.px.* — the pixel-layer command list (shapes,
        // polylines, rounded rects, alpha, PNG images). Coordinates are
        // LOGICAL px relative to the TUI origin. `pyro.tui.clear()` drops
        // the whole list along with the cells; the render pass draws it
        // after the cells. The Workarea TUI gets the same API through
        // `pyro.term.px(id)`.
        let px_tbl = build_px_table(&self.lua, PxSink::Popup(tui.clone()))?;
        let tui_c = tui.clone();
        tui_tbl.set("px", px_tbl)?;
        tui_tbl.set("has_cursor", true)?;
        let pc_c = self.popup_cursors.clone();
        let lp_pc = self.lazy_plugins.clone();
        tui_tbl.set(
            "set_cursor",
            self.lua.create_function(
                move |lua, (popup_id, spec, opts): (usize, String, Option<Table>)| {
                    let plugin_id = current_plugin_id(lua);
                    let mut roots = Vec::new();
                    if let Some(dir) = lookup_plugin_dir(&lp_pc, &plugin_id) {
                        roots.push(dir);
                    }
                    let (hot_x, hot_y, size) = match &opts {
                        Some(t) => (
                            t.get::<Option<u16>>("hot_x")?.unwrap_or(0),
                            t.get::<Option<u16>>("hot_y")?.unwrap_or(0),
                            t.get::<Option<u32>>("size")?,
                        ),
                        None => (0, 0, None),
                    };
                    match crate::cursor_api::parse_cursor_spec(
                        &spec,
                        Some(hot_x),
                        Some(hot_y),
                        size,
                        &roots,
                        if plugin_id.is_empty() { None } else { Some(plugin_id) },
                    ) {
                        Ok(crate::cursor_api::CursorSpec::Default) => {
                            pc_c.borrow_mut().remove(&popup_id);
                            Ok((true, None))
                        }
                        Ok(parsed) => {
                            pc_c.borrow_mut().insert(popup_id, parsed);
                            Ok((true, None))
                        }
                        Err(e) => Ok((false, Some(e))),
                    }
                },
            )?,
        )?;
        tui_tbl.set(
            "clear",
            self.lua.create_function(move |_, (fg, bg): (LuaValue, LuaValue)| {
                let fg = match fg {
                    LuaValue::Nil => crate::tui::TuiColor::Palette(7),
                    v => tui_color_arg(v)?,
                };
                let bg = match bg {
                    LuaValue::Nil => crate::tui::TuiColor::Palette(1),
                    v => tui_color_arg(v)?,
                };
                tui_c.borrow_mut().clear(fg, bg);
                Ok(())
            })?,
        )?;
        let tui_c = tui.clone();
        tui_tbl.set(
            "fill",
            self.lua.create_function(
                move |_, (x, y, w, h, ch, fg, bg): (usize, usize, usize, usize, String, LuaValue, LuaValue)| {
                    let (fg, bg) = (tui_color_arg(fg)?, tui_color_arg(bg)?);
                    let c = ch.chars().next().unwrap_or(' ');
                    tui_c.borrow_mut().fill(x, y, w, h, c, fg, bg);
                    Ok(())
                },
            )?,
        )?;
        let tui_c = tui.clone();
        tui_tbl.set(
            "print",
            self.lua.create_function(move |_, (x, y, text, fg, bg): (usize, usize, String, LuaValue, LuaValue)| {
                let (fg, bg) = (tui_color_arg(fg)?, tui_color_arg(bg)?);
                tui_c.borrow_mut().print(x, y, &text, fg, bg);
                Ok(())
            })?,
        )?;
        let tui_c = tui.clone();
        tui_tbl.set(
            "box",
            self.lua.create_function(
                move |_,
                      (x, y, w, h, title, fg, bg, dbl): (
                    usize,
                    usize,
                    usize,
                    usize,
                    Option<String>,
                    LuaValue,
                    LuaValue,
                    Option<bool>,
                )| {
                    let (fg, bg) = (tui_color_arg(fg)?, tui_color_arg(bg)?);
                    tui_c.borrow_mut().draw_box(
                        x,
                        y,
                        w,
                        h,
                        title.as_deref(),
                        fg,
                        bg,
                        dbl.unwrap_or(false),
                    );
                    Ok(())
                },
            )?,
        )?;
        let tui_c = tui.clone();
        tui_tbl.set(
            "hline",
            self.lua.create_function(move |_, (x, y, len, fg, dbl): (usize, usize, usize, LuaValue, Option<bool>)| {
                let fg = tui_color_arg(fg)?;
                tui_c.borrow_mut().draw_line(x, y, len, true, fg, dbl.unwrap_or(false));
                Ok(())
            })?,
        )?;
        let tui_c = tui;
        tui_tbl.set(
            "vline",
            self.lua.create_function(move |_, (x, y, len, fg, dbl): (usize, usize, usize, LuaValue, Option<bool>)| {
                let fg = tui_color_arg(fg)?;
                tui_c.borrow_mut().draw_line(x, y, len, false, fg, dbl.unwrap_or(false));
                Ok(())
            })?,
        )?;
        // --- pyro.tui.set_interval / clear_interval (redraw scheduling) ---
        let timers_c = self.tui_timers.clone();
        let next_id_c = self.tui_timer_next_id.clone();
        tui_tbl.set(
            "set_interval",
            self.lua.create_function(move |lua, (ms, cb): (u64, mlua::Function)| {
                let clamped = ms.clamp(TUI_TIMER_MIN_INTERVAL_MS, TUI_TIMER_MAX_INTERVAL_MS);
                let id = next_id_c.get();
                next_id_c.set(id.wrapping_add(1).max(1));
                let key = lua.create_registry_value(cb)?;
                let plugin_id = current_plugin_id(lua);
                timers_c.borrow_mut().push(TuiTimer {
                    id,
                    plugin_id,
                    interval: Duration::from_millis(clamped),
                    due: Instant::now() + Duration::from_millis(clamped),
                    cb: key,
                    repeating: true,
                    tui_scoped: true,
                });
                Ok(id)
            })?,
        )?;
        let timers_c = self.tui_timers.clone();
        tui_tbl.set(
            "clear_interval",
            self.lua.create_function(move |lua, id: u32| {
                let mut timers = timers_c.borrow_mut();
                let removed = match timers.iter().position(|t| t.id == id) {
                    Some(pos) => {
                        let t = timers.remove(pos);
                        let _ = lua.remove_registry_value(t.cb);
                        true
                    }
                    None => false,
                };
                Ok(removed)
            })?,
        )?;

        // --- pyro.timer.after / every / cancel (app-scoped scheduling) ---
        // Same monotonic machinery as pyro.tui.set_interval, but these timers
        // keep firing when no TUI window is open: terminal-tab plugins (e.g. the
        // SFTP transfer tab) need delayed reconnect attempts and keepalive
        // ticks while only a term tab is on screen.
        let timer_tbl: Table = pyro_tbl.get("timer")?;
        for (name, repeating) in [("after", false), ("every", true)] {
            let timers_c = self.tui_timers.clone();
            let next_id_c = self.tui_timer_next_id.clone();
            timer_tbl.set(
                name,
                self.lua.create_function(move |lua, (ms, cb): (u64, mlua::Function)| {
                    let clamped = ms.clamp(TUI_TIMER_MIN_INTERVAL_MS, TUI_TIMER_MAX_INTERVAL_MS);
                    let id = next_id_c.get();
                    next_id_c.set(id.wrapping_add(1).max(1));
                    let key = lua.create_registry_value(cb)?;
                    let plugin_id = current_plugin_id(lua);
                    timers_c.borrow_mut().push(TuiTimer {
                        id,
                        plugin_id,
                        interval: Duration::from_millis(clamped),
                        due: Instant::now() + Duration::from_millis(clamped),
                        cb: key,
                        repeating,
                        tui_scoped: false,
                    });
                    Ok(id)
                })?,
            )?;
        }
        let clear_interval: mlua::Function = tui_tbl.get("clear_interval")?;
        timer_tbl.set("cancel", clear_interval)?;

        // --- pyro.game.* (G1: lazy 2D framebuffer renderer stub) ---
        // Zero allocation at startup; GameSurface is created only on open().
        {
            fn game_color_arg(v: LuaValue) -> LuaResult<[u8; 4]> {
                match v {
                    LuaValue::Integer(i) => {
                        if !(0..=15).contains(&i) {
                            return Err(mlua::Error::RuntimeError(format!(
                                "game palette index must be 0..=15 (got {i})"
                            )));
                        }
                        crate::game::parse_color_palette(i as u8)
                            .map_err(mlua::Error::RuntimeError)
                    }
                    LuaValue::Number(n) => {
                        let i = n as i64;
                        if !(0..=15).contains(&i) {
                            return Err(mlua::Error::RuntimeError(format!(
                                "game palette index must be 0..=15 (got {n})"
                            )));
                        }
                        crate::game::parse_color_palette(i as u8)
                            .map_err(mlua::Error::RuntimeError)
                    }
                    LuaValue::String(s) => crate::game::parse_color_hex(&s.to_string_lossy())
                        .map_err(mlua::Error::RuntimeError),
                    other => Err(mlua::Error::RuntimeError(format!(
                        "game color must be palette 0-15, '#rrggbb', or '#rrggbbaa' (got {})",
                        other.type_name()
                    ))),
                }
            }

            fn parse_game_scale_opt(t: &Table) -> mlua::Result<Option<(u32, bool)>> {
                let val: LuaValue = t.get("scale")?;
                match val {
                    LuaValue::Nil => Ok(None),
                    LuaValue::Integer(v) => Ok(Some((v.clamp(1, 8) as u32, false))),
                    LuaValue::Number(v) => {
                        if !v.is_finite() {
                            return Err(mlua::Error::RuntimeError(
                                "game scale must be finite integer 1..=8 or \"auto\"".into(),
                            ));
                        }
                        Ok(Some((v.round().clamp(1.0, 8.0) as u32, false)))
                    }
                    LuaValue::String(s) => {
                        let raw = s.to_string_lossy();
                        if raw.trim().eq_ignore_ascii_case("auto") {
                            Ok(Some((1, true)))
                        } else {
                            Err(mlua::Error::RuntimeError(format!(
                                "invalid game scale {raw:?} (expected integer 1..=8 or \"auto\")"
                            )))
                        }
                    }
                    other => Err(mlua::Error::RuntimeError(format!(
                        "invalid game scale type {} (expected integer 1..=8 or \"auto\")",
                        other.type_name()
                    ))),
                }
            }

            let game_tbl = self.lua.create_table()?;
            // Capability flags (plugin feature detection).
            game_tbl.set("has_sprite_tint", true)?;
            game_tbl.set("has_sprite_src", true)?;
            game_tbl.set("has_palette", true)?;
            game_tbl.set("has_custom_font", true)?;
            game_tbl.set("has_indexed_sprites", true)?;
            game_tbl.set("has_fullscreen", true)?;
            game_tbl.set("has_apng", true)?;
            game_tbl.set("has_gpu_compositor", true)?;

            let gs = self.game_surface.clone();
            game_tbl.set(
                "compositor",
                self.lua.create_function(move |_, ()| {
                    let guard = gs.borrow();
                    let mode = guard
                        .as_ref()
                        .map(|s| s.compositor_active)
                        .unwrap_or(crate::game::CompositorMode::Cpu);
                    Ok(mode.as_str())
                })?,
            )?;

            let gs = self.game_surface.clone();
            let gbinfo = self.game_backend_info.clone();
            game_tbl.set(
                "set_compositor",
                self.lua.create_function(move |_, raw: String| {
                    let req = crate::game::resolve_compositor_mode(Some(&raw))
                        .map_err(mlua::Error::RuntimeError)?;
                    let gpu_avail = cfg!(feature = "gpu")
                        && gbinfo.borrow().active == crate::game::GameBackendMode::Gpu;
                    let active = req.resolve_active(gpu_avail);
                    if let Some(surf) = gs.borrow_mut().as_mut() {
                        surf.compositor_requested = req;
                        surf.compositor_active = active;
                        surf.draw_list.clear();
                    }
                    Ok(active.as_str())
                })?,
            )?;

            let gs = self.game_surface.clone();
            game_tbl.set(
                "sprite_filter",
                self.lua.create_function(move |_, ()| {
                    let guard = gs.borrow();
                    let mode = guard
                        .as_ref()
                        .map(|s| s.sprite_filter)
                        .unwrap_or(crate::game::SpriteFilterMode::Smooth);
                    Ok(mode.as_str())
                })?,
            )?;

            let gs = self.game_surface.clone();
            game_tbl.set(
                "set_sprite_filter",
                self.lua.create_function(move |_, raw: String| {
                    let mode = crate::game::resolve_sprite_filter_mode(Some(&raw))
                        .map_err(mlua::Error::RuntimeError)?;
                    if let Some(surf) = gs.borrow_mut().as_mut() {
                        surf.sprite_filter = mode;
                    }
                    Ok(mode.as_str())
                })?,
            )?;
            let gfs_req = self.game_pending_fullscreen.clone();
            let gfs_state = self.game_is_fullscreen.clone();
            game_tbl.set(
                "set_fullscreen",
                self.lua.create_function(move |_, on: bool| {
                    gfs_state.set(on);
                    gfs_req.set(Some(on));
                    Ok(on)
                })?,
            )?;

            let gfs_state = self.game_is_fullscreen.clone();
            game_tbl.set(
                "is_fullscreen",
                self.lua.create_function(move |_, ()| Ok(gfs_state.get()))?,
            )?;

            let gs = self.game_surface.clone();
            let gopen = self.game_pending_open.clone();
            let gclose = self.game_pending_close.clone();
            let gpres = self.game_pending_present.clone();
            let gbinfo = self.game_backend_info.clone();
            let gowner = self.game_owner_plugin.clone();
            let gfs_state = self.game_is_fullscreen.clone();
            game_tbl.set(
                "open",
                self.lua.create_function(move |lua, opts: Option<Table>| {
                    let owner = current_plugin_id(lua);
                    *gowner.borrow_mut() = if owner.is_empty() { None } else { Some(owner) };
                    let mut w = crate::game::DEFAULT_W;
                    let mut h = crate::game::DEFAULT_H;
                    let mut scale = 1u32;
                    let mut scale_auto = false;
                    let mut fullscreen = false;
                    let mut fps = 30u32;
                    let mut title = "pyro game".to_string();
                    let mut explicit_backend: Option<String> = None;
                    let mut explicit_compositor: Option<String> = None;
                    let mut explicit_sprite_filter: Option<String> = None;
                    if let Some(t) = opts {
                        if let Ok(Some(v)) = t.get::<Option<i64>>("w") {
                            w = v.clamp(1, 4096) as u32;
                        }
                        if let Ok(Some(v)) = t.get::<Option<i64>>("h") {
                            h = v.clamp(1, 4096) as u32;
                        }
                        if let Some((s, auto)) = parse_game_scale_opt(&t)? {
                            scale = s;
                            scale_auto = auto;
                        }
                        if let Ok(Some(v)) = t.get::<Option<bool>>("fullscreen") {
                            fullscreen = v;
                        }
                        if let Ok(Some(v)) = t.get::<Option<i64>>("fps") {
                            fps = v.clamp(16, 60) as u32;
                        }
                        if let Ok(Some(v)) = t.get::<Option<String>>("title") {
                            title = v;
                        }
                        if let Ok(Some(v)) = t.get::<Option<String>>("backend") {
                            explicit_backend = Some(v);
                        }
                        if let Ok(Some(v)) = t.get::<Option<String>>("compositor") {
                            explicit_compositor = Some(v);
                        }
                        if let Ok(Some(v)) = t.get::<Option<String>>("sprite_filter") {
                            explicit_sprite_filter = Some(v);
                        }
                    }
                    let backend = crate::game::resolve_backend_mode(explicit_backend.as_deref())
                        .map_err(mlua::Error::RuntimeError)?;
                    let compositor =
                        crate::game::resolve_compositor_mode(explicit_compositor.as_deref())
                            .map_err(mlua::Error::RuntimeError)?;
                    let sprite_filter =
                        crate::game::resolve_sprite_filter_mode(explicit_sprite_filter.as_deref())
                            .map_err(mlua::Error::RuntimeError)?;
                    *gbinfo.borrow_mut() = crate::game::GameBackendInfo {
                        requested: backend,
                        active: crate::game::GameBackendMode::Cpu,
                        gpu_compiled: cfg!(feature = "gpu"),
                        fallback_reason: if backend == crate::game::GameBackendMode::Gpu
                            && !cfg!(feature = "gpu")
                        {
                            Some("binary built without gpu feature".to_string())
                        } else {
                            None
                        },
                        adapter_name: None,
                        adapter_backend: None,
                    };
                    let mut surf = crate::game::GameSurface::new(w, h);
                    surf.scale = scale;
                    surf.fps = fps;
                    surf.title = title.clone();
                    surf.compositor_requested = compositor;
                    surf.compositor_active = crate::game::CompositorMode::Cpu;
                    surf.sprite_filter = sprite_filter;
                    *gs.borrow_mut() = Some(surf);
                    gfs_state.set(fullscreen);
                    *gopen.borrow_mut() = Some(crate::game::GameOpenRequest {
                        w,
                        h,
                        scale,
                        scale_auto,
                        fullscreen,
                        title,
                        fps,
                        backend,
                        compositor,
                    });
                    gclose.set(false);
                    gpres.set(true);
                    Ok((w, h))
                })?,
            )?;

            let gs = self.game_surface.clone();
            let gopen = self.game_pending_open.clone();
            let gclose = self.game_pending_close.clone();
            let gpres = self.game_pending_present.clone();
            game_tbl.set(
                "close",
                self.lua.create_function(move |_, ()| {
                    *gs.borrow_mut() = None;
                    *gopen.borrow_mut() = None;
                    gpres.set(false);
                    gclose.set(true);
                    Ok(())
                })?,
            )?;

            let gs = self.game_surface.clone();
            game_tbl.set(
                "size",
                self.lua.create_function(move |_, ()| {
                    match gs.borrow().as_ref() {
                        Some(s) => Ok((Some(s.w), Some(s.h))),
                        None => Ok((None, None)),
                    }
                })?,
            )?;

            let gs = self.game_surface.clone();
            game_tbl.set(
                "is_open",
                self.lua.create_function(move |_, ()| Ok(gs.borrow().is_some()))?,
            )?;

            let gs = self.game_surface.clone();
            game_tbl.set(
                "clear",
                self.lua.create_function(move |_, c: LuaValue| {
                    let col = game_color_arg(c)?;
                    let mut guard = gs.borrow_mut();
                    let Some(surf) = guard.as_mut() else {
                        return Err(mlua::Error::RuntimeError(
                            "pyro.game is not open — call pyro.game.open() first".into(),
                        ));
                    };
                    if surf.compositor_requested.wants_gpu() {
                        surf.draw_list.push_clear(col, surf.clip);
                    }
                    crate::game::loop_state::profile_draw(
                        crate::game::loop_state::DrawKind::Fill,
                        || surf.clear(col),
                    );
                    Ok(())
                })?,
            )?;

            let gs = self.game_surface.clone();
            game_tbl.set(
                "pixel",
                self.lua.create_function(move |_, (x, y, c): (i32, i32, LuaValue)| {
                    let col = game_color_arg(c)?;
                    let mut guard = gs.borrow_mut();
                    let Some(surf) = guard.as_mut() else {
                        return Err(mlua::Error::RuntimeError(
                            "pyro.game is not open — call pyro.game.open() first".into(),
                        ));
                    };
                    if surf.compositor_requested.wants_gpu() {
                        surf.draw_list.push_fill(x, y, 1, 1, col, surf.blend, surf.clip);
                    }
                    crate::game::loop_state::profile_draw(
                        crate::game::loop_state::DrawKind::Fill,
                        || surf.pixel(x, y, col),
                    );
                    Ok(())
                })?,
            )?;

            for fname in ["fill", "fill_rect"] {
                let gs = self.game_surface.clone();
                game_tbl.set(
                    fname,
                    self.lua.create_function(move |_, (x, y, w, h, c): (i32, i32, i32, i32, LuaValue)| {
                        let col = game_color_arg(c)?;
                        let mut guard = gs.borrow_mut();
                        let Some(surf) = guard.as_mut() else {
                            return Err(mlua::Error::RuntimeError(
                                "pyro.game is not open — call pyro.game.open() first".into(),
                            ));
                        };
                        if surf.compositor_requested.wants_gpu() {
                            surf.draw_list.push_fill(x, y, w, h, col, surf.blend, surf.clip);
                        }
                        crate::game::loop_state::profile_draw(
                            crate::game::loop_state::DrawKind::Fill,
                            || surf.fill(x, y, w, h, col),
                        );
                        Ok(())
                    })?,
                )?;
            }

            let gs = self.game_surface.clone();
            game_tbl.set(
                "rect",
                self.lua.create_function(move |_, (x, y, w, h, c): (i32, i32, i32, i32, LuaValue)| {
                    let col = game_color_arg(c)?;
                    let mut guard = gs.borrow_mut();
                    let Some(surf) = guard.as_mut() else {
                        return Err(mlua::Error::RuntimeError(
                            "pyro.game is not open — call pyro.game.open() first".into(),
                        ));
                    };
                    if surf.compositor_requested.wants_gpu() {
                        surf.draw_list.push_rect(x, y, w, h, col, surf.blend, surf.clip);
                    }
                    crate::game::loop_state::profile_draw(
                        crate::game::loop_state::DrawKind::Fill,
                        || surf.rect(x, y, w, h, col),
                    );
                    Ok(())
                })?,
            )?;

            let gs = self.game_surface.clone();
            game_tbl.set(
                "line",
                self.lua.create_function(move |_, (x1, y1, x2, y2, c): (i32, i32, i32, i32, LuaValue)| {
                    let col = game_color_arg(c)?;
                    let mut guard = gs.borrow_mut();
                    let Some(surf) = guard.as_mut() else {
                        return Err(mlua::Error::RuntimeError(
                            "pyro.game is not open — call pyro.game.open() first".into(),
                        ));
                    };
                    if surf.compositor_requested.wants_gpu() {
                        surf.draw_list.push_line(x1, y1, x2, y2, col, surf.blend, surf.clip);
                    }
                    crate::game::loop_state::profile_draw(
                        crate::game::loop_state::DrawKind::Line,
                        || surf.line(x1, y1, x2, y2, col),
                    );
                    Ok(())
                })?,
            )?;

            let gs = self.game_surface.clone();
            game_tbl.set(
                "circle",
                self.lua.create_function(move |_, (cx, cy, r, c): (i32, i32, i32, LuaValue)| {
                    let col = game_color_arg(c)?;
                    let mut guard = gs.borrow_mut();
                    let Some(surf) = guard.as_mut() else {
                        return Err(mlua::Error::RuntimeError(
                            "pyro.game is not open — call pyro.game.open() first".into(),
                        ));
                    };
                    if surf.compositor_requested.wants_gpu() {
                        surf.draw_list.push_circle(cx, cy, r, col, surf.blend, surf.clip);
                    }
                    crate::game::loop_state::profile_draw(
                        crate::game::loop_state::DrawKind::Other,
                        || surf.circle(cx, cy, r, col),
                    );
                    Ok(())
                })?,
            )?;

            let gs = self.game_surface.clone();
            game_tbl.set(
                "fill_circle",
                self.lua.create_function(move |_, (cx, cy, r, c): (i32, i32, i32, LuaValue)| {
                    let col = game_color_arg(c)?;
                    let mut guard = gs.borrow_mut();
                    let Some(surf) = guard.as_mut() else {
                        return Err(mlua::Error::RuntimeError(
                            "pyro.game is not open — call pyro.game.open() first".into(),
                        ));
                    };
                    if surf.compositor_requested.wants_gpu() {
                        surf.draw_list.push_fill_circle(cx, cy, r, col, surf.blend, surf.clip);
                    }
                    crate::game::loop_state::profile_draw(
                        crate::game::loop_state::DrawKind::Other,
                        || surf.fill_circle(cx, cy, r, col),
                    );
                    Ok(())
                })?,
            )?;

            let gs = self.game_surface.clone();
            game_tbl.set(
                "clip",
                self.lua.create_function(
                    move |_, (x, y, w, h): (Option<i32>, Option<i32>, Option<i32>, Option<i32>)| {
                        let mut guard = gs.borrow_mut();
                        let Some(surf) = guard.as_mut() else {
                            return Err(mlua::Error::RuntimeError(
                                "pyro.game is not open — call pyro.game.open() first".into(),
                            ));
                        };
                        match (x, y, w, h) {
                            (Some(x), Some(y), Some(w), Some(h)) if w > 0 && h > 0 => {
                                surf.set_clip(Some(crate::game::ClipRect {
                                    x,
                                    y,
                                    w: w as u32,
                                    h: h as u32,
                                }));
                            }
                            _ => surf.set_clip(None),
                        }
                        Ok(())
                    },
                )?,
            )?;

            let gs = self.game_surface.clone();
            let gpres = self.game_pending_present.clone();
            game_tbl.set(
                "present",
                self.lua.create_function(move |_, ()| {
                    let mut guard = gs.borrow_mut();
                    let Some(surf) = guard.as_mut() else {
                        return Err(mlua::Error::RuntimeError(
                            "pyro.game is not open — call pyro.game.open() first".into(),
                        ));
                    };
                    if surf.palette.enabled
                        && surf.palette.auto_apply
                        && !surf.palette.applied_this_frame
                    {
                        if surf.compositor_requested.wants_gpu() {
                            let (lut, dt, no_dither) = surf.palette.snapshot_for_gpu();
                            surf.draw_list.push_palette_dither(surf.clip, lut, dt, no_dither);
                            // Keep safe CPU fb fallback until ping-pong post-process shader is enabled on real GPU.
                            surf.draw_list.mark_cpu_fallback();
                        }
                        crate::game::loop_state::profile_draw(
                            crate::game::loop_state::DrawKind::Dither,
                            || crate::game::palette::apply_on_present(surf),
                        );
                    } else {
                        crate::game::palette::apply_on_present(surf);
                    }
                    gpres.set(true);
                    Ok(())
                })?,
            )?;

            // --- Palette + Bayer 8x8 ordered dithering filter ---
            fn parse_palette_color_val(val: LuaValue) -> mlua::Result<u32> {
                match val {
                    LuaValue::String(s) => {
                        let [r, g, b, _] = crate::game::parse_color_hex(&s.to_string_lossy())
                            .map_err(mlua::Error::RuntimeError)?;
                        Ok(crate::game::pack_rgb(r, g, b))
                    }
                    LuaValue::Integer(idx) => {
                        if !(0..=15).contains(&idx) {
                            return Err(mlua::Error::RuntimeError(format!(
                                "palette color index must be 0..=15 (got {idx})"
                            )));
                        }
                        let [r, g, b, _] = crate::game::parse_color_palette(idx as u8)
                            .map_err(mlua::Error::RuntimeError)?;
                        Ok(crate::game::pack_rgb(r, g, b))
                    }
                    other => Err(mlua::Error::RuntimeError(format!(
                        "palette color must be '#rrggbb' string or 0..=15 index (got {})",
                        other.type_name()
                    ))),
                }
            }

            fn parse_palette_array(tbl: &Table) -> mlua::Result<Vec<u32>> {
                let len = tbl.raw_len();
                let mut colors = Vec::with_capacity(len);
                for i in 1..=len {
                    let v: LuaValue = tbl.raw_get(i)?;
                    colors.push(parse_palette_color_val(v)?);
                }
                Ok(colors)
            }

            fn apply_palette_opts(
                surf: &mut crate::game::GameSurface,
                opts: &Table,
                roots: &[std::path::PathBuf],
            ) -> mlua::Result<()> {
                if let Ok(v) = opts.get::<Option<LuaValue>>("colors") {
                    if let Some(LuaValue::Table(ct)) = v {
                        let colors = parse_palette_array(&ct)?;
                        surf.palette.set_colors(colors).map_err(mlua::Error::RuntimeError)?;
                    } else if let Some(other) = v {
                        return Err(mlua::Error::RuntimeError(format!(
                            "palette opts.colors must be a table (got {})",
                            other.type_name()
                        )));
                    }
                }
                for key in ["path", "file", "png"] {
                    if let Ok(Some(p)) = opts.get::<Option<String>>(key) {
                        let colors =
                            crate::game::palette::load_palette_png_sandboxed(&p, roots)
                                .map_err(mlua::Error::RuntimeError)?;
                        surf.palette.set_colors(colors).map_err(mlua::Error::RuntimeError)?;
                        break;
                    }
                }
                if let Ok(Some(val)) = opts.get::<Option<LuaValue>>("dither") {
                    match val {
                        LuaValue::Boolean(b) => {
                            surf.palette.set_strength(if b { 1.0 } else { 0.0 });
                        }
                        LuaValue::Integer(n) => surf.palette.set_strength(n as f32),
                        LuaValue::Number(n) => surf.palette.set_strength(n as f32),
                        other => {
                            return Err(mlua::Error::RuntimeError(format!(
                                "palette opts.dither must be boolean or number (got {})",
                                other.type_name()
                            )));
                        }
                    }
                }
                if let Ok(Some(val)) = opts.get::<Option<LuaValue>>("strength") {
                    match val {
                        LuaValue::Integer(n) => surf.palette.set_strength(n as f32),
                        LuaValue::Number(n) => surf.palette.set_strength(n as f32),
                        other => {
                            return Err(mlua::Error::RuntimeError(format!(
                                "palette opts.strength must be a number (got {})",
                                other.type_name()
                            )));
                        }
                    }
                }
                if let Ok(Some(auto)) = opts.get::<Option<bool>>("auto") {
                    surf.palette.auto_apply = auto;
                }
                if let Ok(Some(en)) = opts.get::<Option<bool>>("enabled") {
                    surf.palette.set_enabled(en);
                }
                Ok(())
            }

            let gs = self.game_surface.clone();
            let proot = self.plugins_root.clone();
            game_tbl.set(
                "palette",
                self.lua.create_function(move |_, (spec, opts): (LuaValue, Option<Table>)| {
                    let mut guard = gs.borrow_mut();
                    let Some(surf) = guard.as_mut() else {
                        return Err(mlua::Error::RuntimeError(
                            "pyro.game is not open — call pyro.game.open() first".into(),
                        ));
                    };
                    let mut roots = Vec::new();
                    if let Some(p) = proot.borrow().clone() {
                        roots.push(p);
                    }
                    if let Ok(cwd) = std::env::current_dir() {
                        roots.push(cwd);
                    }
                    match spec {
                        LuaValue::Nil | LuaValue::Boolean(false) => {
                            surf.palette.set_enabled(false);
                        }
                        LuaValue::Boolean(true) => {
                            surf.palette.set_enabled(true);
                        }
                        LuaValue::String(s) => {
                            let path = s.to_string_lossy().to_string();
                            let colors =
                                crate::game::palette::load_palette_png_sandboxed(&path, &roots)
                                    .map_err(mlua::Error::RuntimeError)?;
                            surf.palette.set_colors(colors).map_err(mlua::Error::RuntimeError)?;
                            surf.palette.set_enabled(true);
                        }
                        LuaValue::Table(t) => {
                            if t.raw_len() > 0 {
                                let colors = parse_palette_array(&t)?;
                                surf.palette
                                    .set_colors(colors)
                                    .map_err(mlua::Error::RuntimeError)?;
                                surf.palette.set_enabled(true);
                            } else {
                                // Treat as options table (e.g. { colors = {...}, path = "...", dither = 0.5, enabled = true })
                                let has_color_source = t.contains_key("colors")?
                                    || t.contains_key("path")?
                                    || t.contains_key("file")?
                                    || t.contains_key("png")?;
                                apply_palette_opts(surf, &t, &roots)?;
                                if has_color_source && !t.contains_key("enabled")? {
                                    surf.palette.set_enabled(true);
                                }
                            }
                        }
                        other => {
                            return Err(mlua::Error::RuntimeError(format!(
                                "pyro.game.palette expects nil, bool, PNG path, color array, or opts table (got {})",
                                other.type_name()
                            )));
                        }
                    }
                    if let Some(ref extra) = opts {
                        apply_palette_opts(surf, extra, &roots)?;
                    }
                    Ok(surf.palette.color_count())
                })?,
            )?;

            let gs = self.game_surface.clone();
            game_tbl.set(
                "palette_enabled",
                self.lua.create_function(move |_, val: Option<bool>| {
                    let mut guard = gs.borrow_mut();
                    let Some(surf) = guard.as_mut() else {
                        return Err(mlua::Error::RuntimeError(
                            "pyro.game is not open — call pyro.game.open() first".into(),
                        ));
                    };
                    if let Some(en) = val {
                        surf.palette.set_enabled(en);
                    }
                    Ok(surf.palette.enabled)
                })?,
            )?;

            let gs = self.game_surface.clone();
            game_tbl.set(
                "palette_dither",
                self.lua.create_function(move |_, val: Option<LuaValue>| {
                    let mut guard = gs.borrow_mut();
                    let Some(surf) = guard.as_mut() else {
                        return Err(mlua::Error::RuntimeError(
                            "pyro.game is not open — call pyro.game.open() first".into(),
                        ));
                    };
                    if let Some(v) = val {
                        match v {
                            LuaValue::Boolean(b) => {
                                surf.palette.set_strength(if b { 1.0 } else { 0.0 });
                            }
                            LuaValue::Integer(n) => surf.palette.set_strength(n as f32),
                            LuaValue::Number(n) => surf.palette.set_strength(n as f32),
                            other => {
                                return Err(mlua::Error::RuntimeError(format!(
                                    "pyro.game.palette_dither expects bool or number (got {})",
                                    other.type_name()
                                )));
                            }
                        }
                    }
                    Ok(surf.palette.strength() as f64)
                })?,
            )?;

            let gs = self.game_surface.clone();
            game_tbl.set(
                "palette_apply",
                self.lua.create_function(
                    move |_, (x, y, w, h): (Option<i32>, Option<i32>, Option<u32>, Option<u32>)| {
                        let mut guard = gs.borrow_mut();
                        let Some(surf) = guard.as_mut() else {
                            return Err(mlua::Error::RuntimeError(
                                "pyro.game is not open — call pyro.game.open() first".into(),
                            ));
                        };
                        let rect = match (x, y, w, h) {
                            (Some(x), Some(y), Some(w), Some(h)) => {
                                Some(crate::game::ClipRect { x, y, w, h })
                            }
                            (None, None, None, None) => None,
                            _ => {
                                return Err(mlua::Error::RuntimeError(
                                    "pyro.game.palette_apply expects 0 or 4 arguments (x, y, w, h)"
                                        .into(),
                                ));
                            }
                        };
                        if surf.palette.enabled {
                            if surf.compositor_requested.wants_gpu() {
                                let (lut, dt, no_dither) = surf.palette.snapshot_for_gpu();
                                surf.draw_list.push_palette_dither(rect, lut, dt, no_dither);
                                // Keep safe CPU fb fallback until ping-pong post-process shader is enabled on real GPU.
                                surf.draw_list.mark_cpu_fallback();
                            }
                            crate::game::loop_state::profile_draw(
                                crate::game::loop_state::DrawKind::Dither,
                                || crate::game::palette::apply_to_surface(surf, rect),
                            );
                        } else {
                            crate::game::palette::apply_to_surface(surf, rect);
                        }
                        Ok(())
                    },
                )?,
            )?;

            let gs = self.game_surface.clone();
            game_tbl.set(
                "palette_info",
                self.lua.create_function(move |lua, ()| {
                    let guard = gs.borrow();
                    let Some(surf) = guard.as_ref() else {
                        return Err(mlua::Error::RuntimeError(
                            "pyro.game is not open — call pyro.game.open() first".into(),
                        ));
                    };
                    let info = lua.create_table()?;
                    info.set("enabled", surf.palette.enabled)?;
                    info.set("colors", surf.palette.color_count())?;
                    info.set("strength", surf.palette.strength() as f64)?;
                    info.set("auto", surf.palette.auto_apply)?;
                    info.set("lut_size", crate::game::palette::LUT_DIM)?;
                    info.set("applied", surf.palette.applied_this_frame)?;
                    Ok(info)
                })?,
            )?;

            // --- G2: blend / alpha / load_sprite / free_sprite / sprite ---
            let gs = self.game_surface.clone();
            game_tbl.set(
                "blend",
                self.lua.create_function(move |_, mode: String| {
                    let mut guard = gs.borrow_mut();
                    let Some(surf) = guard.as_mut() else {
                        return Err(mlua::Error::RuntimeError(
                            "pyro.game is not open — call pyro.game.open() first".into(),
                        ));
                    };
                    let bm = match mode.to_ascii_lowercase().as_str() {
                        "alpha" => crate::game::BlendMode::Alpha,
                        "add" => crate::game::BlendMode::Add,
                        "mul" => crate::game::BlendMode::Mul,
                        "none" => crate::game::BlendMode::None,
                        other => {
                            return Err(mlua::Error::RuntimeError(format!(
                                "invalid blend mode {other:?} (expected alpha|add|mul|none)"
                            )))
                        }
                    };
                    surf.set_blend(bm);
                    Ok(())
                })?,
            )?;

            let gs = self.game_surface.clone();
            game_tbl.set(
                "alpha",
                self.lua.create_function(move |_, a: f64| {
                    let mut guard = gs.borrow_mut();
                    let Some(surf) = guard.as_mut() else {
                        return Err(mlua::Error::RuntimeError(
                            "pyro.game is not open — call pyro.game.open() first".into(),
                        ));
                    };
                    surf.set_alpha(a as f32);
                    Ok(())
                })?,
            )?;

            let scache = self.game_sprite_cache.clone();
            fn resolve_game_path_via_pak_stack(lua: &Lua, raw: &str, roots: &mut Vec<PathBuf>) -> String {
                if Path::new(raw).is_absolute() || crate::pak::split_pak_path(raw).is_some() {
                    return raw.to_string();
                }
                let pid = current_plugin_id(lua);
                if !pid.is_empty() {
                    if let Some(stack) = crate::pak::get_stack(&pid) {
                        if let Ok(norm) = crate::pak::normalize_entry_path(raw) {
                            if let Some(layer_idx) = stack.resolve_entry_layer(&norm) {
                                if let Some(layer_path) = stack.layer_canonical_path(layer_idx) {
                                    if let Some(parent) = layer_path.parent() {
                                        roots.push(parent.to_path_buf());
                                    }
                                    return format!("{}/{norm}", layer_path.display());
                                }
                            }
                        }
                    }
                }
                raw.to_string()
            }

            let sreg = self.game_sprites.clone();
            let snext = self.game_next_sprite.clone();
            let proot = self.plugins_root.clone();
            game_tbl.set(
                "load_sprite",
                self.lua.create_function(move |lua, path: String| {
                    let mut roots = Vec::new();
                    if let Some(p) = proot.borrow().clone() {
                        roots.push(p);
                    }
                    if let Ok(cwd) = std::env::current_dir() {
                        roots.push(cwd);
                    }
                    let eff_path = resolve_game_path_via_pak_stack(lua, &path, &mut roots);
                    let spr = match scache.borrow_mut().load_png_sandboxed(&eff_path, &roots) {
                        Ok(s) => s,
                        Err(e) => {
                            return Ok((
                                LuaValue::Nil,
                                LuaValue::String(lua.create_string(&e)?),
                                LuaValue::Nil,
                            ));
                        }
                    };
                    let h = snext.get();
                    snext.set(h.saturating_add(1).max(1));
                    let (w, ht) = (spr.w, spr.h);
                    sreg.borrow_mut().insert(h, spr);
                    Ok((
                        LuaValue::Integer(h as i64),
                        LuaValue::Integer(w as i64),
                        LuaValue::Integer(ht as i64),
                    ))
                })?,
            )?;

            let sreg = self.game_sprites.clone();
            let areg = self.game_anims.clone();
            game_tbl.set(
                "free_sprite",
                self.lua.create_function(move |_, h: u32| {
                    sreg.borrow_mut().remove(&h);
                    areg.borrow_mut().remove(&h);
                    Ok(())
                })?,
            )?;

            let areg = self.game_anims.clone();
            let snext = self.game_next_sprite.clone();
            let proot = self.plugins_root.clone();
            game_tbl.set(
                "load_anim",
                self.lua.create_function(move |lua, path: String| {
                    let mut roots = Vec::new();
                    if let Some(p) = proot.borrow().clone() {
                        roots.push(p);
                    }
                    if let Ok(cwd) = std::env::current_dir() {
                        roots.push(cwd);
                    }
                    let eff_path = resolve_game_path_via_pak_stack(lua, &path, &mut roots);
                    let anim = match crate::game::apng::ApngAnim::load_sandboxed(&eff_path, &roots) {
                        Ok(a) => a,
                        Err(e) => {
                            return Ok((
                                LuaValue::Nil,
                                LuaValue::String(lua.create_string(&e)?),
                                LuaValue::Nil,
                                LuaValue::Nil,
                                LuaValue::Nil,
                            ));
                        }
                    };
                    let h = snext.get();
                    snext.set(h.saturating_add(1).max(1));
                    let (w, ht, fc) = (anim.w, anim.h, anim.frame_count);
                    let delays = lua.create_table()?;
                    for (i, &ms) in anim.delays_ms.iter().enumerate() {
                        delays.raw_set(i + 1, ms)?;
                    }
                    areg.borrow_mut().insert(h, anim);
                    Ok((
                        LuaValue::Integer(h as i64),
                        LuaValue::Integer(w as i64),
                        LuaValue::Integer(ht as i64),
                        LuaValue::Integer(fc as i64),
                        LuaValue::Table(delays),
                    ))
                })?,
            )?;

            let areg = self.game_anims.clone();
            game_tbl.set(
                "free_anim",
                self.lua.create_function(move |_, h: u32| {
                    areg.borrow_mut().remove(&h);
                    Ok(())
                })?,
            )?;

            let sreg = self.game_sprites.clone();
            let scache = self.game_sprite_cache.clone();
            let gs = self.game_surface.clone();
            let gbinfo = self.game_backend_info.clone();
            let freg = self.game_fonts.clone();
            game_tbl.set(
                "memory_info",
                self.lua.create_function(move |lua, log: Option<bool>| {
                    let mut sprite_count = 0usize;
                    let mut indexed_count = 0usize;
                    let mut rgba_count = 0usize;
                    let mut index_bytes = 0usize;
                    let mut palette_bytes = 0usize;
                    let mut rgba_bytes = 0usize;
                    for spr in sreg.borrow().values() {
                        sprite_count += 1;
                        match &spr.data {
                            crate::game::sprite::SpriteData::Indexed { indices, palette } => {
                                indexed_count += 1;
                                index_bytes += indices.len();
                                palette_bytes += palette.len() * std::mem::size_of::<u32>();
                            }
                            crate::game::sprite::SpriteData::Rgba(px) => {
                                rgba_count += 1;
                                rgba_bytes += px.len() * std::mem::size_of::<u32>();
                            }
                        }
                    }
                    let total_sprite_bytes = index_bytes + palette_bytes + rgba_bytes;
                    let cache_count = scache.borrow().len();
                    let cache_cap = crate::game::sprite::DEFAULT_CACHE_CAP;
                    let fb_bytes = gs
                        .borrow()
                        .as_ref()
                        .map(|s| s.fb.len() * std::mem::size_of::<u32>())
                        .unwrap_or(0);
                    let gpu_fb_tex_bytes = if gbinfo.borrow().active == crate::game::GameBackendMode::Gpu {
                        fb_bytes
                    } else {
                        0
                    };
                    let font_count = freg.borrow().len();
                    if log.unwrap_or(false) {
                        crate::log_diag(&format!(
                            "[pyro.game.mem] sprites={} (idx={} rgba={}) total={:.2}MB (idx={:.2}MB pal={:.1}KB rgba={:.2}MB) cache={}/{} fb={:.2}MB gpu_tex={:.2}MB fonts={}",
                            sprite_count,
                            indexed_count,
                            rgba_count,
                            total_sprite_bytes as f64 / (1024.0 * 1024.0),
                            index_bytes as f64 / (1024.0 * 1024.0),
                            palette_bytes as f64 / 1024.0,
                            rgba_bytes as f64 / (1024.0 * 1024.0),
                            cache_count,
                            cache_cap,
                            fb_bytes as f64 / (1024.0 * 1024.0),
                            gpu_fb_tex_bytes as f64 / (1024.0 * 1024.0),
                            font_count,
                        ));
                    }
                    let t = lua.create_table()?;
                    t.set("sprite_count", sprite_count)?;
                    t.set("indexed_count", indexed_count)?;
                    t.set("rgba_count", rgba_count)?;
                    t.set("index_bytes", index_bytes)?;
                    t.set("palette_bytes", palette_bytes)?;
                    t.set("rgba_bytes", rgba_bytes)?;
                    t.set("total_sprite_bytes", total_sprite_bytes)?;
                    t.set("cache_count", cache_count)?;
                    t.set("cache_cap", cache_cap)?;
                    t.set("fb_bytes", fb_bytes)?;
                    t.set("gpu_fb_tex_bytes", gpu_fb_tex_bytes)?;
                    t.set("font_count", font_count)?;
                    Ok(t)
                })?,
            )?;

            let sreg = self.game_sprites.clone();
            game_tbl.set(
                "sprite_info",
                self.lua.create_function(move |lua, h: u32| {
                    let reg = sreg.borrow();
                    let Some(spr) = reg.get(&h) else {
                        return Ok(LuaValue::Nil);
                    };
                    let info = lua.create_table()?;
                    info.set("w", spr.w)?;
                    info.set("h", spr.h)?;
                    info.set("indexed", spr.is_indexed())?;
                    info.set("palette_len", spr.palette_len())?;
                    info.set("bytes", spr.resident_bytes())?;
                    Ok(LuaValue::Table(info))
                })?,
            )?;

            let gs = self.game_surface.clone();
            let sreg = self.game_sprites.clone();
            let areg = self.game_anims.clone();
            game_tbl.set(
                "sprite",
                self.lua.create_function(
                    move |_, (h, x, y, opts): (u32, i32, i32, Option<Table>)| {
                        let mut guard = gs.borrow_mut();
                        let Some(surf) = guard.as_mut() else {
                            return Err(mlua::Error::RuntimeError(
                                "pyro.game is not open — call pyro.game.open() first".into(),
                            ));
                        };
                        let is_anim = areg.borrow().contains_key(&h);
                        let (spr_w, spr_h) = if is_anim {
                            let reg = areg.borrow();
                            let a = reg.get(&h).unwrap();
                            (a.w, a.h)
                        } else {
                            let reg = sreg.borrow();
                            let spr = reg.get(&h).ok_or_else(|| {
                                mlua::Error::RuntimeError(format!("unknown sprite handle {h}"))
                            })?;
                            (spr.w, spr.h)
                        };
                        let mut sopts = crate::game::sprite::SpriteOpts::default();
                        let mut src_rect: Option<(u32, u32, u32, u32)> = None;
                        let mut frame_idx = 0u32;
                        if let Some(t) = opts {
                            if let Ok(Some(fi)) = t.get::<Option<i64>>("frame") {
                                frame_idx = fi.max(0) as u32;
                            }
                            if let Ok(v) = t.get::<bool>("flip_x") {
                                sopts.flip_x = v;
                            }
                            if let Ok(v) = t.get::<bool>("flip_y") {
                                sopts.flip_y = v;
                            }
                            if let Ok(v) = t.get::<f64>("alpha") {
                                sopts.alpha = v as f32;
                            }
                            if let Ok(v) = t.get::<f64>("sx") {
                                sopts.sx = v as f32;
                            }
                            if let Ok(v) = t.get::<f64>("sy") {
                                sopts.sy = v as f32;
                            }
                            if let Ok(Some(g)) = t.get::<Option<f64>>("gain") {
                                if !g.is_finite() || g < 0.0 {
                                    return Err(mlua::Error::RuntimeError(
                                        "sprite opts.gain must be a finite number >= 0".into(),
                                    ));
                                }
                                sopts.gain = g as f32;
                            }
                            if let Ok(Some(hex)) = t.get::<Option<String>>("tint") {
                                let c = crate::tui::TuiColor::parse_hex(&hex)
                                    .map_err(mlua::Error::RuntimeError)?;
                                let [r, g, b] = c.rgb();
                                sopts.tint = [
                                    r as f32 / 255.0,
                                    g as f32 / 255.0,
                                    b as f32 / 255.0,
                                ];
                            }
                            // Optional atlas sub-rectangle: src = { x, y, w, h }.
                            if let Ok(Some(src)) = t.get::<Option<Table>>("src") {
                                let sx: i64 = src.get::<Option<i64>>("x")?.unwrap_or(0);
                                let sy: i64 = src.get::<Option<i64>>("y")?.unwrap_or(0);
                                let sw: i64 = src.get::<Option<i64>>("w")?.unwrap_or(spr_w as i64);
                                let sh: i64 = src.get::<Option<i64>>("h")?.unwrap_or(spr_h as i64);
                                if sx < 0 || sy < 0 || sw < 0 || sh < 0 {
                                    return Err(mlua::Error::RuntimeError(
                                        "sprite opts.src x/y/w/h must be >= 0".into(),
                                    ));
                                }
                                src_rect = Some((sx as u32, sy as u32, sw as u32, sh as u32));
                            }
                        }
                        sopts.alpha *= surf.global_alpha;
                        if is_anim {
                            let mut reg = areg.borrow_mut();
                            let anim = reg.get_mut(&h).unwrap();
                            crate::game::loop_state::profile_draw(
                                crate::game::loop_state::DrawKind::Sprite,
                                || anim.blit_frame(surf, frame_idx, x, y, sopts, src_rect),
                            )
                            .map_err(mlua::Error::RuntimeError)?;
                            if surf.compositor_requested.wants_gpu() {
                                let frame_spr = anim.snapshot_current_frame();
                                let anim_key = ((h as u64) << 32)
                                    ^ (frame_idx as u64)
                                    ^ 0x41_50_4E_47_00_00_00_00u64;
                                surf.draw_list.push_sprite_with_key(
                                    anim_key,
                                    frame_spr,
                                    src_rect,
                                    x,
                                    y,
                                    sopts,
                                    surf.blend,
                                    surf.clip,
                                );
                            }
                            return Ok(());
                        }
                        let spr = sreg.borrow().get(&h).cloned().unwrap();
                        if surf.compositor_requested.wants_gpu() {
                            surf.draw_list.push_sprite(
                                spr.clone(),
                                src_rect,
                                x,
                                y,
                                sopts,
                                surf.blend,
                                surf.clip,
                            );
                        }
                        crate::game::loop_state::profile_draw(
                            crate::game::loop_state::DrawKind::Sprite,
                            || {
                                if let Some((sx, sy, sw, sh)) = src_rect {
                                    crate::game::sprite::blit_region(
                                        surf, &spr, sx, sy, sw, sh, x, y, sopts,
                                    );
                                } else {
                                    crate::game::sprite::blit(surf, &spr, x, y, sopts);
                                }
                            },
                        );
                        Ok(())
                    },
                )?,
            )?;

            // --- G3: tilemap / tiles ---
            let sreg = self.game_sprites.clone();
            let tmreg = self.game_tilemaps.clone();
            let tmnext = self.game_next_tilemap.clone();
            game_tbl.set(
                "tilemap",
                self.lua.create_function(move |_, opts: Table| {
                    let ts_h: u32 = opts.get("tileset")?;
                    let tile_w: u32 = opts.get::<Option<u32>>("tile_w")?.unwrap_or(16);
                    let tile_h: u32 = opts.get::<Option<u32>>("tile_h")?.unwrap_or(16);
                    let cols: u32 = opts.get("cols")?;
                    let rows: u32 = opts.get("rows")?;
                    let tileset = sreg.borrow().get(&ts_h).cloned().ok_or_else(|| {
                        mlua::Error::RuntimeError(format!("unknown tileset sprite handle {ts_h}"))
                    })?;
                    let tm = crate::game::tilemap::Tilemap::new(tileset, tile_w, tile_h, cols, rows)
                        .map_err(mlua::Error::RuntimeError)?;
                    let h = tmnext.get();
                    tmnext.set(h.saturating_add(1).max(1));
                    tmreg.borrow_mut().insert(h, tm);
                    Ok(h)
                })?,
            )?;

            let gs = self.game_surface.clone();
            let tmreg = self.game_tilemaps.clone();
            game_tbl.set(
                "tiles",
                self.lua.create_function(
                    move |_, (h, map_tbl, cam_x, cam_y): (u32, Table, Option<i32>, Option<i32>)| {
                        let mut guard = gs.borrow_mut();
                        let Some(surf) = guard.as_mut() else {
                            return Err(mlua::Error::RuntimeError(
                                "pyro.game is not open — call pyro.game.open() first".into(),
                            ));
                        };
                        let tm = tmreg.borrow().get(&h).cloned().ok_or_else(|| {
                            mlua::Error::RuntimeError(format!("unknown tilemap handle {h}"))
                        })?;
                        let expected = (tm.cols as usize).saturating_mul(tm.rows as usize);
                        let n = map_tbl.raw_len().min(expected);
                        let mut map = Vec::with_capacity(n);
                        for i in 1..=n {
                            let v: u32 = map_tbl.raw_get::<Option<u32>>(i)?.unwrap_or(0);
                            map.push(v);
                        }
                        if surf.compositor_requested.wants_gpu() {
                            surf.draw_list.push_tiles(
                                &tm,
                                &map,
                                cam_x.unwrap_or(0),
                                cam_y.unwrap_or(0),
                                surf.w,
                                surf.h,
                                surf.global_alpha,
                                surf.blend,
                                surf.clip,
                            );
                        }
                        crate::game::loop_state::profile_draw(
                            crate::game::loop_state::DrawKind::Other,
                            || {
                                tm.draw_tiles_with_alpha(
                                    surf,
                                    &map,
                                    cam_x.unwrap_or(0),
                                    cam_y.unwrap_or(0),
                                    surf.global_alpha,
                                )
                            },
                        );
                        Ok(())
                    },
                )?,
            )?;

            // --- G4: frame loop / input callbacks / key_mode / start / run / stop ---
            let gof = self.game_on_frame.clone();
            game_tbl.set(
                "on_frame",
                self.lua.create_function(move |lua, cb: Option<Function>| {
                    let mut slot = gof.borrow_mut();
                    if let Some(old) = slot.take() {
                        let _ = lua.remove_registry_value(old);
                    }
                    if let Some(f) = cb {
                        *slot = Some(lua.create_registry_value(f)?);
                    }
                    Ok(())
                })?,
            )?;

            let gok = self.game_on_key.clone();
            game_tbl.set(
                "on_key",
                self.lua.create_function(move |lua, cb: Option<Function>| {
                    let mut slot = gok.borrow_mut();
                    if let Some(old) = slot.take() {
                        let _ = lua.remove_registry_value(old);
                    }
                    if let Some(f) = cb {
                        *slot = Some(lua.create_registry_value(f)?);
                    }
                    Ok(())
                })?,
            )?;

            let gom = self.game_on_mouse.clone();
            game_tbl.set(
                "on_mouse",
                self.lua.create_function(move |lua, cb: Option<Function>| {
                    let mut slot = gom.borrow_mut();
                    if let Some(old) = slot.take() {
                        let _ = lua.remove_registry_value(old);
                    }
                    if let Some(f) = cb {
                        *slot = Some(lua.create_registry_value(f)?);
                    }
                    Ok(())
                })?,
            )?;

            let gomm = self.game_on_mouse_move.clone();
            game_tbl.set(
                "on_mouse_move",
                self.lua.create_function(move |lua, cb: Option<Function>| {
                    let mut slot = gomm.borrow_mut();
                    if let Some(old) = slot.take() {
                        let _ = lua.remove_registry_value(old);
                    }
                    if let Some(f) = cb {
                        *slot = Some(lua.create_registry_value(f)?);
                    }
                    Ok(())
                })?,
            )?;

            // pyro.game.set_cursor(nil | "default"|"none"| path.png | {image=, hot_x=, hot_y=, size=})
            let gcur = self.game_cursor_spec.clone();
            let gico = self.game_cursor_icon.clone();
            let lp_c = self.lazy_plugins.clone();
            game_tbl.set(
                "set_cursor",
                self.lua.create_function(move |lua, spec: LuaValue| {
                    let (raw, hot_x, hot_y, size) = match spec {
                        LuaValue::Nil => {
                            *gcur.borrow_mut() = None;
                            *gico.borrow_mut() = None;
                            return Ok(true);
                        }
                        LuaValue::String(s) => (s.to_string_lossy().to_string(), 0u16, 0u16, None),
                        LuaValue::Table(t) => {
                            let image: String = t.get::<Option<String>>("image")?.ok_or_else(|| {
                                mlua::Error::RuntimeError(
                                    "set_cursor table needs image = \"path.png\"".into(),
                                )
                            })?;
                            (
                                image,
                                t.get::<Option<u16>>("hot_x")?.unwrap_or(0),
                                t.get::<Option<u16>>("hot_y")?.unwrap_or(0),
                                t.get::<Option<u32>>("size")?,
                            )
                        }
                        other => {
                            return Err(mlua::Error::RuntimeError(format!(
                                "set_cursor expects nil, a shape name, or {{image=...}} (got {})",
                                other.type_name()
                            )))
                        }
                    };
                    let plugin_id = current_plugin_id(lua);
                    // Named system shapes (arrow/hand/text/...).
                    let lower = raw.trim().to_ascii_lowercase();
                    if !lower.contains('.') {
                        match lower.as_str() {
                            "default" | "arrow" => {
                                *gcur.borrow_mut() = None;
                                *gico.borrow_mut() = None;
                                return Ok(true);
                            }
                            "hidden" | "none" => {
                                *gcur.borrow_mut() =
                                    Some(crate::cursor_api::CursorSpec::Hidden { owner_plugin: None });
                                *gico.borrow_mut() = None;
                                return Ok(true);
                            }
                            "pointer" | "hand" | "text" | "ibeam" | "crosshair" | "wait"
                            | "busy" | "grab" | "grabbing" | "not-allowed" | "help" | "move"
                            | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" => {
                                *gcur.borrow_mut() = None;
                                *gico.borrow_mut() = Some(lower);
                                return Ok(true);
                            }
                            _ => {}
                        }
                    }
                    let mut roots = Vec::new();
                    if let Some(dir) = lookup_plugin_dir(&lp_c, &plugin_id) {
                        roots.push(dir);
                    }
                    let owner = if plugin_id.is_empty() { None } else { Some(plugin_id) };
                    match crate::cursor_api::parse_cursor_spec(
                        &raw,
                        Some(hot_x),
                        Some(hot_y),
                        size,
                        &roots,
                        owner,
                    ) {
                        Ok(crate::cursor_api::CursorSpec::Default) => {
                            *gcur.borrow_mut() = None;
                            *gico.borrow_mut() = None;
                            Ok(true)
                        }
                        Ok(parsed) => {
                            *gcur.borrow_mut() = Some(parsed);
                            *gico.borrow_mut() = None;
                            Ok(true)
                        }
                        Err(e) => Err(mlua::Error::RuntimeError(e)),
                    }
                })?,
            )?;

            let gocl = self.game_on_close.clone();
            game_tbl.set(
                "on_close",
                self.lua.create_function(move |lua, cb: Option<Function>| {
                    let mut slot = gocl.borrow_mut();
                    if let Some(old) = slot.take() {
                        let _ = lua.remove_registry_value(old);
                    }
                    if let Some(f) = cb {
                        *slot = Some(lua.create_registry_value(f)?);
                    }
                    Ok(())
                })?,
            )?;

            let gs = self.game_surface.clone();
            game_tbl.set(
                "key_mode",
                self.lua.create_function(move |_, val: Option<bool>| {
                    let mut guard = gs.borrow_mut();
                    let Some(surf) = guard.as_mut() else {
                        return Ok(false);
                    };
                    if let Some(v) = val {
                        surf.game_key_mode = v;
                    }
                    Ok(surf.game_key_mode)
                })?,
            )?;

            let gloop = self.game_loop.clone();
            game_tbl.set(
                "stop",
                self.lua.create_function(move |_, ()| {
                    gloop.borrow_mut().stop();
                    Ok(())
                })?,
            )?;

            game_tbl.set(
                "profile",
                self.lua.create_function(|_, val: Option<bool>| {
                    if let Some(on) = val {
                        crate::game::loop_state::set_profile_enabled(on);
                    }
                    Ok(crate::game::loop_state::is_profile_enabled())
                })?,
            )?;

            let gloop = self.game_loop.clone();
            let gs = self.game_surface.clone();
            let gopen = self.game_pending_open.clone();
            let gof = self.game_on_frame.clone();
            let gok = self.game_on_key.clone();
            let gom = self.game_on_mouse.clone();
            let gocl = self.game_on_close.clone();
            let gbinfo = self.game_backend_info.clone();
            let gowner = self.game_owner_plugin.clone();
            let gfs_state = self.game_is_fullscreen.clone();
            let start_fn = self.lua.create_function(move |lua, opts: Option<Table>| {
                let owner = current_plugin_id(lua);
                *gowner.borrow_mut() = if owner.is_empty() { None } else { Some(owner) };
                let mut w = crate::game::DEFAULT_W;
                let mut h = crate::game::DEFAULT_H;
                let mut scale = 1u32;
                let mut scale_auto = false;
                let mut fullscreen = false;
                let mut title = "pyro game".to_string();
                let mut fps = crate::game::loop_state::DEFAULT_FPS;
                let mut explicit_backend: Option<String> = None;
                let mut explicit_compositor: Option<String> = None;
                let mut explicit_sprite_filter: Option<String> = None;
                let mut should_open = gs.borrow().is_none();
                if let Some(t) = opts {
                    if let Ok(v) = t.get::<u32>("w") {
                        w = v.clamp(1, 4096);
                        should_open = true;
                    }
                    if let Ok(v) = t.get::<u32>("h") {
                        h = v.clamp(1, 4096);
                        should_open = true;
                    }
                    if let Some((s, auto)) = parse_game_scale_opt(&t)? {
                        scale = s;
                        scale_auto = auto;
                    }
                    if let Ok(Some(v)) = t.get::<Option<bool>>("fullscreen") {
                        fullscreen = v;
                    }
                    if let Ok(v) = t.get::<String>("title") {
                        title = v;
                    }
                    if let Ok(v) = t.get::<u32>("fps") {
                        fps = v.clamp(1, 120);
                    }
                    if let Ok(Some(v)) = t.get::<Option<String>>("backend") {
                        explicit_backend = Some(v);
                        should_open = true;
                    }
                    if let Ok(Some(v)) = t.get::<Option<String>>("compositor") {
                        explicit_compositor = Some(v);
                        should_open = true;
                    }
                    if let Ok(Some(v)) = t.get::<Option<String>>("sprite_filter") {
                        explicit_sprite_filter = Some(v);
                    }
                    if let Ok(f) = t.get::<Function>("on_frame") {
                        let mut slot = gof.borrow_mut();
                        if let Some(old) = slot.take() {
                            let _ = lua.remove_registry_value(old);
                        }
                        *slot = Some(lua.create_registry_value(f)?);
                    }
                    if let Ok(f) = t.get::<Function>("on_key") {
                        let mut slot = gok.borrow_mut();
                        if let Some(old) = slot.take() {
                            let _ = lua.remove_registry_value(old);
                        }
                        *slot = Some(lua.create_registry_value(f)?);
                    }
                    if let Ok(f) = t.get::<Function>("on_mouse") {
                        let mut slot = gom.borrow_mut();
                        if let Some(old) = slot.take() {
                            let _ = lua.remove_registry_value(old);
                        }
                        *slot = Some(lua.create_registry_value(f)?);
                    }
                    if let Ok(f) = t.get::<Function>("on_close") {
                        let mut slot = gocl.borrow_mut();
                        if let Some(old) = slot.take() {
                            let _ = lua.remove_registry_value(old);
                        }
                        *slot = Some(lua.create_registry_value(f)?);
                    }
                }
                let backend = crate::game::resolve_backend_mode(explicit_backend.as_deref())
                    .map_err(mlua::Error::RuntimeError)?;
                let compositor =
                    crate::game::resolve_compositor_mode(explicit_compositor.as_deref())
                        .map_err(mlua::Error::RuntimeError)?;
                let sprite_filter =
                    crate::game::resolve_sprite_filter_mode(explicit_sprite_filter.as_deref())
                        .map_err(mlua::Error::RuntimeError)?;
                if should_open {
                    *gbinfo.borrow_mut() = crate::game::GameBackendInfo {
                        requested: backend,
                        active: crate::game::GameBackendMode::Cpu,
                        gpu_compiled: cfg!(feature = "gpu"),
                        fallback_reason: if backend == crate::game::GameBackendMode::Gpu
                            && !cfg!(feature = "gpu")
                        {
                            Some("binary built without gpu feature".to_string())
                        } else {
                            None
                        },
                        adapter_name: None,
                        adapter_backend: None,
                    };
                    let mut surf = crate::game::GameSurface::new(w, h);
                    surf.title = title.clone();
                    surf.scale = scale;
                    surf.fps = fps;
                    surf.compositor_requested = compositor;
                    surf.compositor_active = crate::game::CompositorMode::Cpu;
                    surf.sprite_filter = sprite_filter;
                    *gs.borrow_mut() = Some(surf);
                    gfs_state.set(fullscreen);
                    *gopen.borrow_mut() = Some(crate::game::GameOpenRequest {
                        w,
                        h,
                        scale,
                        scale_auto,
                        fullscreen,
                        title,
                        fps,
                        backend,
                        compositor,
                    });
                }
                let mut lp = gloop.borrow_mut();
                lp.set_fps(fps);
                lp.start();
                Ok((w, h))
            })?;
            game_tbl.set("start", start_fn.clone())?;

            let gbinfo = self.game_backend_info.clone();
            game_tbl.set(
                "backend",
                self.lua.create_function(move |_, ()| Ok(gbinfo.borrow().active.as_str()))?,
            )?;
            let gbinfo = self.game_backend_info.clone();
            game_tbl.set(
                "backend_info",
                self.lua.create_function(move |lua, ()| {
                    let info = gbinfo.borrow();
                    let t = lua.create_table()?;
                    t.set("requested", info.requested.as_str())?;
                    t.set("active", info.active.as_str())?;
                    t.set("gpu_compiled", info.gpu_compiled)?;
                    match &info.fallback_reason {
                        Some(r) => t.set("fallback_reason", r.as_str())?,
                        None => t.set("fallback_reason", LuaValue::Nil)?,
                    }
                    match &info.adapter_name {
                        Some(a) => t.set("adapter_name", a.as_str())?,
                        None => t.set("adapter_name", LuaValue::Nil)?,
                    }
                    match &info.adapter_backend {
                        Some(b) => t.set("adapter_backend", b.as_str())?,
                        None => t.set("adapter_backend", LuaValue::Nil)?,
                    }
                    Ok(t)
                })?,
            )?;
            // Non-blocking inside pyro's event loop so editor UI never blocks.
            game_tbl.set("run", start_fn)?;

            // --- G5: bitmap font text / text_width (8x8 ASCII + 16x16 Hangul) + custom TTF/OTF ---
            let parse_text_opts = |v: &Option<LuaValue>| -> (u32, Option<u32>) {
                match v {
                    Some(LuaValue::Table(t)) => (
                        t.get::<u32>("scale").unwrap_or(1).clamp(1, 8),
                        t.get::<Option<u32>>("font").ok().flatten(),
                    ),
                    Some(LuaValue::Integer(n)) => ((*n).max(1) as u32, None),
                    Some(LuaValue::Number(n)) => ((*n).max(1.0) as u32, None),
                    _ => (1, None),
                }
            };

            let freg = self.game_fonts.clone();
            let fnext = self.game_next_font.clone();
            let proot = self.plugins_root.clone();
            game_tbl.set(
                "load_font",
                self.lua.create_function(
                    move |lua, (path, size, opts): (String, Option<f64>, Option<Table>)| {
                        let size_px = size.unwrap_or(12.0) as f32;
                        let mut threshold = true;
                        if let Some(t) = opts {
                            if let Ok(Some(aa)) = t.get::<Option<bool>>("aa") {
                                threshold = !aa;
                            }
                            if let Ok(Some(th)) = t.get::<Option<bool>>("threshold") {
                                threshold = th;
                            }
                        }
                        let mut roots = Vec::new();
                        if let Some(p) = proot.borrow().clone() {
                            roots.push(p);
                        }
                        if let Ok(cwd) = std::env::current_dir() {
                            roots.push(cwd);
                        }
                        let eff_path = resolve_game_path_via_pak_stack(lua, &path, &mut roots);
                        match crate::game::ttf_font::GameFont::load_sandboxed(
                            &eff_path,
                            &roots,
                            size_px,
                            threshold,
                        ) {
                            Ok(font) => {
                                let h = fnext.get();
                                fnext.set(h.saturating_add(1).max(1));
                                let line_h = font.line_h;
                                freg.borrow_mut().insert(h, font);
                                Ok((
                                    LuaValue::Integer(h as i64),
                                    LuaValue::Integer(line_h as i64),
                                ))
                            }
                            Err(e) => Ok((
                                LuaValue::Nil,
                                LuaValue::String(lua.create_string(&e)?),
                            )),
                        }
                    },
                )?,
            )?;

            let freg = self.game_fonts.clone();
            let factive = self.game_active_font.clone();
            game_tbl.set(
                "free_font",
                self.lua.create_function(move |_, h: u32| {
                    freg.borrow_mut().remove(&h);
                    if factive.get() == Some(h) {
                        factive.set(None);
                    }
                    Ok(())
                })?,
            )?;

            let freg = self.game_fonts.clone();
            let factive = self.game_active_font.clone();
            game_tbl.set(
                "set_font",
                self.lua.create_function(move |_, handle: Option<u32>| {
                    match handle {
                        None => {
                            factive.set(None);
                            Ok(true)
                        }
                        Some(h) => {
                            if freg.borrow().contains_key(&h) {
                                factive.set(Some(h));
                                Ok(true)
                            } else {
                                Err(mlua::Error::RuntimeError(format!(
                                    "unknown game font handle: {h}"
                                )))
                            }
                        }
                    }
                })?,
            )?;

            let gs = self.game_surface.clone();
            let freg = self.game_fonts.clone();
            let factive = self.game_active_font.clone();
            game_tbl.set(
                "text",
                self.lua.create_function(
                    move |_, (x, y, text, color, opts): (i32, i32, String, LuaValue, Option<LuaValue>)| {
                        let col = game_color_arg(color)?;
                        let (scale, opt_font) = parse_text_opts(&opts);
                        let scale = scale.clamp(1, 8);
                        let mut guard = gs.borrow_mut();
                        let Some(surf) = guard.as_mut() else {
                            return Err(mlua::Error::RuntimeError(
                                "pyro.game is not open — call pyro.game.open() first".into(),
                            ));
                        };
                        let fh = opt_font.or_else(|| factive.get());
                        let want_gpu = surf.compositor_requested.wants_gpu();
                        let adv = crate::game::loop_state::profile_draw(
                            crate::game::loop_state::DrawKind::Text,
                            || {
                                if let Some(h) = fh {
                                    let mut fonts = freg.borrow_mut();
                                    if let Some(font) = fonts.get_mut(&h) {
                                        if want_gpu {
                                            font.record_text_gpu(surf, &text, x, y, col, scale);
                                        }
                                        font.draw_text(surf, &text, x, y, col, scale)
                                    } else {
                                        if want_gpu {
                                            crate::game::record_text_mixed_gpu(
                                                surf,
                                                &text,
                                                x,
                                                y,
                                                col,
                                                crate::game::font::TextOpts { scale },
                                            );
                                        }
                                        crate::game::draw_text_mixed(
                                            surf,
                                            &text,
                                            x,
                                            y,
                                            col,
                                            crate::game::font::TextOpts { scale },
                                        )
                                    }
                                } else {
                                    if want_gpu {
                                        crate::game::record_text_mixed_gpu(
                                            surf,
                                            &text,
                                            x,
                                            y,
                                            col,
                                            crate::game::font::TextOpts { scale },
                                        );
                                    }
                                    crate::game::draw_text_mixed(
                                        surf,
                                        &text,
                                        x,
                                        y,
                                        col,
                                        crate::game::font::TextOpts { scale },
                                    )
                                }
                            },
                        );
                        Ok(adv)
                    },
                )?,
            )?;

            let freg = self.game_fonts.clone();
            let factive = self.game_active_font.clone();
            game_tbl.set(
                "text_width",
                self.lua.create_function(move |_, (text, opts): (String, Option<LuaValue>)| {
                    let (scale, opt_font) = parse_text_opts(&opts);
                    let scale = scale.clamp(1, 8);
                    let fh = opt_font.or_else(|| factive.get());
                    if let Some(h) = fh {
                        let mut fonts = freg.borrow_mut();
                        if let Some(font) = fonts.get_mut(&h) {
                            return Ok(font.text_width(&text, scale));
                        }
                    }
                    Ok(crate::game::text_width_mixed(
                        &text,
                        crate::game::font::TextOpts { scale },
                    ))
                })?,
            )?;

            pyro_tbl.set("game", game_tbl)?;
        }

        // --- pyro.debug_output.* (live in-app stdout/stderr/diag output tab) ---
        {
            let dbg_tbl = self.lua.create_table()?;
            let flag = self.debug_output_pending_open.clone();
            let title_slot = self.debug_output_pending_title.clone();
            dbg_tbl.set(
                "open",
                self.lua.create_function(move |_, opts: Option<Table>| {
                    let custom_title = opts
                        .and_then(|t| t.get::<Option<String>>("title").ok().flatten())
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                    *title_slot.borrow_mut() = custom_title;
                    flag.set(true);
                    Ok(true)
                })?,
            )?;
            dbg_tbl.set(
                "log",
                self.lua.create_function(|_, (level, msg): (String, String)| {
                    match level.trim().to_ascii_lowercase().as_str() {
                        "error" | "err" | "stderr" => {
                            crate::console::log_stream_no_echo(crate::console::LogStream::Stderr, &msg);
                        }
                        "warn" | "warning" => {
                            crate::console::log_stream_no_echo(
                                crate::console::LogStream::Stderr,
                                format!("[WARN] {msg}"),
                            );
                        }
                        "print" | "stdout" => {
                            crate::console::log_stream_no_echo(crate::console::LogStream::Stdout, &msg);
                        }
                        _ => {
                            crate::console::log_stream_no_echo(crate::console::LogStream::Info, &msg);
                        }
                    }
                    Ok(true)
                })?,
            )?;
            pyro_tbl.set("debug_output", dbg_tbl)?;
        }

        // --- pyro.console.* (built-in interactive Lua/command REPL tab) ---
        {
            let con_tbl = self.lua.create_table()?;
            let flag = self.console_repl_pending_open.clone();
            con_tbl.set(
                "open",
                self.lua.create_function(move |_, ()| {
                    flag.set(true);
                    Ok(true)
                })?,
            )?;
            pyro_tbl.set("console", con_tbl)?;
        }

        // --- pyro.term_profiles.* (term-01: local terminal profiles) ---
        // Detection is the pure crate::term_profiles core; `open` below is
        // defined in Lua because it only composes existing primitives -
        // a Workarea TUI terminal tab + the PTY connect path with a program
        // override - exactly like the SSH plugin runs remote shells.
        let tp_tbl: Table = pyro_tbl.get("term_profiles")?;
        const TERM_PROFILES_LUA: &str = r#"
            -- term-01: launch a detected local shell in a NEW terminal tab.
            -- open() reuses the SSH plugin's primitives: a Workarea TUI
            -- terminal tab fed by the PTY connect path with a program
            -- override (no host involved). Bytes flow both ways; closing the
            -- tab closes the shell, and an exiting shell says so in the tab.
            -- term-02b2: the tab opts into split panes (on_pane_open) and
            -- keys every PTY conn by the SESSION id its events carry: the
            -- tab's own shell under the tab id, one shell per split pane
            -- under the announced pane id (program override connect).
            function pyro.term_profiles.open(profile_id)
              local prof
              if profile_id == nil or profile_id == "" then
                prof = pyro.term_profiles.default_profile()
              else
                for _, p in ipairs(pyro.term_profiles.detect()) do
                  if p.id == profile_id then prof = p break end
                end
              end
              if not prof then
                return nil, "no such terminal profile: " .. tostring(profile_id)
              end
              local sess = { closed = false } -- tab teardown latch
              local conns = {}                -- session id -> PTY conn id
              local function shell_for(id, cols, rows)
                local cid, err = pyro.ssh.connect({
                  program = prof.program,
                  extra_args = prof.args,
                  cols = cols,
                  rows = rows,
                  on_data = function(_, data)
                    if not sess.closed then pyro.term.write(id, data) end
                  end,
                  on_close = function()
                    conns[id] = nil
                    if not sess.closed then
                      pyro.term.write(id, "\27[90m[pyro] shell exited.\27[0m\r\n")
                    end
                  end,
                })
                if cid then conns[id] = cid end
                return cid, err
              end
              -- Declare tid BEFORE the callbacks: on_close compares against
              -- it, and a closure inside `local tid = pyro.tui.open({...})`
              -- would capture the GLOBAL instead of this local.
              local tid
              tid = pyro.tui.open({
                kind = "workarea",
                title = "shell:" .. prof.id,
                context = "workarea.term_profiles",
                cols = 100,
                rows = 30,
                on_input = function(id, bytes)
                  local cid = conns[id]
                  if cid then pyro.ssh.send(cid, bytes) end
                end,
                on_resize = function(id, cols, rows)
                  local cid = conns[id]
                  if cid then pyro.ssh.resize(cid, cols, rows) end
                end,
                on_pane_open = function(pane_id, cols, rows)
                  local cid, err = shell_for(pane_id, cols, rows)
                  if not cid then
                    pyro.term.write(pane_id, "\27[31m[pyro] Could not start " .. prof.name .. ": " .. tostring(err) .. "\27[0m\r\n")
                  end
                end,
                on_close = function(id)
                  local cid = conns[id]
                  if cid then conns[id] = nil pyro.ssh.close(cid) end
                  if id == tid then
                    -- The tab dies: reap every pane shell still running.
                    sess.closed = true
                    for _, c in pairs(conns) do pyro.ssh.close(c) end
                    conns = {}
                  end
                end,
              })
              local cid, err = shell_for(tid, 100, 30)
              if not cid then
                pyro.term.write(tid, "\27[31m[pyro] Could not start " .. prof.name .. ": " .. tostring(err) .. "\27[0m\r\n")
                return nil, err
              end
              return tid, cid
            end
        "#;
        tp_tbl.set(
            "detect",
            self.lua.create_function(|lua, ()| {
                let profiles = crate::term_profiles::detect_real();
                crate::term_profiles::to_lua(lua, &profiles)
            })?,
        )?;
        tp_tbl.set(
            "default_profile",
            self.lua.create_function(|lua, ()| -> mlua::Result<mlua::Value> {
                let profiles = crate::term_profiles::detect_real();
                match crate::term_profiles::pick_default_real(&profiles) {
                    Some(p) => Ok(mlua::Value::Table(crate::term_profiles::profile_to_lua(
                        lua, p,
                    )?)),
                    None => Ok(mlua::Value::Nil),
                }
            })?,
        )?;
        self.lua.load(TERM_PROFILES_LUA).exec()?;

        // --- pyro.fs.* ---
        let fs_tbl: Table = pyro_tbl.get("fs")?;
        fs_tbl.set(
            "cwd",
            self.lua.create_function(|_, ()| {
                let p = std::env::current_dir()
                    .unwrap_or_else(|_| PathBuf::from("."))
                    .to_string_lossy()
                    .into_owned();
                Ok(p)
            })?,
        )?;
        fs_tbl.set(
            "parent",
            self.lua.create_function(|_, path: String| {
                let p = PathBuf::from(&path);
                let canon = std::fs::canonicalize(&p).unwrap_or(p);
                let out = canon
                    .parent()
                    .map(|pp| clean_display_path(pp));
                Ok(out)
            })?,
        )?;
        fs_tbl.set(
            "join",
            self.lua.create_function(|_, (a, b): (String, String)| {
                let joined = PathBuf::from(a).join(b);
                Ok(clean_display_path(&joined))
            })?,
        )?;
        // sftp-05b: recursive downloads recreate local dirs before each copy.
        fs_tbl.set(
            "mkdir",
            self.lua.create_function(|_, path: String| {
                match std::fs::create_dir_all(&path) {
                    Ok(()) => Ok((true, Option::<String>::None)),
                    Err(e) => Ok((false, Some(e.to_string()))),
                }
            })?,
        )?;
        fs_tbl.set(
            "drives",
            self.lua.create_function(|lua, ()| {
                let tbl = lua.create_table()?;
                #[cfg(target_os = "windows")]
                {
                    let mut idx = 1;
                    for b in b'A'..=b'Z' {
                        let root = format!("{}:\\", b as char);
                        if Path::new(&root).exists() {
                            tbl.set(idx, root)?;
                            idx += 1;
                        }
                    }
                }
                #[cfg(not(target_os = "windows"))]
                {
                    tbl.set(1, "/")?;
                }
                Ok(tbl)
            })?,
        )?;
        fs_tbl.set(
            "list_dir",
            self.lua.create_function(|lua, path: String| {
                let tbl = lua.create_table()?;
                let p = PathBuf::from(&path);
                let resolved = std::fs::canonicalize(&p).unwrap_or(p);
                let Ok(rd) = std::fs::read_dir(&resolved) else {
                    tbl.set("ok", false)?;
                    return Ok(tbl);
                };
                let mut dirs: Vec<(String, u64, i64, String)> = Vec::new();
                let mut files: Vec<(String, u64, i64, String)> = Vec::new();
                for entry in rd.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let meta = entry.metadata().ok();
                    let ft_dir = entry.file_type().map(|ft| ft.is_dir());
                    let is_dir = match ft_dir {
                        Ok(true) => true,
                        Ok(false) => false,
                        Err(_) => entry.metadata().map(|m| m.is_dir()).unwrap_or(false),
                    };
                    let mtime = meta
                        .as_ref()
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(0);
                    let perms = meta
                        .as_ref()
                        .map(|m| {
                            #[cfg(unix)]
                            {
                                use std::os::unix::fs::PermissionsExt;
                                format!("{:03o}", m.permissions().mode() & 0o777)
                            }
                            #[cfg(not(unix))]
                            {
                                String::new()
                            }
                        })
                        .unwrap_or_default();
                    if is_dir {
                        dirs.push((name, 0, mtime, perms));
                    } else {
                        let size = meta.map(|m| m.len()).unwrap_or(0);
                        files.push((name, size, mtime, perms));
                    }
                }
                let cmp_ci = |a: &(String, u64, i64, String), b: &(String, u64, i64, String)| {
                    if a.0.is_ascii() && b.0.is_ascii() {
                        a.0.bytes()
                            .map(|c| c.to_ascii_lowercase())
                            .cmp(b.0.bytes().map(|c| c.to_ascii_lowercase()))
                    } else {
                        a.0.to_lowercase().cmp(&b.0.to_lowercase())
                    }
                };
                dirs.sort_by(cmp_ci);
                files.sort_by(cmp_ci);

                let entries = lua.create_table()?;
                let mut idx = 1;
                for (name, _, mtime, perms) in dirs {
                    let row = lua.create_table()?;
                    row.set("name", name)?;
                    row.set("is_dir", true)?;
                    row.set("size", 0)?;
                    row.set("mtime", mtime)?;
                    row.set("perms", perms)?;
                    entries.set(idx, row)?;
                    idx += 1;
                }
                for (name, size, mtime, perms) in files {
                    let row = lua.create_table()?;
                    row.set("name", name)?;
                    row.set("is_dir", false)?;
                    row.set("size", size)?;
                    row.set("mtime", mtime)?;
                    row.set("perms", perms)?;
                    entries.set(idx, row)?;
                    idx += 1;
                }
                tbl.set("ok", true)?;
                tbl.set("path", clean_display_path(&resolved))?;
                tbl.set("entries", entries)?;
                Ok(tbl)
            })?,
        )?;
        fs_tbl.set(
            "size",
            self.lua.create_function(move |_, path: String| {
                // sftp-08: size of an existing local file (for resume decisions); nil otherwise.
                match std::fs::metadata(&path) {
                    Ok(m) if m.is_file() => Ok(Some(m.len())),
                    _ => Ok(None),
                }
            })?,
        )?;
        fs_tbl.set(
            "mtime",
            self.lua.create_function(move |_, path: String| {
                // sftp-12: mtime of an existing local file in epoch seconds (remote-edit
                // save detection); nil for missing files, dirs and unpublishable mtimes.
                match std::fs::metadata(&path) {
                    Ok(m) if m.is_file() => Ok(m
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_secs() as i64)),
                    _ => Ok(None),
                }
            })?,
        )?;
        fs_tbl.set(
            "config_dir",
            self.lua.create_function(|_, ()| {
                let p = settings_file_path()
                    .parent()
                    .map(clean_display_path)
                    .unwrap_or_else(|| ".".to_string());
                Ok(p)
            })?,
        )?;
        fs_tbl.set(
            "read_text",
            self.lua.create_function(|_, path: String| {
                Ok(std::fs::read_to_string(&path).ok())
            })?,
        )?;
        fs_tbl.set(
            "write_text",
            self.lua.create_function(|_, (path, content): (String, String)| {
                let p = PathBuf::from(&path);
                if let Some(parent) = p.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                match std::fs::write(&p, content) {
                    Ok(()) => Ok((true, Option::<String>::None)),
                    Err(e) => Ok((false, Some(e.to_string()))),
                }
            })?,
        )?;
        // ssh-07: session logs append on every terminal flush; a rewrite-the-
        // whole-file path would be O(n^2) over a session. Parents created on
        // demand, same as write_text. Returns (ok, err).
        fs_tbl.set(
            "append_text",
            self.lua.create_function(|_, (path, content): (String, String)| {
                use std::io::Write;
                let p = PathBuf::from(&path);
                if let Some(parent) = p.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                match std::fs::OpenOptions::new().create(true).append(true).open(&p) {
                    Ok(mut f) => match f.write_all(content.as_bytes()) {
                        Ok(()) => Ok((true, Option::<String>::None)),
                        Err(e) => Ok((false, Some(e.to_string()))),
                    },
                    Err(e) => Ok((false, Some(e.to_string()))),
                }
            })?,
        )?;
        fs_tbl.set(
            "rename",
            self.lua.create_function(|_, (from, to): (String, String)| match std::fs::rename(&from, &to) {
                Ok(()) => Ok((true, Option::<String>::None)),
                Err(e) => Ok((false, Some(e.to_string()))),
            })?,
        )?;
        fs_tbl.set(
            "remove",
            self.lua.create_function(|_, (path, is_dir): (String, Option<bool>)| {
                let res = if is_dir.unwrap_or(false) {
                    std::fs::remove_dir(&path)
                } else {
                    std::fs::remove_file(&path)
                };
                match res {
                    Ok(()) => Ok((true, Option::<String>::None)),
                    Err(e) => Ok((false, Some(e.to_string()))),
                }
            })?,
        )?;
        fs_tbl.set(
            "chmod",
            self.lua.create_function(|_, (path, mode): (String, u32)| {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    match std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)) {
                        Ok(()) => Ok((true, Option::<String>::None)),
                        Err(e) => Ok((false, Some(e.to_string()))),
                    }
                }
                #[cfg(not(unix))]
                {
                    let _ = (path, mode);
                    Ok((false, Some("chmod unsupported on this platform".to_string())))
                }
            })?,
        )?;

        // --- pyro.clipboard.* ---
        // No manifest permission required: local clipboard access matches
        // existing editor copy/paste actions (user-initiated plugin commands).
        let clip_tbl = self.lua.create_table()?;
        let clip_set = self.clipboard.clone();
        clip_tbl.set(
            "set_text",
            self.lua.create_function(move |_, text: String| {
                let cb = clip_set.borrow().clone();
                match cb.set_text(&text) {
                    Ok(()) => Ok((true, Option::<String>::None)),
                    Err(e) => Ok((false, Some(e))),
                }
            })?,
        )?;
        let clip_get = self.clipboard.clone();
        clip_tbl.set(
            "get_text",
            self.lua.create_function(move |_, ()| {
                let cb = clip_get.borrow().clone();
                match cb.get_text() {
                    Ok(text) => Ok((Some(text), Option::<String>::None)),
                    Err(e) => Ok((Option::<String>::None, Some(e))),
                }
            })?,
        )?;
        pyro_tbl.set("clipboard", clip_tbl)?;

        // --- pyro.sound.* (Lazy cpal + WAV/Opus Audio Engine) ---
        let sound_tbl = self.lua.create_table()?;
        sound_tbl.set(
            "available",
            self.lua.create_function(|_, ()| Ok(crate::audio::available()))?,
        )?;
        let lp_sound_load = self.lazy_plugins.clone();
        sound_tbl.set(
            "load",
            self.lua.create_function(
                move |lua, (id, rel_path, opts): (String, String, Option<Table>)| {
                    let stream_override = match opts {
                        Some(t) => match t.get::<LuaValue>("stream") {
                            Ok(LuaValue::Nil) => None,
                            Ok(LuaValue::Boolean(b)) => Some(b),
                            Ok(other) => {
                                return Ok((
                                    false,
                                    Some(format!(
                                        "sound load opts.stream must be a boolean (got {})",
                                        other.type_name()
                                    )),
                                ));
                            }
                            Err(e) => return Ok((false, Some(format!("sound load opts error: {e}")))),
                        },
                        None => None,
                    };
                    let plugin_id = current_plugin_id(lua);
                    let plugin_dir = lookup_plugin_dir(&lp_sound_load, &plugin_id);
                    match crate::audio::load_with_opts(
                        &plugin_id,
                        plugin_dir.as_deref(),
                        &id,
                        &rel_path,
                        stream_override,
                    ) {
                        Ok(()) => Ok((true, Option::<String>::None)),
                        Err(e) => Ok((false, Some(e))),
                    }
                },
            )?,
        )?;
        sound_tbl.set(
            "unload",
            self.lua.create_function(|lua, id: String| {
                let plugin_id = current_plugin_id(lua);
                Ok(crate::audio::unload(&plugin_id, &id))
            })?,
        )?;
        let lp_sound_play = self.lazy_plugins.clone();
        let cb_sound_play = self.sound_callbacks.clone();
        sound_tbl.set(
            "play",
            self.lua.create_function(move |lua, (id, opts): (String, Option<Table>)| {
                let (parsed, on_end) = match parse_sound_opts(opts, crate::audio::Channel::Sfx, false) {
                    Ok(o) => o,
                    Err(e) => return Ok((false, Some(e))),
                };
                let plugin_id = current_plugin_id(lua);
                let plugin_dir = lookup_plugin_dir(&lp_sound_play, &plugin_id);
                match crate::audio::play_with_seq(&plugin_id, plugin_dir.as_deref(), &id, parsed) {
                    Ok(Some(seq)) => {
                        if let Some(f) = on_end {
                            if let Ok(key) = lua.create_registry_value(f) {
                                cb_sound_play.borrow_mut().insert(seq, (plugin_id, key));
                            }
                        }
                        Ok((true, Option::<String>::None))
                    }
                    Ok(None) => Ok((false, Option::<String>::None)),
                    Err(e) => Ok((false, Some(e))),
                }
            })?,
        )?;
        let lp_sound_music = self.lazy_plugins.clone();
        let cb_sound_music = self.sound_callbacks.clone();
        sound_tbl.set(
            "music",
            self.lua.create_function(move |lua, (id, opts): (String, Option<Table>)| {
                let (parsed, on_end) = match parse_sound_opts(opts, crate::audio::Channel::Music, true) {
                    Ok(o) => o,
                    Err(e) => return Ok((false, Some(e))),
                };
                let plugin_id = current_plugin_id(lua);
                let plugin_dir = lookup_plugin_dir(&lp_sound_music, &plugin_id);
                match crate::audio::music_with_seq(&plugin_id, plugin_dir.as_deref(), &id, parsed) {
                    Ok(Some(seq)) => {
                        if let Some(f) = on_end {
                            if let Ok(key) = lua.create_registry_value(f) {
                                cb_sound_music.borrow_mut().insert(seq, (plugin_id, key));
                            }
                        }
                        Ok((true, Option::<String>::None))
                    }
                    Ok(None) => Ok((false, Option::<String>::None)),
                    Err(e) => Ok((false, Some(e))),
                }
            })?,
        )?;
        let lp_sound_ambient = self.lazy_plugins.clone();
        let cb_sound_ambient = self.sound_callbacks.clone();
        sound_tbl.set(
            "ambient",
            self.lua.create_function(move |lua, (id, opts): (String, Option<Table>)| {
                let (parsed, on_end) = match parse_sound_opts(opts, crate::audio::Channel::Ambient, true) {
                    Ok(o) => o,
                    Err(e) => return Ok((false, Some(e))),
                };
                let plugin_id = current_plugin_id(lua);
                let plugin_dir = lookup_plugin_dir(&lp_sound_ambient, &plugin_id);
                match crate::audio::ambient_with_seq(&plugin_id, plugin_dir.as_deref(), &id, parsed) {
                    Ok(Some(seq)) => {
                        if let Some(f) = on_end {
                            if let Ok(key) = lua.create_registry_value(f) {
                                cb_sound_ambient.borrow_mut().insert(seq, (plugin_id, key));
                            }
                        }
                        Ok((true, Option::<String>::None))
                    }
                    Ok(None) => Ok((false, Option::<String>::None)),
                    Err(e) => Ok((false, Some(e))),
                }
            })?,
        )?;
        let lp_sound_voice = self.lazy_plugins.clone();
        let cb_sound_voice = self.sound_callbacks.clone();
        sound_tbl.set(
            "voice",
            self.lua.create_function(move |lua, (id, opts): (String, Option<Table>)| {
                let (parsed, on_end) = match parse_sound_opts(opts, crate::audio::Channel::Voice, false) {
                    Ok(o) => o,
                    Err(e) => return Ok((false, Some(e))),
                };
                let plugin_id = current_plugin_id(lua);
                let plugin_dir = lookup_plugin_dir(&lp_sound_voice, &plugin_id);
                match crate::audio::voice_with_seq(&plugin_id, plugin_dir.as_deref(), &id, parsed) {
                    Ok(Some(seq)) => {
                        if let Some(f) = on_end {
                            if let Ok(key) = lua.create_registry_value(f) {
                                cb_sound_voice.borrow_mut().insert(seq, (plugin_id, key));
                            }
                        }
                        Ok((true, Option::<String>::None))
                    }
                    Ok(None) => Ok((false, Option::<String>::None)),
                    Err(e) => Ok((false, Some(e))),
                }
            })?,
        )?;
        sound_tbl.set(
            "stop",
            self.lua.create_function(|lua, which: String| {
                let plugin_id = current_plugin_id(lua);
                crate::audio::stop(&plugin_id, &which);
                Ok(())
            })?,
        )?;
        sound_tbl.set(
            "volume",
            self.lua.create_function(|_, (which, vol): (String, f64)| {
                if !vol.is_finite() {
                    return Ok((false, Some("volume must be a finite number".to_string())));
                }
                match crate::audio::set_volume(&which, vol as f32) {
                    Ok(()) => Ok((true, Option::<String>::None)),
                    Err(e) => Ok((false, Some(e))),
                }
            })?,
        )?;
        let lp_sound_dur = self.lazy_plugins.clone();
        sound_tbl.set(
            "duration",
            self.lua.create_function(move |lua, id_or_ch: String| {
                let plugin_id = current_plugin_id(lua);
                let plugin_dir = lookup_plugin_dir(&lp_sound_dur, &plugin_id);
                Ok(crate::audio::duration(&plugin_id, plugin_dir.as_deref(), &id_or_ch))
            })?,
        )?;
        sound_tbl.set(
            "position",
            self.lua.create_function(|lua, ch_or_id: String| {
                let plugin_id = current_plugin_id(lua);
                Ok(crate::audio::position(&plugin_id, &ch_or_id))
            })?,
        )?;
        sound_tbl.set(
            "is_playing",
            self.lua.create_function(|lua, ch_or_id: String| {
                let plugin_id = current_plugin_id(lua);
                Ok(crate::audio::is_playing(&plugin_id, &ch_or_id))
            })?,
        )?;
        sound_tbl.set(
            "duck",
            self.lua.create_function(|_, opts: Option<Table>| {
                let mut cfg = crate::audio::get_duck();
                if let Some(t) = opts {
                    if let Ok(LuaValue::Boolean(b)) = t.get::<LuaValue>("enabled") {
                        cfg.enabled = b;
                    }
                    match t.get::<LuaValue>("gain") {
                        Ok(LuaValue::Nil) => {}
                        Ok(LuaValue::Number(n)) if n.is_finite() => cfg.gain = n as f32,
                        Ok(LuaValue::Integer(i)) => cfg.gain = i as f32,
                        Ok(other) => {
                            return Ok((
                                false,
                                Some(format!("duck.gain must be a finite number (got {})", other.type_name())),
                            ));
                        }
                        Err(e) => return Ok((false, Some(format!("duck.gain error: {e}")))),
                    }
                    match t.get::<LuaValue>("attack") {
                        Ok(LuaValue::Nil) => {}
                        Ok(LuaValue::Number(n)) if n.is_finite() && n >= 0.0 => cfg.attack_sec = n as f32,
                        Ok(LuaValue::Integer(i)) if i >= 0 => cfg.attack_sec = i as f32,
                        Ok(other) => {
                            return Ok((
                                false,
                                Some(format!("duck.attack must be non-negative (got {})", other.type_name())),
                            ));
                        }
                        Err(e) => return Ok((false, Some(format!("duck.attack error: {e}")))),
                    }
                    match t.get::<LuaValue>("release") {
                        Ok(LuaValue::Nil) => {}
                        Ok(LuaValue::Number(n)) if n.is_finite() && n >= 0.0 => cfg.release_sec = n as f32,
                        Ok(LuaValue::Integer(i)) if i >= 0 => cfg.release_sec = i as f32,
                        Ok(other) => {
                            return Ok((
                                false,
                                Some(format!("duck.release must be non-negative (got {})", other.type_name())),
                            ));
                        }
                        Err(e) => return Ok((false, Some(format!("duck.release error: {e}")))),
                    }
                    if let Ok(LuaValue::Table(chs)) = t.get::<LuaValue>("channels") {
                        let mut parsed = Vec::new();
                        for v in chs.sequence_values::<String>() {
                            if let Ok(name) = v {
                                if let Some(ch) = crate::audio::Channel::parse(&name) {
                                    parsed.push(ch);
                                } else {
                                    return Ok((false, Some(format!("unknown duck channel: {name}"))));
                                }
                            }
                        }
                        if !parsed.is_empty() {
                            cfg.channels = parsed;
                        }
                    }
                }
                match crate::audio::set_duck(cfg) {
                    Ok(()) => Ok((true, Option::<String>::None)),
                    Err(e) => Ok((false, Some(e))),
                }
            })?,
        )?;
        sound_tbl.set(
            "cache_stats",
            self.lua.create_function(|lua, ()| {
                let s = crate::audio::cache_stats();
                let t = lua.create_table()?;
                t.set("used_bytes", s.used_bytes)?;
                t.set("limit_bytes", s.limit_bytes)?;
                t.set("entries", s.entries)?;
                Ok(t)
            })?,
        )?;
        sound_tbl.set(
            "seek",
            self.lua.create_function(|lua, (which, sec): (String, f64)| {
                let plugin_id = current_plugin_id(lua);
                match crate::audio::seek(&plugin_id, &which, sec) {
                    Ok(()) => Ok((true, Option::<String>::None)),
                    Err(e) => Ok((false, Some(e))),
                }
            })?,
        )?;
        pyro_tbl.set("sound", sound_tbl)?;

        // --- pyro.plugin.* (PakStack-aware read_text / exists / list for current plugin) ---
        fn validate_plugin_rel_path(raw: &str, allow_empty: bool) -> Result<String, String> {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                if allow_empty {
                    return Ok(String::new());
                }
                return Err("plugin path cannot be empty".to_string());
            }
            if trimmed.contains('\0') {
                return Err("plugin path must not contain NUL bytes".to_string());
            }
            if trimmed.starts_with('/') || trimmed.starts_with('\\') {
                return Err(format!("plugin path must be relative: {raw:?}"));
            }
            let bytes = trimmed.as_bytes();
            if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                return Err(format!("plugin path must not contain drive prefix: {raw:?}"));
            }
            let norm = trimmed.replace('\\', "/");
            let mut parts: Vec<&str> = Vec::new();
            for part in norm.split('/') {
                if part.is_empty() || part == "." {
                    continue;
                }
                if part == ".." {
                    return Err(format!("plugin path must not contain '..': {raw:?}"));
                }
                parts.push(part);
            }
            if parts.is_empty() {
                if allow_empty {
                    return Ok(String::new());
                }
                return Err(format!("plugin path cannot be empty: {raw:?}"));
            }
            Ok(parts.join("/"))
        }

        fn collect_dir_files_rel(
            root: &Path,
            cur: &Path,
            out: &mut Vec<String>,
        ) {
            let Ok(entries) = std::fs::read_dir(cur) else {
                return;
            };
            for entry in entries.flatten() {
                let p = entry.path();
                if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                    if name == ".git" {
                        continue;
                    }
                }
                if p.is_dir() {
                    collect_dir_files_rel(root, &p, out);
                } else if p.is_file() {
                    if let Ok(rel) = p.strip_prefix(root) {
                        out.push(rel.to_string_lossy().replace('\\', "/"));
                    }
                }
            }
        }

        let resolve_plugin_dir = |lp: &Rc<RefCell<Vec<LazyPluginEntry>>>, pid: &str| -> Option<PathBuf> {
            lp.borrow()
                .iter()
                .find(|e| e.manifest.name == pid)
                .map(|e| e.dir.clone())
        };

        let plugin_tbl = self.lua.create_table()?;
        let lp_r = self.lazy_plugins.clone();
        plugin_tbl.set(
            "read_text",
            self.lua.create_function(move |lua, rel: String| {
                let norm = match validate_plugin_rel_path(&rel, false) {
                    Ok(p) => p,
                    Err(e) => {
                        return Ok((LuaValue::Nil, Some(e)));
                    }
                };
                let pid = current_plugin_id(lua);
                if pid.is_empty() {
                    return Ok((LuaValue::Nil, Some("no active plugin scope".to_string())));
                }
                if let Some(stack) = crate::pak::get_stack(&pid) {
                    return match stack.read_string(&norm) {
                        Ok(s) => Ok((LuaValue::String(lua.create_string(&s)?), None)),
                        Err(e) => Ok((LuaValue::Nil, Some(e))),
                    };
                }
                let Some(dir) = resolve_plugin_dir(&lp_r, &pid) else {
                    return Ok((
                        LuaValue::Nil,
                        Some(format!("unknown plugin '{pid}'")),
                    ));
                };
                if crate::pak::is_pak_path(&dir) {
                    let archive = match crate::pak::get_registered(&dir)
                        .ok_or_else(|| format!("pak not registered: {}", dir.display()))
                        .or_else(|_| crate::pak::PakArchive::open(&dir).map(std::sync::Arc::new))
                    {
                        Ok(a) => a,
                        Err(e) => return Ok((LuaValue::Nil, Some(e))),
                    };
                    return match archive.read_string(&norm) {
                        Ok(s) => Ok((LuaValue::String(lua.create_string(&s)?), None)),
                        Err(e) => Ok((LuaValue::Nil, Some(e))),
                    };
                }
                let canon_root = match dir.canonicalize() {
                    Ok(c) => c,
                    Err(e) => return Ok((LuaValue::Nil, Some(e.to_string()))),
                };
                let target = dir.join(&norm);
                let canon_target = match target.canonicalize() {
                    Ok(c) => c,
                    Err(e) => return Ok((LuaValue::Nil, Some(format!("not found '{norm}': {e}")))),
                };
                if !canon_target.starts_with(&canon_root) {
                    return Ok((
                        LuaValue::Nil,
                        Some(format!("plugin path escapes plugin directory: {rel:?}")),
                    ));
                }
                match std::fs::read_to_string(&canon_target) {
                    Ok(s) => Ok((LuaValue::String(lua.create_string(&s)?), None)),
                    Err(e) => Ok((LuaValue::Nil, Some(format!("failed to read '{norm}': {e}")))),
                }
            })?,
        )?;

        let lp_e = self.lazy_plugins.clone();
        plugin_tbl.set(
            "exists",
            self.lua.create_function(move |lua, rel: String| {
                let Ok(norm) = validate_plugin_rel_path(&rel, false) else {
                    return Ok(false);
                };
                let pid = current_plugin_id(lua);
                if pid.is_empty() {
                    return Ok(false);
                }
                if let Some(stack) = crate::pak::get_stack(&pid) {
                    return Ok(stack.contains(&norm));
                }
                let Some(dir) = resolve_plugin_dir(&lp_e, &pid) else {
                    return Ok(false);
                };
                if crate::pak::is_pak_path(&dir) {
                    if let Some(a) = crate::pak::get_registered(&dir) {
                        return Ok(a.contains(&norm));
                    }
                    return Ok(crate::pak::PakArchive::open(&dir)
                        .map(|a| a.contains(&norm))
                        .unwrap_or(false));
                }
                let Ok(canon_root) = dir.canonicalize() else {
                    return Ok(false);
                };
                let Ok(canon_target) = dir.join(&norm).canonicalize() else {
                    return Ok(false);
                };
                Ok(canon_target.starts_with(&canon_root) && canon_target.is_file())
            })?,
        )?;

        let lp_l = self.lazy_plugins.clone();
        plugin_tbl.set(
            "list",
            self.lua.create_function(move |lua, rel_dir: Option<String>| {
                let prefix = match validate_plugin_rel_path(rel_dir.as_deref().unwrap_or(""), true) {
                    Ok(p) => p,
                    Err(e) => {
                        return Ok((LuaValue::Nil, Some(e)));
                    }
                };
                let pid = current_plugin_id(lua);
                if pid.is_empty() {
                    return Ok((LuaValue::Nil, Some("no active plugin scope".to_string())));
                }
                let mut all: Vec<String> = if let Some(stack) = crate::pak::get_stack(&pid) {
                    stack.list()
                } else {
                    let Some(dir) = resolve_plugin_dir(&lp_l, &pid) else {
                        return Ok((LuaValue::Nil, Some(format!("unknown plugin '{pid}'"))));
                    };
                    if crate::pak::is_pak_path(&dir) {
                        let archive = match crate::pak::get_registered(&dir)
                            .ok_or_else(|| format!("pak not registered: {}", dir.display()))
                            .or_else(|_| crate::pak::PakArchive::open(&dir).map(std::sync::Arc::new))
                        {
                            Ok(a) => a,
                            Err(e) => return Ok((LuaValue::Nil, Some(e))),
                        };
                        archive.list()
                    } else {
                        let mut v = Vec::new();
                        collect_dir_files_rel(&dir, &dir, &mut v);
                        v
                    }
                };
                if !prefix.is_empty() {
                    let pfx = format!("{prefix}/");
                    all.retain(|name| name.starts_with(&pfx));
                }
                all.sort();
                all.dedup();
                let tbl = lua.create_table()?;
                for (i, name) in all.iter().enumerate() {
                    tbl.raw_set(i + 1, name.as_str())?;
                }
                Ok((LuaValue::Table(tbl), None))
            })?,
        )?;
        pyro_tbl.set("plugin", plugin_tbl)?;

        // --- pyro.music.* (High-level track library & music deck built on pyro.sound.*) ---
        let music_init: Function = self.lua.load(r#"
local pyro = ...
do
  local sound = pyro.sound
  local tracks = {}
  local playlist = {}
  local playlist_idx = 0
  local cur_id = nil
  local cur_volume = 1.0
  local cur_loop = "one"
  local cur_paused = false
  local paused_pos = 0.0
  local suppress_pause_stop = false
  local next_queued = nil
  local end_cb = nil

  local function fire_end(id, reason)
    if type(end_cb) == "function" then
      pcall(end_cb, id, reason)
    end
  end

  local function normalize_loop(v)
    if v == nil then return "one" end
    if v == true then return "one" end
    if v == false then return "none" end
    if v == "one" or v == "none" or v == "all" then return v end
    return nil
  end

  local music = {}

  function music.register(id, rel_path, meta)
    if type(id) ~= "string" or id == "" then return false, "track id is empty" end
    local ok, err = sound.load(id, rel_path, { stream = true })
    if not ok then return false, err end
    tracks[id] = { path = rel_path, meta = meta }
    return true, nil
  end

  function music.unregister(id)
    if cur_id == id then
      sound.stop("music")
      cur_id = nil
    end
    tracks[id] = nil
    return sound.unload(id)
  end

  function music.preload(id)
    local t = tracks[id]
    if not t then return false, "unknown track id: " .. tostring(id) end
    return sound.load(id, t.path, { stream = true })
  end

  function music.set_playlist(ids)
    if type(ids) ~= "table" then return false, "playlist must be an array table" end
    local out = {}
    for i = 1, #ids do
      local id = ids[i]
      if type(id) ~= "string" or id == "" then
        return false, "playlist entry must be a non-empty string"
      end
      out[i] = id
    end
    playlist = out
    playlist_idx = 0
    return true, nil
  end

  function music.play(id, opts)
    opts = opts or {}
    if type(id) ~= "string" or id == "" then return false, "track id is empty" end
    local loop_mode = normalize_loop(opts.loop)
    if not loop_mode then return false, "invalid loop mode (use none|one|all)" end
    if cur_id == id and not opts.restart and sound.is_playing("music") and not cur_paused then
      return true, nil
    end
    local vol = opts.volume
    if vol == nil then vol = cur_volume end
    local fade = opts.fade_in or opts.fade or 0.0
    local crossfade = opts.crossfade or 0.0
    local user_on_end = opts.on_end
    local sound_opts = {
      volume = vol,
      fade = fade,
      crossfade = crossfade,
      loop = (loop_mode == "one"),
      loop_start = opts.loop_start,
      loop_end = opts.loop_end,
      stream = opts.stream,
      on_end = function(ev)
        local reason = ev and ev.reason or "ended"
        -- Suppress internal stop event emitted while pausing so cur_id/cur_paused survive.
        if reason == "stopped" and suppress_pause_stop then
          suppress_pause_stop = false
          return
        end
        if type(user_on_end) == "function" then pcall(user_on_end, ev) end
        if reason == "ended" then
          if next_queued then
            local q = next_queued
            next_queued = nil
            music.play(q.id, q.opts)
            return
          end
          if cur_loop == "all" and #playlist > 0 then
            playlist_idx = (playlist_idx % #playlist) + 1
            music.play(playlist[playlist_idx], { loop = "all", volume = cur_volume })
            return
          end
        end
        if cur_id == id and reason ~= "replaced" then
          cur_id = nil
          cur_paused = false
        end
        fire_end(id, reason)
      end,
    }
    local ok, err = sound.music(id, sound_opts)
    if not ok then
      if err then return false, err end
      -- Fail-open (no audio device): track stays stopped without error.
      return false, nil
    end
    cur_id = id
    cur_volume = vol
    cur_loop = loop_mode
    cur_paused = false
    for i = 1, #playlist do
      if playlist[i] == id then playlist_idx = i break end
    end
    return true, nil
  end

  function music.queue_next(id, opts)
    if type(id) ~= "string" or id == "" then return false, "track id is empty" end
    next_queued = { id = id, opts = opts or {} }
    return true, nil
  end

  function music.stop(_fade_sec)
    local prev = cur_id
    local was_playing = sound.is_playing("music")
    next_queued = nil
    cur_id = nil
    cur_paused = false
    suppress_pause_stop = false
    sound.stop("music")
    -- If a voice was active, sound.stop emits EndReason::Stopped which fires on_end once.
    -- Only synthesize on_end when no active voice existed (e.g., paused or fail-open).
    if prev and not was_playing then fire_end(prev, "stopped") end
  end

  function music.pause()
    if not cur_id then return false, "no active track" end
    if cur_paused then return true, nil end
    paused_pos = sound.position("music") or paused_pos or 0.0
    cur_paused = true
    if sound.is_playing("music") then
      suppress_pause_stop = true
      sound.stop("music")
    end
    return true, nil
  end

  function music.resume(fade_sec)
    if not cur_id or not cur_paused then return false, "music is not paused" end
    local target = paused_pos or 0.0
    local ok, err = music.play(cur_id, { volume = cur_volume, fade_in = fade_sec or 0.0, loop = cur_loop, restart = true })
    if ok and target > 0 then
      sound.seek("music", target)
    end
    return ok, err
  end

  function music.seek(sec)
    if type(sec) ~= "number" or sec ~= sec or sec < 0 then
      return false, "seek position must be a non-negative finite number"
    end
    if cur_paused then
      paused_pos = sec
      return true, nil
    end
    return sound.seek("music", sec)
  end

  function music.volume(vol)
    local ok, err = sound.volume("music", vol)
    if ok then cur_volume = vol end
    return ok, err
  end

  function music.set_duck(opts)
    opts = opts or {}
    local gain = opts.level
    if gain == nil then gain = opts.gain end
    return sound.duck({
      enabled = opts.enabled,
      gain = gain,
      attack = opts.attack,
      release = opts.release,
      channels = opts.channels or { "music" },
    })
  end

  function music.current()
    if not cur_id then return nil end
    local state = cur_paused and "paused" or (sound.is_playing("music") and "playing" or "stopped")
    return {
      id = cur_id,
      state = state,
      position = sound.position("music"),
      duration = sound.duration(cur_id),
      volume = cur_volume,
      loop = cur_loop,
      paused = cur_paused,
    }
  end

  function music.on_end(fn)
    if fn ~= nil and type(fn) ~= "function" then
      return false, "on_end callback must be a function or nil"
    end
    end_cb = fn
    return true, nil
  end

  pyro.music = music
end
"#).into_function()?;
        music_init.call::<()>(pyro_tbl.clone())?;

        // --- pyro.ssh.* (PTY + OpenSSH Client Bridge) ---
        let ssh_tbl: Table = pyro_tbl.get("ssh")?;
        let ssh_mgr_c = self.ssh_mgr.clone();
        let ssh_cb_c = self.ssh_callbacks.clone();
        ssh_tbl.set(
            "connect",
            self.lua.create_function(move |lua, opts: Table| {
                let host: String = opts.get("host").unwrap_or_default();
                let port: u16 = opts.get("port").unwrap_or(22);
                let user: Option<String> = opts.get("user").ok();
                let identity_file: Option<String> = opts.get("identity_file").ok();
                let cols: u16 = opts.get("cols").unwrap_or(80);
                let rows: u16 = opts.get("rows").unwrap_or(24);
                let program: Option<String> = opts.get("program").ok();
                let mut extra_args = Vec::new();
                if let Ok(t) = opts.get::<Table>("extra_args") {
                    for pair in t.sequence_values::<String>() {
                        if let Ok(s) = pair {
                            extra_args.push(s);
                        }
                    }
                }
                // ssh-09a: local_forwards = { "8080:db:3306", ... } — the
                // whole list is validated before dialing; one bad spec
                // refuses the connect instead of half-porting.
                let mut forwards = Vec::new();
                if let Ok(t) = opts.get::<Table>("local_forwards") {
                    let mut specs = Vec::new();
                    for pair in t.sequence_values::<String>() {
                        if let Ok(s) = pair {
                            specs.push(s);
                        }
                    }
                    match crate::portforward::parse_specs(&specs) {
                        Ok(f) => forwards = f,
                        Err(e) => return Ok((None, Some(e))),
                    }
                }
                // ssh-09b: remote_forwards = { "2080:api:8080", ... } - same
                // all-or-nothing gate; one bad -R spec refuses the dial too.
                let mut remote_forwards = Vec::new();
                if let Ok(t) = opts.get::<Table>("remote_forwards") {
                    let mut specs = Vec::new();
                    for pair in t.sequence_values::<String>() {
                        if let Ok(s) = pair {
                            specs.push(s);
                        }
                    }
                    match crate::portforward::parse_remote_specs(&specs) {
                        Ok(f) => remote_forwards = f,
                        Err(e) => return Ok((None, Some(e))),
                    }
                }
                let on_connect = opts
                    .get::<Function>("on_connect")
                    .ok()
                    .and_then(|f| lua.create_registry_value(f).ok());
                let on_data = opts
                    .get::<Function>("on_data")
                    .ok()
                    .and_then(|f| lua.create_registry_value(f).ok());
                let on_close = opts
                    .get::<Function>("on_close")
                    .ok()
                    .and_then(|f| lua.create_registry_value(f).ok());

                match ssh_mgr_c.borrow_mut().connect(SshConnectOpts {
                    host,
                    port,
                    user,
                    identity_file,
                    cols,
                    rows,
                    extra_args,
                    program,
                    forwards,
                    remote_forwards,
                }) {
                    Ok(id) => {
                        ssh_cb_c.borrow_mut().insert(
                            id,
                            SshCallbacks {
                                on_connect,
                                on_data,
                                on_close,
                            },
                        );
                        Ok((Some(id), Option::<String>::None))
                    }
                    Err(e) => Ok((None, Some(e))),
                }
            })?,
        )?;
        let ssh_mgr_c = self.ssh_mgr.clone();
        ssh_tbl.set(
            "send",
            self.lua.create_function(move |_, (id, data): (usize, LuaString)| {
                Ok(ssh_mgr_c.borrow().send(id, &data.as_bytes()).is_ok())
            })?,
        )?;
        let ssh_mgr_c = self.ssh_mgr.clone();
        ssh_tbl.set(
            "resize",
            self.lua.create_function(move |_, (id, cols, rows): (usize, u16, u16)| {
                Ok(ssh_mgr_c.borrow().resize(id, cols, rows).is_ok())
            })?,
        )?;
        let ssh_mgr_c = self.ssh_mgr.clone();
        let ssh_cb_c = self.ssh_callbacks.clone();
        ssh_tbl.set(
            "close",
            self.lua.create_function(move |_, id: usize| {
                ssh_cb_c.borrow_mut().remove(&id);
                Ok(ssh_mgr_c.borrow_mut().close(id))
            })?,
        )?;
        let ssh_mgr_c = self.ssh_mgr.clone();
        ssh_tbl.set(
            "list",
            self.lua.create_function(move |lua, ()| {
                let tbl = lua.create_table()?;
                for (idx, (id, target)) in ssh_mgr_c.borrow().list().into_iter().enumerate() {
                    let row = lua.create_table()?;
                    row.set("id", id)?;
                    row.set("target", target)?;
                    tbl.set(idx + 1, row)?;
                }
                Ok(tbl)
            })?,
        )?;
        // ssh-09a: per-session forward table. local_forwards(id) returns
        // { {spec=..., active=..., kind="L"|"R"}, ... } or (nil, err).
        // ssh-09b: the table carries -R rows too; kind names them.
        // stop/start flip a forward for the session's NEXT connect (the
        // running ssh process keeps its listener; docs/manual/ssh/terminal.md).
        let ssh_mgr_c = self.ssh_mgr.clone();
        ssh_tbl.set(
            "local_forwards",
            self.lua.create_function(move |lua, id: usize| {
                match ssh_mgr_c.borrow().list_forwards_flagged(id) {
                    None => Ok((Option::<mlua::Table>::None, Some(format!("no such ssh session: {id}")))),
                    Some(rows) => {
                        let tbl = lua.create_table()?;
                        for (idx, (kind, spec, active)) in rows.into_iter().enumerate() {
                            let row = lua.create_table()?;
                            row.set("kind", kind)?;
                            row.set("spec", spec)?;
                            row.set("active", active)?;
                            tbl.set(idx + 1, row)?;
                        }
                        Ok((Some(tbl), Option::<String>::None))
                    }
                }
            })?,
        )?;
        let ssh_mgr_c = self.ssh_mgr.clone();
        ssh_tbl.set(
            "stop_local_forward",
            self.lua.create_function(move |_, (id, spec): (usize, String)| {
                match ssh_mgr_c.borrow_mut().set_forward_active(id, &spec, false) {
                    Ok(()) => Ok((true, Option::<String>::None)),
                    Err(e) => Ok((false, Some(e))),
                }
            })?,
        )?;
        let ssh_mgr_c = self.ssh_mgr.clone();
        ssh_tbl.set(
            "start_local_forward",
            self.lua.create_function(move |_, (id, spec): (usize, String)| {
                match ssh_mgr_c.borrow_mut().set_forward_active(id, &spec, true) {
                    Ok(()) => Ok((true, Option::<String>::None)),
                    Err(e) => Ok((false, Some(e))),
                }
            })?,
        )?;
        // ssh-04b: probe the peer host key BEFORE dialing (ssh-keyscan on a
        // worker thread). Returns (probe_id, nil) or (nil, err); on_result
        // fires exactly once as (id, ok, info) with info = {key_type,
        // key_b64, fingerprint} or {error}.
        let ssh_mgr_c = self.ssh_mgr.clone();
        let ssh_probe_c = self.ssh_probe_callbacks.clone();
        ssh_tbl.set(
            "probe_host_key",
            self.lua.create_function(move |lua, opts: Table| {
                let host: String = opts.get("host").unwrap_or_default();
                let port: u16 = opts.get("port").unwrap_or(22);
                let on_result = opts
                    .get::<Function>("on_result")
                    .ok()
                    .and_then(|f| lua.create_registry_value(f).ok());
                match ssh_mgr_c.borrow_mut().probe_host_key(host.trim(), port) {
                    Ok(id) => {
                        if let Some(k) = on_result {
                            ssh_probe_c.borrow_mut().insert(id, k);
                        }
                        Ok((Some(id), Option::<String>::None))
                    }
                    Err(e) => Ok((None, Some(e))),
                }
            })?,
        )?;

        // --- pyro.hostkey.* (ssh-04b: known_hosts trust decisions for dials) ---
        // Same file & decisions as the pure layer (src/hostkey.rs, ssh-04a);
        // `path` overrides the store file (tests; default <config>/known_hosts).
        let hostkey_tbl: Table = pyro_tbl.get("hostkey")?;
        fn hostkey_store_path(path: &Option<String>) -> PathBuf {
            match path {
                Some(p) => PathBuf::from(p),
                None => crate::hostkey::KnownHosts::default_path(
                    &settings_file_path()
                        .parent()
                        .map(PathBuf::from)
                        .unwrap_or_else(|| PathBuf::from(".")),
                ),
            }
        }
        hostkey_tbl.set(
            "verify",
            self.lua.create_function(move |lua, opts: Table| {
                let host: String = opts.get("host").unwrap_or_default();
                let port: u16 = opts.get("port").unwrap_or(22);
                let key_type: String = opts.get("key_type").unwrap_or_default();
                let key_b64: String = opts.get("key_b64").unwrap_or_default();
                let path: Option<String> = opts.get("path").ok();
                let kh_path = hostkey_store_path(&path);
                let kh = crate::hostkey::KnownHosts::load(&kh_path)
                    .unwrap_or_else(|_| crate::hostkey::KnownHosts::new(&kh_path));
                let d = kh.verify(host.trim(), port, &key_type, &key_b64);
                let host_t = host.trim().to_string();
                let name = match &d {
                    crate::hostkey::Decision::Unknown => "unknown",
                    crate::hostkey::Decision::Trusted => "trusted",
                    crate::hostkey::Decision::Changed { .. } => "changed",
                    crate::hostkey::Decision::Revoked { .. } => "revoked",
                    crate::hostkey::Decision::NoPlainKey { .. } => "no_plain_key",
                };
                let got_fp = match &d {
                    crate::hostkey::Decision::Changed { got_fp, .. } => got_fp.clone(),
                    crate::hostkey::Decision::Revoked { fp, .. } => fp.clone(),
                    crate::hostkey::Decision::NoPlainKey { got_fp, .. } => got_fp.clone(),
                    _ => crate::hostkey::fingerprint(&key_type, &key_b64)
                        .unwrap_or_default(),
                };
                let text = match &d {
                    crate::hostkey::Decision::Unknown => crate::hostkey::first_connect_text(
                        &host_t,
                        port,
                        &key_type,
                        &got_fp,
                    ),
                    crate::hostkey::Decision::Trusted => String::new(),
                    crate::hostkey::Decision::NoPlainKey { .. } => format!(
                        "Only cert-authority entries cover {}; no plain host key to match.",
                        crate::hostkey::canonical_pattern(&host_t, port)
                    ),
                    _ => crate::hostkey::changed_key_text(&d),
                };
                let info = lua.create_table()?;
                info.set("fingerprint", got_fp)?;
                info.set("text", text)?;
                if let crate::hostkey::Decision::Changed {
                    stored_type,
                    stored_fp,
                    got_type,
                    ..
                } = &d
                {
                    info.set("stored_type", stored_type.as_str())?;
                    info.set("stored_fingerprint", stored_fp.as_str())?;
                    info.set("received_type", got_type.as_str())?;
                }
                Ok((name, info))
            })?,
        )?;
        hostkey_tbl.set(
            "accept",
            self.lua.create_function(move |_, opts: Table| {
                let host: String = opts.get("host").unwrap_or_default();
                let port: u16 = opts.get("port").unwrap_or(22);
                let key_type: String = opts.get("key_type").unwrap_or_default();
                let key_b64: String = opts.get("key_b64").unwrap_or_default();
                let path: Option<String> = opts.get("path").ok();
                let kh_path = hostkey_store_path(&path);
                let mut kh = crate::hostkey::KnownHosts::load(&kh_path)
                    .unwrap_or_else(|_| crate::hostkey::KnownHosts::new(&kh_path));
                kh.accept(host.trim(), port, &key_type, &key_b64);
                match kh.save() {
                    Ok(()) => Ok((true, Option::<String>::None)),
                    Err(e) => Ok((false, Some(format!("known_hosts save failed: {e}")))),
                }
            })?,
        )?;
        hostkey_tbl.set(
            "fingerprint",
            self.lua
                .create_function(|_, (key_type, key_b64): (String, String)| {
                    Ok(crate::hostkey::fingerprint(&key_type, &key_b64))
                })?,
        )?;

        // --- pyro.sftp.* (FTP / SFTP File Transfer Engine) ---
        let sftp_tbl: Table = pyro_tbl.get("sftp")?;
        let xfer_mgr_c = self.xfer_mgr.clone();
        let xfer_cb_c = self.xfer_callbacks.clone();
        sftp_tbl.set(
            "connect",
            self.lua.create_function(move |lua, opts: Table| {
                let proto_s: String = opts.get("protocol").unwrap_or_else(|_| "sftp".into());
                let protocol = TransferProtocol::from_str(&proto_s);
                let host: String = opts.get("host").unwrap_or_default();
                let port: u16 = opts.get("port").unwrap_or(0);
                let user: String = opts.get("user").unwrap_or_default();
                let password: String = opts.get("password").unwrap_or_default();
                let identity_file: Option<String> = opts.get("identity_file").ok();
                let on_event = opts
                    .get::<Function>("on_event")
                    .ok()
                    .and_then(|f| lua.create_registry_value(f).ok());
                match xfer_mgr_c.borrow_mut().connect(TransferConnectOpts {
                    protocol,
                    host,
                    port,
                    user,
                    password,
                    identity_file,
                }) {
                    Ok(id) => {
                        if let Some(key) = on_event {
                            xfer_cb_c.borrow_mut().insert(id, key);
                        }
                        Ok((Some(id), Option::<String>::None))
                    }
                    Err(e) => Ok((None, Some(e))),
                }
            })?,
        )?;
        let xfer_mgr_c = self.xfer_mgr.clone();
        sftp_tbl.set(
            "list_dir",
            self.lua.create_function(move |_, (id, path): (usize, Option<String>)| {
                Ok(xfer_mgr_c.borrow().list_dir(id, path.unwrap_or_default()).is_ok())
            })?,
        )?;
        let xfer_mgr_c = self.xfer_mgr.clone();
        sftp_tbl.set(
            "get",
            self.lua.create_function(move |_, (id, remote, local, resume_from): (usize, String, String, Option<u64>)| {
                Ok(xfer_mgr_c.borrow().get(id, remote, local, resume_from).is_ok())
            })?,
        )?;
        let xfer_mgr_c = self.xfer_mgr.clone();
        sftp_tbl.set(
            "put",
            self.lua.create_function(move |_, (id, local, remote, resume_from): (usize, String, String, Option<u64>)| {
                Ok(xfer_mgr_c.borrow().put(id, local, remote, resume_from).is_ok())
            })?,
        )?;
        let xfer_mgr_c = self.xfer_mgr.clone();
        sftp_tbl.set(
            "mkdir",
            self.lua.create_function(move |_, (id, path): (usize, String)| {
                Ok(xfer_mgr_c.borrow().mkdir(id, path).is_ok())
            })?,
        )?;
        let xfer_mgr_c = self.xfer_mgr.clone();
        sftp_tbl.set(
            "remove",
            self.lua.create_function(move |_, (id, path, is_dir): (usize, String, Option<bool>)| {
                Ok(xfer_mgr_c.borrow().remove(id, path, is_dir.unwrap_or(false)).is_ok())
            })?,
        )?;
        let xfer_mgr_c = self.xfer_mgr.clone();
        sftp_tbl.set(
            "rename",
            self.lua.create_function(move |_, (id, from, to): (usize, String, String)| {
                Ok(xfer_mgr_c.borrow().rename(id, from, to).is_ok())
            })?,
        )?;
        let xfer_mgr_c = self.xfer_mgr.clone();
        sftp_tbl.set(
            "chmod",
            self.lua.create_function(move |_, (id, path, mode): (usize, String, u32)| {
                Ok(xfer_mgr_c.borrow().chmod(id, path, mode).is_ok())
            })?,
        )?;
        let xfer_mgr_c = self.xfer_mgr.clone();
        let xfer_cb_c = self.xfer_callbacks.clone();
        sftp_tbl.set(
            "close",
            self.lua.create_function(move |_, id: usize| {
                xfer_cb_c.borrow_mut().remove(&id);
                Ok(xfer_mgr_c.borrow_mut().close(id))
            })?,
        )?;
        let xfer_mgr_c = self.xfer_mgr.clone();
        sftp_tbl.set(
            "list",
            self.lua.create_function(move |lua, ()| {
                let tbl = lua.create_table()?;
                for (idx, (id, target)) in xfer_mgr_c.borrow().list().into_iter().enumerate() {
                    let row = lua.create_table()?;
                    row.set("id", id)?;
                    row.set("target", target)?;
                    tbl.set(idx + 1, row)?;
                }
                Ok(tbl)
            })?,
        )?;

        // --- pyro.net.* (On-Demand Lazy PNT) ---
        let net_tbl: Table = pyro_tbl.get("net")?;
        let pnt_c = self.pnt.clone();
        net_tbl.set(
            "is_active",
            self.lua.create_function(move |_, ()| Ok(pnt_c.borrow().is_active()))?,
        )?;
        let pnt_c = self.pnt.clone();
        net_tbl.set(
            "connect",
            self.lua.create_function(move |lua, opts: Table| {
                let plugin_id = current_plugin_id(lua);
                let host: String = opts.get("host")?;
                let port: u16 = opts.get("port")?;
                let framing_s: String = opts.get("framing").unwrap_or_else(|_| "raw".into());
                let framing = FramingMode::from_str(&framing_s);
                let script: Option<String> = opts.get("script").ok();
                let lang: String = opts.get("lang").unwrap_or_else(|_| "moon".into());
                let is_moon = !lang.eq_ignore_ascii_case("lua");
                let config_val = opts
                    .get::<LuaValue>("config")
                    .ok()
                    .map(NetValue::from_lua)
                    .transpose()?
                    .unwrap_or(NetValue::Nil);

                let mut mgr = pnt_c.borrow_mut();
                let conn_id = mgr.alloc_conn_id();
                mgr.ensure_pnt().send_cmd(PntCommand::Connect {
                    conn_id,
                    plugin_id,
                    host,
                    port,
                    framing,
                    script,
                    is_moon,
                    config: config_val,
                });
                Ok(conn_id)
            })?,
        )?;
        let pnt_c = self.pnt.clone();
        net_tbl.set(
            "send",
            self.lua.create_function(move |_, (conn_id, data): (u64, LuaString)| {
                let mut mgr = pnt_c.borrow_mut();
                let (tx, rx) = std::sync::mpsc::sync_channel(1);
                mgr.ensure_pnt().send_cmd(PntCommand::Send {
                    conn_id,
                    data: data.as_bytes().to_vec(),
                    reply: Some(tx),
                });
                Ok(rx.recv().unwrap_or(false))
            })?,
        )?;
        let pnt_c = self.pnt.clone();
        net_tbl.set(
            "close",
            self.lua.create_function(move |_, conn_id: u64| {
                let mut mgr = pnt_c.borrow_mut();
                if mgr.is_active() {
                    mgr.ensure_pnt().send_cmd(PntCommand::Close { conn_id });
                }
                Ok(true)
            })?,
        )?;

        // --- pyro.bus.* (In-Process Pub/Sub, triggers Lazy PNT) ---
        let bus_tbl: Table = pyro_tbl.get("bus")?;
        let pnt_c = self.pnt.clone();
        let bus_specs_c = self.plugin_bus_specs.clone();
        bus_tbl.set(
            "publish",
            self.lua.create_function(move |lua, (topic, val, opts): (String, LuaValue, Option<Table>)| {
                let publisher_id = current_plugin_id(lua);
                if (topic.starts_with("pyro.") || topic.starts_with("net."))
                    && publisher_id != "core"
                    && publisher_id != "user"
                {
                    let reason = format!("reserved bus prefix publish denied: '{topic}'");
                    pnt_c.borrow_mut().record_strike(
                        &publisher_id,
                        crate::pnt::StrikeKind::Error,
                        &reason,
                    );
                    return Ok(());
                }
                if publisher_id != "core" && publisher_id != "user" {
                    if let Some(spec) = bus_specs_c.borrow().get(&publisher_id) {
                        if !spec.publish.iter().any(|p| topic_matches(p, &topic)) {
                            eprintln!(
                                "[pyro-plugin:{publisher_id}] warning: publishing undeclared topic '{topic}'"
                            );
                        }
                    }
                }
                let coalesce = opts
                    .as_ref()
                    .and_then(|t| t.get::<bool>("coalesce").ok())
                    .unwrap_or(false);
                let nv = NetValue::from_lua(val)?;
                pnt_c.borrow_mut().ensure_pnt().publish_from_ui(topic, publisher_id, nv, coalesce);
                Ok(())
            })?,
        )?;
        let pnt_c = self.pnt.clone();
        let subs_c = self.bus_subs.clone();
        let next_sub_c = self.next_sub_id.clone();
        bus_tbl.set(
            "subscribe",
            self.lua.create_function(move |lua, (pattern, func): (String, Function)| {
                let plugin_id = current_plugin_id(lua);
                pnt_c.borrow_mut().ensure_pnt();
                let id = next_sub_c.get();
                next_sub_c.set(id + 1);
                let key = lua.create_registry_value(func)?;
                subs_c.borrow_mut().push((id, plugin_id, pattern, key));
                Ok(id)
            })?,
        )?;
        let subs_c = self.bus_subs.clone();
        bus_tbl.set(
            "unsubscribe",
            self.lua.create_function(move |lua, sub_id: u64| {
                let mut subs = subs_c.borrow_mut();
                if let Some(pos) = subs.iter().position(|(id, _, _, _)| *id == sub_id) {
                    let (_, _, _, key) = subs.swap_remove(pos);
                    let _ = lua.remove_registry_value(key);
                    Ok(true)
                } else {
                    Ok(false)
                }
            })?,
        )?;

        Ok(())
    }

    pub fn take_pending_permission_request(&self) -> Option<PendingPermissionRequest> {
        self.pending_permission_requests.borrow_mut().pop_front()
    }

    fn mark_plugin_fs_allowed(&self, plugin_id: &str) {
        if let Ok(tbl) = self.lua.named_registry_value::<Table>("__pyro_fs_plugins") {
            let _ = tbl.set(plugin_id, true);
        } else if let Ok(tbl) = self.lua.create_table() {
            let _ = tbl.set(plugin_id, true);
            let _ = self.lua.set_named_registry_value("__pyro_fs_plugins", tbl);
        }
    }

    pub fn approve_plugin_permissions(
        &self,
        plugin_id: &str,
        perms: crate::plugin_manifest::ManifestPermissions,
    ) -> Result<(), String> {
        {
            let mut approvals = self.permission_approvals.borrow_mut();
            let entry = approvals.entry(plugin_id.to_string()).or_default();
            entry.ffi |= perms.ffi;
            entry.process |= perms.process;
            entry.net |= perms.net;
            entry.fs |= perms.fs;
            if entry.fs {
                self.mark_plugin_fs_allowed(plugin_id);
            }
            if let Some(root) = self.plugins_root.borrow().as_ref() {
                crate::plugin_manifest::save_permission_approvals(root, &approvals)?;
            }
        }
        self.pending_permission_requests
            .borrow_mut()
            .retain(|r| r.plugin_id != plugin_id);
        Ok(())
    }

    pub fn activate_plugin_by_name(&self, plugin_id: &str) -> Result<bool, String> {
        let idx = {
            let lp = self.lazy_plugins.borrow();
            lp.iter().position(|e| e.manifest.name == plugin_id)
        };
        if let Some(idx) = idx {
            self.activate_lazy_plugin_at(idx, None)
        } else {
            Ok(false)
        }
    }

    pub fn is_plugin_activated(&self, plugin_id: &str) -> bool {
        self.lazy_plugins
            .borrow()
            .iter()
            .any(|e| e.manifest.name == plugin_id && e.activated)
    }

    pub fn list_plugins_summary(
        &self,
    ) -> Vec<(
        String,
        String,
        crate::plugin_manifest::PluginOrigin,
        bool,
        crate::plugin_manifest::ManifestPermissions,
    )> {
        self.lazy_plugins
            .borrow()
            .iter()
            .map(|e| {
                (
                    e.manifest.name.clone(),
                    e.manifest.version.clone(),
                    e.origin,
                    e.activated,
                    e.manifest.permissions.clone(),
                )
            })
            .collect()
    }

    /// Returns `(label, command_id)` for standalone plugins declaring at least
    /// one command, sorted case-insensitively by label.
    pub fn list_standalone_plugins(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = self
            .lazy_plugins
            .borrow()
            .iter()
            .filter(|e| e.manifest.standalone)
            .filter_map(|e| {
                let cmd_id = e.manifest.commands.first()?.id.clone();
                let label = if !e.manifest.name.is_empty() {
                    e.manifest.name.clone()
                } else {
                    cmd_id.clone()
                };
                Some((label, cmd_id))
            })
            .collect();
        out.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
        out
    }

    pub fn reload_plugins_dir(&self, plugins_dir: &Path) -> Vec<(String, String)> {
        let active_names: Vec<String> = self
            .lazy_plugins
            .borrow()
            .iter()
            .filter(|e| e.activated)
            .map(|e| e.manifest.name.clone())
            .collect();
        for name in active_names {
            self.deactivate_plugin(&name);
        }
        self.lazy_plugins.borrow_mut().clear();
        self.plugin_bus_specs.borrow_mut().clear();
        self.plugin_permissions.borrow_mut().clear();
        self.load_plugins_dir(plugins_dir)
    }

    fn needs_high_risk_approval(
        &self,
        plugin_id: &str,
        origin: crate::plugin_manifest::PluginOrigin,
        perms: &crate::plugin_manifest::ManifestPermissions,
    ) -> bool {
        if origin != crate::plugin_manifest::PluginOrigin::Installed {
            return false;
        }
        if !perms.ffi && !perms.process {
            return false;
        }
        let approvals = self.permission_approvals.borrow();
        match approvals.get(plugin_id) {
            Some(approved) => (perms.ffi && !approved.ffi) || (perms.process && !approved.process),
            None => true,
        }
    }

    pub fn load_plugins_dir(&self, plugins_dir: &Path) -> Vec<(String, String)> {
        let mut errors = Vec::new();
        *self.plugins_root.borrow_mut() = Some(plugins_dir.to_path_buf());
        if !plugins_dir.exists() {
            let _ = std::fs::create_dir_all(plugins_dir);
            return errors;
        }
        let loaded_approvals =
            crate::plugin_manifest::load_permission_approvals(&self.lua, plugins_dir);
        if let Ok(tbl) = self.lua.create_table() {
            for (pid, perms) in &loaded_approvals {
                if perms.fs {
                    let _ = tbl.set(pid.as_str(), true);
                }
            }
            let _ = self.lua.set_named_registry_value("__pyro_fs_plugins", tbl);
        }
        *self.permission_approvals.borrow_mut() = loaded_approvals;
        *self.bus_grants.borrow_mut() =
            crate::plugin_manifest::load_bus_grants(&self.lua, plugins_dir);

        // Quarantine legacy flat local/*.moon files that collide with builtin plugin names.
        let builtin_dir = plugins_dir.join("builtin");
        let mut builtin_names: std::collections::HashSet<String> =
            crate::config::BUNDLED_PLUGIN_NAMES
                .iter()
                .map(|s| (*s).to_string())
                .collect();
        if let Ok(entries) = std::fs::read_dir(&builtin_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    if let Some(n) = p.file_name().and_then(|s| s.to_str()) {
                        builtin_names.insert(n.to_string());
                    }
                }
            }
        }
        Self::quarantine_legacy_local_plugins(plugins_dir, &builtin_names);

        let mut seen_names = std::collections::HashSet::<String>::new();
        let mut pending_eager = Vec::<usize>::new();
        // Pre-load bundled builtins so they can never be shadowed by local/installed copies.
        if builtin_dir.is_dir() {
            let bundled_only: std::collections::HashSet<String> =
                crate::config::BUNDLED_PLUGIN_NAMES
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect();
            self.load_plugins_from_single_dir(
                &builtin_dir,
                crate::plugin_manifest::PluginOrigin::Builtin,
                &mut seen_names,
                &mut errors,
                &mut pending_eager,
                false,
                Some(&bundled_only),
            );
        }

        let tiers = [
            (plugins_dir.join("local"), crate::plugin_manifest::PluginOrigin::Local),
            (plugins_dir.join("installed"), crate::plugin_manifest::PluginOrigin::Installed),
            (builtin_dir, crate::plugin_manifest::PluginOrigin::Builtin),
        ];
        for (tier_dir, origin) in &tiers {
            if tier_dir.is_dir() {
                self.load_plugins_from_single_dir(
                    tier_dir,
                    *origin,
                    &mut seen_names,
                    &mut errors,
                    &mut pending_eager,
                    false,
                    None,
                );
            }
        }
        // Backward compatibility for flat test directories or unmigrated root entries
        self.load_plugins_from_single_dir(
            plugins_dir,
            crate::plugin_manifest::PluginOrigin::Local,
            &mut seen_names,
            &mut errors,
            &mut pending_eager,
            true,
            None,
        );

        // Validate manifest.dependencies across all discovered plugins and log/surface mismatches.
        let mut installed_versions: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        let mut name_to_idx: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        {
            let lp = self.lazy_plugins.borrow();
            for (i, entry) in lp.iter().enumerate() {
                installed_versions.insert(entry.manifest.name.clone(), entry.manifest.version.clone());
                name_to_idx.insert(entry.manifest.name.clone(), i);
            }
            for entry in lp.iter() {
                for warn in crate::plugin_manifest::check_dependencies(&entry.manifest, &installed_versions) {
                    crate::log_diag(&format!("[pyro-plugin] DEP_WARN: {warn}"));
                    errors.push((entry.manifest.name.clone(), warn));
                }
            }
        }

        // Topologically sort eager startup plugins so dependencies load before dependents.
        let ordered_eager: Vec<usize> = {
            let lp = self.lazy_plugins.borrow();
            let eager_set: std::collections::HashSet<usize> = pending_eager.iter().copied().collect();
            let mut visited = std::collections::HashSet::<usize>::new();
            let mut visiting = std::collections::HashSet::<usize>::new();
            let mut out = Vec::<usize>::with_capacity(pending_eager.len());
            fn dfs(
                idx: usize,
                lp: &[LazyPluginEntry],
                name_to_idx: &std::collections::HashMap<String, usize>,
                eager_set: &std::collections::HashSet<usize>,
                visited: &mut std::collections::HashSet<usize>,
                visiting: &mut std::collections::HashSet<usize>,
                out: &mut Vec<usize>,
            ) {
                if visited.contains(&idx) || visiting.contains(&idx) {
                    return;
                }
                visiting.insert(idx);
                let mut deps: Vec<&String> = lp[idx].manifest.dependencies.keys().collect();
                deps.sort();
                for dep_name in deps {
                    if let Some(&dep_idx) = name_to_idx.get(dep_name.as_str()) {
                        if eager_set.contains(&dep_idx) {
                            dfs(dep_idx, lp, name_to_idx, eager_set, visited, visiting, out);
                        }
                    }
                }
                visiting.remove(&idx);
                visited.insert(idx);
                out.push(idx);
            }
            for &idx in &pending_eager {
                dfs(idx, &lp, &name_to_idx, &eager_set, &mut visited, &mut visiting, &mut out);
            }
            out
        };

        for idx in ordered_eager {
            let err_label = {
                let lp = self.lazy_plugins.borrow();
                lp.get(idx)
                    .map(|e| e.dir.display().to_string())
                    .unwrap_or_else(|| "plugin".to_string())
            };
            if let Err(e) = self.activate_lazy_plugin_at(idx, None) {
                errors.push((err_label, e));
            }
        }
        errors
    }

    fn quarantine_legacy_local_plugins(
        plugins_dir: &Path,
        builtin_names: &std::collections::HashSet<String>,
    ) {
        let local_dir = plugins_dir.join("local");
        let Ok(entries) = std::fs::read_dir(&local_dir) else {
            return;
        };
        let legacy_dir = crate::config::legacy_plugins_dir_for(plugins_dir);
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
                continue;
            };
            if !ext.eq_ignore_ascii_case("moon") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if !builtin_names.contains(stem) {
                continue;
            }
            let Some(fname) = path.file_name() else {
                continue;
            };
            if let Err(e) = std::fs::create_dir_all(&legacy_dir) {
                eprintln!(
                    "[pyro-plugin] WARN: failed to create legacy dir '{}': {e}",
                    legacy_dir.display()
                );
                continue;
            }
            let dst = legacy_dir.join(fname);
            if dst.exists() {
                let _ = std::fs::remove_file(&dst);
            }
            match std::fs::rename(&path, &dst) {
                Ok(()) => eprintln!(
                    "[pyro-plugin] WARN: quarantined legacy local plugin '{}' to '{}'",
                    path.display(),
                    dst.display()
                ),
                Err(e) => eprintln!(
                    "[pyro-plugin] WARN: failed to quarantine legacy local plugin '{}': {e}",
                    path.display()
                ),
            }
        }
    }

    fn load_plugins_from_single_dir(
        &self,
        dir: &Path,
        origin: crate::plugin_manifest::PluginOrigin,
        seen_names: &mut std::collections::HashSet<String>,
        errors: &mut Vec<(String, String)>,
        pending_eager: &mut Vec<usize>,
        skip_tier_dirs: bool,
        name_filter: Option<&std::collections::HashSet<String>>,
    ) {
        let dir_str = dir.to_string_lossy().replace('\\', "/");
        let add_root_paths = format!(
            r#"
            package.moonpath = "{dir_str}/?.moon;{dir_str}/?/init.moon;" .. (package.moonpath or "")
            package.path = "{dir_str}/?.lua;{dir_str}/?/init.lua;" .. package.path
            "#
        );
        if let Err(e) = self.lua.load(&add_root_paths).exec() {
            errors.push(("plugins_init".to_string(), e.to_string()));
            return;
        }

        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        // Sort directories before files so development folders always take precedence over .pak files.
        paths.sort_by(|a, b| {
            let a_dir = a.is_dir();
            let b_dir = b.is_dir();
            b_dir.cmp(&a_dir).then_with(|| a.cmp(b))
        });

        let mut grouped_paks_done = std::collections::HashSet::<String>::new();
        for path in &paths {
            if path.is_dir() {
                let dir_name = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("plugin")
                    .to_string();
                if skip_tier_dirs
                    && matches!(dir_name.as_str(), "builtin" | "installed" | "local" | "cache")
                {
                    continue;
                }

                let manifest_path = path.join("pyro-plugin.moon");
                if manifest_path.exists() {
                    let manifest = match crate::plugin_manifest::parse_plugin_manifest_moon(&self.lua, &manifest_path) {
                        Ok(m) => m,
                        Err(e) => {
                            errors.push((manifest_path.display().to_string(), e));
                            continue;
                        }
                    };
                    if let Some(filter) = name_filter {
                        if !filter.contains(&manifest.name) {
                            continue;
                        }
                    }
                    if !seen_names.insert(manifest.name.clone()) {
                        if origin != crate::plugin_manifest::PluginOrigin::Builtin
                            && crate::config::BUNDLED_PLUGIN_NAMES.contains(&manifest.name.as_str())
                        {
                            eprintln!(
                                "[pyro-plugin] WARN: local plugin '{}' shadows builtin — builtin wins",
                                manifest.name
                            );
                        }
                        continue;
                    }
                    self.plugin_bus_specs
                        .borrow_mut()
                        .insert(manifest.name.clone(), manifest.bus.clone());
                    self.register_manifest_stubs(&manifest);
                    let mut entry_path = path.join(&manifest.entry);
                    if !entry_path.exists() && manifest.entry == "init.moon" && path.join("init.lua").exists() {
                        entry_path = path.join("init.lua");
                    }
                    let is_moon = entry_path
                        .extension()
                        .and_then(|s| s.to_str())
                        .map(|s| s.eq_ignore_ascii_case("moon"))
                        .unwrap_or(true);
                    let eager = manifest.activation.on_event.iter().any(|e| e == "startup");
                    let idx = {
                        let mut lp = self.lazy_plugins.borrow_mut();
                        lp.push(LazyPluginEntry {
                            manifest,
                            dir: path.clone(),
                            entry_path,
                            is_moon,
                            origin,
                            activated: false,
                        });
                        lp.len() - 1
                    };
                    if eager {
                        pending_eager.push(idx);
                    }
                    continue;
                }

                let init_moon = path.join("init.moon");
                let init_lua = path.join("init.lua");
                if !init_moon.exists() && !init_lua.exists() {
                    // Empty/non-plugin directory (e.g. leftover cache or staging dir):
                    // do not claim `seen_names` or shadow a valid `.pak` archive.
                    continue;
                }
                if let Some(filter) = name_filter {
                    if !filter.contains(&dir_name) {
                        continue;
                    }
                }
                if !seen_names.insert(dir_name.clone()) {
                    if origin != crate::plugin_manifest::PluginOrigin::Builtin
                        && crate::config::BUNDLED_PLUGIN_NAMES.contains(&dir_name.as_str())
                    {
                        eprintln!(
                            "[pyro-plugin] WARN: local plugin '{}' shadows builtin — builtin wins",
                            dir_name
                        );
                    }
                    continue;
                }
                let sub_str = path.to_string_lossy().replace('\\', "/");
                let add_sub = format!(
                    r#"
                    package.moonpath = "{sub_str}/?.moon;" .. package.moonpath
                    package.path = "{sub_str}/?.lua;" .. package.path
                    "#
                );
                let _ = self.lua.load(&add_sub).exec();

                let _ = self.set_current_plugin(Some(&dir_name));
                if init_moon.exists() {
                    self.compiled_plugin_count.set(self.compiled_plugin_count.get() + 1);
                    if let Err(e) = self.exec_moon_file_for_plugin(&dir_name, &init_moon) {
                        errors.push((init_moon.display().to_string(), e));
                    }
                } else if init_lua.exists() {
                    self.compiled_plugin_count.set(self.compiled_plugin_count.get() + 1);
                    if let Err(e) = self.exec_lua_file_for_plugin(&dir_name, &init_lua) {
                        errors.push((init_lua.display().to_string(), e));
                    }
                }
                let _ = self.set_current_plugin(None);
            } else if let Some(ext) = path.extension().and_then(|s| s.to_str()) {
                if ext.eq_ignore_ascii_case("pak") {
                    // Group companion multi-pak files (<plugin>.assets.pak, <plugin>.code.pak, <plugin>.patch.pak)
                    // into an ordered PakStack; single <plugin>.pak behaves as a 1-layer stack.
                    let (group_name, maybe_layer) = crate::pak::split_pak_group_and_layer(&path);
                    if maybe_layer.is_some() {
                        if !grouped_paks_done.insert(group_name.clone()) {
                            continue;
                        }
                        let mut group_paths: Vec<(u8, String, PathBuf)> = Vec::new();
                        for sibling in &paths {
                            let is_pak = sibling
                                .extension()
                                .and_then(|e| e.to_str())
                                .is_some_and(|e| e.eq_ignore_ascii_case("pak"));
                            if !is_pak {
                                continue;
                            }
                            let (gn, ml) = crate::pak::split_pak_group_and_layer(sibling);
                            if gn == group_name {
                                let lname = ml.unwrap_or_default();
                                let rank = crate::pak::pak_layer_rank(&lname);
                                group_paths.push((rank, lname, sibling.clone()));
                            }
                        }
                        group_paths.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                        let mut archives = Vec::new();
                        for (_, _, gp) in &group_paths {
                            match crate::pak::PakArchive::open(gp) {
                                Ok(a) => {
                                    let arc = std::sync::Arc::new(a);
                                    crate::pak::register(arc.clone());
                                    archives.push(arc);
                                }
                                Err(e) => {
                                    eprintln!("[pyro-pak] WARN: skipping invalid pak '{}': {e}", gp.display());
                                    errors.push((gp.display().to_string(), e));
                                }
                            }
                        }
                        if archives.is_empty() {
                            continue;
                        }
                        let stack = std::sync::Arc::new(crate::pak::PakStack::new(
                            group_name.clone(),
                            archives,
                        ));
                        let manifest_src = match stack.read_string("pyro-plugin.moon") {
                            Ok(s) => s,
                            Err(e) => {
                                eprintln!("[pyro-pak] WARN: multi-pak '{group_name}' missing pyro-plugin.moon: {e}");
                                errors.push((group_name.clone(), e));
                                continue;
                            }
                        };
                        let manifest = match crate::plugin_manifest::parse_plugin_manifest_str(&self.lua, &manifest_src) {
                            Ok(m) => m,
                            Err(e) => {
                                eprintln!("[pyro-pak] WARN: invalid manifest in multi-pak '{group_name}': {e}");
                                errors.push((group_name.clone(), e));
                                continue;
                            }
                        };
                        if let Some(filter) = name_filter {
                            if !filter.contains(&manifest.name) {
                                continue;
                            }
                        }
                        if !seen_names.insert(manifest.name.clone()) {
                            eprintln!(
                                "[pyro-pak] WARN: directory shadows multi-pak '{}' — directory wins",
                                manifest.name
                            );
                            continue;
                        }
                        crate::pak::register_stack(stack.clone());
                        self.plugin_bus_specs
                            .borrow_mut()
                            .insert(manifest.name.clone(), manifest.bus.clone());
                        self.register_manifest_stubs(&manifest);
                        let mut entry_rel = manifest.entry.replace('\\', "/");
                        if !stack.contains(&entry_rel)
                            && entry_rel == "init.moon"
                            && stack.contains("init.lua")
                        {
                            entry_rel = "init.lua".to_string();
                        }
                        let top_path = crate::pak::highest_layer_path(&stack)
                            .unwrap_or_else(|| path.clone());
                        let entry_path = top_path.join(&entry_rel);
                        let is_moon = entry_path
                            .extension()
                            .and_then(|s| s.to_str())
                            .map(|s| s.eq_ignore_ascii_case("moon"))
                            .unwrap_or(true);
                        let eager = manifest.activation.on_event.iter().any(|e| e == "startup");
                        let idx = {
                            let mut lp = self.lazy_plugins.borrow_mut();
                            lp.push(LazyPluginEntry {
                                manifest,
                                dir: top_path,
                                entry_path,
                                is_moon,
                                origin,
                                activated: false,
                            });
                            lp.len() - 1
                        };
                        if eager {
                            pending_eager.push(idx);
                        }
                        continue;
                    }

                    let archive = match crate::pak::PakArchive::open(&path) {
                        Ok(a) => std::sync::Arc::new(a),
                        Err(e) => {
                            eprintln!("[pyro-pak] WARN: skipping invalid pak '{}': {e}", path.display());
                            errors.push((path.display().to_string(), e));
                            continue;
                        }
                    };
                    let manifest_src = match archive.read_string("pyro-plugin.moon") {
                        Ok(s) => s,
                        Err(e) => {
                            eprintln!("[pyro-pak] WARN: '{}' missing pyro-plugin.moon: {e}", path.display());
                            errors.push((path.display().to_string(), e));
                            continue;
                        }
                    };
                    let manifest = match crate::plugin_manifest::parse_plugin_manifest_str(&self.lua, &manifest_src) {
                        Ok(m) => m,
                        Err(e) => {
                            eprintln!("[pyro-pak] WARN: invalid manifest in '{}': {e}", path.display());
                            errors.push((path.display().to_string(), e));
                            continue;
                        }
                    };
                    if let Some(filter) = name_filter {
                        if !filter.contains(&manifest.name) {
                            continue;
                        }
                    }
                    // Directory-precedence: if seen_names already contains this plugin name, folder wins.
                    if !seen_names.insert(manifest.name.clone()) {
                        eprintln!(
                            "[pyro-pak] WARN: directory shadows pak '{}' ({}) — directory wins",
                            manifest.name,
                            path.display()
                        );
                        continue;
                    }
                    crate::pak::register(archive.clone());
                    self.plugin_bus_specs
                        .borrow_mut()
                        .insert(manifest.name.clone(), manifest.bus.clone());
                    self.register_manifest_stubs(&manifest);
                    let mut entry_rel = manifest.entry.replace('\\', "/");
                    if !archive.contains(&entry_rel)
                        && entry_rel == "init.moon"
                        && archive.contains("init.lua")
                    {
                        entry_rel = "init.lua".to_string();
                    }
                    let entry_path = path.join(&entry_rel);
                    let is_moon = entry_path
                        .extension()
                        .and_then(|s| s.to_str())
                        .map(|s| s.eq_ignore_ascii_case("moon"))
                        .unwrap_or(true);
                    let eager = manifest.activation.on_event.iter().any(|e| e == "startup");
                    let idx = {
                        let mut lp = self.lazy_plugins.borrow_mut();
                        lp.push(LazyPluginEntry {
                            manifest,
                            dir: path.clone(),
                            entry_path,
                            is_moon,
                            origin,
                            activated: false,
                        });
                        lp.len() - 1
                    };
                    if eager {
                        pending_eager.push(idx);
                    }
                    continue;
                }
                if !ext.eq_ignore_ascii_case("moon") && !ext.eq_ignore_ascii_case("lua") {
                    continue;
                }
                let plugin_name = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("plugin")
                    .to_string();
                if let Some(filter) = name_filter {
                    if !filter.contains(&plugin_name) {
                        continue;
                    }
                }
                if !seen_names.insert(plugin_name.clone()) {
                    if origin != crate::plugin_manifest::PluginOrigin::Builtin
                        && crate::config::BUNDLED_PLUGIN_NAMES.contains(&plugin_name.as_str())
                    {
                        eprintln!(
                            "[pyro-plugin] WARN: local plugin '{}' shadows builtin — builtin wins",
                            plugin_name
                        );
                    }
                    continue;
                }
                let _ = self.set_current_plugin(Some(&plugin_name));
                if ext.eq_ignore_ascii_case("moon") {
                    self.compiled_plugin_count.set(self.compiled_plugin_count.get() + 1);
                    if let Err(e) = self.exec_moon_file_for_plugin(&plugin_name, &path) {
                        errors.push((path.display().to_string(), e));
                    }
                } else if ext.eq_ignore_ascii_case("lua") {
                    self.compiled_plugin_count.set(self.compiled_plugin_count.get() + 1);
                    if let Err(e) = self.exec_lua_file_for_plugin(&plugin_name, &path) {
                        errors.push((path.display().to_string(), e));
                    }
                }
                let _ = self.set_current_plugin(None);
            }
        }
    }

    fn set_current_plugin(&self, name: Option<&str>) -> LuaResult<()> {
        let _ = set_active_plugin_raw(&self.lua, name);
        Ok(())
    }

    pub fn list_plugin_commands(&self) -> Vec<(String, String)> {
        self.list_plugin_commands_detailed()
            .into_iter()
            .map(|(id, desc, _)| (id, desc))
            .collect()
    }

    /// Return `(id, desc, plugin)` for every registered plugin command.
    /// Supports both `plugin` and `plugin_id` metadata fields; entries
    /// lacking both yield an empty plugin string for backward compatibility.
    pub fn list_plugin_commands_detailed(&self) -> Vec<(String, String, String)> {
        let mut out = Vec::new();
        let Ok(pyro_tbl) = self.lua.globals().get::<Table>("pyro") else {
            return out;
        };
        let Ok(meta) = pyro_tbl.get::<Table>("_command_meta") else {
            return out;
        };
        for pair in meta.pairs::<String, Table>() {
            if let Ok((id, info)) = pair {
                let desc = info.get::<String>("desc").unwrap_or_default();
                let plugin = info
                    .get::<String>("plugin")
                    .or_else(|_| info.get::<String>("plugin_id"))
                    .unwrap_or_default();
                out.push((id, desc, plugin));
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    fn moonscript_table(&self) -> LuaResult<Table> {
        if let Ok(pkg) = self.lua.globals().get::<Table>("package") {
            if let Ok(loaded) = pkg.get::<Table>("loaded") {
                if let Ok(ms) = loaded.get::<Table>("moonscript.base") {
                    return Ok(ms);
                }
            }
        }
        let req: Function = self.lua.globals().get("require")?;
        req.call("moonscript.base")
    }

    fn prepare_plugin_env(&self, plugin_id: &str, path: &Path) -> Result<Table, String> {
        let env = self.get_or_create_plugin_env(plugin_id).map_err(|e| e.to_string())?;
        let (origin, perms) = self
            .plugin_permissions
            .borrow()
            .get(plugin_id)
            .cloned()
            .unwrap_or((
                crate::plugin_manifest::PluginOrigin::Local,
                crate::plugin_manifest::ManifestPermissions::default(),
            ));
        let allow_ffi = origin != crate::plugin_manifest::PluginOrigin::Installed || perms.ffi;
        if let Some(parent) = path.parent() {
            crate::pnt::install_scoped_require(&self.lua, plugin_id, parent, &env, allow_ffi)
                .map_err(|e| e.to_string())?;
            if crate::pak::is_pak_path(parent) && parent.is_file() {
                self.install_pak_scoped_require(plugin_id, parent, &env)
                    .map_err(|e| e.to_string())?;
            }
        }
        crate::pnt::apply_plugin_permissions(&self.lua, plugin_id, &env, origin, &perms)
            .map_err(|e| e.to_string())?;
        Ok(env)
    }

    fn read_plugin_source(path: &Path) -> Result<String, String> {
        let raw = path.to_string_lossy();
        if let Some((pak_path, inner_rel)) = crate::pak::split_pak_path(&raw) {
            if let Some(stack) = crate::pak::get_stack_for_pak_path(&pak_path) {
                return stack.read_string(&inner_rel);
            }
            let archive = crate::pak::get_registered(&pak_path)
                .ok_or_else(|| format!("pak archive not registered: {}", pak_path.display()))?;
            return archive.read_string(&inner_rel);
        }
        std::fs::read_to_string(path).map_err(|e| e.to_string())
    }

    fn install_pak_scoped_require(
        &self,
        plugin_id: &str,
        pak_path: &Path,
        env: &Table,
    ) -> LuaResult<()> {
        let stack_opt = crate::pak::get_stack(plugin_id)
            .or_else(|| crate::pak::get_stack_for_pak_path(pak_path));
        let archive_opt = if stack_opt.is_none() {
            crate::pak::get_registered(pak_path)
        } else {
            None
        };
        if stack_opt.is_none() && archive_opt.is_none() {
            return Ok(());
        }
        let fallback_req: Function = env
            .get::<Function>("require")
            .or_else(|_| self.lua.globals().get::<Function>("require"))?;
        let env_clone = env.clone();
        let pid = plugin_id.to_string();
        let pkg_loaded_key = format!("__pyro_pak_loaded:{pid}");
        let loaded_tbl: Table = match env.get::<Table>(pkg_loaded_key.as_str()) {
            Ok(t) => t,
            Err(_) => {
                let t = self.lua.create_table()?;
                env.set(pkg_loaded_key.as_str(), t.clone())?;
                t
            }
        };
        let pak_req = self.lua.create_function(move |lua, modname: String| {
            if let Ok(cached) = loaded_tbl.get::<LuaValue>(modname.as_str()) {
                if !matches!(cached, LuaValue::Nil) {
                    return Ok(cached);
                }
            }
            let rel_base = modname.replace('.', "/");
            let candidates = [
                (format!("{rel_base}.lua"), false),
                (format!("{rel_base}/init.lua"), false),
                (format!("code/{rel_base}.lua"), false),
                (format!("code/{rel_base}/init.lua"), false),
                (format!("{rel_base}.moon"), true),
                (format!("{rel_base}/init.moon"), true),
                (format!("code/{rel_base}.moon"), true),
                (format!("code/{rel_base}/init.moon"), true),
            ];
            for (rel, is_moon) in &candidates {
                let hit = if let Some(ref st) = stack_opt {
                    if st.contains(rel) {
                        Some((st.read_string(rel), format!("@{}/{rel}", st.plugin_name)))
                    } else {
                        None
                    }
                } else if let Some(ref ar) = archive_opt {
                    if ar.contains(rel) {
                        Some((ar.read_string(rel), format!("@{}/{rel}", ar.path.display())))
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some((src_res, chunk_name)) = hit {
                    let src = src_res.map_err(mlua::Error::RuntimeError)?;
                    let ret: LuaValue = if *is_moon {
                        let req_g: Function = lua.globals().get("require")?;
                        let ms: Table = req_g.call("moonscript.base")?;
                        let ls: Function = ms.get("loadstring")?;
                        let (fn_opt, err_opt): (Option<Function>, Option<String>) =
                            ls.call((src, chunk_name))?;
                        let func = fn_opt.ok_or_else(|| {
                            mlua::Error::RuntimeError(
                                err_opt.unwrap_or_else(|| "MoonScript compile error".into()),
                            )
                        })?;
                        func.set_environment(env_clone.clone())?;
                        func.call(())?
                    } else {
                        lua.load(&src)
                            .set_name(&chunk_name)
                            .set_environment(env_clone.clone())
                            .eval()?
                    };
                    let val = if matches!(ret, LuaValue::Nil) {
                        LuaValue::Boolean(true)
                    } else {
                        ret
                    };
                    loaded_tbl.set(modname.as_str(), val.clone())?;
                    return Ok(val);
                }
            }
            fallback_req.call::<LuaValue>(modname)
        })?;
        env.set("require", pak_req)?;
        Ok(())
    }

    pub fn exec_moon_file_for_plugin(&self, plugin_id: &str, path: &Path) -> Result<(), String> {
        let src = Self::read_plugin_source(path)?;
        let chunk_name = format!("@{}", path.display());
        let env = self.prepare_plugin_env(plugin_id, path)?;
        let ms = self.moonscript_table().map_err(|e| e.to_string())?;
        let loadstring: Function = ms.get("loadstring").map_err(|e| e.to_string())?;
        let (fn_opt, err_opt): (Option<Function>, Option<String>) = loadstring
            .call((src, chunk_name))
            .map_err(|e| e.to_string())?;
        match fn_opt {
            Some(func) => {
                func.set_environment(env.clone()).map_err(|e| e.to_string())?;
                let ret: LuaValue = func.call(()).map_err(|e| e.to_string())?;
                self.capture_main_deactivate_hook(plugin_id, &env, ret);
                Ok(())
            }
            None => Err(err_opt.unwrap_or_else(|| "Unknown MoonScript compile error".into())),
        }
    }

    pub fn exec_lua_file_for_plugin(&self, plugin_id: &str, path: &Path) -> Result<(), String> {
        let src = Self::read_plugin_source(path)?;
        let chunk_name = format!("@{}", path.display());
        let env = self.prepare_plugin_env(plugin_id, path)?;
        let ret: LuaValue = self
            .lua
            .load(&src)
            .set_name(&chunk_name)
            .set_environment(env.clone())
            .eval()
            .map_err(|e| e.to_string())?;
        self.capture_main_deactivate_hook(plugin_id, &env, ret);
        Ok(())
    }

    fn capture_main_deactivate_hook(&self, plugin_id: &str, env: &Table, ret: LuaValue) {
        let hook_fn: Option<Function> = match ret {
            LuaValue::Table(tbl) => tbl.get::<Function>("on_deactivate").ok(),
            _ => None,
        }
        .or_else(|| env.get::<Function>("on_deactivate").ok());
        if let Some(f) = hook_fn {
            if let Ok(key) = self.lua.create_registry_value(f) {
                if let Some(old_key) = self
                    .main_deactivate_hooks
                    .borrow_mut()
                    .insert(plugin_id.to_string(), key)
                {
                    let _ = self.lua.remove_registry_value(old_key);
                }
            }
        }
    }

    #[allow(dead_code)]
    pub fn exec_moon_file(&self, path: &Path) -> Result<(), String> {
        let src = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let chunk_name = format!("@{}", path.display());
        let ms = self.moonscript_table().map_err(|e| e.to_string())?;
        let loadstring: Function = ms.get("loadstring").map_err(|e| e.to_string())?;
        let (fn_opt, err_opt): (Option<Function>, Option<String>) = loadstring
            .call((src, chunk_name))
            .map_err(|e| e.to_string())?;
        match fn_opt {
            Some(func) => func.call::<()>(()).map_err(|e| e.to_string()),
            None => Err(err_opt.unwrap_or_else(|| "Unknown MoonScript compile error".into())),
        }
    }

    #[allow(dead_code)]
    pub fn exec_lua_file(&self, path: &Path) -> Result<(), String> {
        let src = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let chunk_name = format!("@{}", path.display());
        self.lua
            .load(&src)
            .set_name(&chunk_name)
            .exec()
            .map_err(|e| e.to_string())
    }

    pub fn collect_plugin_bindings(&self) -> HashMap<String, String> {
        let mut map = HashMap::new();
        let Ok(pyro_tbl) = self.lua.globals().get::<Table>("pyro") else {
            return map;
        };
        let Ok(bindings) = pyro_tbl.get::<Table>("_bindings") else {
            return map;
        };
        for pair in bindings.pairs::<String, mlua::Value>() {
            if let Ok((chord, val)) = pair {
                match val {
                    mlua::Value::String(s) => {
                        if let Ok(cmd) = s.to_str() {
                            map.insert(chord, cmd.to_string());
                        }
                    }
                    mlua::Value::Function(_) => {
                        let cmd_name = format!("__lua_bind:{chord}");
                        if let Ok(cmds) = pyro_tbl.get::<Table>("_commands") {
                            let _ = cmds.set(cmd_name.as_str(), val);
                            map.insert(chord, cmd_name);
                        }
                    }
                    _ => {}
                }
            }
        }
        map
    }

    #[allow(dead_code)]
    pub fn compiled_plugin_count(&self) -> usize {
        self.compiled_plugin_count.get()
    }

    fn register_manifest_stubs(&self, manifest: &crate::plugin_manifest::PluginManifest) {
        let Ok(pyro_tbl) = self.lua.globals().get::<Table>("pyro") else {
            return;
        };
        if let Ok(meta) = pyro_tbl.get::<Table>("_command_meta") {
            for cmd in &manifest.commands {
                if let Ok(info) = self.lua.create_table() {
                    let _ = info.set("id", cmd.id.as_str());
                    let _ = info.set("desc", cmd.desc.as_str());
                    let _ = info.set("plugin_id", manifest.name.as_str());
                    let _ = meta.set(cmd.id.as_str(), info);
                }
            }
        }
        if let Ok(bindings) = pyro_tbl.get::<Table>("_bindings") {
            for cmd in &manifest.commands {
                if let Some(dk) = &cmd.default_key {
                    let _ = bindings.set(dk.to_ascii_lowercase(), cmd.id.as_str());
                }
            }
        }
    }

    fn activate_lazy_plugin_at(
        &self,
        idx: usize,
        deferred_command: Option<&str>,
    ) -> Result<bool, String> {
        let (plugin_name, version, vm_target, dir, entry_path, is_moon, pnt_entry, origin, perms) = {
            let mut lp = self.lazy_plugins.borrow_mut();
            let Some(entry) = lp.get_mut(idx) else {
                return Ok(true);
            };
            if entry.activated {
                return Ok(true);
            }
            if self.needs_high_risk_approval(&entry.manifest.name, entry.origin, &entry.manifest.permissions) {
                let mut q = self.pending_permission_requests.borrow_mut();
                if !q.iter().any(|r| r.plugin_id == entry.manifest.name) {
                    q.push_back(PendingPermissionRequest {
                        plugin_id: entry.manifest.name.clone(),
                        version: entry.manifest.version.clone(),
                        permissions: entry.manifest.permissions.clone(),
                        deferred_command: deferred_command.map(|s| s.to_string()),
                    });
                }
                return Ok(false);
            }
            entry.activated = true;
            (
                entry.manifest.name.clone(),
                entry.manifest.version.clone(),
                entry.manifest.vm.clone(),
                entry.dir.clone(),
                entry.entry_path.clone(),
                entry.is_moon,
                entry.manifest.pnt_entry.clone(),
                entry.origin,
                entry.manifest.permissions.clone(),
            )
        };
        let _ = version;
        self.plugin_permissions
            .borrow_mut()
            .insert(plugin_name.clone(), (origin, perms.clone()));
        if perms.fs {
            self.mark_plugin_fs_allowed(&plugin_name);
        }

        let _ = self.set_current_plugin(Some(&plugin_name));
        self.compiled_plugin_count.set(self.compiled_plugin_count.get() + 1);

        let mut res = Ok(());
        if vm_target == "main" || vm_target == "both" {
            res = if is_moon {
                self.exec_moon_file_for_plugin(&plugin_name, &entry_path)
            } else {
                self.exec_lua_file_for_plugin(&plugin_name, &entry_path)
            };
        }
        if res.is_ok() && (vm_target == "pnt" || vm_target == "both") {
            let pnt_path = pnt_entry
                .as_ref()
                .map(|p| dir.join(p))
                .unwrap_or_else(|| entry_path.clone());
            let pnt_is_moon = pnt_path
                .extension()
                .and_then(|s| s.to_str())
                .map(|s| s.eq_ignore_ascii_case("moon"))
                .unwrap_or(true);
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            self.pnt.borrow_mut().ensure_pnt().send_cmd(PntCommand::LoadPlugin {
                plugin_id: plugin_name.clone(),
                dir: dir.clone(),
                entry_path: pnt_path,
                is_moon: pnt_is_moon,
                origin,
                permissions: perms,
                ack: Some(tx),
            });
            if let Ok(pnt_res) = rx.recv() {
                res = pnt_res;
            }
        }
        let _ = self.set_current_plugin(None);
        res.map(|()| true)
    }

    fn matches_lazy_command(e: &LazyPluginEntry, cmd_id: &str) -> bool {
        !e.activated
            && (e.manifest.activation.on_command.iter().any(|c| c == cmd_id)
                || e.manifest.commands.iter().any(|c| c.id == cmd_id))
    }

    fn matches_lazy_event(e: &LazyPluginEntry, event: &str, arg: Option<&str>) -> bool {
        if e.activated {
            return false;
        }
        if e.manifest.activation.on_event.iter().any(|ev| ev == event) {
            return true;
        }
        if event == "on_filetype" {
            if let Some(ft) = arg {
                return e
                    .manifest
                    .activation
                    .on_filetype
                    .iter()
                    .any(|f| f.eq_ignore_ascii_case(ft));
            }
        }
        if event == "on_key" {
            if let Some(k) = arg {
                return e
                    .manifest
                    .activation
                    .on_key
                    .iter()
                    .any(|ak| ak.eq_ignore_ascii_case(k));
            }
        }
        false
    }

    fn activate_for_command(&self, cmd_id: &str) -> Result<bool, String> {
        let indices: Vec<usize> = {
            let lp = self.lazy_plugins.borrow();
            if !lp.iter().any(|e| Self::matches_lazy_command(e, cmd_id)) {
                return Ok(true);
            }
            lp.iter()
                .enumerate()
                .filter(|(_, e)| Self::matches_lazy_command(e, cmd_id))
                .map(|(i, _)| i)
                .collect()
        };
        let mut all_active = true;
        for idx in indices {
            if !self.activate_lazy_plugin_at(idx, Some(cmd_id))? {
                all_active = false;
            }
        }
        Ok(all_active)
    }

    fn activate_for_event(&self, event: &str, arg: Option<&str>) {
        let indices: Vec<usize> = {
            let lp = self.lazy_plugins.borrow();
            if !lp.iter().any(|e| Self::matches_lazy_event(e, event, arg)) {
                return;
            }
            lp.iter()
                .enumerate()
                .filter(|(_, e)| Self::matches_lazy_event(e, event, arg))
                .map(|(i, _)| i)
                .collect()
        };
        for idx in indices {
            if let Err(e) = self.activate_lazy_plugin_at(idx, None) {
                crate::console::log_stderr(format!("[pyro-plugin] lazy activation error on '{event}': {e}"));
            }
        }
    }

    pub fn run_command(&self, name: &str) -> Result<bool, String> {
        if !self.activate_for_command(name)? {
            return Ok(false);
        }
        let pyro_tbl: Table = self
            .lua
            .globals()
            .get("pyro")
            .map_err(|e| e.to_string())?;
        let cmds: Table = pyro_tbl.get("_commands").map_err(|e| e.to_string())?;
        if let Ok(func) = cmds.get::<Function>(name) {
            let cmd_plugin = pyro_tbl
                .get::<Table>("_command_meta")
                .ok()
                .and_then(|m| m.get::<Table>(name).ok())
                .and_then(|info| info.get::<Option<String>>("plugin_id").ok().flatten());
            let res = with_plugin_scope(&self.lua, cmd_plugin.as_deref(), || {
                func.call::<()>(()).map_err(|e| e.to_string())
            });
            self.drain_pending_deactivates();
            res?;
            return Ok(true);
        }
        Ok(false)
    }

    pub fn has_filetype_handler(&self, ext: &str) -> bool {
        self.lazy_plugins.borrow().iter().any(|e| {
            e.manifest
                .activation
                .on_filetype
                .iter()
                .any(|f| f.eq_ignore_ascii_case(ext))
        })
    }

    /// Emit `on_filetype(ext, full_path)` and lazily activate any plugin
    /// declaring `activation.on_filetype` for `path`'s extension.
    /// Returns `true` when at least one filetype handler matched so callers
    /// can skip UTF-8 text opening and suppress binary-file errors.
    pub fn emit_filetype_open(&self, path: &Path) -> bool {
        let Some(ext) = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
        else {
            return false;
        };
        if !self.has_filetype_handler(&ext) {
            return false;
        }
        self.activate_for_event("on_filetype", Some(&ext));
        let path_str = path.to_string_lossy().into_owned();
        if let Ok(pyro_tbl) = self.lua.globals().get::<Table>("pyro") {
            if let Ok(emit_fn) = pyro_tbl.get::<Function>("emit") {
                let _ = emit_fn.call::<()>(("on_filetype", ext.as_str(), path_str.as_str()));
            }
        }
        true
    }

    pub fn emit_event(&self, event: &str, arg: Option<&str>) {
        self.activate_for_event(event, arg);
        let Ok(pyro_tbl) = self.lua.globals().get::<Table>("pyro") else {
            return;
        };
        let Ok(emit_fn) = pyro_tbl.get::<Function>("emit") else {
            return;
        };
        let _ = match arg {
            Some(a) => emit_fn.call::<()>((event, a)),
            None => emit_fn.call::<()>(event),
        };
    }

    pub fn drain_pending_alerts(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        let Ok(pyro_tbl) = self.lua.globals().get::<Table>("pyro") else {
            return out;
        };
        let Ok(alerts) = pyro_tbl.get::<Table>("_pending_alerts") else {
            return out;
        };
        if alerts.raw_len() == 0 {
            return out;
        }
        for item in alerts.sequence_values::<Table>().flatten() {
            if let (Ok(t), Ok(b)) = (item.get::<String>("title"), item.get::<String>("body")) {
                out.push((t, b));
            }
        }
        let _ = pyro_tbl.set("_pending_alerts", self.lua.create_table().unwrap());
        out
    }

    fn eval_table(&self, code: &str, is_moon: bool, chunk_name: &str) -> LuaResult<Table> {
        if !is_moon {
            return self.lua.load(code).set_name(chunk_name).eval();
        }
        let ms = self.moonscript_table()?;
        let loadstring: Function = ms.get("loadstring")?;
        let (fn_opt, err_opt): (Option<Function>, Option<String>) =
            loadstring.call((code, chunk_name))?;
        match fn_opt {
            Some(func) => func.call::<Table>(()),
            None => Err(mlua::Error::RuntimeError(
                err_opt.unwrap_or_else(|| "MoonScript compile error".into()),
            )),
        }
    }

    pub fn load_ui_theme(&self, name: &str, themes_dir: &Path, plugins_dir: &Path) -> crate::theme::UiTheme {
        let mut out = crate::theme::UiTheme::pyro_dark();
        let entries = crate::theme::discover_ui_themes(themes_dir, plugins_dir);
        let Some(entry) = entries.into_iter().find(|e| e.name.eq_ignore_ascii_case(name)) else {
            return out;
        };
        let Some(path) = entry.path else {
            return out;
        };
        let Ok(code) = std::fs::read_to_string(&path) else {
            return out;
        };
        let Ok(tbl) = self.eval_table(&code, true, "@pyro_theme") else {
            return out;
        };
        if let Ok(n) = tbl.get::<String>("name") {
            if !n.trim().is_empty() {
                out.name = n;
            }
        }
        if let Ok(cs) = tbl.get::<String>("default_color_scheme") {
            if !cs.trim().is_empty() {
                out.default_color_scheme = Some(cs);
            }
        }
        if let Ok(ui) = tbl.get::<Table>("ui") {
            let apply_rgba = |key: &str, dst: &mut [f32; 4]| {
                if let Ok(hex) = ui.get::<String>(key) {
                    if let Some(c) = crate::theme::parse_hex_rgba(&hex) {
                        *dst = c;
                    }
                }
            };
            apply_rgba("menu_bar_bg", &mut out.menu_bar_bg);
            apply_rgba("tab_bar_bg", &mut out.tab_bar_bg);
            apply_rgba("tab_active_bg", &mut out.tab_active_bg);
            apply_rgba("tab_inactive_bg", &mut out.tab_inactive_bg);
            apply_rgba("sidebar_bg", &mut out.sidebar_bg);
            apply_rgba("status_bar_bg", &mut out.status_bar_bg);
            apply_rgba("modal_bg", &mut out.modal_bg);
            apply_rgba("modal_border", &mut out.modal_border);
            apply_rgba("hover_bg", &mut out.hover_bg);
            apply_rgba("accent", &mut out.accent);
            if let Ok(hex) = ui.get::<String>("text_primary") {
                if let Some(c) = crate::theme::parse_hex_text_color(&hex) {
                    out.text_primary = c;
                }
            }
            if let Ok(hex) = ui.get::<String>("text_muted") {
                if let Some(c) = crate::theme::parse_hex_text_color(&hex) {
                    out.text_muted = c;
                }
            }
        }
        out
    }

    pub fn load_config(&self, code: &str, is_moon: bool) -> LuaResult<PyroConfig> {
        let tbl: Table = self.eval_table(code, is_moon, "@pyro_settings")?;
        let mut cfg = PyroConfig::default();
        if let Ok(v) = tbl.get::<String>("font_family") {
            if !v.trim().is_empty() {
                cfg.font_family = v;
            }
        }
        if let Ok(v) = tbl.get::<f32>("font_size") {
            cfg.font_size = v.clamp(8.0, 48.0);
        }
        if let Ok(v) = tbl.get::<f32>("line_height") {
            cfg.line_height = v.clamp(12.0, 72.0);
        }
        if let Ok(v) = tbl.get::<usize>("tab_size") {
            cfg.tab_size = v.clamp(1, 16);
        }
        if let Ok(v) = tbl.get::<bool>("show_line_numbers") {
            cfg.show_line_numbers = v;
        }
        if let Ok(v) = tbl.get::<bool>("show_menu_bar") {
            cfg.show_menu_bar = v;
        }
        if let Ok(v) = tbl.get::<bool>("show_sidebar") {
            cfg.show_sidebar = v;
        }
        if let Ok(v) = tbl.get::<bool>("word_wrap") {
            cfg.word_wrap = v;
        }
        if let Ok(v) = tbl.get::<bool>("check_update_on_startup") {
            cfg.check_update_on_startup = v;
        }
        if let Ok(v) = tbl.get::<u64>("plugin_index_ttl_hours") {
            cfg.plugin_index_ttl_hours = v.max(1);
        }
        if let Ok(v) = tbl.get::<bool>("plugin_auto_update") {
            cfg.plugin_auto_update = v;
        }
        if let Ok(channels_tbl) = tbl.get::<Table>("plugin_indexes") {
            let mut channels = Vec::new();
            for item in channels_tbl.sequence_values::<Table>() {
                if let Ok(ch) = item {
                    let name = ch.get::<String>("name").unwrap_or_default();
                    let url = ch.get::<String>("url").unwrap_or_default();
                    let pubkey = ch.get::<Option<String>>("pubkey").ok().flatten().filter(|s| !s.trim().is_empty());
                    let allow_unsigned = ch.get::<bool>("allow_unsigned").unwrap_or(false);
                    if !name.trim().is_empty() && !url.trim().is_empty() {
                        channels.push(crate::config::PluginIndexChannel {
                            name,
                            url,
                            pubkey,
                            allow_unsigned,
                        });
                    }
                }
            }
            cfg.plugin_indexes = channels;
        }
        if let Ok(v) = tbl.get::<String>("color_scheme") {
            if !v.trim().is_empty() {
                cfg.color_scheme = v;
            }
        }
        if let Ok(v) = tbl.get::<String>("theme") {
            if !v.trim().is_empty() {
                cfg.theme = v;
            }
        }
        if let (Ok(r), Ok(g), Ok(b)) = (
            tbl.get::<f64>("bg_r"),
            tbl.get::<f64>("bg_g"),
            tbl.get::<f64>("bg_b"),
        ) {
            cfg.bg_color = [r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0)];
        }
        if let (Ok(r), Ok(g), Ok(b)) = (
            tbl.get::<f32>("cursor_r"),
            tbl.get::<f32>("cursor_g"),
            tbl.get::<f32>("cursor_b"),
        ) {
            cfg.cursor_color = [r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0)];
        }
        if let Ok(pnt_tbl) = tbl.get::<Table>("pnt") {
            if let Ok(b_tbl) = pnt_tbl.get::<Table>("budget") {
                if let Ok(v) = b_tbl.get::<u64>("soft_ms") {
                    cfg.pnt.soft_ms = v;
                }
                if let Ok(v) = b_tbl.get::<u64>("hard_ms") {
                    cfg.pnt.hard_ms = v;
                }
            }
            if let Ok(s_tbl) = pnt_tbl.get::<Table>("strikes") {
                if let Ok(v) = s_tbl.get::<u64>("window_s") {
                    cfg.pnt.window_s = v;
                }
                if let Ok(v) = s_tbl.get::<usize>("warn") {
                    cfg.pnt.warn = v;
                }
                if let Ok(v) = s_tbl.get::<usize>("suspend") {
                    cfg.pnt.suspend = v;
                }
            }
        }
        Ok(cfg)
    }

    pub fn load_keybindings(&self, code: &str, is_moon: bool) -> LuaResult<HashMap<String, String>> {
        let tbl: Table = self.eval_table(code, is_moon, "@pyro_keybindings")?;
        let mut map = HashMap::new();
        for pair in tbl.pairs::<String, String>() {
            let (k, v) = pair?;
            map.insert(k.to_ascii_lowercase(), v);
        }
        Ok(map)
    }

    pub fn load_project(&self, code: &str, is_moon: bool) -> LuaResult<ProjectConfig> {
        let tbl: Table = self.eval_table(code, is_moon, "@pyro_project")?;
        let mut proj = ProjectConfig::default();
        if let Ok(folders_tbl) = tbl.get::<Table>("folders") {
            proj.folders.clear();
            for item in folders_tbl.sequence_values::<String>() {
                proj.folders.push(PathBuf::from(item?));
            }
        }
        if let Ok(ex_tbl) = tbl.get::<Table>("folder_exclude_patterns") {
            proj.folder_exclude_patterns.clear();
            for item in ex_tbl.sequence_values::<String>() {
                proj.folder_exclude_patterns.push(item?);
            }
        }
        if let Ok(ex_tbl) = tbl.get::<Table>("file_exclude_patterns") {
            proj.file_exclude_patterns.clear();
            for item in ex_tbl.sequence_values::<String>() {
                proj.file_exclude_patterns.push(item?);
            }
        }
        Ok(proj)
    }

    pub fn load_session(&self, code: &str) -> LuaResult<SessionState> {
        let tbl: Table = self.lua.load(code).eval()?;
        let mut state = SessionState::default();
        if let Ok(active) = tbl.get::<usize>("active_tab") {
            state.active_tab = active;
        }
        if let Ok(dir) = tbl.get::<String>("last_dir") {
            state.last_dir = Some(dir);
        }
        if let Ok(pf) = tbl.get::<String>("project_file") {
            state.project_file = Some(pf);
        }
        if let Ok(folders_tbl) = tbl.get::<Table>("folders") {
            for item in folders_tbl.sequence_values::<String>() {
                state.folders.push(item?);
            }
        }
        if let Ok(recent_tbl) = tbl.get::<Table>("recent_files") {
            for item in recent_tbl.sequence_values::<String>() {
                state.recent_files.push(item?);
            }
        }
        if let Ok(tabs_tbl) = tbl.get::<Table>("tabs") {
            for item in tabs_tbl.sequence_values::<Table>() {
                let t = item?;
                let path = t.get::<String>("path").ok();
                let dirty = t.get::<bool>("dirty").unwrap_or(false);
                let cursor_line = t.get::<usize>("cursor_line").unwrap_or(0);
                let cursor_col = t.get::<usize>("cursor_col").unwrap_or(0);
                let content = t.get::<String>("content").ok();
                state.tabs.push(crate::config::SessionTab {
                    path,
                    dirty,
                    cursor_line,
                    cursor_col,
                    content,
                });
            }
        }
        Ok(state)
    }

    pub fn dispatch_tui_key(
        &self,
        tui: &Rc<RefCell<PopupTui>>,
        key: &str,
        text: Option<&str>,
        ctrl: bool,
        shift: bool,
        alt: bool,
    ) {
        // Extract Lua callback without holding a borrow across Lua execution
        let (func_opt, owner_opt): (Option<Function>, Option<String>) = {
            let t = tui.borrow();
            (
                t.on_key_cb
                    .as_ref()
                    .and_then(|rk| self.lua.registry_value::<Function>(rk).ok()),
                t.owner_plugin.clone(),
            )
        };
        let Some(func) = func_opt else {
            return;
        };
        if let Ok(ev) = self.lua.create_table() {
            let _ = ev.set("key", key);
            if let Some(txt) = text {
                let _ = ev.set("text", txt);
            }
            let _ = ev.set("ctrl", ctrl);
            let _ = ev.set("shift", shift);
            let _ = ev.set("alt", alt);
            let call_res = with_plugin_scope(&self.lua, owner_opt.as_deref(), || {
                func.call::<()>(ev)
            });
            if let Err(e) = call_res {
                if let Ok(pyro) = self.lua.globals().get::<Table>("pyro") {
                    if let Ok(alert) = pyro.get::<Function>("alert") {
                        let _ = alert.call::<()>(("TUI Plugin Error", e.to_string()));
                    }
                }
            }
        }
    }

    fn mouse_event_table(&self, ev: &crate::tui_mouse::MouseEvent) -> LuaResult<Table> {
        let t = self.lua.create_table()?;
        t.set("type", ev.kind.as_str())?;
        t.set("col", ev.col)?;
        t.set("row", ev.row)?;
        if let Some(b) = ev.button {
            t.set("button", b.as_str())?;
        }
        if let Some((px_x, px_y)) = ev.px {
            t.set("px_x", px_x)?;
            t.set("px_y", px_y)?;
        }
        if ev.kind == crate::tui_mouse::MouseKind::Wheel {
            t.set("dx", ev.dx)?;
            t.set("dy", ev.dy)?;
        }
        t.set("shift", ev.mods.shift)?;
        t.set("ctrl", ev.mods.ctrl)?;
        t.set("alt", ev.mods.alt)?;
        Ok(t)
    }

    /// tui-mouse: does the Popup TUI have an `on_mouse` subscriber? (the
    /// whole routing cost of an unsubscribed popup: this nil check.)
    pub fn tui_has_mouse(&self, tui: &Rc<RefCell<PopupTui>>) -> bool {
        tui.borrow().on_mouse_cb.is_some()
    }

    /// tui-mouse: deliver one event to the Popup TUI's `on_mouse(ev)`. Errors
    /// surface once per session (stderr + alert); the session survives.
    pub fn dispatch_tui_mouse(&self, tui: &Rc<RefCell<PopupTui>>, ev: &crate::tui_mouse::MouseEvent) {
        let (func_opt, owner_opt): (Option<Function>, Option<String>) = {
            let t = tui.borrow();
            (
                t.on_mouse_cb
                    .as_ref()
                    .and_then(|rk| self.lua.registry_value::<Function>(rk).ok()),
                t.owner_plugin.clone(),
            )
        };
        let Some(func) = func_opt else {
            return;
        };
        let Ok(tbl) = self.mouse_event_table(ev) else {
            return;
        };
        let call_res = with_plugin_scope(&self.lua, owner_opt.as_deref(), || {
            func.call::<()>(tbl)
        });
        if let Err(e) = call_res {
            crate::console::log_stderr(format!("[pyro.tui] on_mouse error: {e}"));
            let first = {
                let mut t = tui.borrow_mut();
                let first = !t.mouse_err_reported;
                t.mouse_err_reported = true;
                first
            };
            if first {
                if let Ok(pyro) = self.lua.globals().get::<Table>("pyro") {
                    if let Ok(alert) = pyro.get::<Function>("alert") {
                        let _ = alert.call::<()>(("TUI Plugin Error", e.to_string()));
                    }
                }
            }
        }
    }

    /// tui-mouse: does this Workarea TUI tab (callbacks keyed by TAB id)
    /// have an `on_mouse` subscriber?
    pub fn term_has_mouse(&self, tab_id: usize) -> bool {
        self.workarea_callbacks
            .borrow()
            .get(&tab_id)
            .is_some_and(|c| c.on_mouse.is_some())
    }

    /// tui-mouse: did this Workarea TUI tab opt into hover (`move`/`leave`)?
    pub fn term_has_hover(&self, tab_id: usize) -> bool {
        self.workarea_callbacks
            .borrow()
            .get(&tab_id)
            .is_some_and(|c| c.on_mouse.is_some() && c.mouse_hover)
    }

    #[allow(dead_code)]
    pub fn term_cursor_spec(&self, tab_id: usize) -> Option<crate::cursor_api::CursorSpec> {
        self.term_cursors.borrow().get(&tab_id).cloned()
    }

    #[allow(dead_code)]
    pub fn popup_cursor_spec(&self, popup_id: usize) -> Option<crate::cursor_api::CursorSpec> {
        self.popup_cursors.borrow().get(&popup_id).cloned()
    }

    /// Resolve cursor spec for the active singleton Popup TUI regardless of
    /// whether the plugin passed popup_id 0, 1, or another id.
    #[allow(dead_code)]
    pub fn active_popup_cursor_spec(&self) -> Option<crate::cursor_api::CursorSpec> {
        let map = self.popup_cursors.borrow();
        if let Some(spec) = map.get(&0) {
            return Some(spec.clone());
        }
        map.iter().min_by_key(|(id, _)| **id).map(|(_, spec)| spec.clone())
    }

    #[allow(dead_code)]
    pub fn cursor_cache_generation(&self) -> u64 {
        self.cursor_cache.borrow().generation()
    }

    #[allow(dead_code)]
    pub fn clear_term_cursor(&self, tab_id: usize) {
        if self.term_cursors.borrow_mut().remove(&tab_id).is_some() {
            self.cursor_cache.borrow_mut().bump_generation();
        }
    }

    #[allow(dead_code)]
    pub fn clear_popup_cursor(&self, popup_id: usize) {
        if self.popup_cursors.borrow_mut().remove(&popup_id).is_some() {
            self.cursor_cache.borrow_mut().bump_generation();
        }
    }

    #[allow(dead_code)]
    pub fn load_cursor_rgba(
        &self,
        path: &std::path::Path,
        hot_x: u16,
        hot_y: u16,
        size: Option<u32>,
        dpi_scale: f64,
        owner_plugin: Option<&str>,
    ) -> Result<crate::cursor_api::DecodedCursor, String> {
        self.cursor_cache
            .borrow_mut()
            .get_or_load(path, hot_x, hot_y, size, dpi_scale, owner_plugin)
    }

    /// Deliver one structured key event to `pyro.term.on_key` of tab `tab_id`.
    /// Uses the same event table shape as Popup TUI `on_key` (`key`, `text`,
    /// `ctrl`, `shift`, `alt`) plus `pressed`. Returns `true` when the callback
    /// returned `true` (consuming the key and suppressing byte encoding).
    pub fn dispatch_term_key(
        &self,
        tab_id: usize,
        key: &str,
        text: Option<&str>,
        ctrl: bool,
        shift: bool,
        alt: bool,
        pressed: bool,
    ) -> bool {
        let (func_opt, owner_opt): (Option<Function>, Option<String>) = {
            let map = self.workarea_callbacks.borrow();
            match map.get(&tab_id) {
                Some(c) => (
                    c.on_key
                        .as_ref()
                        .and_then(|rk| self.lua.registry_value::<Function>(rk).ok()),
                    c.owner_plugin.clone(),
                ),
                None => (None, None),
            }
        };
        let Some(func) = func_opt else {
            return false;
        };
        let Ok(ev) = self.lua.create_table() else {
            return false;
        };
        let _ = ev.set("key", key);
        if let Some(txt) = text {
            let _ = ev.set("text", txt);
        }
        let _ = ev.set("ctrl", ctrl);
        let _ = ev.set("shift", shift);
        let _ = ev.set("alt", alt);
        let _ = ev.set("pressed", pressed);
        let call_res = with_plugin_scope(&self.lua, owner_opt.as_deref(), || {
            func.call::<LuaValue>(ev)
        });
        match call_res {
            Ok(LuaValue::Boolean(true)) => true,
            Ok(_) => false,
            Err(e) => {
                crate::console::log_stderr(format!("[pyro.term] on_key error: {e}"));
                let first = self
                    .workarea_callbacks
                    .borrow_mut()
                    .get_mut(&tab_id)
                    .map(|c| {
                        let was = c.key_err_reported;
                        c.key_err_reported = true;
                        !was
                    })
                    .unwrap_or(false);
                if first {
                    if let Ok(pyro) = self.lua.globals().get::<Table>("pyro") {
                        if let Ok(alert) = pyro.get::<Function>("alert") {
                            let _ = alert.call::<()>(("TUI Plugin Error", e.to_string()));
                        }
                    }
                }
                false
            }
        }
    }

    /// tui-mouse: deliver one event to `pyro.term.on_mouse` of tab `tab_id`.
    pub fn emit_term_mouse(&self, tab_id: usize, ev: &crate::tui_mouse::MouseEvent) {
        let (func_opt, owner_opt) = {
            let map = self.workarea_callbacks.borrow();
            match map.get(&tab_id) {
                Some(c) => (
                    c.on_mouse
                        .as_ref()
                        .and_then(|k| self.lua.registry_value::<Function>(k).ok()),
                    c.owner_plugin.clone(),
                ),
                None => (None, None),
            }
        };
        let Some(func) = func_opt else {
            return;
        };
        let Ok(tbl) = self.mouse_event_table(ev) else {
            return;
        };
        let call_res = with_plugin_scope(&self.lua, owner_opt.as_deref(), || {
            func.call::<()>(tbl)
        });
        if let Err(e) = call_res {
            crate::console::log_stderr(format!("[pyro.term] on_mouse error: {e}"));
            let first = {
                let mut map = self.workarea_callbacks.borrow_mut();
                match map.get_mut(&tab_id) {
                    Some(c) => {
                        let first = !c.mouse_err_reported;
                        c.mouse_err_reported = true;
                        first
                    }
                    None => false,
                }
            };
            if first {
                if let Ok(pyro) = self.lua.globals().get::<Table>("pyro") {
                    if let Ok(alert) = pyro.get::<Function>("alert") {
                        let _ = alert.call::<()>(("TUI Plugin Error", e.to_string()));
                    }
                }
            }
        }
    }

    /// m2-05: The audit-table context id this Workarea TUI tab declared at
    /// creation time — `pyro.term.create` or its alias
    /// `pyro.tui.open { kind = "workarea" }` (F1 shows exactly that context's
    /// keys).
    pub fn term_context(&self, term_id: usize) -> Option<String> {
        self.workarea_callbacks.borrow().get(&term_id).and_then(|c| c.context.clone())
    }

    /// Number of pending main-VM TUI interval timers (event loop / diagnostics).
    #[allow(dead_code)] // diagnostics + targeted tests
    pub fn tui_timer_count(&self) -> usize {
        self.tui_timers.borrow().len()
    }

    /// Effective (clamped) interval of each pending TUI timer in milliseconds.
    #[allow(dead_code)] // diagnostics + targeted tests
    pub fn tui_timer_intervals_ms(&self) -> Vec<u64> {
        let mut v: Vec<u64> = self
            .tui_timers
            .borrow()
            .iter()
            .map(|t| t.interval.as_millis() as u64)
            .collect();
        v.sort_unstable();
        v
    }

    /// Earliest monotonic wake-up instant among pending TUI timers. The event
    /// loop uses this to `ControlFlow::WaitUntil`, so idle apps still sleep.
    pub fn next_tui_timer_due(&self) -> Option<Instant> {
        self.tui_timers.borrow().iter().map(|t| t.due).min()
    }

    /// Fires every due main-VM timer and returns how many callbacks ran.
    /// Contract:
    /// - TUI-scoped timers (`pyro.tui.set_interval`) are released, not fired,
    ///   when the TUI is not active — no stale callbacks survive a closed TUI.
    /// - App-scoped timers (`pyro.timer.after/every`) fire regardless of TUI
    ///   state; they end via one-shot fire, `pyro.timer.cancel`, or callback
    ///   error.
    /// - Repeating timers reschedule from the fire instant on the monotonic
    ///   clock; missed ticks coalesce into one, never a catch-up burst.
    ///   One-shots are dropped after a successful call.
    /// - A callback error is reported once (stderr + `pyro.alert`) and that
    ///   timer is cancelled; other timers keep running.
    /// - Re-entrant `set_interval`/`clear_interval`/`after`/`cancel` from
    ///   callbacks is safe.
    pub fn dispatch_tui_timers(&self, tui: &Rc<RefCell<PopupTui>>) -> usize {
        let now = Instant::now();
        let any_tui_active = tui.borrow().active || !self.workarea_callbacks.borrow().is_empty();
        let due: Vec<TuiTimer> = {
            let mut timers = self.tui_timers.borrow_mut();
            if timers.is_empty() {
                return 0;
            }
            let mut due = Vec::new();
            let mut keep = Vec::new();
            for t in timers.drain(..) {
                if t.tui_scoped && !any_tui_active {
                    crate::console::log_stderr(format!(
                        "[pyro-plugin:{}] dropped tui_scoped timer (id={}): no active popup or workarea TUI",
                        t.plugin_id, t.id
                    ));
                    let _ = self.lua.remove_registry_value(t.cb);
                } else if t.due <= now {
                    due.push(t);
                } else {
                    keep.push(t);
                }
            }
            timers.extend(keep);
            due
        };
        if due.is_empty() {
            return 0;
        }
        let mut fired = 0usize;
        for mut t in due {
            // The TUI (popup or workarea) may have closed inside an earlier callback this round.
            if t.tui_scoped && !(tui.borrow().active || !self.workarea_callbacks.borrow().is_empty()) {
                crate::console::log_stderr(format!(
                    "[pyro-plugin:{}] dropped tui_scoped timer (id={}): no active popup or workarea TUI",
                    t.plugin_id, t.id
                ));
                let _ = self.lua.remove_registry_value(t.cb);
                continue;
            }
            match self.lua.registry_value::<Function>(&t.cb) {
                Ok(f) => {
                    fired += 1;
                    let owner = if t.plugin_id.is_empty() || t.plugin_id == "user" {
                        None
                    } else {
                        Some(t.plugin_id.as_str())
                    };
                    let call_res = with_plugin_scope(&self.lua, owner, || f.call::<()>(()));
                    if let Err(e) = call_res {
                        crate::console::log_stderr(format!("[pyro-plugin:{}] tui timer callback error:\n{e}", t.plugin_id));
                        if let Ok(pyro) = self.lua.globals().get::<Table>("pyro") {
                            if let Ok(alert) = pyro.get::<Function>("alert") {
                                let _ = alert.call::<()>((
                                    "TUI Timer Error",
                                    format!("[{}] timer callback stopped: {}", t.plugin_id, e),
                                ));
                            }
                        }
                        // Stop on error: one report, then cancelled.
                        let _ = self.lua.remove_registry_value(t.cb);
                    } else if t.repeating {
                        t.due = Instant::now() + t.interval;
                        self.tui_timers.borrow_mut().push(t);
                    } else {
                        // One-shot (`pyro.timer.after`): done after a clean call.
                        let _ = self.lua.remove_registry_value(t.cb);
                    }
                }
                Err(_) => {
                    let _ = self.lua.remove_registry_value(t.cb);
                }
            }
        }
        self.lua.expire_registry_values();
        fired
    }
}

fn clean_display_path(p: &Path) -> String {
    let s = p.to_string_lossy();
    #[cfg(target_os = "windows")]
    {
        if let Some(stripped) = s.strip_prefix(r"\\?\") {
            return stripped.to_string();
        }
    }
    s.into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{DEFAULT_KEYBINDINGS_MOON, DEFAULT_SETTINGS_MOON};
    use std::cell::Cell;

    #[test]
    fn test_moonscript_settings_and_keybindings_load() {
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg_rc = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg_rc, reload_flag, tui).expect("LuaVm::new must succeed");
        let cfg = vm.load_config(DEFAULT_SETTINGS_MOON, true).expect("MoonScript settings must load");
        assert_eq!(cfg.tab_size, 4);
        assert_eq!(cfg.font_size, 16.0);
        assert!(cfg.word_wrap);
        let kb = vm.load_keybindings(DEFAULT_KEYBINDINGS_MOON, true).expect("MoonScript keybindings must load");
        assert_eq!(kb.get("ctrl+f").map(String::as_str), Some("find"));
        assert_eq!(kb.get("ctrl+h").map(String::as_str), Some("replace"));
        assert_eq!(kb.get("ctrl+z").map(String::as_str), Some("undo"));
    }

    #[test]
    fn test_session_serialize_parse_roundtrip() {
        // ed-10: the EXACT text a running editor writes (config::session_file_text)
        // must re-parse through load_session into an equal SessionState — this is
        // the bytes a restart restores unsaved buffers from.
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        let nasty = "say \"hi\"\t\\nope\\\r\nsecond \u{1} line\n한글 \u{1F389} end";
        let state = crate::config::SessionState {
            active_tab: 1,
            last_dir: Some("/tmp".into()),
            project_file: Some("/tmp/proj \\ \"x\".pyro-project".into()),
            folders: vec!["/tmp/a".into(), "/tmp/b b".into()],
            recent_files: vec!["/tmp/b b/x.rs".into(), "C:\\we\"ird.txt".into()],
            tabs: vec![
                crate::config::SessionTab {
                    path: Some("/tmp/n\u{e9}st\tname.txt".into()),
                    dirty: true,
                    cursor_line: 3,
                    cursor_col: 7,
                    content: Some(nasty.to_string()),
                },
                crate::config::SessionTab {
                    path: Some("/tmp/clean.txt".into()),
                    dirty: false,
                    cursor_line: 0,
                    cursor_col: 0,
                    content: None,
                },
                crate::config::SessionTab {
                    path: None,
                    dirty: true,
                    cursor_line: 0,
                    cursor_col: 4,
                    content: Some("untitled".into()),
                },
            ],
        };
        let text = crate::config::session_file_text(&state);
        // A content string must never smuggle raw newlines/quotes into the file.
        assert!(!text.contains("say \"hi\""), "content must stay escaped");
        assert!(!text.contains("\u{1}"), "control bytes must be escaped");
        let back = vm.load_session(&text).expect("session file must re-parse");
        assert_eq!(back.active_tab, 1);
        assert_eq!(back.last_dir.as_deref(), Some("/tmp"));
        assert_eq!(
            back.project_file.as_deref(),
            Some("/tmp/proj \\ \"x\".pyro-project")
        );
        assert_eq!(back.folders, state.folders);
        assert_eq!(back.recent_files, state.recent_files);
        assert_eq!(back.tabs.len(), 3);
        assert_eq!(back.tabs[0].path.as_deref(), Some("/tmp/n\u{e9}st\tname.txt"));
        assert!(back.tabs[0].dirty);
        assert_eq!((back.tabs[0].cursor_line, back.tabs[0].cursor_col), (3, 7));
        assert_eq!(back.tabs[0].content.as_deref().unwrap(), nasty);
        assert_eq!(back.tabs[1].content, None);
        assert!(!back.tabs[1].dirty);
        assert_eq!(back.tabs[2].path, None);
        assert_eq!(back.tabs[2].content.as_deref(), Some("untitled"));

        // Empty session (everything closed) must round-trip to an empty state.
        let empty = crate::config::SessionState::default();
        let back_empty = vm
            .load_session(&crate::config::session_file_text(&empty))
            .expect("empty session must parse");
        assert!(back_empty.tabs.is_empty() && back_empty.folders.is_empty());
    }

    #[test]
    fn test_pyro_buffer_and_view_lua_api() {
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        vm.lua
            .load(
                r#"
                pyro.buffer.insert("alpha  \n  beta ")
                assert(pyro.buffer.line_count() == 2)
                assert(pyro.buffer.trim_trailing_whitespace() == 2)
                pyro.buffer.set_cursor(1, 1)
                pyro.buffer.join_lines()
                assert(pyro.buffer.get_text() == "alpha beta")
                assert(pyro.buffer.undo() == true)
                assert(pyro.buffer.redo() == true)
                local sz = pyro.view.zoom_in()
                assert(sz == 17)
                assert(pyro.view.zoom_reset() == 16)
                assert(pyro.view.toggle_word_wrap() == false)
                assert(pyro.view.toggle_word_wrap() == true)
                -- PNT must remain lazy (inactive) during normal editor operations
                assert(pyro.net.is_active() == false)
            "#,
            )
            .exec()
            .expect("Lua API integration test must pass");
    }

    #[test]
    fn test_pnt_lazy_load_and_pubsub_dispatch() {
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        assert!(!vm.is_pnt_active(), "PNT must not spawn until pyro.net/bus is used");

        let woke = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let woke_c = woke.clone();
        vm.set_pnt_wake_callback(Arc::new(move || {
            woke_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }));

        vm.lua
            .load(
                r#"
                _received = {}
                _sub_id = pyro.bus.subscribe("quote.*", function(topic, val)
                    table.insert(_received, topic .. ":" .. tostring(val.price))
                end)
                pyro.bus.publish("quote.005930", { price = 75000 })
                pyro.bus.publish("quote.000660", { price = 180000 })
                pyro.bus.publish("other.ignored", { price = 1 })
                assert(pyro.net.is_active() == true)
            "#,
            )
            .exec()
            .unwrap();

        assert!(vm.is_pnt_active());
        // Wake coalescing: multiple publishes before drain trigger only 1 wake callback
        assert_eq!(woke.load(std::sync::atomic::Ordering::SeqCst), 1);

        let count = vm.dispatch_pnt_events();
        assert_eq!(count, 2);

        let out: String = vm
            .lua
            .load(r#"return table.concat(_received, ",")"#)
            .eval()
            .unwrap();
        assert_eq!(out, "quote.005930:75000,quote.000660:180000");
    }

    #[test]
    fn test_pnt_tcp_echo_with_moonscript_handler() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).is_ok() {
                    let reply = format!("ECHO:{}\n", line.trim());
                    let _ = stream.write_all(reply.as_bytes());
                }
            }
        });

        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        let code = format!(
            r#"
            _echo_msg = nil
            pyro.bus.subscribe("echo.reply", function(topic, val)
                _echo_msg = val.msg
            end)
            local handler_moon = [[
                return {{
                    on_connect: (conn_id, cfg) ->
                        pyro.net.send(conn_id, "hello_pnt\n")
                    on_receive: (conn_id, data, cfg) ->
                        pyro.bus.publish("echo.reply", {{ msg: data }})
                        pyro.net.close(conn_id)
                }}
            ]]
            pyro.net.connect({{
                host = "127.0.0.1",
                port = {port},
                framing = "line",
                lang = "moon",
                script = handler_moon,
            }})
        "#
        );
        vm.lua.load(&code).exec().unwrap();

        let start = std::time::Instant::now();
        let mut got: Option<String> = None;
        while start.elapsed() < std::time::Duration::from_secs(15) {
            vm.dispatch_pnt_events();
            let v: Option<String> = vm.lua.globals().get("_echo_msg").unwrap();
            if v.is_some() {
                got = v;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(got.as_deref(), Some("ECHO:hello_pnt"));
        let _ = server.join();
    }

    #[test]
    fn test_term_pane_open_and_id_tagged_routing() {
        // term-02b2: the app splits a tab's grid into panes but keeps ONE
        // callback table per tab. The plugin opts in with `on_pane_open`
        // (it must launch a PTY shell into the announced pane id) and then
        // routes input/resize/close events by the id tag they carry.
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws.clone(), cfg, reload_flag, tui.clone()).expect("LuaVm::new must succeed");

        let id: f64 = vm
            .lua
            .load(
                r#"
                _ev = {}
                local id = pyro.term.create({
                    title = "term-02b2",
                    cols = 80,
                    rows = 24,
                    on_input = function(tid, data) table.insert(_ev, "in:" .. tostring(tid) .. ":" .. #data) end,
                    on_resize = function(tid, c, r) table.insert(_ev, "rs:" .. tostring(tid) .. ":" .. c .. "x" .. r) end,
                    on_close = function(tid) table.insert(_ev, "close:" .. tostring(tid)) end,
                    on_pane_open = function(tid, c, r) table.insert(_ev, "open:" .. tostring(tid) .. ":" .. c .. "x" .. r) end,
                })
                return id
            "#,
            )
            .eval()
            .expect("term.create with on_pane_open");
        let tid = id as usize;
        assert!(vm.term_supports_panes(tid), "on_pane_open opts the tab into splits");
        assert!(!vm.term_supports_panes(tid + 77), "unknown tabs never split");

        // The group chord split a new pane (session 777) under this tab.
        assert!(vm.emit_term_pane_open(tid, 777, 40, 24));
        // Survivors were re-tiled: the app tags the resize with the PANE id.
        vm.emit_term_resize_as(tid, tid, 39, 24);
        // Bytes typed while the pane is focused carry the pane's id.
        vm.emit_term_input_as(tid, 777, b"ls\r");
        // The pane died; its PTY close is tagged, the tab's callback survives.
        vm.emit_term_pane_close(tid, 777);
        vm.emit_term_input_as(tid, tid, b"x");

        let seen: String = vm.lua.load("return table.concat(_ev, '|')").eval().unwrap();
        let t = tid.to_string();
        let expect =
            format!("open:777:40x24|rs:{t}:39x24|in:777:3|close:777|in:{t}:1");
        assert_eq!(seen, expect, "pane events tagged by id, callbacks registered under the tab");
    }

    #[test]
    fn test_pyro_term_lua_api() {
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws.clone(), cfg, reload_flag, tui.clone()).expect("LuaVm::new must succeed");

        vm.lua
            .load(
                r#"
                _term_events = {}
                local id = pyro.term.create({
                    title = "ssh:prod",
                    cols = 100,
                    rows = 30,
                    on_input = function(tid, data)
                        table.insert(_term_events, "in:" .. tostring(tid) .. ":" .. data)
                    end,
                    on_resize = function(tid, c, r)
                        table.insert(_term_events, "resize:" .. tostring(tid) .. ":" .. c .. "x" .. r)
                    end,
                    on_close = function(tid)
                        table.insert(_term_events, "close:" .. tostring(tid))
                    end,
                })
                _tid = id
                assert(type(id) == "number" and id > 0)
                pyro.term.write(id, "\x1b[32mhello\x1b[0m\r\n")
                pyro.term.set_title(id, "ssh:staging")
                local lst = pyro.term.list()
                assert(#lst == 1)
                assert(lst[1].id == id)
                assert(lst[1].title == "ssh:staging")
                assert(lst[1].cols == 100 and lst[1].rows == 30)
                "#,
            )
            .exec()
            .expect("pyro.term Lua API test must succeed");

        let tid: usize = vm.lua.globals().get("_tid").unwrap();
        {
            let ws_ref = ws.borrow();
            let term = ws_ref.active_terminal().expect("active terminal should exist");
            assert_eq!(term.id, tid);
            assert_eq!(term.title, "ssh:staging");
            let row0: String = term.visible_row(0).unwrap().iter().take(5).map(|c| c.ch).collect();
            assert_eq!(row0, "hello");
        }

        vm.lua
            .load("pyro.term.clear(_tid)")
            .exec()
            .expect("pyro.term.clear must succeed");
        {
            let ws_ref = ws.borrow();
            let term = ws_ref.active_terminal().expect("active terminal should exist");
            let row0: String = term.visible_row(0).unwrap().iter().take(5).map(|c| c.ch).collect();
            assert_eq!(row0, "     ");
            assert_eq!(term.cursor_row, 0);
            assert_eq!(term.cursor_col, 0);
        }

        vm.emit_term_input(tid, b"ls\r");
        vm.emit_term_input(tid, "한글".as_bytes());
        vm.emit_term_resize(tid, 120, 40);
        vm.emit_term_close(tid);

        vm.lua
            .load(
                r#"
                assert(#_term_events == 4)
                assert(_term_events[1] == "in:" .. tostring(_tid) .. ":ls\r")
                assert(_term_events[2] == "in:" .. tostring(_tid) .. ":한글")
                assert(_term_events[3] == "resize:" .. tostring(_tid) .. ":120x40")
                assert(_term_events[4] == "close:" .. tostring(_tid))
                pyro.term.close(_tid)
                assert(#pyro.term.list() == 0)
                "#,
            )
            .exec()
            .expect("pyro.term callbacks and close must succeed");
    }

    #[test]
    fn test_term_close_request_gate() {
        // ssh-06: `on_close_request` lets a Workarea TUI plugin take over
        // the app's close decision (an SSH tab asks before killing a live
        // session). True = the plugin owns the decision; no handler or a
        // false return = the app closes the tab as before. A refused close
        // must NOT consume the gate: it fires again on the next attempt.
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws.clone(), cfg, reload_flag, tui.clone()).expect("LuaVm::new must succeed");

        vm.lua
            .load(
                r#"
                gated = pyro.term.create({ title = "ssh:live", cols = 80, rows = 24,
                    on_close_request = function(tid) asked = asked + 1 return true end })
                plain = pyro.term.create({ title = "buf", cols = 80, rows = 24 })
                refused = pyro.term.create({ title = "ssh:dead", cols = 80, rows = 24,
                    on_close_request = function(tid) return false end })
                asked = 0
                "#,
            )
            .exec()
            .expect("term.create gate test must succeed");
        vm.lua.load("asked = 0").exec().unwrap();
        let gated: usize = vm.lua.globals().get("gated").unwrap();
        let plain: usize = vm.lua.globals().get("plain").unwrap();
        let refused: usize = vm.lua.globals().get("refused").unwrap();

        assert!(vm.emit_term_close_request(gated), "handler true takes over");
        assert!(!vm.emit_term_close_request(plain), "no handler -> normal close");
        assert!(!vm.emit_term_close_request(refused), "handler false -> normal close");
        assert!(!vm.emit_term_close_request(999_999), "unknown id -> normal close");

        // A taken-over close leaves the tab AND its gate in place: closing is
        // the plugin's call (pyro.term.close), and Ctrl+W again asks again.
        assert!(vm.emit_term_close_request(gated), "gate survives a refused close");
        let asked: i64 = vm.lua.load("return asked").eval().unwrap();
        assert_eq!(asked, 2, "the plugin is asked exactly once per close attempt");
        assert_eq!(ws.borrow().terminals.len(), 3, "no close path may drop tabs itself");

        // The normal close path (on_close) still dispatches afterwards.
        vm.emit_term_close(gated);
        assert_eq!(ws.borrow().terminals.len(), 3, "emit_term_close only notifies");
    }

    #[test]
    fn test_workarea_last_tab_close_deactivates_and_reloads_fresh_state() {
        let dir = std::env::temp_dir().join(format!(
            "pyro_test_workarea_close_{}_{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let pdir = dir.join("stateful_game");
        std::fs::create_dir_all(&pdir).unwrap();
        std::fs::write(
            pdir.join("pyro-plugin.moon"),
            r#"{
  name: "stateful_game"
  version: "0.1.0"
  entry: "init.lua"
  vm: "main"
  activation: { on_command: { "stateful_game:play" } }
  commands: { { id: "stateful_game:play", desc: "Play" } }
}"#,
        )
        .unwrap();
        std::fs::write(
            pdir.join("init.lua"),
            r#"
_G.__LOAD_COUNT = (_G.__LOAD_COUNT or 0) + 1
_G.__ORDER = _G.__ORDER or {}
local score = 0
local tid = nil
function on_deactivate()
  table.insert(_G.__ORDER, "deactivate")
end
pyro.command("stateful_game:play", function()
  score = score + 10
  _G.__LAST_SCORE = score
  tid = pyro.term.create({
    title = "StatefulGame",
    cols = 40,
    rows = 12,
    on_input = function(id, data)
      if data == "quit" then
        pyro.term.close(id)
      else
        score = score + 5
        _G.__LAST_SCORE = score
      end
    end,
    on_close = function(id)
      table.insert(_G.__ORDER, "close")
    end,
  })
  _G.__LAST_TID = tid
end, "Play")
"#,
        )
        .unwrap();

        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws.clone(), cfg, reload_flag, tui).expect("LuaVm::new");
        vm.load_plugins_dir(&dir);

        // First launch: loads init.lua, score starts at 0 -> +10 = 10
        assert!(vm.run_command("stateful_game:play").unwrap());
        let tid1: usize = vm.lua.globals().get("__LAST_TID").unwrap();
        assert_eq!(vm.lua.globals().get::<i64>("__LOAD_COUNT").unwrap(), 1);
        assert_eq!(vm.lua.globals().get::<i64>("__LAST_SCORE").unwrap(), 10);
        assert!(vm.term_requires_close_confirm(tid1), "workarea tabs default to confirm_close=true");
        assert!(vm.has_workarea_tabs_for("stateful_game"));

        // Mutate state inside the tab
        vm.emit_term_input(tid1, b"step");
        assert_eq!(vm.lua.globals().get::<i64>("__LAST_SCORE").unwrap(), 15);

        // Close via emit_term_close (Ctrl+W confirm / tab X): on_close BEFORE on_deactivate
        ws.borrow_mut().close_terminal_id(tid1);
        vm.emit_term_close(tid1);
        assert!(!vm.has_workarea_tabs_for("stateful_game"));
        let order: String = vm.lua.load("return table.concat(_G.__ORDER, ',')").eval().unwrap();
        assert_eq!(order, "close,deactivate", "on_close must run before on_deactivate");
        assert!(
            !vm.lazy_plugins.borrow().iter().find(|e| e.manifest.name == "stateful_game").unwrap().activated,
            "plugin must be marked deactivated after last workarea tab closes"
        );

        // Second launch: init.lua MUST reload with fresh score (0 -> 10, NOT 25!)
        assert!(vm.run_command("stateful_game:play").unwrap());
        let tid2: usize = vm.lua.globals().get("__LAST_TID").unwrap();
        assert_eq!(vm.lua.globals().get::<i64>("__LOAD_COUNT").unwrap(), 2, "init.lua must reload on reopen");
        assert_eq!(vm.lua.globals().get::<i64>("__LAST_SCORE").unwrap(), 10, "module state must reset cleanly");

        // Close via pyro.term.close inside on_input (in-game quit) -> queued deactivate drains
        vm.emit_term_input(tid2, b"quit");
        assert!(!vm.has_workarea_tabs_for("stateful_game"));
        assert!(
            !vm.lazy_plugins.borrow().iter().find(|e| e.manifest.name == "stateful_game").unwrap().activated,
            "in-game pyro.term.close must also deactivate the plugin"
        );

        // Third launch after in-game quit: reloads again with score == 10
        assert!(vm.run_command("stateful_game:play").unwrap());
        assert_eq!(vm.lua.globals().get::<i64>("__LOAD_COUNT").unwrap(), 3);
        assert_eq!(vm.lua.globals().get::<i64>("__LAST_SCORE").unwrap(), 10);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_workarea_multi_tab_keep_alive_and_confirm_close_opt_out() {
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws.clone(), cfg, reload_flag, tui).expect("LuaVm::new");

        // Register a fake plugin deactivate hook via main_deactivate_hooks
        let hook1 = vm.lua.load("return function() _G.__DEACT = _G.__DEACT + 1 end").eval::<Function>().unwrap();
        vm.main_deactivate_hooks.borrow_mut().insert("multi_plug".to_string(), vm.lua.create_registry_value(hook1).unwrap());
        let hook2 = vm.lua.load("return function() _G.__KEEP_DEACT = (_G.__KEEP_DEACT or 0) + 1 end").eval::<Function>().unwrap();
        vm.main_deactivate_hooks.borrow_mut().insert("keep_plug".to_string(), vm.lua.create_registry_value(hook2).unwrap());
        vm.lua.load("_G.__DEACT = 0").exec().unwrap();
        vm.set_current_plugin(Some("multi_plug")).unwrap();
        vm.lua
            .load(
                r#"
                t1 = pyro.term.create({ title = "m1", cols = 40, rows = 12 })
                t2 = pyro.term.create({ title = "m2", cols = 40, rows = 12, confirm_close = false })
                "#,
            )
            .exec()
            .unwrap();
        vm.set_current_plugin(Some("keep_plug")).unwrap();
        vm.lua
            .load(
                r#"
                tk = pyro.term.create({ title = "keep", cols = 40, rows = 12, keep_alive = true })
                "#,
            )
            .exec()
            .unwrap();
        vm.set_current_plugin(None).unwrap();
        let t1: usize = vm.lua.globals().get("t1").unwrap();
        let t2: usize = vm.lua.globals().get("t2").unwrap();
        let tk: usize = vm.lua.globals().get("tk").unwrap();

        assert!(vm.term_requires_close_confirm(t1), "default confirm_close must be true");
        assert!(!vm.term_requires_close_confirm(t2), "confirm_close=false opts out");

        // Closing 1st of 2 tabs must NOT deactivate multi_plug
        vm.emit_term_close(t1);
        assert!(vm.has_workarea_tabs_for("multi_plug"));
        assert_eq!(vm.lua.globals().get::<i64>("__DEACT").unwrap(), 0);

        // Closing 2nd (last) tab DOES deactivate multi_plug
        vm.emit_term_close(t2);
        assert!(!vm.has_workarea_tabs_for("multi_plug"));
        assert_eq!(vm.lua.globals().get::<i64>("__DEACT").unwrap(), 1);

        // keep_alive = true prevents deactivation even on the last tab
        vm.emit_term_close(tk);
        let keep_deact: i64 = vm.lua.load("return _G.__KEEP_DEACT or 0").eval().unwrap();
        assert_eq!(keep_deact, 0, "keep_alive=true must skip deactivate");
    }

    #[test]
    fn test_tui_open_kind_workarea_is_the_term_create_alias() {
        // m2-07: pyro.tui.open { kind = "workarea" } creates a Workarea TUI
        // tab exactly like pyro.term.create: numeric id back, tab listed,
        // on_resize/on_close dispatch, and the Popup TUI buffer stays shut.
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws.clone(), cfg, reload_flag, tui.clone()).expect("LuaVm::new must succeed");

        let id: f64 = vm
            .lua
            .load(
                r#"
                id = pyro.tui.open({
                    kind = "workarea",
                    title = "sftp: transfer",
                    cols = 120,
                    rows = 40,
                    on_resize = function(tid, c, r) resize_seen = c .. "x" .. r end,
                    on_close = function(tid) closed_id = tid end,
                })
                return id
            "#,
            )
            .eval()
            .expect("kind=\"workarea\" must open a Workarea TUI tab");
        assert!(id >= 1.0, "workarea open must return the tab id, got {id}");
        assert!(!tui.borrow().active, "Workarea kind must not activate the Popup TUI buffer");
        assert_eq!(ws.borrow().terminals.len(), 1);
        assert_eq!(ws.borrow().terminals[0].title, "sftp: transfer");
        assert_eq!((ws.borrow().terminals[0].cols, ws.borrow().terminals[0].rows), (120, 40));

        // The alias registers the callbacks through the same wiring.
        vm.emit_term_resize(id as usize, 100, 30);
        let seen: String = vm.lua.load("return resize_seen").eval().unwrap();
        assert_eq!(seen, "100x30");
        // pyro.tui.close() closes only the Popup TUI; the tab survives.
        vm.lua.load("pyro.tui.close()").exec().unwrap();
        assert_eq!(ws.borrow().terminals.len(), 1);
        // Closing the tab from the app side (the user's X / tab-close) fires
        // on_close through the shared registry, then term.close drops the tab.
        vm.emit_term_close(id as usize);
        let closed: f64 = vm.lua.load("return closed_id").eval().unwrap();
        assert_eq!(closed, id);
        vm.lua
            .load("assert(pyro.term.close ~= nil) pyro.term.close(id)")
            .exec()
            .unwrap();
        assert_eq!(ws.borrow().terminals.len(), 0);
    }

    #[test]
    fn test_tui_open_kind_popup_matches_kindless_calls() {
        // m2-07 backward compat: kindless calls stay Popup TUI, return nil,
        // and behave identically to the explicit kind = "popup" spelling.
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws.clone(), cfg, reload_flag, tui.clone()).expect("LuaVm::new must succeed");

        vm.lua
            .load(
                r#"
                local r1 = pyro.tui.open({ cols = 30, rows = 12 })
                assert(r1 == nil, "popup open must keep returning nil")
                local c, r = pyro.tui.size()
                assert(c == 30 and r == 12)
                assert(#pyro.term.list() == 0, "popup must not create tabs")

                local r2 = pyro.tui.open({ kind = "popup", cols = 40, rows = 14, window = true })
                assert(r2 == nil)
                local c2, r2h = pyro.tui.size()
                assert(c2 == 40 and r2h == 14)
                assert(#pyro.term.list() == 0)
            "#,
            )
            .exec()
            .expect("kindless and kind=\"popup\" opens must both behave as before");
        assert!(tui.borrow().active);
        assert!(tui.borrow().is_window, "window = true must still open the OS window");

        // An explicit kind = "popup" is what the bundled plugins now pass.
        let ok: bool = vm
            .lua
            .load("return pyro.tui.open({ kind = 'popup', cols = 22, rows = 11 }) == nil")
            .eval()
            .unwrap();
        assert!(ok);
    }

    #[test]
    fn test_tui_open_kind_invalid_errors_without_side_effects() {
        // m2-07: unknown kind = loud Lua error, never a silent Popup; and
        // pyro.term.create rejects a kind that is not "workarea".
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws.clone(), cfg, reload_flag, tui.clone()).expect("LuaVm::new must succeed");

        let err: String = vm
            .lua
            .load(
                r#"
                local ok, msg = pcall(pyro.tui.open, { kind = "work_area", cols = 30, rows = 10 })
                assert(not ok, "unknown kind must error")
                return tostring(msg)
            "#,
            )
            .eval()
            .unwrap();
        assert!(err.contains("unknown TUI kind"), "error text: {err}");
        assert!(!tui.borrow().active, "a rejected open must not activate the Popup TUI");
        assert_eq!(ws.borrow().terminals.len(), 0);

        // Forbidden terminology is rejected too (runbook: never "modal"/"pane").
        vm.lua
            .load(
                "assert(not pcall(pyro.tui.open, { kind = 'modal' }))",
            )
            .exec()
            .unwrap();
        // term.create only ever makes the Workarea kind.
        let err2: String = vm
            .lua
            .load("local ok, msg = pcall(pyro.term.create, { kind = 'popup' }) assert(not ok) return tostring(msg)")
            .eval()
            .unwrap();
        assert!(err2.contains("workarea"), "error text: {err2}");
        assert_eq!(ws.borrow().terminals.len(), 0);
    }

    #[test]
    fn test_g01_truecolor_colors_flow_through_the_lua_api() {
        use crate::tui::TuiColor;
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(std::cell::Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui.clone()).expect("LuaVm::new");
        let cols = tui.borrow().cols;

        vm.lua
            .load(
                r##"
                pyro.tui.clear()
                pyro.tui.print(2, 1, "hi", 3, 1)
                pyro.tui.print(2, 2, "rgb", pyro.tui.rgb(10, 20, 30), "#000000")
                pyro.tui.print(2, 3, "hex", "#0A0b0C", 1)
                pyro.tui.fill(0, 4, 2, 1, "#", 7, "#102030")
                pyro.tui.box(1, 5, 10, 4, "t", "#ff0000", 1)
                pyro.tui.hline(0, 10, 5, "#00ff00")
                pyro.tui.vline(0, 11, 3, 9)
            "##,
            )
            .exec()
            .expect("numbers and #rrggbb must both paint");
        {
            let t = tui.borrow();
            // Backward compat: numbers are still palette indices.
            assert_eq!(t.cells[1 * cols + 2].fg, TuiColor::Palette(3));
            // rgb() output feeds straight back in as a color argument.
            assert_eq!(t.cells[2 * cols + 2].fg, TuiColor::Rgb([10, 20, 30]));
            assert_eq!(t.cells[2 * cols + 2].bg, TuiColor::Rgb([0, 0, 0]));
            // Hex spelling is case-insensitive.
            assert_eq!(t.cells[3 * cols + 2].fg, TuiColor::Rgb([10, 11, 12]));
            assert_eq!(t.cells[4 * cols].bg, TuiColor::Rgb([0x10, 0x20, 0x30]));
            assert_eq!(t.boxes[0].fg, TuiColor::Rgb([255, 0, 0]));
            assert_eq!(t.lines[0].fg, TuiColor::Rgb([0, 255, 0]));
            assert_eq!(t.lines[1].fg, TuiColor::Palette(9));
        }

        // rgb() returns the canonical lowercase "#rrggbb", clamped per channel.
        let hex: String = vm
            .lua
            .load(r#"return pyro.tui.rgb(300, -5, 12.9)"#)
            .eval()
            .unwrap();
        assert_eq!(hex, "#ff000c");

        // clear() with no arguments keeps the old palette defaults 7/1; an RGB
        // background repaints every cell.
        vm.lua.load("pyro.tui.clear()").exec().unwrap();
        assert_eq!(tui.borrow().cells[0].fg, TuiColor::Palette(7));
        assert_eq!(tui.borrow().cells[0].bg, TuiColor::Palette(1));
        vm.lua
            .load("pyro.tui.clear(7, \"#000010\")")
            .exec()
            .unwrap();
        assert_eq!(tui.borrow().cells[0].bg, TuiColor::Rgb([0, 0, 16]));

        // A bad color errors with the accepted spellings, never paints black.
        let err: String = vm
            .lua
            .load(
                r#"
                local ok, msg = pcall(pyro.tui.print, 1, 1, "x", "redd", 1)
                assert(not ok, "bad color must error")
                return tostring(msg)
            "#,
            )
            .eval()
            .unwrap();
        assert!(err.contains("#rrggbb"), "error text: {err}");
        for bad in ["true", "nil", "{}"] {
            let ok: bool = vm
                .lua
                .load(&format!("return not pcall(pyro.tui.print, 1, 1, \"x\", {bad}, 1)"))
                .eval()
                .unwrap();
            assert!(ok, "{bad} must be rejected");
        }
    }

    #[test]
    fn test_g03a_px_layer_lua_api() {
        use crate::tui::{PxCommand, TuiColor};
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(std::cell::Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui.clone()).expect("LuaVm::new");

        // All five shapes, colors in every accepted spelling; omitted color
        // defaults to palette 7 and omitted text size to 16 px.
        vm.lua
            .load(
                r##"
                pyro.tui.px.rect(1, 2, 3, 4, 9)
                pyro.tui.px.fill_rect(5, 6, 7, 8, "#102030")
                pyro.tui.px.line(0, 0, 100, 50, pyro.tui.rgb(1, 2, 3))
                pyro.tui.px.circle(50, 50, 25)
                pyro.tui.px.text(3, 400, "label")
            "##,
            )
            .exec()
            .expect("px commands must record without a window");
        {
            let t = tui.borrow();
            assert_eq!(t.px_cmds.len(), 5);
            assert_eq!(
                t.px_cmds[0],
                PxCommand::Rect { x: 1.0, y: 2.0, w: 3.0, h: 4.0, color: TuiColor::Palette(9) }
            );
            assert_eq!(
                t.px_cmds[1],
                PxCommand::FillRect {
                    x: 5.0,
                    y: 6.0,
                    w: 7.0,
                    h: 8.0,
                    color: TuiColor::Rgb([0x10, 0x20, 0x30])
                }
            );
            assert_eq!(
                t.px_cmds[2],
                PxCommand::Line {
                    x1: 0.0,
                    y1: 0.0,
                    x2: 100.0,
                    y2: 50.0,
                    color: TuiColor::Rgb([1, 2, 3])
                }
            );
            assert_eq!(
                t.px_cmds[3],
                PxCommand::Circle { cx: 50.0, cy: 50.0, r: 25.0, color: TuiColor::Palette(7) }
            );
            match &t.px_cmds[4] {
                PxCommand::Text { x, y, text, size, color } => {
                    assert_eq!((*x, *y, text.as_str(), *size, *color), (3.0, 400.0, "label", 16.0, TuiColor::Palette(7)));
                }
                other => panic!("expected text, got {other:?}"),
            }
        }

        // size_px: logical extent first, then the cell size, so plugins
        // never hardcode renderer metrics.
        let (w, h, cw, ch): (f64, f64, f64, f64) =
            vm.lua.load("return pyro.tui.size_px()").eval().unwrap();
        let t = tui.borrow();
        let (ew, eh) = t.size_px();
        assert!((w - ew as f64).abs() < 0.01 && (h - eh as f64).abs() < 0.01);
        assert!((cw - 8.4).abs() < 0.01 && (ch - 20.0).abs() < 0.01);
        drop(t);

        // clear() drops the pixel list together with the cells.
        vm.lua.load("pyro.tui.clear()").exec().unwrap();
        assert!(tui.borrow().px_cmds.is_empty());
        assert_eq!(tui.borrow().cells[0].fg, TuiColor::Palette(7));

        // Bad colors and non-finite coordinates error and store nothing.
        let err: String = vm
            .lua
            .load(
                r#"
                local ok, msg = pcall(pyro.tui.px.rect, 0, 0, 1, 1, "redd")
                assert(not ok, "bad color must error")
                return tostring(msg)
            "#,
            )
            .eval()
            .unwrap();
        assert!(err.contains("#rrggbb"), "error text: {err}");
        let err: String = vm
            .lua
            .load(
                r#"
                local ok, msg = pcall(pyro.tui.px.line, 0/0, 0, 1, 1, 7)
                assert(not ok, "NaN coordinates must error")
                return tostring(msg)
            "#,
            )
            .eval()
            .unwrap();
        assert!(err.contains("finite"), "error text: {err}");
        assert!(tui.borrow().px_cmds.is_empty(), "rejected commands store nothing");
    }

    fn g04_vm() -> (LuaVm, Rc<RefCell<Workspace>>, Rc<RefCell<PopupTui>>) {
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(std::cell::Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws.clone(), cfg, reload_flag, tui.clone()).expect("LuaVm::new");
        (vm, ws, tui)
    }

    #[test]
    fn test_g04_px_new_shapes_alpha_and_points_api() {
        use crate::tui::{PxCommand, TuiColor};
        let (vm, _ws, tui) = g04_vm();
        vm.lua
            .load(
                r##"
                local px = pyro.tui.px
                px.line(0, 0, 10, 10, 9)                    -- legacy 5-arg call
                px.line(0, 0, 10, 10, 9, 3)                 -- width
                px.fill_circle(5, 5, 4, "#11223344")        -- alpha hex
                px.round_rect(1, 2, 30, 20, 6, pyro.tui.rgba(255, 0, 0, 0.5), 2)
                px.fill_round_rect(1, 2, 30, 20, 6, 4)
                px.polyline({0, 0, 10, 5, 20, 0}, 11, 2)          -- flat points
                px.polyline({{0, 0}, {10, 5}, {20, 0}}, 11, 1, true) -- pair points
                px.fill_polygon({0, 0, 10, 0, 5, 9}, "#ff000080")
            "##,
            )
            .exec()
            .expect("new px calls must record");
        let t = tui.borrow();
        assert_eq!(t.px_cmds.len(), 8);
        assert!(matches!(t.px_cmds[0], PxCommand::Line { .. }), "5-arg line stays a hairline Line");
        match &t.px_cmds[1] {
            PxCommand::Poly { pts, closed, width, color } => {
                assert_eq!(pts.len(), 2);
                assert!(!closed);
                assert_eq!(*width, 3.0);
                assert_eq!(*color, TuiColor::Palette(9));
            }
            o => panic!("{o:?}"),
        }
        assert_eq!(
            t.px_cmds[2],
            PxCommand::FillCircle { cx: 5.0, cy: 5.0, r: 4.0, color: TuiColor::Rgba([0x11, 0x22, 0x33, 0x44]) }
        );
        match &t.px_cmds[3] {
            PxCommand::RoundRect { radius, width, color, .. } => {
                assert_eq!((*radius, *width), (6.0, 2.0));
                assert_eq!(*color, TuiColor::Rgba([255, 0, 0, 128]), "rgba(): alpha 0.5 -> 128");
            }
            o => panic!("{o:?}"),
        }
        assert!(matches!(t.px_cmds[4], PxCommand::FillRoundRect { radius, .. } if radius == 6.0));
        let flat = match &t.px_cmds[5] {
            PxCommand::Poly { pts, closed, width, .. } => (pts.clone(), *closed, *width),
            o => panic!("{o:?}"),
        };
        assert_eq!(flat.0, vec![(0.0, 0.0), (10.0, 5.0), (20.0, 0.0)]);
        assert_eq!((flat.1, flat.2), (false, 2.0));
        match &t.px_cmds[6] {
            PxCommand::Poly { pts, closed, .. } => {
                assert_eq!(pts, &flat.0, "flat and pair spellings agree");
                assert!(*closed);
            }
            o => panic!("{o:?}"),
        }
        assert!(matches!(&t.px_cmds[7], PxCommand::FillPoly { pts, color }
            if pts.len() == 3 && *color == TuiColor::Rgba([255, 0, 0, 128])));
        drop(t);

        // rgba() spelling + clamping.
        let s: String = vm.lua.load("return pyro.tui.rgba(300, -5, 128.9, 2)").eval().unwrap();
        assert_eq!(s, "#ff0080ff");
        let s: String = vm.lua.load("return pyro.tui.rgba(1, 2, 3, 0)").eval().unwrap();
        assert_eq!(s, "#01020300");

        // px.size() + px.clear() (pixel list only; cells survive).
        let (w, h): (f64, f64) = vm.lua.load("return pyro.tui.px.size()").eval().unwrap();
        let (ew, eh) = tui.borrow().size_px();
        assert!((w - ew as f64).abs() < 0.01 && (h - eh as f64).abs() < 0.01);
        tui.borrow_mut().print(0, 0, "keep", 7, 1);
        vm.lua.load("pyro.tui.px.clear()").exec().unwrap();
        assert!(tui.borrow().px_cmds.is_empty());
        assert_eq!(tui.borrow().cells[0].ch, 'k', "px.clear leaves the cell grid alone");

        // Bad inputs raise and store nothing.
        for bad in [
            r#"pyro.tui.px.polyline({1, 2, 3}, 7)"#,                 // odd flat count
            r#"pyro.tui.px.polyline({{1, 2}, {3}}, 7)"#,              // short pair
            r#"pyro.tui.px.polyline({1, "a", 3, 4}, 7)"#,             // non-number
            r#"pyro.tui.px.fill_polygon({1, 2, 0/0, 4, 5, 6}, 7)"#,   // NaN
            r##"pyro.tui.px.fill_circle(1, 1, 2, "#12345")"##,        // 5 hex digits
            r#"pyro.tui.px.line(0, 0, 3e9, 0, 7)"#,                   // out of range
        ] {
            let ok: bool = vm.lua.load(format!("return not pcall(function() {bad} end)")).eval().unwrap();
            assert!(ok, "must be rejected: {bad}");
        }
        assert!(tui.borrow().px_cmds.is_empty(), "rejected commands store nothing");
    }

    #[test]
    fn test_g04_px_image_sandbox_decode_cache_and_handles() {
        use crate::tui::PxCommand;
        let (vm, _ws, tui) = g04_vm();
        let cwd = std::env::current_dir().unwrap();
        let inside = cwd.join(format!("g04_img_test_{}", std::process::id()));
        std::fs::create_dir_all(&inside).unwrap();
        let outside = std::env::temp_dir().join(format!("g04_img_out_{}", std::process::id()));
        std::fs::create_dir_all(&outside).unwrap();
        let mk = |p: &std::path::Path, w: u32, h: u32| {
            let mut img = image::RgbaImage::new(w, h);
            for px in img.pixels_mut() {
                *px = image::Rgba([10, 20, 30, 255]);
            }
            img.save_with_format(p, image::ImageFormat::Png).unwrap();
        };
        mk(&inside.join("ok.png"), 8, 4);
        mk(&outside.join("no.png"), 8, 4);
        let (ip, op) = (inside.join("ok.png"), outside.join("no.png"));
        vm.lua.globals().set("IN_PNG", ip.to_string_lossy().to_string()).unwrap();
        vm.lua.globals().set("OUT_PNG", op.to_string_lossy().to_string()).unwrap();

        // Inside the working dir: draws; w/h defaults; one-dimension keeps aspect.
        vm.lua
            .load(
                r#"
                local px = pyro.tui.px
                assert(px.image(IN_PNG, 5, 6))                 -- natural 8x4
                assert(px.image(IN_PNG, 0, 0, 16))              -- w only -> h = 8
                assert(px.image(IN_PNG, 0, 0, nil, 2))          -- h only -> w = 4
                assert(px.image(IN_PNG, 0, 0, 10, 10, 0.25))    -- explicit + alpha
            "#,
            )
            .exec()
            .expect("sandboxed image must draw");
        {
            let t = tui.borrow();
            let dims: Vec<(f32, f32, f32)> = t
                .px_cmds
                .iter()
                .map(|c| match c {
                    PxCommand::Image { w, h, alpha, .. } => (*w, *h, *alpha),
                    o => panic!("{o:?}"),
                })
                .collect();
            assert_eq!(dims, vec![(8.0, 4.0, 1.0), (16.0, 8.0, 1.0), (4.0, 2.0, 1.0), (10.0, 10.0, 0.25)]);
        }
        // Denied outside the allowed roots: false + message, nothing recorded.
        let (ok, err): (bool, String) = vm
            .lua
            .load("local ok, e = pyro.tui.px.image(OUT_PNG, 0, 0) return ok, e")
            .eval()
            .unwrap();
        assert!(!ok);
        assert!(err.contains("permission denied"), "{err}");
        assert_eq!(tui.borrow().px_cmds.len(), 4);
        // load_image: handle + size inside, nil + err outside.
        let (h, w, hh): (u32, u32, u32) = vm.lua.load("return pyro.tui.px.load_image(IN_PNG)").eval().unwrap();
        assert_eq!((w, hh), (8, 4));
        let (n, e): (LuaValue, String) = vm.lua.load("return pyro.tui.px.load_image(OUT_PNG)").eval().unwrap();
        assert!(matches!(n, LuaValue::Nil) && e.contains("permission denied"));
        vm.lua.globals().set("H", h).unwrap();
        vm.lua.load("assert(pyro.tui.px.image(H, 1, 1, 8))").exec().unwrap();
        assert_eq!(tui.borrow().px_cmds.len(), 5);
        // free_image: the handle stops working (false + message, no crash).
        let freed: bool = vm.lua.load("return pyro.tui.px.free_image(H)").eval().unwrap();
        assert!(freed);
        let (ok, err): (bool, String) = vm
            .lua
            .load("local ok, e = pyro.tui.px.image(H, 0, 0) return ok, e")
            .eval()
            .unwrap();
        assert!(!ok && err.contains("handle"), "{err}");
        // Wrong source type / non-positive size raise.
        for bad in ["pyro.tui.px.image({}, 0, 0)", "pyro.tui.px.image(IN_PNG, 0, 0, 0, 5)"] {
            let rejected: bool = vm.lua.load(format!("return not pcall(function() {bad} end)")).eval().unwrap();
            assert!(rejected, "{bad}");
        }
        // Not-a-png content under a .png name -> decode error, not a panic.
        std::fs::write(inside.join("fake.png"), b"definitely not a png").unwrap();
        vm.lua.globals().set("FAKE", inside.join("fake.png").to_string_lossy().to_string()).unwrap();
        let (ok, err): (bool, String) = vm
            .lua
            .load("local ok, e = pyro.tui.px.image(FAKE, 0, 0) return ok, e")
            .eval()
            .unwrap();
        assert!(!ok && err.contains("decode"), "{err}");
        let _ = std::fs::remove_dir_all(&inside);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn test_g04_workarea_px_api_via_term_px() {
        use crate::tui::{PxCommand, TuiColor};
        let (vm, ws, tui) = g04_vm();
        let id: usize = vm
            .lua
            .load(r#"return pyro.tui.open({ kind = "workarea", title = "chart", cols = 60, rows = 12 })"#)
            .eval()
            .unwrap();
        vm.lua.globals().set("ID", id).unwrap();
        vm.lua
            .load(
                r##"
                local px = pyro.term.px(ID)
                px.fill_rect(1, 2, 3, 4, "#102030")
                px.polyline({0, 0, 50, 20, 100, 0}, 11, 2)
                px.fill_circle(30, 30, 5, pyro.tui.rgba(1, 2, 3, 0.5))
            "##,
            )
            .exec()
            .expect("workarea px calls");
        {
            let w = ws.borrow();
            let t = w.terminals.iter().find(|t| t.id == id).unwrap();
            assert_eq!(t.px_cmds.len(), 3);
            assert_eq!(
                t.px_cmds[0],
                PxCommand::FillRect { x: 1.0, y: 2.0, w: 3.0, h: 4.0, color: TuiColor::Rgb([0x10, 0x20, 0x30]) }
            );
        }
        assert!(tui.borrow().px_cmds.is_empty(), "the Popup TUI list is untouched");
        let (w, h): (f64, f64) = vm.lua.load("return pyro.term.px(ID).size()").eval().unwrap();
        let (cols, rows) = {
            let wb = ws.borrow();
            let t = wb.terminals.iter().find(|t| t.id == id).unwrap();
            (t.cols, t.rows)
        };
        assert!((w - cols as f64 * 8.4).abs() < 0.01 && (h - rows as f64 * 20.0).abs() < 0.01);
        // px.clear() and pyro.term.clear(id) both drop the layer.
        vm.lua.load("pyro.term.px(ID).clear()").exec().unwrap();
        assert!(ws.borrow().terminals.iter().find(|t| t.id == id).unwrap().px_cmds.is_empty());
        vm.lua.load("pyro.term.px(ID).fill_rect(0, 0, 5, 5, 7)").exec().unwrap();
        vm.lua.load("pyro.term.clear(ID)").exec().unwrap();
        assert!(ws.borrow().terminals.iter().find(|t| t.id == id).unwrap().px_cmds.is_empty());
        // Unknown ids raise; a stale table errors once the tab is closed.
        let rejected: bool = vm.lua.load("return not pcall(pyro.term.px, 99999)").eval().unwrap();
        assert!(rejected);
        vm.lua.load("PX = pyro.term.px(ID) pyro.term.close(ID)").exec().unwrap();
        let rejected: bool = vm.lua.load("return not pcall(PX.fill_rect, 0, 0, 1, 1, 7)").eval().unwrap();
        assert!(rejected, "closed tab refuses new commands");
    }

    #[test]
    fn test_pyro_ssh_and_moon_plugin_load() {
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws.clone(), cfg, reload_flag, tui.clone()).expect("LuaVm::new must succeed");

        let tmp_dir = std::env::temp_dir().join(format!("pyro_test_ssh_plugin_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp_dir);
        let plugin_file = tmp_dir.join("ssh_terminal.moon");
        std::fs::write(&plugin_file, include_str!("../plugins/ssh_terminal.moon")).unwrap();
        let errs = vm.load_plugins_dir(&tmp_dir);
        let _ = std::fs::remove_dir_all(&tmp_dir);
        assert!(errs.is_empty(), "ssh_terminal.moon load errors: {errs:?}");

        let cmds = vm.list_plugin_commands();
        assert!(cmds.iter().any(|(id, _)| id == "ssh_terminal:open"));
        assert!(cmds.iter().any(|(id, _)| id == "ssh_terminal:quick"));

        // Invoke ssh_terminal:open, navigate Quick Connect & New Host forms, then Escape to close
        assert!(vm.run_command("ssh_terminal:open").unwrap());
        assert!(tui.borrow().active);
        vm.dispatch_tui_key(&tui, "Char", Some("q"), true, false, false);
        vm.dispatch_tui_key(&tui, "Escape", None, false, false, false);
        vm.dispatch_tui_key(&tui, "Char", Some("n"), true, false, false);
        vm.dispatch_tui_key(&tui, "Escape", None, false, false, false);
        vm.dispatch_tui_key(&tui, "PageDown", None, false, false, false);
        vm.dispatch_tui_key(&tui, "Home", None, false, false, false);
        vm.dispatch_tui_key(&tui, "End", None, false, false, false);
        vm.dispatch_tui_key(&tui, "Char", Some("k"), true, false, false);
        vm.dispatch_tui_key(&tui, "Escape", None, false, false, false);
        vm.dispatch_tui_key(&tui, "Escape", None, false, false, false);
        assert!(!tui.borrow().active);

        #[cfg(unix)]
        let prog_snippet = r#"program = "sh", extra_args = { "-c", "echo LUA_SSH_OK" }"#;
        #[cfg(windows)]
        let prog_snippet = r#"program = "cmd.exe", extra_args = { "/C", "echo LUA_SSH_OK" }"#;

        let script = format!(
            r#"
            _ssh_buf = ""
            _ssh_closed = false
            local cid, err = pyro.ssh.connect({{
                {prog_snippet},
                cols = 80,
                rows = 24,
                on_data = function(id, data)
                    _ssh_buf = _ssh_buf .. data
                end,
                on_close = function(id, reason)
                    _ssh_closed = true
                end,
            }})
            assert(cid ~= nil, tostring(err))
            assert(#pyro.ssh.list() == 1)
            "#
        );
        vm.lua.load(&script).exec().unwrap();

        let start = std::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_secs(15) {
            vm.dispatch_pnt_events();
            let closed: bool = vm.lua.globals().get("_ssh_closed").unwrap();
            if closed {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let buf: String = vm.lua.globals().get("_ssh_buf").unwrap();
        assert!(buf.contains("LUA_SSH_OK"), "expected LUA_SSH_OK in '{buf}'");
    }

    #[test]
    fn test_pyro_ssh_local_forwards_bindings() {
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws.clone(), cfg, reload_flag, tui.clone()).expect("LuaVm::new must succeed");

        #[cfg(unix)]
        let prog_snippet = r#"program = "sh", extra_args = { "-c", "sleep 30" }"#;
        #[cfg(windows)]
        let prog_snippet = r#"program = "cmd.exe", extra_args = { "/C", "ping -n 30 127.0.0.1" }"#;
        let script = format!(
            r#"
            -- one bad spec refuses the whole connect, nothing is dialed
            local cid, err = pyro.ssh.connect({{
                {prog_snippet},
                local_forwards = {{ "8080:db:3306", "broken" }},
            }})
            assert(cid == nil and err:find("broken"), tostring(err))
            assert(#pyro.ssh.list() == 0, "bad forward must not dial")

            cid, err = pyro.ssh.connect({{
                {prog_snippet},
                local_forwards = {{ "8080:db:3306", "[::1]:18080:metrics:9090" }},
                remote_forwards = {{ "2080:api:8080" }},
            }})
            assert(cid ~= nil, tostring(err))
            local fw = pyro.ssh.local_forwards(cid)
            assert(#fw == 3 and fw[1].spec == "8080:db:3306" and fw[1].active
                and fw[2].spec == "[::1]:18080:metrics:9090" and fw[2].active)
            assert(fw[1].kind == "L" and fw[2].kind == "L", "ssh-09a rows keep their kind")
            -- ssh-09b: -R rows ride the same per-session table and toggle too
            assert(fw[3].kind == "R" and fw[3].spec == "2080:api:8080" and fw[3].active)
            assert(pyro.ssh.stop_local_forward(cid, "2080:api:8080"))
            assert(pyro.ssh.local_forwards(cid)[3].active == false)
            assert(pyro.ssh.start_local_forward(cid, "2080:api:8080"))
            assert(pyro.ssh.local_forwards(cid)[3].active)

            local ok, e = pyro.ssh.stop_local_forward(cid, "8080:db:3306")
            assert(ok, tostring(e))
            fw = pyro.ssh.local_forwards(cid)
            assert(fw[1].active == false and fw[2].active)
            -- stopping again is fine; unknown specs and ids fail with text
            assert(pyro.ssh.stop_local_forward(cid, " 8080:db:3306 "))
            local ok2, e2 = pyro.ssh.stop_local_forward(cid, "2222:x:22")
            assert(not ok2 and e2:find("no such forward"), tostring(e2))
            assert(pyro.ssh.start_local_forward(cid, "8080:db:3306"))
            assert(pyro.ssh.local_forwards(cid)[1].active)
            local ok3, e3 = pyro.ssh.stop_local_forward(999999, "8080:db:3306")
            assert(not ok3 and e3:find("no such ssh session"), tostring(e3))

            -- ssh-09b: one bad -R spec refuses the whole dial as well
            local bad2, err2 = pyro.ssh.connect({{
                {prog_snippet},
                remote_forwards = {{ "2080:api:8080", "nope" }},
            }})
            assert(bad2 == nil and err2:find("nope"), tostring(err2))
            assert(#pyro.ssh.list() == 1, "bad remote forward must not dial either")

            pyro.ssh.close(cid)
            local rows, e4 = pyro.ssh.local_forwards(cid)
            assert(rows == nil and e4 ~= nil)
            "#,
            prog_snippet = prog_snippet
        );
        vm.lua.load(&script).exec().unwrap();
    }

    #[test]
    fn test_pyro_sftp_and_ftp_plugin_load() {
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws.clone(), cfg, reload_flag, tui.clone()).expect("LuaVm::new must succeed");

        let tmp_dir = std::env::temp_dir().join(format!("pyro_test_ftp_plugin_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp_dir);
        std::fs::write(tmp_dir.join("ftp_sftp.moon"), include_str!("../plugins/ftp_sftp.moon")).unwrap();
        let errs = vm.load_plugins_dir(&tmp_dir);
        let _ = std::fs::remove_dir_all(&tmp_dir);
        assert!(errs.is_empty(), "ftp_sftp.moon load errors: {errs:?}");

        let cmds = vm.list_plugin_commands();
        assert!(cmds.iter().any(|(id, _)| id == "ftp_sftp:open"));

        assert!(vm.run_command("ftp_sftp:open").unwrap());
        assert!(tui.borrow().active);
        vm.dispatch_tui_key(&tui, "Char", Some("n"), true, false, false);
        vm.dispatch_tui_key(&tui, "Escape", None, false, false, false);
        vm.dispatch_tui_key(&tui, "PageDown", None, false, false, false);
        vm.dispatch_tui_key(&tui, "Home", None, false, false, false);
        vm.dispatch_tui_key(&tui, "End", None, false, false, false);
        vm.dispatch_tui_key(&tui, "Char", Some("k"), true, false, false);
        vm.dispatch_tui_key(&tui, "Escape", None, false, false, false);
        vm.dispatch_tui_key(&tui, "Escape", None, false, false, false);
        assert!(!tui.borrow().active);
    }

    #[test]
    fn test_ftp_sftp_bulk_transfer_confirm_helpers() {
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui.clone()).expect("LuaVm::new must succeed");

        let tmp_dir = std::env::temp_dir().join(format!("pyro_test_ftp_bulk_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp_dir);
        std::fs::write(tmp_dir.join("ftp_sftp.moon"), include_str!("../plugins/ftp_sftp.moon")).unwrap();
        let errs = vm.load_plugins_dir(&tmp_dir);
        let _ = std::fs::remove_dir_all(&tmp_dir);
        assert!(errs.is_empty(), "ftp_sftp.moon load errors: {errs:?}");

        // Execute the module once (opens + closes the Site Manager TUI) so its
        // exports, including the pure BulkTransfer table, land in the plugin env.
        assert!(vm.run_command("ftp_sftp:open").unwrap());
        vm.dispatch_tui_key(&tui, "Escape", None, false, false, false);

        let env = vm.get_or_create_plugin_env("ftp_sftp").expect("ftp_sftp plugin env");
        let bt: Table = env.get("BulkTransfer").expect("exported BulkTransfer");
        let fmt_f: Function = bt.get("fmt_bytes").expect("BulkTransfer.fmt_bytes");
        let sum_f: Function = bt.get("sum_sizes").expect("BulkTransfer.sum_sizes");
        let text_f: Function = bt.get("confirm_text").expect("BulkTransfer.confirm_text");
        let yes_f: Function = bt.get("is_yes").expect("BulkTransfer.is_yes");
        let plan_f: Function = bt.get("plan_pairs").expect("BulkTransfer.plan_pairs");

        // fmt_bytes: units switch at the 1024 boundaries, space between value and unit.
        let cases: Vec<(i64, &str)> = vec![
            (0, "0 B"),
            (512, "512 B"),
            (1024, "1.0 KB"),
            (36175872, "34.5 MB"),
            (1073741824, "1.0 GB"),
        ];
        for (n, want) in cases {
            let got: mlua::String = fmt_f.call((n,)).unwrap();
            assert_eq!(got.to_str().unwrap().to_string(), want, "fmt_bytes({n})");
        }

        let mk = |name: &str, size: i64, is_dir: bool| -> Table {
            let t = vm.lua.create_table().unwrap();
            t.set("name", name).unwrap();
            t.set("size", size).unwrap();
            t.set("is_dir", is_dir).unwrap();
            t
        };

        // sum_sizes: directories never count toward the total.
        let items = vm.lua.create_table().unwrap();
        items.set(1, mk("a.txt", 1000, false)).unwrap();
        items.set(2, mk("sub", 0, true)).unwrap();
        items.set(3, mk("b.bin", 2048, false)).unwrap();
        let total: i64 = sum_f.call((items.clone(),)).unwrap();
        assert_eq!(total, 3048, "sum_sizes must skip directories and sum file sizes");

        // confirm_text: count + total size + target path + [y/N], singular/plural.
        let got: mlua::String = text_f.call(("Download", items.clone(), "/home/user/dl")).unwrap();
        assert_eq!(
            got.to_str().unwrap().to_string(),
            "Download 2 items (3.0 KB) to /home/user/dl? [y/N]"
        );
        let one = vm.lua.create_table().unwrap();
        one.set(1, mk("x.bin", 512, false)).unwrap();
        one.set(2, mk("logs", 0, true)).unwrap(); // dirs are not counted either
        let got: mlua::String = text_f.call(("Upload", one.clone(), "/srv/incoming")).unwrap();
        assert_eq!(
            got.to_str().unwrap().to_string(),
            "Upload 1 item (512 B) to /srv/incoming? [y/N]"
        );

        // is_yes: default is No; only y/yes (any case, trimmed) proceeds.
        let yes_cases: Vec<(&str, bool)> = vec![
            ("y", true), ("Y", true), (" yes ", true), ("YES", true),
            ("", false), ("n", false), ("N", false), ("no", false), ("1", false), ("maybe", false),
        ];
        for (inp, want) in yes_cases {
            let got: bool = yes_f.call((inp,)).unwrap();
            assert_eq!(got, want, "is_yes({inp:?})");
        }
        let nil_yes: bool = yes_f.call((LuaValue::Nil,)).unwrap();
        assert!(!nil_yes, "absent input must default to No");

        // plan_pairs: only regular files, joined per side; '..' and dirs excluded.
        let join = vm
            .lua
            .create_function(|_, (base, name): (mlua::String, mlua::String)| {
                let base = base.to_str().unwrap().to_string();
                let name = name.to_str().unwrap().to_string();
                Ok(if base == "/" || base.is_empty() || base.ends_with('/') {
                    format!("{base}{name}")
                } else {
                    format!("{base}/{name}")
                })
            })
            .unwrap();
        let entries = vm.lua.create_table().unwrap();
        entries.set(1, mk("..", 0, true)).unwrap();
        entries.set(2, mk("docs", 0, true)).unwrap();
        entries.set(3, mk("a.txt", 1000, false)).unwrap();
        entries.set(4, mk("b.bin", 2048, false)).unwrap();
        let plan: Table = plan_f
            .call((entries.clone(), "/remote", "/local", join.clone(), LuaValue::Nil))
            .unwrap();
        assert_eq!(plan.raw_len(), 2, "dirs and '..' must never enter the plan");
        let p1: Table = plan.get(1).unwrap();
        assert_eq!(p1.get::<String>("name").unwrap(), "a.txt");
        assert_eq!(p1.get::<String>("src").unwrap(), "/remote/a.txt");
        assert_eq!(p1.get::<String>("dest").unwrap(), "/local/a.txt");
        assert_eq!(p1.get::<i64>("size").unwrap(), 1000);
        let p2: Table = plan.get(2).unwrap();
        assert_eq!(p2.get::<String>("src").unwrap(), "/remote/b.bin");
        assert_eq!(p2.get::<String>("dest").unwrap(), "/local/b.bin");
        // Root base must not double the separator; omitted join_dest reuses join_src.
        let plan2: Table = plan_f
            .call((entries.clone(), "/", "/dst", join.clone(), LuaValue::Nil))
            .unwrap();
        let q: Table = plan2.get(1).unwrap();
        assert_eq!(q.get::<String>("src").unwrap(), "/a.txt");
        assert_eq!(q.get::<String>("dest").unwrap(), "/dst/a.txt");
        // A directory-only listing yields an empty plan (=> "Nothing to transfer").
        let dirs_only = vm.lua.create_table().unwrap();
        dirs_only.set(1, mk("..", 0, true)).unwrap();
        dirs_only.set(2, mk("docs", 0, true)).unwrap();
        let plan3: Table = plan_f
            .call((dirs_only, "/remote", "/local", join.clone(), LuaValue::Nil))
            .unwrap();
        assert_eq!(plan3.raw_len(), 0, "no files => empty plan");
    }

    #[test]
    fn test_ftp_sftp_selection_model_toggle_range_selectall_clear() {
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui.clone()).expect("LuaVm::new must succeed");

        let tmp_dir = std::env::temp_dir().join(format!("pyro_test_ftp_sel_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp_dir);
        std::fs::write(tmp_dir.join("ftp_sftp.moon"), include_str!("../plugins/ftp_sftp.moon")).unwrap();
        let errs = vm.load_plugins_dir(&tmp_dir);
        let _ = std::fs::remove_dir_all(&tmp_dir);
        assert!(errs.is_empty(), "ftp_sftp.moon load errors: {errs:?}");

        // Execute the module once (opens + closes the Site Manager TUI) so that its
        // exports, including the pure SelectionModel used by the transfer panes, land
        // in the plugin env where this test can drive it directly.
        assert!(vm.run_command("ftp_sftp:open").unwrap());
        vm.dispatch_tui_key(&tui, "Escape", None, false, false, false);

        let env = vm.get_or_create_plugin_env("ftp_sftp").expect("ftp_sftp plugin env");
        let sel: Table = env.get("SelectionModel").expect("exported SelectionModel");
        let new_f: Function = sel.get("new").expect("SelectionModel.new");
        let toggle: Function = sel.get("toggle").expect("SelectionModel.toggle");
        let range_f: Function = sel.get("range").expect("SelectionModel.range");
        let has: Function = sel.get("has").expect("SelectionModel.has");
        let count_f: Function = sel.get("count_selected").expect("SelectionModel.count_selected");
        let total_f: Function = sel.get("total_size").expect("SelectionModel.total_size");
        let select_all_f: Function = sel.get("select_all").expect("SelectionModel.select_all");
        let dir_changed_f: Function = sel.get("dir_changed").expect("SelectionModel.dir_changed");
        let footer_f: Function = sel.get("footer").expect("SelectionModel.footer");

        let mk_entry = |name: &str, size: i64, is_dir: bool| -> Table {
            let t = vm.lua.create_table().unwrap();
            t.set("name", name).unwrap();
            t.set("size", size).unwrap();
            t.set("is_dir", is_dir).unwrap();
            t
        };
        let entries = vm.lua.create_table().unwrap();
        entries.set(1, mk_entry("..", 0, true)).unwrap();
        entries.set(2, mk_entry("a.txt", 1000, false)).unwrap();
        entries.set(3, mk_entry("b.bin", 2048, false)).unwrap();

        // toggle: adds, removes, and keeps every other member selected.
        let m1: Table = new_f.call(()).unwrap();
        toggle.call::<()>((m1.clone(), 2)).unwrap();
        let h2: bool = has.call((m1.clone(), 2)).unwrap();
        assert!(h2, "toggle must add the index");
        toggle.call::<()>((m1.clone(), 3)).unwrap();
        toggle.call::<()>((m1.clone(), 2)).unwrap();
        let h2: bool = has.call((m1.clone(), 2)).unwrap();
        assert!(!h2, "second toggle must remove the index");
        let h3: bool = has.call((m1.clone(), 3)).unwrap();
        assert!(h3, "toggling one row must not drop other selections");
        let n: i64 = count_f.call((m1.clone(),)).unwrap();
        assert_eq!(n, 1);
        let total: i64 = total_f.call((m1.clone(), entries.clone())).unwrap();
        assert_eq!(total, 2048, "total_size must sum selected files only");
        let footer: mlua::String = footer_f.call((m1.clone(), entries.clone())).unwrap();
        assert_eq!(footer.to_str().unwrap().to_string(), " 1 selected (2.0K)");

        // range: Shift+Down from the anchor, then Shift+Up back across the range, with
        // clamping to the listing size.
        let m2: Table = new_f.call(()).unwrap();
        toggle.call::<()>((m2.clone(), 3)).unwrap(); // cursor/anchor at 3
        range_f.call::<()>((m2.clone(), 5, 8)).unwrap(); // anchor 3 -> 5 selects 3..5
        for i in 3..=5 {
            let hi: bool = has.call((m2.clone(), i)).unwrap();
            assert!(hi, "range must select {i}");
        }
        let h2: bool = has.call((m2.clone(), 2)).unwrap();
        assert!(!h2, "range must not select above the anchor");
        let n: i64 = count_f.call((m2.clone(),)).unwrap();
        assert_eq!(n, 3);
        range_f.call::<()>((m2.clone(), 4, 8)).unwrap(); // Shift+Up: anchor 5 -> 4
        range_f.call::<()>((m2.clone(), 9, 8)).unwrap(); // clamped at count 8 -> selects 4..8
        let h8: bool = has.call((m2.clone(), 8)).unwrap();
        assert!(h8, "range must clamp to the listing size and select up to it");
        let h9: bool = has.call((m2.clone(), 9)).unwrap();
        assert!(!h9, "index past the listing must stay unselected");
        let n: i64 = count_f.call((m2.clone(),)).unwrap();
        assert_eq!(n, 6, "selection must be 3..8");

        // select_all + clear on directory change.
        let m3: Table = new_f.call(()).unwrap();
        select_all_f.call::<()>((m3.clone(), 5)).unwrap();
        let n: i64 = count_f.call((m3.clone(),)).unwrap();
        assert_eq!(n, 5);
        dir_changed_f.call::<()>((m3.clone(),)).unwrap();
        let n: i64 = count_f.call((m3.clone(),)).unwrap();
        assert_eq!(n, 0, "directory change must clear the selection");
        let h1: bool = has.call((m3.clone(), 1)).unwrap();
        assert!(!h1);
        let footer: mlua::String = footer_f.call((m3.clone(), entries.clone())).unwrap();
        assert_eq!(footer.to_str().unwrap().to_string(), " 0 selected (0B)");
    }

    #[test]
    fn test_ftp_sftp_overwrite_policy_decisions() {
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui.clone()).expect("LuaVm::new must succeed");

        let tmp_dir = std::env::temp_dir().join(format!("pyro_test_ftp_ovr_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp_dir);
        std::fs::write(tmp_dir.join("ftp_sftp.moon"), include_str!("../plugins/ftp_sftp.moon")).unwrap();
        let errs = vm.load_plugins_dir(&tmp_dir);
        let _ = std::fs::remove_dir_all(&tmp_dir);
        assert!(errs.is_empty(), "ftp_sftp.moon load errors: {errs:?}");

        // Execute the module once so its exports (incl. the pure OverwritePolicy
        // table) land in the plugin env.
        assert!(vm.run_command("ftp_sftp:open").unwrap());
        vm.dispatch_tui_key(&tui, "Escape", None, false, false, false);

        let env = vm.get_or_create_plugin_env("ftp_sftp").expect("ftp_sftp plugin env");
        let op: Table = env.get("OverwritePolicy").expect("exported OverwritePolicy");
        let decide: Function = op.get("decide").expect("OverwritePolicy.decide");
        let unique_f: Function = op.get("unique_name").expect("OverwritePolicy.unique_name");
        let split_f: Function = op.get("split_ext").expect("OverwritePolicy.split_ext");
        let key_f: Function = op.get("key_policy").expect("OverwritePolicy.key_policy");
        let all_f: Function = op.get("is_apply_all").expect("OverwritePolicy.is_apply_all");
        let label_f: Function = op.get("label").expect("OverwritePolicy.label");
        let resolve_f: Function = op.get("resolve").expect("OverwritePolicy.resolve");
        let new_state_f: Function = op.get("new_state").expect("OverwritePolicy.new_state");
        let remember_f: Function = op.get("remember").expect("OverwritePolicy.remember");
        let reset_f: Function = op.get("reset_state").expect("OverwritePolicy.reset_state");
        let text_f: Function = op.get("prompt_text").expect("OverwritePolicy.prompt_text");

        let s = |x: &str| -> LuaValue { LuaValue::String(vm.lua.create_string(x).unwrap()) };
        let b = |x: bool| -> LuaValue { LuaValue::Boolean(x) };
        let n = |x: i64| -> LuaValue { LuaValue::Integer(x) };
        let txt = |v: LuaValue| -> String {
            match v {
                LuaValue::String(str_) => str_.to_str().unwrap().to_string(),
                LuaValue::Nil => String::new(),
                LuaValue::Boolean(x) => x.to_string(),
                LuaValue::Integer(x) => x.to_string(),
                other => format!("{other:?}"),
            }
        };
        let names = |items: &[&str]| -> Table {
            let t = vm.lua.create_table().unwrap();
            for (i, name) in items.iter().enumerate() {
                t.set(i + 1, *name).unwrap();
            }
            t
        };
        let opts = |fields: Vec<(&str, LuaValue)>| -> Table {
            let t = vm.lua.create_table().unwrap();
            for (k, v) in fields {
                t.set(k, v).unwrap();
            }
            t
        };
        let field = |d: &Table, key: &str| -> String { txt(d.get::<LuaValue>(key).unwrap()) };
        let action_of = |fields: Vec<(&str, LuaValue)>| -> (String, String) {
            let d: Table = decide.call((opts(fields),)).unwrap();
            (field(&d, "action"), field(&d, "name"))
        };

        // label + key bindings.
        for (pol, want) in [
            ("overwrite", "Overwrite"),
            ("skip", "Skip"),
            ("newer", "Overwrite if newer"),
            ("rename", "Rename"),
        ] {
            let got: LuaString = label_f.call((pol,)).unwrap();
            assert_eq!(got.to_str().unwrap(), want, "label({pol})");
        }
        assert_eq!(txt(label_f.call((LuaValue::Nil,)).unwrap()), "Ask");
        for (key, want) in [("o", "overwrite"), ("S", "skip"), ("i", "newer"), ("r", "rename")] {
            let got: LuaString = key_f.call((key,)).unwrap();
            assert_eq!(got.to_str().unwrap(), want, "key_policy({key})");
        }
        for bad in ["", "x", "\r", "\x1b"] {
            let v: LuaValue = key_f.call((bad,)).unwrap();
            assert!(v.is_nil(), "key_policy({bad:?}) must be ignored");
        }
        let v: LuaValue = key_f.call((LuaValue::Nil,)).unwrap();
        assert!(v.is_nil());
        for (key, want) in [("O", true), ("R", true), ("o", false), ("n", false), ("1", false)] {
            let got: bool = all_f.call((key,)).unwrap();
            assert_eq!(got, want, "is_apply_all({key:?})");
        }
        let no_key: bool = all_f.call((LuaValue::Nil,)).unwrap();
        assert!(!no_key, "no key must not mean apply-to-all");

        // split_ext: (base, ext); hidden and trailing dots keep the whole name.
        let split_of = |name: &str| -> (String, String) {
            let mv: mlua::MultiValue = split_f.call((name,)).unwrap();
            let vals = mv.into_vec();
            (txt(vals[0].clone()), txt(vals[1].clone()))
        };
        assert_eq!(split_of("a.txt"), ("a".to_string(), ".txt".to_string()));
        assert_eq!(split_of("archive.tar.gz"), ("archive.tar".to_string(), ".gz".to_string()));
        assert_eq!(split_of("Makefile"), ("Makefile".to_string(), String::new()));
        assert_eq!(split_of(".bashrc"), (".bashrc".to_string(), String::new()));
        assert_eq!(split_of("trailing."), ("trailing.".to_string(), String::new()));

        // unique_name: "file (N).ext", skipping candidates already in use.
        let unique_of = |name: &str, taken: &Table| -> String {
            txt(unique_f.call((name, taken.clone())).unwrap())
        };
        assert_eq!(unique_of("a.txt", &names(&[])), "a.txt");
        assert_eq!(unique_of("a.txt", &names(&["a.txt"])), "a (1).txt");
        assert_eq!(
            unique_of("a.txt", &names(&["a.txt", "a (1).txt"])),
            "a (2).txt",
            "rename must skip names that already exist"
        );
        assert_eq!(unique_of("Makefile", &names(&["Makefile"])), "Makefile (1)");
        assert_eq!(unique_of(".bashrc", &names(&[".bashrc"])), ".bashrc (1)");
        assert_eq!(unique_of("a.tar.gz", &names(&["a.tar.gz"])), "a.tar (1).gz");
        let as_set = vm.lua.create_table().unwrap();
        as_set.set("a.txt", true).unwrap();
        assert_eq!(unique_of("a.txt", &as_set), "a (1).txt", "name=>true set also accepted");

        // decide: no conflict, ask, and each explicit policy.
        let (action, name) = action_of(vec![("name", s("a.txt")), ("exists", b(false))]);
        assert_eq!(action, "overwrite", "no target => transfer as-is");
        assert_eq!(name, "a.txt");

        let (action, _) = action_of(vec![("name", s("a.txt")), ("exists", b(true))]);
        assert_eq!(action, "ask", "conflict with no policy set must ask");

        let (action, name) = action_of(vec![("name", s("a.txt")), ("exists", b(true)), ("policy", s("overwrite"))]);
        assert_eq!((action.as_str(), name.as_str()), ("overwrite", "a.txt"));
        let (action, name) = action_of(vec![("name", s("a.txt")), ("exists", b(true)), ("policy", s("skip"))]);
        assert_eq!((action.as_str(), name.as_str()), ("skip", "a.txt"));
        let (action, name) = action_of(vec![
            ("name", s("a.txt")),
            ("exists", b(true)),
            ("policy", s("rename")),
            ("taken", LuaValue::Table(names(&["a.txt", "a (1).txt"]).clone())),
        ]);
        assert_eq!((action.as_str(), name.as_str()), ("rename", "a (2).txt"));
        let (action, _) = action_of(vec![("name", s("a.txt")), ("exists", b(true)), ("policy", s("bogus"))]);
        assert_eq!(action, "ask", "unknown policy must not guess");

        // newer: timestamps win; differing size is the documented fallback.
        let newer = |src_mtime: Option<i64>, dst_mtime: Option<i64>, src_size: i64, dst_size: i64| -> (String, String) {
            let mut fields: Vec<(&str, LuaValue)> = vec![
                ("name", s("a.txt")),
                ("exists", b(true)),
                ("policy", s("newer")),
                ("src_size", n(src_size)),
                ("dst_size", n(dst_size)),
            ];
            if let Some(m) = src_mtime {
                fields.push(("src_mtime", LuaValue::Number(m as f64)));
            }
            if let Some(m) = dst_mtime {
                fields.push(("dst_mtime", LuaValue::Number(m as f64)));
            }
            let d: Table = decide.call((opts(fields),)).unwrap();
            (field(&d, "action"), field(&d, "reason"))
        };
        assert_eq!(newer(Some(200), Some(100), 10, 10).0, "overwrite", "src mtime newer");
        assert_eq!(newer(Some(100), Some(200), 999, 1).0, "skip", "older src skips despite size");
        assert_eq!(newer(Some(100), Some(100), 999, 1).0, "skip", "equal mtime is not newer");
        assert_eq!(newer(None, None, 3000, 1000).0, "overwrite", "size differs => transfer");
        let (act, why) = newer(None, None, 1000, 1000);
        assert_eq!((act.as_str(), why.as_str()), ("skip", "same size (timestamps unavailable)"));

        // resolve + "apply to all remaining" state.
        let conflict = opts(vec![
            ("name", s("a.txt")),
            ("exists", b(true)),
            ("src_size", n(3000)),
            ("dst_size", n(1000)),
            ("taken", LuaValue::Table(names(&["a.txt", "a (1).txt"]).clone())),
        ]);
        let state: Table = new_state_f.call(()).unwrap();
        let d: Table = resolve_f.call((state.clone(), conflict.clone())).unwrap();
        assert_eq!(field(&d, "action"), "ask", "empty state still asks");
        assert!(!d.contains_key("all").unwrap_or(false), "a fresh decision is not an all-decision");
        let _: Table = remember_f.call((state.clone(), "skip")).unwrap();
        let d: Table = resolve_f.call((state.clone(), conflict.clone())).unwrap();
        assert_eq!(field(&d, "action"), "skip", "remembered policy applies to the rest");
        assert!(d.get::<bool>("all").unwrap_or(false), "applied-all is reported");
        let d: Table = resolve_f.call((
            state.clone(),
            opts(vec![("name", s("a.txt")), ("exists", b(true)), ("policy", s("overwrite"))]),
        ))
        .unwrap();
        assert_eq!(field(&d, "action"), "overwrite", "an explicit policy beats the remembered one");
        let _: Table = reset_f.call((state.clone(),)).unwrap();
        let d: Table = resolve_f.call((state.clone(), conflict.clone())).unwrap();
        assert_eq!(field(&d, "action"), "ask", "reset forgets the remembered policy");
        let _: Table = remember_f.call((state.clone(), "skip")).unwrap();
        let d: Table = resolve_f
            .call((state, opts(vec![("name", s("new.txt")), ("exists", b(false))])))
            .unwrap();
        assert_eq!(field(&d, "action"), "overwrite", "no conflict => never skipped");

        // prompt_text: target path + both sizes + the four choices.
        let got: LuaString = text_f
            .call(opts(vec![
                ("name", s("report.pdf")),
                ("target", s("/srv/incoming")),
                ("src_size", n(3_600_000)),
                ("dst_size", n(1200)),
            ]))
            .unwrap();
        assert_eq!(
            got.to_str().unwrap(),
            "Overwrite 'report.pdf' in /srv/incoming? exists 1.2K, src 3.4M. [O]ver [S]kip [I]f-newer [R]name"
        );
        let got: LuaString = text_f.call(opts(vec![])).unwrap();
        assert!(
            got.to_str().unwrap().starts_with("Overwrite '' in ? exists 0B, src 0B."),
            "missing fields must not error: {:?}",
            got.to_str().unwrap()
        );
    }

    #[test]
    fn test_ftp_sftp_transfer_queue_state_machine() {
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui.clone()).expect("LuaVm::new must succeed");

        let tmp_dir = std::env::temp_dir().join(format!("pyro_test_ftp_queue_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp_dir);
        std::fs::write(tmp_dir.join("ftp_sftp.moon"), include_str!("../plugins/ftp_sftp.moon")).unwrap();
        let errs = vm.load_plugins_dir(&tmp_dir);
        let _ = std::fs::remove_dir_all(&tmp_dir);
        assert!(errs.is_empty(), "ftp_sftp.moon load errors: {errs:?}");

        // Execute the module once so its exports (incl. the pure TransferQueue)
        // land in the plugin env.
        assert!(vm.run_command("ftp_sftp:open").unwrap());
        vm.dispatch_tui_key(&tui, "Escape", None, false, false, false);

        let env = vm.get_or_create_plugin_env("ftp_sftp").expect("ftp_sftp plugin env");
        let tq: Table = env.get("TransferQueue").expect("exported TransferQueue");
        let f = |name: &str| -> Function {
            tq.get::<Function>(name).unwrap_or_else(|_| panic!("TransferQueue.{name}"))
        };
        let (new_f, enqueue_f, start_f) = (f("new"), f("enqueue"), f("start_next"));
        let (prog_f, done_f, fail_f, cancel_f) = (f("progress"), f("complete"), f("fail"), f("cancel"));
        let (cancel_all_f, retry_f, counts_f, stats_f) = (f("cancel_all"), f("retry_failed"), f("counts"), f("stats"));
        let (summary_f, line_f, fmt_f) = (f("summary_text"), f("line_text"), f("fmt_bytes"));
        let find_f = f("find");
        let text = |v: LuaString| v.to_str().unwrap().to_string();
        let is_nil = |v: LuaValue| matches!(v, LuaValue::Nil);
        let state_of = |q: &Table, id: i64| -> String {
            let it: Table = find_f.call((q.clone(), id)).unwrap();
            it.get::<String>("state").unwrap()
        };
        let spec = |vm_: &LuaVm, kind: &str, name: &str, size: i64| -> Table {
            let t = vm_.lua.create_table().unwrap();
            t.set("kind", kind).unwrap();
            t.set("name", name).unwrap();
            t.set("src", format!("/src/{name}")).unwrap();
            t.set("dest", format!("/dest/{name}")).unwrap();
            t.set("size", size).unwrap();
            t
        };

        // fmt_bytes units match the bulk-transfer prompt.
        for (n, want) in [(0i64, "0 B"), (512, "512 B"), (1024, "1.0 KB"), (36175872, "34.5 MB"), (1073741824, "1.0 GB")] {
            assert_eq!(text(fmt_f.call((n,)).unwrap()), want, "fmt_bytes({n})");
        }

        // Empty queue.
        let q: Table = new_f.call(()).unwrap();
        assert_eq!(text(summary_f.call((q.clone(),)).unwrap()), "Queue empty");
        assert!(start_f.call::<LuaValue>((q.clone(),)).unwrap().is_nil(), "nothing to start");

        // Enqueue: queued state + ids in order.
        let a: Table = enqueue_f.call((q.clone(), spec(&vm, "upload", "a.txt", 1024))).unwrap();
        let b: Table = enqueue_f.call((q.clone(), spec(&vm, "upload", "b.bin", 2048))).unwrap();
        let c: Table = enqueue_f.call((q.clone(), spec(&vm, "download", "c.log", 1024))).unwrap();
        assert_eq!(a.get::<i64>("id").unwrap(), 1);
        assert_eq!(b.get::<i64>("id").unwrap(), 2);
        assert_eq!(c.get::<i64>("id").unwrap(), 3);
        assert_eq!(state_of(&q, 1), "queued");

        // Only one active at a time; FIFO order.
        let started: Table = start_f.call((q.clone(),)).unwrap();
        assert_eq!(started.get::<i64>("id").unwrap(), 1);
        assert_eq!(state_of(&q, 1), "active");
        assert!(start_f.call::<LuaValue>((q.clone(),)).unwrap().is_nil(), "second start blocked");

        // Per-item progress with clamping, and the active line shows percent.
        let _: LuaValue = prog_f.call((q.clone(), 1, 256i64, 1024i64)).unwrap();
        let it1: Table = find_f.call((q.clone(), 1)).unwrap();
        assert_eq!(it1.get::<i64>("done").unwrap(), 256);
        let _: LuaValue = prog_f.call((q.clone(), 1, 9999i64, 1024i64)).unwrap();
        assert_eq!(it1.get::<i64>("done").unwrap(), 1024, "progress clamps to total");
        assert!(text(line_f.call((q.clone(), it1.clone())).unwrap()).contains("100%"));

        // done -> terminal; complete() on a done item is a no-op.
        let fin: Table = done_f.call((q.clone(), 1, 1024i64)).unwrap();
        assert_eq!(fin.get::<String>("state").unwrap(), "done");
        assert!(done_f.call::<LuaValue>((q.clone(), 1, 5i64)).unwrap().is_nil(), "complete only from active");
        assert!(cancel_f.call::<LuaValue>((q.clone(), 1)).unwrap().is_nil(), "cannot cancel done");
        assert!(!start_f.call::<LuaValue>((q.clone(),)).unwrap().is_nil(), "next queued auto-starts after finish");
        assert_eq!(state_of(&q, 2), "active");

        // fail -> failed with reason shown on the line; retry_failed re-queues.
        let _: LuaValue = fail_f.call((q.clone(), 2, "Permission denied")).unwrap();
        assert_eq!(state_of(&q, 2), "failed");
        assert!(text(line_f.call((q.clone(), b)).unwrap()).contains("Permission denied"));
        let requeued: i64 = retry_f.call((q.clone(),)).unwrap();
        assert_eq!(requeued, 1);
        assert_eq!(state_of(&q, 2), "queued");
        let counts: Table = counts_f.call((q.clone(),)).unwrap();
        assert_eq!(counts.get::<i64>("done").unwrap(), 1);
        assert_eq!(counts.get::<i64>("queued").unwrap(), 2);

        // Cancel one: queued -> "cancelled", active -> "abort", terminal -> nil.
        assert_eq!(text(cancel_f.call((q.clone(), 3)).unwrap()), "cancelled");
        assert_eq!(state_of(&q, 3), "cancelled");
        assert!(cancel_f.call::<LuaValue>((q.clone(), 3)).unwrap().is_nil(), "cannot cancel twice");
        let _: LuaValue = start_f.call((q.clone(),)).unwrap(); // item 2 active again
        assert_eq!(text(cancel_f.call((q.clone(), 2)).unwrap()), "abort");
        assert!(start_f.call::<LuaValue>((q.clone(),)).unwrap().is_nil(), "no queued items left");

        // Cancel-all drops queued and returns the active id to abort.
        let _: LuaValue = enqueue_f.call((q.clone(), spec(&vm, "upload", "d.txt", 0))).unwrap();
        let _: LuaValue = start_f.call((q.clone(),)).unwrap();
        let d_id: i64 = 4;
        let aborted: i64 = cancel_all_f.call((q.clone(),)).unwrap();
        assert_eq!(aborted, d_id);
        assert_eq!(state_of(&q, d_id), "cancelled");
        let s0: Table = stats_f.call((q.clone(),)).unwrap();
        assert!(s0.get::<LuaValue>("active_id").unwrap().is_nil(), "cancel_all clears active");

        // Total progress: finished/total bytes across non-cancelled items, floored pct.
        let q2: Table = new_f.call(()).unwrap();
        let _: LuaValue = enqueue_f.call((q2.clone(), spec(&vm, "upload", "x", 1024))).unwrap(); // id1
        let _: LuaValue = enqueue_f.call((q2.clone(), spec(&vm, "upload", "y", 2048))).unwrap(); // id2
        let _: LuaValue = enqueue_f.call((q2.clone(), spec(&vm, "upload", "z-cancelled", 999999))).unwrap(); // id3
        let it1t: Table = start_f.call((q2.clone(),)).unwrap();
        assert_eq!(it1t.get::<i64>("id").unwrap(), 1);
        let _: LuaValue = done_f.call((q2.clone(), 1, 1024i64)).unwrap();
        let it2: Table = start_f.call((q2.clone(),)).unwrap();
        assert_eq!(it2.get::<i64>("id").unwrap(), 2, "id2 becomes active next");
        let _: LuaValue = prog_f.call((q2.clone(), 2, 1536i64, 2048i64)).unwrap();
        let _: LuaValue = cancel_f.call((q2.clone(), 3)).unwrap(); // cancelled: excluded from totals
        let s: Table = stats_f.call((q2.clone(),)).unwrap();
        assert_eq!(s.get::<i64>("total").unwrap(), 3072, "cancelled bytes excluded");
        assert_eq!(s.get::<i64>("finished").unwrap(), 2560);
        assert_eq!(s.get::<i64>("pct").unwrap(), 83, "pct floored");
        assert_eq!(text(summary_f.call((q2.clone(),)).unwrap()), "Queue 0q 1a 1d 0f | 2.5 KB/3.0 KB (83%)");

        // All-terminal queue reports 100%.
        let _: LuaValue = done_f.call((q2.clone(), 2, 2048i64)).unwrap();
        let s2: Table = stats_f.call((q2.clone(),)).unwrap();
        assert_eq!(s2.get::<i64>("pct").unwrap(), 100);
    }

    #[test]
    fn test_ftp_sftp_recursive_plan_helpers() {
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui.clone()).expect("LuaVm::new must succeed");

        let tmp_dir = std::env::temp_dir().join(format!("pyro_test_ftp_recurse_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp_dir);
        std::fs::write(tmp_dir.join("ftp_sftp.moon"), include_str!("../plugins/ftp_sftp.moon")).unwrap();
        let errs = vm.load_plugins_dir(&tmp_dir);
        let _ = std::fs::remove_dir_all(&tmp_dir);
        assert!(errs.is_empty(), "ftp_sftp.moon load errors: {errs:?}");

        // Execute the module once (opens + closes the Site Manager TUI) so its
        // exports, including the pure RecursePlan table, land in the plugin env.
        assert!(vm.run_command("ftp_sftp:open").unwrap());
        vm.dispatch_tui_key(&tui, "Escape", None, false, false, false);

        let env = vm.get_or_create_plugin_env("ftp_sftp").expect("ftp_sftp plugin env");
        let rp: Table = env.get("RecursePlan").expect("exported RecursePlan");
        let build_f: Function = rp.get("build").expect("RecursePlan.build");
        let stats_f: Function = rp.get("stats").expect("RecursePlan.stats");
        let text_f: Function = rp.get("confirm_text").expect("RecursePlan.confirm_text");
        let collect_f: Function = rp.get("collect_tree").expect("RecursePlan.collect_tree");
        let join_f: Function = rp.get("join_slash").expect("RecursePlan.join_slash");
        let fmt_f: Function = rp.get("fmt_bytes").expect("RecursePlan.fmt_bytes");
        let max_depth: i64 = rp.get("MAX_DEPTH").expect("RecursePlan.MAX_DEPTH");

        let file = |name: &str, size: i64| -> Table {
            let t = vm.lua.create_table().unwrap();
            t.set("name", name).unwrap();
            t.set("size", size).unwrap();
            t
        };
        let dir = |name: &str, kids: Vec<Table>| -> Table {
            let t = vm.lua.create_table().unwrap();
            t.set("name", name).unwrap();
            t.set("is_dir", true).unwrap();
            let arr = vm.lua.create_table().unwrap();
            for (i, k) in kids.into_iter().enumerate() {
                arr.set(i + 1, k).unwrap();
            }
            t.set("entries", arr).unwrap();
            t
        };

        // fmt_bytes keeps the same units as the bulk prompt.
        let fmt_cases: Vec<(i64, &str)> = vec![
            (0, "0 B"),
            (512, "512 B"),
            (1024, "1.0 KB"),
            (36175872, "34.5 MB"),
            (1073741824, "1.0 GB"),
        ];
        for (n, want) in fmt_cases {
            let got: LuaString = fmt_f.call((n,)).unwrap();
            assert_eq!(got.to_str().unwrap().to_string(), want, "fmt_bytes({n})");
        }

        // Fake tree: proj/{a.txt, .hidden, src/{main.c, gen/out.h}, empty/} plus a
        // ".." entry that must never be part of a plan.
        let tree = dir(
            "proj",
            vec![
                dir("..", vec![]),
                file("a.txt", 1000),
                file(".hidden", 42),
                dir("src", vec![file("main.c", 2048), dir("gen", vec![file("out.h", 0)])]),
                dir("empty", vec![]),
            ],
        );
        let plan: Table = build_f
            .call((tree.clone(), "/home/u", "/srv/app", join_f.clone(), join_f.clone(), LuaValue::Nil))
            .unwrap();

        // Every dir is created (top-down, parent before child) and every file is
        // copied after its containing dirs exist; the relative tree is preserved.
        let want: Vec<(&str, &str, &str)> = vec![
            ("mkdir", "/home/u/proj", "/srv/app/proj"),
            ("copy", "/home/u/proj/a.txt", "/srv/app/proj/a.txt"),
            ("copy", "/home/u/proj/.hidden", "/srv/app/proj/.hidden"),
            ("mkdir", "/home/u/proj/src", "/srv/app/proj/src"),
            ("copy", "/home/u/proj/src/main.c", "/srv/app/proj/src/main.c"),
            ("mkdir", "/home/u/proj/src/gen", "/srv/app/proj/src/gen"),
            ("copy", "/home/u/proj/src/gen/out.h", "/srv/app/proj/src/gen/out.h"),
            ("mkdir", "/home/u/proj/empty", "/srv/app/proj/empty"),
        ];
        assert_eq!(plan.raw_len(), want.len(), "full plan (skip_hidden off)");
        for (i, (op_want, src_want, dest_want)) in want.into_iter().enumerate() {
            let op: Table = plan.get(i + 1).unwrap();
            assert_eq!(op.get::<String>("op").unwrap(), op_want, "op #{} op", i + 1);
            if op_want == "copy" {
                assert_eq!(op.get::<String>("src").unwrap(), src_want, "op #{} src", i + 1);
                assert_eq!(op.get::<String>("dest").unwrap(), dest_want, "op #{} dest", i + 1);
            } else {
                assert_eq!(op.get::<String>("dest").unwrap(), dest_want, "op #{} dest", i + 1);
            }
        }

        // stats counts dirs, files, and total bytes for the confirm prompt.
        let st: Table = stats_f.call((plan.clone(),)).unwrap();
        assert_eq!(st.get::<i64>("dirs").unwrap(), 4);
        assert_eq!(st.get::<i64>("files").unwrap(), 4);
        assert_eq!(st.get::<i64>("size").unwrap(), 1000 + 42 + 2048 + 0);

        // Confirm prompt shows count + dir count + total size + target, [y/N].
        let got: LuaString = text_f.call(("Upload", plan.clone(), "/srv/app/proj")).unwrap();
        assert_eq!(
            got.to_str().unwrap().to_string(),
            "Upload 4 files in 4 dirs (3.0 KB) to /srv/app/proj? [y/N]"
        );
        // Single file, no dirs: singular noun, no "in N dirs" segment.
        let one = dir("d", vec![file("x.bin", 512)]);
        let plan_one: Table = build_f
            .call((one, "", "/dst", join_f.clone(), LuaValue::Nil, LuaValue::Nil))
            .unwrap();
        // dirs counts the root dir itself: 1 file in 1 dir.
        let got: LuaString = text_f.call(("Download", plan_one, "/dst/d")).unwrap();
        assert_eq!(
            got.to_str().unwrap().to_string(),
            "Download 1 file in 1 dir (512 B) to /dst/d? [y/N]"
        );
        // Pure file tree (no dir at all): no "in N dirs" segment.
        let plan_file: Table = build_f
            .call((file("solo.txt", 7), "/s", "/d", join_f.clone(), LuaValue::Nil, LuaValue::Nil))
            .unwrap();
        assert_eq!(plan_file.raw_len(), 1);
        let solo: Table = plan_file.get(1).unwrap();
        assert_eq!(solo.get::<String>("op").unwrap(), "copy");
        let got: LuaString = text_f.call(("Upload", plan_file, "/d/solo.txt")).unwrap();
        assert_eq!(got.to_str().unwrap().to_string(), "Upload 1 file (7 B) to /d/solo.txt? [y/N]");

        // skip_hidden drops dotfiles but keeps the chosen root dir itself.
        let opts = vm.lua.create_table().unwrap();
        opts.set("skip_hidden", true).unwrap();
        let plan_h: Table = build_f
            .call((tree.clone(), "/home/u", "/srv/app", join_f.clone(), join_f.clone(), opts))
            .unwrap();
        for i in 1..=plan_h.raw_len() {
            let op: Table = plan_h.get(i).unwrap();
            assert_ne!(op.get::<String>("name").unwrap(), ".hidden", "skip_hidden must drop dotfiles");
        }
        assert_eq!(plan_h.raw_len(), 7);

        // Depth is capped: deeper dirs are truncated, never infinite.
        let mut deep = dir("leaf", vec![]);
        for i in 0..(max_depth + 6) {
            deep = dir(&format!("d{i}"), vec![deep]);
        }
        let plan_d: Table = build_f
            .call((deep, "/s", "/d", join_f.clone(), LuaValue::Nil, LuaValue::Nil))
            .unwrap();
        let std_d: Table = stats_f.call((plan_d,)).unwrap();
        assert_eq!(std_d.get::<i64>("dirs").unwrap(), max_depth, "mkdir ops cap at MAX_DEPTH");

        // collect_tree with a fake list_fn feeds the same builder: a ".." entry in a
        // listing never leaks into the plan, and relative paths use the join_fn.
        let mut listing: std::collections::HashMap<String, LuaValue> = std::collections::HashMap::new();
        let root_entries = vm.lua.create_table().unwrap();
        root_entries.set(1, file("f.txt", 10)).unwrap();
        root_entries.set(2, dir("sub", vec![file("b.bin", 5)])).unwrap();
        root_entries.set(3, dir("..", vec![])).unwrap();
        listing.insert("/root".into(), LuaValue::Table(root_entries));
        let sub_entries = vm.lua.create_table().unwrap();
        sub_entries.set(1, file("b.bin", 5)).unwrap();
        sub_entries.set(2, dir("..", vec![])).unwrap();
        listing.insert("/root/sub".into(), LuaValue::Table(sub_entries));
        let list_fn = vm
            .lua
            .create_function(move |_, path: LuaString| {
                let key = path.to_str().unwrap().to_string();
                Ok(listing.get(&key).cloned().unwrap_or(LuaValue::Nil))
            })
            .unwrap();
        let gathered: Table = collect_f.call(("root", "/root", list_fn.clone(), join_f.clone(), LuaValue::Nil)).unwrap();
        let plan_c: Table = build_f
            .call((gathered, "", "/dst", join_f.clone(), join_f.clone(), LuaValue::Nil))
            .unwrap();
        let want_c: Vec<(&str, &str)> = vec![
            ("mkdir", "/dst/root"),
            ("copy", "/dst/root/f.txt"),
            ("mkdir", "/dst/root/sub"),
            ("copy", "/dst/root/sub/b.bin"),
        ];
        assert_eq!(plan_c.raw_len(), want_c.len());
        for (i, (op_want, dest_want)) in want_c.into_iter().enumerate() {
            let op: Table = plan_c.get(i + 1).unwrap();
            assert_eq!(op.get::<String>("op").unwrap(), op_want, "collect op #{}", i + 1);
            assert_eq!(op.get::<String>("dest").unwrap(), dest_want, "collect op #{} dest", i + 1);
        }
        // An empty listing yields just the root mkdir; nil listing behaves the same.
        let empty_dir = vm.lua.create_function(|_, _: LuaString| Ok(LuaValue::Nil)).unwrap();
        let gathered_e: Table = collect_f.call(("e", "/e", empty_dir, join_f.clone(), LuaValue::Nil)).unwrap();
        let plan_e: Table = build_f
            .call((gathered_e, "/s", "/d", join_f.clone(), join_f.clone(), LuaValue::Nil))
            .unwrap();
        assert_eq!(plan_e.raw_len(), 1);
        let only: Table = plan_e.get(1).unwrap();
        assert_eq!(only.get::<String>("op").unwrap(), "mkdir");
        assert_eq!(only.get::<String>("dest").unwrap(), "/d/e");
    }

    #[test]
    fn test_ftp_sftp_recursive_download_collector() {
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui.clone()).expect("LuaVm::new must succeed");

        let tmp_dir = std::env::temp_dir().join(format!("pyro_test_ftp_recurse_dl_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp_dir);
        std::fs::write(tmp_dir.join("ftp_sftp.moon"), include_str!("../plugins/ftp_sftp.moon")).unwrap();
        let errs = vm.load_plugins_dir(&tmp_dir);
        let _ = std::fs::remove_dir_all(&tmp_dir);
        assert!(errs.is_empty(), "ftp_sftp.moon load errors: {errs:?}");

        assert!(vm.run_command("ftp_sftp:open").unwrap());
        vm.dispatch_tui_key(&tui, "Escape", None, false, false, false);

        let env = vm.get_or_create_plugin_env("ftp_sftp").expect("ftp_sftp plugin env");
        let rp: Table = env.get("RecursePlan").expect("exported RecursePlan");
        let new_f: Function = rp.get("new_collector").expect("RecursePlan.new_collector");
        let build_f: Function = rp.get("build").expect("RecursePlan.build");
        let stats_f: Function = rp.get("stats").expect("RecursePlan.stats");
        let text_f: Function = rp.get("confirm_text").expect("RecursePlan.confirm_text");
        let join_f: Function = rp.get("join_slash").expect("RecursePlan.join_slash");

        let file = |name: &str, size: i64| -> Table {
            let t = vm.lua.create_table().unwrap();
            t.set("name", name).unwrap();
            t.set("size", size).unwrap();
            t
        };
        let dir = |name: &str| -> Table {
            let t = vm.lua.create_table().unwrap();
            t.set("name", name).unwrap();
            t.set("is_dir", true).unwrap();
            t
        };
        let listing = |items: Vec<Table>| -> Table {
            let arr = vm.lua.create_table().unwrap();
            for (i, k) in items.into_iter().enumerate() {
                arr.set(i + 1, k).unwrap();
            }
            arr
        };

        // Drive the async collector the way the event pump does: ask for a path,
        // feed the dir_listed payload back, repeat until done. Fake remote tree:
        // /srv/proj/{a.txt, .hidden, src/{main.c, gen/out.h}, empty/, ".."}.
        let c: Table = new_f.call(("proj", "/srv/proj", LuaValue::Nil)).unwrap();
        let next_f: Function = c.get("next_path").unwrap();
        let feed_f: Function = c.get("feed").unwrap();
        let done_f: Function = c.get("done").unwrap();
        let tree_f: Function = c.get("tree").unwrap();

        assert_eq!(next_f.call::<LuaString>(()).unwrap().to_str().unwrap(), "/srv/proj");
        // A user refresh landing mid-scan is not ours: feed says false, queue intact.
        assert!(!feed_f.call::<bool>(("/srv/elsewhere", LuaValue::Nil)).unwrap());
        assert!(!done_f.call::<bool>(()).unwrap());

        let root_entries = listing(vec![
            file("a.txt", 1000),
            file(".hidden", 42),
            dir("src"),
            dir("empty"),
            dir(".."),
        ]);
        assert!(feed_f.call::<bool>(("/srv/proj", root_entries)).unwrap());
        // Sub-dirs queue in listing order; ".." never travels.
        assert_eq!(next_f.call::<LuaString>(()).unwrap().to_str().unwrap(), "/srv/proj/src");
        assert!(feed_f.call::<bool>(("/srv/proj/src", listing(vec![file("main.c", 2048), dir("gen")]))).unwrap());
        assert_eq!(next_f.call::<LuaString>(()).unwrap().to_str().unwrap(), "/srv/proj/empty");
        // A nil payload (empty dir listing) is accepted and yields an empty node.
        assert!(feed_f.call::<bool>(("/srv/proj/empty", LuaValue::Nil)).unwrap());
        assert_eq!(next_f.call::<LuaString>(()).unwrap().to_str().unwrap(), "/srv/proj/src/gen");
        assert!(feed_f.call::<bool>(("/srv/proj/src/gen", listing(vec![file("out.h", 0)]))).unwrap());
        assert!(done_f.call::<bool>(()).unwrap());

        // The tree feeds the very same builder as uploads, sides swapped: every
        // mkdir is parent-first, so local dirs exist right before each copy.
        let tree: Table = tree_f.call(()).unwrap();
        let plan: Table = build_f
            .call((tree, "/srv", "/local", join_f.clone(), join_f.clone(), LuaValue::Nil))
            .unwrap();
        let want: Vec<(&str, &str, &str)> = vec![
            ("mkdir", "/srv/proj", "/local/proj"),
            ("copy", "/srv/proj/a.txt", "/local/proj/a.txt"),
            ("copy", "/srv/proj/.hidden", "/local/proj/.hidden"),
            ("mkdir", "/srv/proj/src", "/local/proj/src"),
            ("copy", "/srv/proj/src/main.c", "/local/proj/src/main.c"),
            ("mkdir", "/srv/proj/src/gen", "/local/proj/src/gen"),
            ("copy", "/srv/proj/src/gen/out.h", "/local/proj/src/gen/out.h"),
            ("mkdir", "/srv/proj/empty", "/local/proj/empty"),
        ];
        assert_eq!(plan.raw_len(), want.len(), "download plan length");
        for (i, (op_want, src_want, dest_want)) in want.into_iter().enumerate() {
            let op: Table = plan.get(i + 1).unwrap();
            assert_eq!(op.get::<String>("op").unwrap(), op_want, "op #{} op", i + 1);
            if op_want == "copy" {
                assert_eq!(op.get::<String>("src").unwrap(), src_want, "op #{} src", i + 1);
            }
            assert_eq!(op.get::<String>("dest").unwrap(), dest_want, "op #{} dest", i + 1);
        }

        let st: Table = stats_f.call((plan.clone(),)).unwrap();
        assert_eq!(st.get::<i64>("dirs").unwrap(), 4);
        assert_eq!(st.get::<i64>("files").unwrap(), 4);
        assert_eq!(st.get::<i64>("size").unwrap(), 1000 + 42 + 2048 + 0);

        // The counted prompt is the same shape as uploads, verb "Download".
        let got: LuaString = text_f.call(("Download", plan, "/local/proj")).unwrap();
        assert_eq!(
            got.to_str().unwrap().to_string(),
            "Download 4 files in 4 dirs (3.0 KB) to /local/proj? [y/N]"
        );

        // skip_hidden drops dotfiles at feed time.
        let opts = vm.lua.create_table().unwrap();
        opts.set("skip_hidden", true).unwrap();
        let ch: Table = new_f.call(("proj", "/srv/proj", opts)).unwrap();
        let ch_feed: Function = ch.get("feed").unwrap();
        let ch_tree_f: Function = ch.get("tree").unwrap();
        assert!(ch_feed
            .call::<bool>(("/srv/proj", listing(vec![file("a.txt", 1), file(".hidden", 2)])))
            .unwrap());
        let ch_tree: Table = ch_tree_f.call(()).unwrap();
        let ch_plan: Table = build_f
            .call((ch_tree, "/srv", "/local", join_f.clone(), join_f.clone(), LuaValue::Nil))
            .unwrap();
        for i in 1..=ch_plan.raw_len() {
            let op: Table = ch_plan.get(i).unwrap();
            assert_ne!(op.get::<String>("name").unwrap(), ".hidden", "skip_hidden must drop dotfiles");
        }

        // Depth cap: with max_depth = 2 the src dir is still listed, but its
        // child gen is never queued and drops from the plan entirely, matching
        // what the sync collect_tree() would have produced.
        let opts2 = vm.lua.create_table().unwrap();
        opts2.set("max_depth", 2).unwrap();
        let cd: Table = new_f.call(("proj", "/srv/proj", opts2)).unwrap();
        let cd_next: Function = cd.get("next_path").unwrap();
        let cd_feed: Function = cd.get("feed").unwrap();
        let cd_done: Function = cd.get("done").unwrap();
        let cd_tree_f: Function = cd.get("tree").unwrap();
        assert!(cd_feed.call::<bool>(("/srv/proj", listing(vec![file("a.txt", 1), dir("src")]))).unwrap());
        assert_eq!(cd_next.call::<LuaString>(()).unwrap().to_str().unwrap(), "/srv/proj/src");
        assert!(cd_feed.call::<bool>(("/srv/proj/src", listing(vec![file("main.c", 2), dir("gen")]))).unwrap());
        assert!(cd_done.call::<bool>(()).unwrap(), "over-deep dirs must never queue");
        let cd_tree: Table = cd_tree_f.call(()).unwrap();
        let cd_plan: Table = build_f
            .call((cd_tree, "/srv", "/local", join_f.clone(), join_f.clone(), LuaValue::Nil))
            .unwrap();
        for i in 1..=cd_plan.raw_len() {
            let op: Table = cd_plan.get(i).unwrap();
            let dest: String = op.get("dest").unwrap();
            assert!(!dest.contains("/gen"), "depth cap must drop over-deep dirs, got {dest}");
        }
        let cd_st: Table = stats_f.call((cd_plan,)).unwrap();
        assert_eq!(cd_st.get::<i64>("dirs").unwrap(), 2);
        assert_eq!(cd_st.get::<i64>("files").unwrap(), 2);
    }

    #[test]
    fn test_bundled_ftp_sftp_pane_sort_and_columns() {
        let tmp = std::env::temp_dir().join(format!("pyro_psort_r1_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        crate::config::ensure_plugins_in_dir(&tmp).unwrap();
        std::fs::write(
            tmp.join("builtin").join("ftp_sftp").join("probe.txt"),
            "probe\n",
        )
        .unwrap();

        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).unwrap();
        assert!(vm.load_plugins_dir(&tmp).is_empty());

        let pass: bool = vm
            .lua
            .load(
                r#"
                local moon_path, is_unix = ...
                local dir_path = assert(moon_path:match("^(.*)[/\\]"), "dir of " .. moon_path)
                local ms = require("moonscript.base")
                local fn = assert(ms.loadstring(pyro.fs.read_text(moon_path), "@psort_test"))
                local mod = fn()
                local f = assert(mod.psort, "psort export missing")
                -- compare: mixed case name order, byte tiebreak ("Apple" < "apple")
                assert(f.compare({ name = "b" }, { name = "A" }, "name", false, true) == 1, "ci order")
                assert(f.compare({ name = "Apple" }, { name = "apple" }, "name", false, true) == -1, "tiebreak")
                assert(f.compare({ name = "x" }, { name = "x" }, "name", false, true) == 0, "equal")
                -- dirs-first wins over column and desc
                assert(f.compare({ name = "z", is_dir = true }, { name = "a" }, "name", true, true) == -1, "dirs first asc/desc")
                assert(f.compare({ name = "z", is_dir = true }, { name = "a" }, "name", false, false) == 1, "dirs_first=false")
                -- size/modified/perms comparators, nil-safe; ties break by name
                assert(f.compare({ name = "s", size = 5 }, { name = "t", size = 20 }, "size", false, true) == -1, "size asc")
                assert(f.compare({ name = "s", size = 5 }, { name = "t" }, "size", false, true) == 1, "nil size is 0")
                assert(f.compare({ name = "s", size = 5 }, { name = "t", size = 5, mtime = 1 }, "size", false, true) == -1, "tie -> name")
                assert(f.compare({ name = "m", mtime = 100 }, { name = "n", mtime = 50 }, "modified", false, true) == 1, "mtime asc")
                assert(f.compare({ name = "m" }, { name = "n", mtime = 1 }, "modified", false, true) == -1, "no mtime oldest asc")
                assert(f.compare({ name = "m", perms = "755" }, { name = "n", perms = "644" }, "perms", true, true) == -1, "perms desc")
                assert(f.compare({ name = "m", perms = "644" }, { name = "m" }, "perms", false, true) == 1, "nil perms sorts first")
                -- sort_entries: full list behaviors
                local list = {
                  { name = "..", is_dir = true },
                  { name = "Zeta", size = 9 },
                  { name = "beta", size = 300, mtime = 2000 },
                  { name = "docs", is_dir = true },
                  { name = "Apple", size = 300, mtime = 1000 },
                  { name = "apple", size = 300, mtime = 1000 }
                }
                local names = function(t) local s = {} for i = 1, #t do s[i] = t[i].name end return table.concat(s, ",") end
                assert(names(f.sort_entries(list, "name", false, true)) == "..,docs,Apple,apple,beta,Zeta", "name asc: " .. names(f.sort_entries(list, "name", false, true)))
                assert(names(f.sort_entries(list, "name", true, true)) == "..,docs,Zeta,beta,apple,Apple", "name desc keeps dirs first: " .. names(f.sort_entries(list, "name", true, true)))
                assert(names(f.sort_entries(list, "size", false, true)) == "..,docs,Zeta,Apple,apple,beta", "size asc, ties by name, no-size dir first")
                assert(names(f.sort_entries(list, "modified", true, true)) == "..,docs,beta,Apple,apple,Zeta", "mtime desc; Zeta(no mtime)=oldest")
                -- input not mutated, ".." pinned first even in desc
                assert(#list == 6 and list[1].name == ".." and list[2].name == "Zeta", "input untouched")
                assert(f.sort_entries(list, "size", true, true)[1].name == "..", "dotdot pinned")
                assert(f.sort_entries({}, "name", false, true) ~= nil and #f.sort_entries({}, "name", false, true) == 0, "empty ok")
                -- toggle: same column flips, new column resets asc, bogus ignored
                local c, d = f.toggle("name", false, "name")
                assert(c == "name" and d == true, "flip")
                c, d = f.toggle("size", true, "modified")
                assert(c == "modified" and d == false, "reset asc")
                c, d = f.toggle("perms", true, "bogus")
                assert(c == "perms" and d == true, "ignore bogus")
                -- column header marks the active column
                local h = f.col_header("name", false)
                assert(h:find("Name^", 1, true) and h:find("Size", 1, true) and h:find("Mod", 1, true) and h:find("Perms", 1, true), "header cols")
                assert(#h == #f.col_header("size", true), "header width stable")
                assert(f.col_header("size", true):find("Sizev", 1, true), "desc mark")
                assert(f.col_header("bogus", false):find("^", 1, true) == nil, "no mark for bogus column")
                -- mod_text / line renderer
                assert(f.mod_text({ mtime = 0 }) == "--", "no mtime")
                assert(f.mod_text({ mtime = 1796342400 }) == "2026-12-04", "utc date: " .. f.mod_text({ mtime = 1796342400 }))
                local line = f.line({ name = "app.log", size = 1234, perms = "-rw-r--r--", mtime = 1796342400 }, 46, { has_mod = true, has_perms = true })
                assert(line:find("app.log", 1, true) and line:find("-rw-r--r--", 1, true) and line:find("2026-12-04", 1, true) and line:find("1.2K", 1, true), "cells: " .. line)
                assert(#line == 46, "row padded to width")
                local dl = f.line({ name = "src", is_dir = true }, 46, { has_mod = false, has_perms = false })
                assert(dl:find("src/", 1, true) and dl:find("<DIR>", 1, true), "dir row")
                assert(#dl == 46, "dir row width")
                -- pyro.fs.list_dir now exposes mtime/perms used by the columns
                local res = pyro.fs.list_dir(dir_path)
                assert(res and res.ok, "list_dir ok")
                local found
                for _, e in ipairs(res.entries or {}) do
                  if e.name == "probe.txt" then found = e end
                end
                assert(found and found.mtime and found.mtime > 0 and found.perms, "list_dir fields: " .. tostring(found and found.perms))
                -- perms are POSIX mode bits; Windows reports "" (column hidden)
                if is_unix then assert(#found.perms >= 3, "unix perms: " .. found.perms) end
                return true
                "#,
            )
            .call((
                tmp.join("builtin").join("ftp_sftp").join("init.moon").to_string_lossy().to_string(),
                cfg!(unix),
            ))
            .unwrap();
        assert!(pass);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_pyro_fs_mkdir_binding() {
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui.clone()).expect("LuaVm::new must succeed");

        // sftp-05b: recursive downloads recreate local dirs through pyro.fs.mkdir.
        let base = std::env::temp_dir().join(format!("pyro_test_fs_mkdir_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("blocked.txt"), "x").unwrap();
        let base_s = base.to_string_lossy().replace('\\', "\\\\");
        std::fs::write(
            base.join("mkdirtest.moon"),
            format!(
                "pyro.command \"go\", ->\n  ok1 = pyro.fs.mkdir \"{base_s}/a/b/c\"\n  ok2, err = pyro.fs.mkdir \"{base_s}/blocked.txt/x\"\n  pyro.fs.write_text \"{base_s}/result.txt\", \"#{{ok1}} #{{ok2}} #{{err != nil}}\"\n",
            ),
        )
        .unwrap();
        let errs = vm.load_plugins_dir(&base);
        assert!(errs.is_empty(), "mkdirtest load errors: {errs:?}");
        assert!(vm.run_command("mkdirtest:go").unwrap());

        assert!(base.join("a/b/c").is_dir(), "pyro.fs.mkdir must create nested dirs");
        let result = std::fs::read_to_string(base.join("result.txt")).unwrap();
        assert_eq!(result.trim(), "true false true", "mkdir: nested ok, blocked fails with a message");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn test_ftp_sftp_resume_offset_decision() {
        // sftp-08: the resume offset decision (fresh / resume / complete / stale / policy-off)
        // is a pure helper inside the plugin; prove it through mlua.
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        let tmp_dir = std::env::temp_dir().join(format!("pyro_resume_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        crate::config::ensure_plugins_in_dir(&tmp_dir).unwrap();
        assert!(vm.load_plugins_dir(&tmp_dir).is_empty());
        std::fs::write(tmp_dir.join("ftp_sftp_resume.moon"), include_str!("../plugins/ftp_sftp.moon")).unwrap();

        let res: String = vm
            .lua
            .load(
                r#"
                local ms = require("moonscript.base")
                local fn = assert(ms.loadstring(pyro.fs.read_text(...), "@resume_test"))
                local R = assert(fn().Resume, "plugin must export Resume")
                -- fresh target: no partial to trust
                local d = R.decide(100, nil)
                assert(d.action == "start" and d.offset == 0 and d.remaining == 100, "fresh")
                assert(R.decide(100, 0).action == "start", "zero existing")

                -- interrupted copy: resume exactly at the existing size
                d = R.decide(100, 40)
                assert(d.action == "resume" and d.offset == 40 and d.remaining == 60 and d.percent == 40, "partial")

                -- byte-complete target: nothing left to send
                d = R.decide(100, 100)
                assert(d.action == "complete" and d.offset == 100 and d.remaining == 0 and d.percent == 100, "complete")

                -- target bigger than source: stale bytes, never resume, restart from 0
                d = R.decide(100, 130)
                assert(d.action == "start" and d.offset == 0, "stale bigger")

                -- resume policy off forces a fresh full copy even with a partial
                d = R.decide(100, 40, { enabled = false })
                assert(d.action == "start" and d.offset == 0, "policy off")

                -- unknown or garbage source size: never trust a partial
                assert(R.decide(nil, 40).action == "start", "unknown src")
                assert(R.decide("abc", 40).action == "start", "garbage src")
                assert(R.decide(0, 40).action == "start", "empty src")
                assert(R.decide(100, -5).action == "start", "negative existing")

                -- percent floored and clamped
                assert(R.percent(1, 100) == 1, "p floored down")
                assert(R.percent(1, 3) == 33, "p floor")
                assert(R.percent(2, 3) == 66, "p 66")
                assert(R.percent(999, 100) == 100, "p clamp hi")
                assert(R.percent(-1, 100) == 0, "p clamp lo")
                assert(R.percent(10, 0) == 0, "p zero total")

                -- human-readable status lines name the file, byte counts and pct
                local st = R.status_text("a.bin", R.decide(100, 40), 100)
                assert(st == "Resuming a.bin from 40B of 100B (40%)", st)
                assert(R.status_text("a.bin", R.decide(100, 100), 100) == "Complete: a.bin already 100B on target")
                assert(R.status_text("a.bin", R.decide(100, nil), 100) == "Starting a.bin (100B)")

                -- confirm prompt only when a partial copy was actually found
                assert(R.confirm_text("a.bin", R.decide(100, nil), 100, "upload") == nil, "no prompt on fresh")
                local ct = R.confirm_text("big.zip", R.decide(1048576, 524288), 1048576, "download")
                assert(ct and ct:find("resume 'big.zip' at 512.0K of 1.0M (50%)", 1, true), tostring(ct))
                assert(ct:find("[y:Resume r:Restart", 1, true), "restart escape hatch")
                local cc = R.confirm_text("a.bin", R.decide(100, 100), 100, "upload")
                assert(cc and cc:find("already has all 100B", 1, true), tostring(cc))
                return "ok"
                "#,
            )
            .call(tmp_dir.join("ftp_sftp_resume.moon").to_string_lossy().to_string())
            .unwrap();
        assert_eq!(res, "ok");
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_ftp_sftp_reconnect_retry_backoff_policy() {
        // sftp-09: keepalive + auto-reconnect use a pure retry/backoff policy
        // inside the plugin (attempt cap, exponential capped delays, sticky
        // giveup, reset on success/manual retry). Prove it through mlua.
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        let tmp_dir = std::env::temp_dir().join(format!("pyro_recon_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        crate::config::ensure_plugins_in_dir(&tmp_dir).unwrap();
        assert!(vm.load_plugins_dir(&tmp_dir).is_empty());
        std::fs::write(tmp_dir.join("ftp_sftp_recon.moon"), include_str!("../plugins/ftp_sftp.moon")).unwrap();

        let res: String = vm
            .lua
            .load(
                r#"
                local ms = require("moonscript.base")
                local fn = assert(ms.loadstring(pyro.fs.read_text(...), "@recon_test"))
                local K = assert(fn().Reconnect, "plugin must export Reconnect")

                -- defaults: 3 attempts, 1s base, x2 growth, 30s cap
                local st = K.new()
                assert(st.max_attempts == 3 and st.base_ms == 1000, "defaults")
                assert(st.factor == 2 and st.max_delay_ms == 30000, "growth defaults")
                assert(st.attempts == 0 and K.can_retry(st), "fresh state retries")

                -- retry sequence: attempts 1..3 with exponential backoff,
                -- then a sticky giveup with no further attempts
                local d1 = K.record_failure(st)
                assert(d1.action == "retry" and d1.attempt == 1 and d1.delay_ms == 1000, "d1")
                local d2 = K.record_failure(st)
                assert(d2.action == "retry" and d2.attempt == 2 and d2.delay_ms == 2000, "d2")
                local d3 = K.record_failure(st)
                assert(d3.action == "retry" and d3.attempt == 3 and d3.delay_ms == 4000, "d3")
                assert(not K.can_retry(st), "exhausted")
                local d4 = K.record_failure(st)
                assert(d4.action == "giveup" and d4.attempt == 3 and d4.delay_ms == 0, "d4 giveup")
                assert(K.record_failure(st).action == "giveup", "giveup is sticky")

                -- a successful connect / manual r resets the streak
                K.reset(st)
                assert(st.attempts == 0 and K.can_retry(st), "reset clears")
                assert(K.record_failure(st).action == "retry", "retry after reset")

                -- backoff curve: exponential, floored ms, capped, safe inputs
                assert(K.delay_ms(st, 0) == 0 and K.delay_ms(st, -1) == 0, "non-positive attempt")
                assert(K.delay_ms(st, 1) == 1000, "a1 = base")
                assert(K.delay_ms(st, 2) == 2000 and K.delay_ms(st, 3) == 4000, "x2 growth")
                assert(K.delay_ms(st, 6) == 30000, "capped at max_delay_ms")
                assert(K.delay_ms(st, "x") == 0, "garbage attempt")
                local cst = K.new({ base_ms = 750, factor = 3, max_delay_ms = 5000 })
                assert(K.delay_ms(cst, 2) == 2250, "x3 growth")
                assert(K.delay_ms(cst, 3) == 5000, "cap 5000")
                local flat = K.new({ base_ms = 500, factor = 1 })
                assert(K.delay_ms(flat, 5) == 500, "factor 1 stays flat")

                -- max_attempts = 0 means never auto-reconnect (immediate giveup)
                local off = K.new({ max_attempts = 0 })
                assert(not K.can_retry(off), "zero attempts")
                local dg = K.record_failure(off)
                assert(dg.action == "giveup" and dg.attempt == 0 and dg.delay_ms == 0, "giveup at once")

                -- garbage opts fall back to sane defaults, never crash
                local g = K.new({ max_attempts = "x", base_ms = -5, factor = 0, max_delay_ms = -1 })
                assert(g.max_attempts == 3 and g.base_ms == 0 and g.factor == 1, "garbage opts")
                assert(K.delay_ms(g, 2) == 0, "zero base stays zero")
                assert(K.delay_ms(nil, 2) == 0, "nil state never crashes")
                assert(K.record_failure(nil).action == "giveup", "nil state gives up")

                -- the exact status line the tab shows while retrying
                local s2 = K.record_failure(K.new({ max_attempts = 3 }))
                local d2s = K.record_failure({ max_attempts = 3, base_ms = 1000, factor = 2, max_delay_ms = 30000, attempts = 1, gave_up = false })
                assert(K.status_text(s2) == "Reconnecting (1/3)...", K.status_text(s2))
                assert(K.status_text(d2s) == "Reconnecting (2/3)...", K.status_text(d2s))
                assert(type(K.status_text(nil)) == "string", "nil decision still a line")
                local gt = K.giveup_text({ attempt = 3, max_attempts = 3 })
                assert(gt:find("Disconnected after 3 reconnect attempt(s)", 1, true), gt)
                assert(gt:find("Press r or F5", 1, true), "manual escape hatch stays")
                return "ok"
                "#,
            )
            .call(tmp_dir.join("ftp_sftp_recon.moon").to_string_lossy().to_string())
            .unwrap();
        assert_eq!(res, "ok");
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_ftp_e2e_mock_upload_download_resume_reconnect_overwrite() {
        // m2-06: the whole file-transfer workflow against the in-process
        // loopback FTP mock (no real network) through the real TransferManager
        // and FtpClient: upload, the plugin's own OverwritePolicy prompt flow
        // (ask -> O/S/R, with the mock as the source of truth for what landed),
        // download, resume after a mid-transfer cut (cut is an error, the
        // partial survives, REST resumes byte-exact), and auto-reconnect after
        // a forced control drop driven by the plugin's Reconnect policy.
        use crate::sftp::mock::MockFtp;
        use crate::sftp::{TransferConnectOpts, TransferEvent, TransferManager, TransferProtocol};

        fn drain_until(
            mgr: &mut TransferManager,
            tag: &str,
            f: impl Fn(&TransferEvent) -> bool,
        ) -> Vec<TransferEvent> {
            let start = std::time::Instant::now();
            let mut out = Vec::new();
            loop {
                for ev in mgr.drain_events() {
                    let done = f(&ev);
                    out.push(ev);
                    if done {
                        return out;
                    }
                }
                assert!(start.elapsed() < std::time::Duration::from_secs(20), "m2-06 timeout waiting for {tag}");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        fn err_in(evs: &[TransferEvent]) -> Option<String> {
            evs.iter().find_map(|ev| match ev {
                TransferEvent::Error { op, message, .. } => Some(format!("{op}: {message}")),
                _ => None,
            })
        }
        fn listed(mgr: &mut TransferManager, tag: &str) -> Vec<crate::sftp::RemoteEntry> {
            let evs = drain_until(mgr, tag, |ev| matches!(ev, TransferEvent::DirListed { .. }));
            match evs.into_iter().rev().find(|e| matches!(e, TransferEvent::DirListed { .. })) {
                Some(TransferEvent::DirListed { entries, .. }) => entries,
                _ => unreachable!(),
            }
        }
        fn wait_done(mgr: &mut TransferManager, tag: &str) -> u64 {
            let evs = drain_until(mgr, tag, |ev| {
                matches!(ev, TransferEvent::TransferDone { .. } | TransferEvent::Error { .. })
            });
            if let Some(e) = err_in(&evs) {
                panic!("m2-06 unexpected transfer error in {tag}: {e}");
            }
            match evs.last().unwrap() {
                TransferEvent::TransferDone { bytes, .. } => *bytes,
                ev => panic!("m2-06 expected TransferDone in {tag}, got {ev:?}"),
            }
        }
        fn wait_err(mgr: &mut TransferManager, tag: &str, op_want: &str) -> String {
            let evs = drain_until(mgr, tag, |ev| matches!(ev, TransferEvent::Error { op, .. } if op == op_want));
            match evs.last().unwrap() {
                TransferEvent::Error { message, .. } => message.clone(),
                _ => unreachable!(),
            }
        }

        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        // Load the plugin's REAL policy modules (same tables the transfer tab uses).
        let plug_dir = std::env::temp_dir().join(format!("pyro_m206_plugin_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&plug_dir);
        std::fs::create_dir_all(&plug_dir).unwrap();
        let plug_file = plug_dir.join("ftp_sftp.moon");
        std::fs::write(&plug_file, include_str!("../plugins/ftp_sftp.moon")).unwrap();
        let mods: Table = vm
            .lua
            .load(
                r#"
                local ms = require("moonscript.base")
                local fn = assert(ms.loadstring(pyro.fs.read_text(...), "@m2_06_e2e"))
                local m = fn()
                return { op = assert(m.OverwritePolicy, "OverwritePolicy export"), rc = assert(m.Reconnect, "Reconnect export") }
                "#,
            )
            .call(plug_file.to_string_lossy().to_string())
            .expect("ftp_sftp.moon exports must load");
        let op: Table = mods.get("op").unwrap();
        let rc: Table = mods.get("rc").unwrap();
        let lua = &vm.lua;
        let s = |x: &str| LuaValue::String(lua.create_string(x).unwrap());
        let yes = |x: bool| LuaValue::Boolean(x);
        let num = |x: i64| LuaValue::Number(x as f64);
        let opts = |fields: Vec<(&str, LuaValue)>| {
            let t = lua.create_table().unwrap();
            for (k, v) in fields {
                t.set(k, v).unwrap();
            }
            t
        };
        let call_f = |t: &Table, name: &str| -> Function {
            t.get::<Function>(name).unwrap_or_else(|_| panic!("plugin export {name}"))
        };
        let resolve_f = call_f(&op, "resolve");
        let new_state_f = call_f(&op, "new_state");
        let key_f = call_f(&op, "key_policy");
        let rc_new_f = call_f(&rc, "new");
        let rc_fail_f = call_f(&rc, "record_failure");
        let rc_status_f = call_f(&rc, "status_text");
        let rc_reset_f = call_f(&rc, "reset");
        let rc_can_f = call_f(&rc, "can_retry");

        let tmp = std::env::temp_dir().join(format!("pyro_m206_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let src = tmp.join("a.txt");
        std::fs::write(&src, vec![b'S'; 3000]).unwrap();
        let ul_src = tmp.join("ul.bin");
        std::fs::write(&ul_src, b"1234567890").unwrap();

        let a1000 = vec![b'A'; 1000];
        let mock = MockFtp::spawn(&[("/a.txt", &a1000)]);
        let mut mgr = TransferManager::new();
        let copts = || TransferConnectOpts {
            protocol: TransferProtocol::Ftp,
            host: "127.0.0.1".into(),
            port: mock.port,
            user: "u".into(),
            password: "p".into(),
            identity_file: None,
        };
        let connect = |mgr: &mut TransferManager| -> usize {
            let id = mgr.connect(copts()).unwrap();
            drain_until(mgr, "Connected", |ev| {
                matches!(ev, TransferEvent::Connected { id: i, .. } if *i == id)
            });
            id
        };

        // ---- connect + listing feeds the prompt the same data the panes use ----
        let id1 = connect(&mut mgr);
        mgr.list_dir(id1, String::new()).unwrap();
        let entries = listed(&mut mgr, "initial listing");
        let a_size = entries.iter().find(|e| e.name == "a.txt").expect("a.txt listed").size;
        assert_eq!(a_size, 1000);

        // ---- upload with the overwrite prompt: ask first, then each policy ----
        let state: Table = new_state_f.call(()).unwrap();
        let conflict = opts(vec![
            ("name", s("a.txt")),
            ("exists", yes(true)),
            ("src_size", num(3000)),
            ("dst_size", num(a_size as i64)),
        ]);
        let d: Table = resolve_f.call((state.clone(), conflict.clone())).unwrap();
        assert_eq!(d.get::<String>("action").unwrap(), "ask", "a conflict with no policy opens the prompt");

        // R => Rename: upload lands under the unique name, original untouched.
        let k: String = key_f.call("R").unwrap();
        assert_eq!(k, "rename");
        let taken = lua.create_table().unwrap();
        taken.set(1, "a.txt").unwrap();
        let d: Table = resolve_f
            .call((state.clone(), opts(vec![
                ("name", s("a.txt")), ("exists", yes(true)), ("policy", s("rename")),
                ("taken", LuaValue::Table(taken)),
            ])))
            .unwrap();
        assert_eq!(d.get::<String>("action").unwrap(), "rename");
        assert_eq!(d.get::<String>("name").unwrap(), "a (1).txt");
        mgr.put(id1, src.to_string_lossy().into_owned(), "/a (1).txt".into(), None).unwrap();
        assert_eq!(wait_done(&mut mgr, "rename upload"), 3000);
        assert_eq!(mock.file("/a (1).txt").unwrap(), vec![b'S'; 3000]);
        assert_eq!(mock.file("/a.txt").unwrap(), a1000, "rename never touches the original");

        // O => Overwrite: the server copy is replaced.
        let k: String = key_f.call("O").unwrap();
        assert_eq!(k, "overwrite");
        let d: Table = resolve_f
            .call((state.clone(), opts(vec![
                ("name", s("a.txt")), ("exists", yes(true)), ("policy", s("overwrite")),
            ])))
            .unwrap();
        assert_eq!(d.get::<String>("action").unwrap(), "overwrite");
        mgr.put(id1, src.to_string_lossy().into_owned(), "/a.txt".into(), None).unwrap();
        assert_eq!(wait_done(&mut mgr, "overwrite upload"), 3000);
        assert_eq!(mock.file("/a.txt").unwrap(), vec![b'S'; 3000]);

        // S => Skip: the plugin must not issue a transfer at all; the mock's
        // STOR count (exactly the two real uploads) proves it.
        let k: String = key_f.call("S").unwrap();
        assert_eq!(k, "skip");
        let d: Table = resolve_f
            .call((state.clone(), opts(vec![
                ("name", s("a.txt")), ("exists", yes(true)), ("policy", s("skip")),
            ])))
            .unwrap();
        assert_eq!(d.get::<String>("action").unwrap(), "skip");
        assert_eq!(
            mock.requests().iter().filter(|r| r.starts_with("STOR")).count(),
            2,
            "skip must not upload anything"
        );
        assert_eq!(mock.file("/a.txt").unwrap(), vec![b'S'; 3000], "skipped target stays as-is");

        // ---- download ----
        let dl = tmp.join("dl.txt");
        mgr.get(id1, "/a.txt".into(), dl.to_string_lossy().into_owned(), None).unwrap();
        assert_eq!(wait_done(&mut mgr, "download"), 3000);
        assert_eq!(std::fs::read(&dl).unwrap(), vec![b'S'; 3000]);

        // ---- resume after a cut download: error, not a false success ----
        mock.edit(|g| {
            g.files.insert("/big.bin".into(), b"AAAABBBBCCCC".to_vec());
            g.cut_retr_after = Some(5);
        });
        let dl2 = tmp.join("dl2.bin");
        mgr.get(id1, "/big.bin".into(), dl2.to_string_lossy().into_owned(), None).unwrap();
        let msg = wait_err(&mut mgr, "cut download reported", "get");
        assert!(msg.contains("cut"), "a truncated download must report a cut, got: {msg}");
        assert_eq!(std::fs::read(&dl2).unwrap(), b"AAAAB", "the partial copy survives the cut");

        // The plugin's Reconnect policy drives the recovery: retry with backoff.
        let rc_state: Table = rc_new_f.call(()).unwrap();
        let dec: Table = rc_fail_f.call((rc_state.clone(),)).unwrap();
        assert_eq!(dec.get::<String>("action").unwrap(), "retry");
        assert_eq!(dec.get::<i64>("attempt").unwrap(), 1);
        assert_eq!(dec.get::<i64>("delay_ms").unwrap(), 1000);
        let status: String = rc_status_f.call((dec,)).unwrap();
        assert_eq!(status, "Reconnecting (1/3)...");
        // (The tab would wait delay_ms via pyro.timer.after; the test reconnects now.)
        let id2 = connect(&mut mgr);
        mgr.list_dir(id2, String::new()).unwrap();
        listed(&mut mgr, "listing after reconnect");
        let off = std::fs::metadata(&dl2).unwrap().len();
        assert_eq!(off, 5);
        mgr.get(id2, "/big.bin".into(), dl2.to_string_lossy().into_owned(), Some(off)).unwrap();
        assert_eq!(wait_done(&mut mgr, "resumed download"), 7, "only the missing tail is fetched");
        assert_eq!(std::fs::read(&dl2).unwrap(), b"AAAABBBBCCCC", "resumed byte-exact");
        assert!(mock.requests().iter().any(|r| r == "REST 5"), "resume sent REST 5");
        rc_reset_f.call::<()>((rc_state.clone(),)).unwrap();
        let can: bool = rc_can_f.call((rc_state.clone(),)).unwrap();
        assert!(can, "reset clears the streak");

        // ---- resume after a cut upload: remote partial from the listing ----
        mock.edit(|g| {
            g.files.insert("/up.bin".into(), b"ZZ".to_vec());
            g.cut_stor_after = Some(4);
        });
        mgr.put(id2, ul_src.to_string_lossy().into_owned(), "/up.bin".into(), None).unwrap();
        let msg = wait_err(&mut mgr, "cut upload reported", "put");
        assert!(msg.contains("cut"), "a truncated upload must report a cut, got: {msg}");
        // A fresh failure after a reset restarts the streak at attempt 1.
        let dec: Table = rc_fail_f.call((rc_state.clone(),)).unwrap();
        assert_eq!((dec.get::<String>("action").unwrap(), dec.get::<i64>("attempt").unwrap()), ("retry".to_string(), 1));
        let id3 = connect(&mut mgr);
        mgr.list_dir(id3, String::new()).unwrap();
        let entries = listed(&mut mgr, "listing after upload cut");
        let up_size = entries.iter().find(|e| e.name == "up.bin").expect("up.bin listed").size;
        assert_eq!(up_size, 4, "the re-listing exposes the stored partial for resume_from");
        mgr.put(id3, ul_src.to_string_lossy().into_owned(), "/up.bin".into(), Some(up_size)).unwrap();
        assert_eq!(wait_done(&mut mgr, "resumed upload"), 6, "upload resumes at the remote size");
        assert_eq!(mock.file("/up.bin").unwrap(), b"1234567890", "resumed upload byte-exact");
        assert!(mock.requests().iter().any(|r| r == "REST 4"), "resumed upload sent REST 4");
        rc_reset_f.call::<()>((rc_state.clone(),)).unwrap();

        // ---- forced drop + auto-reconnect: answered command, hard drop, retry ----
        mgr.list_dir(id3, String::new()).unwrap();
        listed(&mut mgr, "listing before forced drop");
        mock.edit(|g| g.kill_after_commands = 0); // next command: control gone, no reply
        mgr.list_dir(id3, String::new()).unwrap();
        let msg = wait_err(&mut mgr, "forced drop reported", "list");
        assert!(msg.contains("closed") || msg.contains("read error"), "drop must surface an error, got: {msg}");
        let dec: Table = rc_fail_f.call((rc_state.clone(),)).unwrap();
        assert_eq!(dec.get::<String>("action").unwrap(), "retry");
        let status: String = rc_status_f.call((dec,)).unwrap();
        assert_eq!(status, "Reconnecting (1/3)...");
        mock.edit(|g| g.kill_after_commands = -1); // server healthy again
        let id4 = connect(&mut mgr);
        mgr.list_dir(id4, String::new()).unwrap();
        let entries = listed(&mut mgr, "listing after auto-reconnect");
        assert!(entries.iter().any(|e| e.name == "a.txt"), "the reconnected session is usable");
        rc_reset_f.call::<()>((rc_state,)).unwrap();
        assert!(mock.requests().iter().any(|r| r.starts_with("USER")));

        for id in [id1, id2, id3, id4] {
            mgr.close(id);
        }
        let _ = std::fs::remove_dir_all(&tmp);
        let _ = std::fs::remove_dir_all(&plug_dir);
    }

    #[test]
    fn test_ftp_sftp_site_quick_connect_and_last_dir() {
        // sftp-10: the Site Manager's pure layer (Sites) — quick-connect string
        // parsing, per-site last-used-directory tracking, site lookup, and the
        // duplicate/remove ops behind Ctrl+K / Ctrl+D. Proven through mlua.
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        let tmp_dir = std::env::temp_dir().join(format!("pyro_site_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        crate::config::ensure_plugins_in_dir(&tmp_dir).unwrap();
        assert!(vm.load_plugins_dir(&tmp_dir).is_empty());
        std::fs::write(tmp_dir.join("ftp_sftp_site.moon"), include_str!("../plugins/ftp_sftp.moon")).unwrap();

        let res: String = vm
            .lua
            .load(
                r#"
                local ms = require("moonscript.base")
                local path = ...
                local src = assert(pyro.fs.read_text(path))
                local fn = assert(ms.loadstring(src, "@site_test"))
                local S = assert(fn().Sites, "plugin must export Sites")

                -- quick connect: bare host defaults to sftp:22, no user, no dir
                local e = assert(S.parse_quick("example.com"))
                assert(e.protocol == "sftp" and e.host == "example.com", "bare host")
                assert(e.port == 22 and e.user == "" and e.last_dir == "", "sftp:22 defaults")
                assert(e.name == "example.com", "name defaults to host")
                assert(S.parse_quick("  user@example.com  ").user == "user", "trims + user@")
                assert(S.parse_quick("bob@files.example.org:2222").port == 2222, "explicit port")
                local f = assert(S.parse_quick("ftp://files.example.org"))
                assert(f.protocol == "ftp" and f.port == 21, "ftp:// defaults to 21")
                local q = assert(S.parse_quick("SFTP://bob@srv:2222/srv/data/"))
                assert(q.protocol == "sftp", "protocol case folded")
                assert(q.user == "bob" and q.host == "srv" and q.port == 2222, "full authority")
                assert(q.last_dir == "/srv/data", "path becomes the initial remote dir")
                assert(S.parse_quick("ftp://host:").port == 21, "trailing colon keeps default")
                local ip6 = assert(S.parse_quick("sftp://bob@[::1]:2222/tmp"))
                assert(ip6.host == "::1" and ip6.port == 2222 and ip6.last_dir == "/tmp", "bracketed ipv6")
                assert(assert(S.parse_quick("[::1]")).host == "::1", "bare bracketed ipv6")

                -- malformed addresses are rejected with a reason, never crash
                for _, bad in ipairs({ "", "   ", "a b", "user@", "@host", ":2222", "host:0",
                  "host:65536", "host:22x", "http://host", "fe80::1", "bob@[::1", "[::1]x", "[]",
                  "host]]", "user@host@x" }) do
                  local ok, err = S.parse_quick(bad)
                  assert(ok == nil and type(err) == "string" and #err > 0, "must reject: " .. bad)
                end
                assert(S.parse_quick(nil) == nil, "nil never parses")

                -- remembered folder: set, deduped, and empty never erases it
                assert(S.start_dir({}) == "" and S.start_dir(nil) == "", "no remembered dir")
                local site = {}
                assert(S.remember_dir(site, "/srv/data") == true, "first remember")
                assert(S.start_dir(site) == "/srv/data", "start_dir reads it back")
                assert(S.remember_dir(site, "/srv/data") == false, "same dir is no change")
                assert(S.remember_dir(site, "") == false, "empty ignored")
                assert(S.remember_dir(site, nil) == false, "nil ignored")
                assert(site.last_dir == "/srv/data", "remembered dir survived")
                assert(S.remember_dir(nil, "/x") == false, "nil site never crashes")

                -- find_site matches a saved site by proto/host/port/user
                local hosts = {
                  { name = "A", protocol = "sftp", host = "h1", port = 22, user = "u" },
                  { name = "B", protocol = "ftp", host = "h2", port = 21, user = "" },
                }
                assert(S.find_site(hosts, { protocol = "sftp", host = "h1", port = 22, user = "u" }) == 1, "match")
                assert(S.find_site(hosts, { protocol = "ftp", host = "h2", port = 21, user = "" }) == 2, "ftp match")
                assert(S.find_site(hosts, { protocol = "sftp", host = "h1", port = 2222, user = "u" }) == nil, "port differs")
                assert(S.find_site(hosts, { protocol = "ftp", host = "h2", port = 21, user = "u" }) == nil, "user differs")
                assert(S.find_site(hosts, { protocol = "sftp", host = "h2", port = 21, user = "" }) == nil, "proto differs")
                assert(S.find_site(nil, hosts[1]) == nil, "nil host list")

                -- duplicate: clash-free name, inserted after the source, secrets
                -- and the remembered folder carried over
                local hs = { { name = "srv", protocol = "sftp", host = "a", port = 22, user = "u",
                  password = "pw", last_dir = "/d1" }, { name = "srv (2)", host = "z" } }
                assert(S.unique_name(hs, "srv") == "srv (3)", "collision chain skips taken names")
                assert(S.unique_name({}, "x") == "x", "free name kept")
                local dup = assert(S.duplicate(hs, 1))
                assert(#hs == 3 and hs[2] == dup, "clone inserted right after the source")
                assert(dup.name == "srv (3)", "clone name skips both taken names")
                assert(dup.password == "pw" and dup.last_dir == "/d1", "secrets + remembered dir carried")

                -- remove: takes out exactly one entry; bogus index reports why
                local gone = assert(S.remove(hs, 2))
                assert(gone == dup and #hs == 2, "clone removed")
                local ok_b, err_b = S.remove(hs, 9)
                assert(ok_b == nil and err_b, "remove bogus idx")
                local ok_d, err_d = S.duplicate(hs, 9)
                assert(ok_d == nil and err_d, "duplicate bogus idx")

                -- the GUI keys wired to this layer are present in the plugin
                assert(src:find("[Ctrl+O] Quick Connect", 1, true), "quick connect shortcut listed")
                assert(src:find("Sites.duplicate ui.hosts, cur.idx", 1, true), "Ctrl+K routes through Sites")
                assert(src:find("Sites.remove ui.hosts, cur.idx", 1, true), "Ctrl+D routes through Sites")
                assert(src:find("last_dir: #{quote_moon_str h.last_dir}", 1, true), "last_dir persisted in the hosts file")
                return "ok"
                "#,
            )
            .call(tmp_dir.join("ftp_sftp_site.moon").to_string_lossy().to_string())
            .unwrap();
        assert_eq!(res, "ok");
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_ftp_sftp_pane_filter_and_hidden_toggle() {
        // sftp-11: pane filter-as-you-type + show-hidden toggle use a pure
        // PaneFilter module inside the plugin (substring matching, hidden-file
        // rule, ".." pinning, badge/status lines). Prove it through mlua.
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        let tmp_dir = std::env::temp_dir().join(format!("pyro_filter_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        crate::config::ensure_plugins_in_dir(&tmp_dir).unwrap();
        assert!(vm.load_plugins_dir(&tmp_dir).is_empty());
        std::fs::write(tmp_dir.join("ftp_sftp_filter.moon"), include_str!("../plugins/ftp_sftp.moon")).unwrap();

        let res: String = vm
            .lua
            .load(
                r#"
                local ms = require("moonscript.base")
                local path = ...
                local fn = assert(ms.loadstring(pyro.fs.read_text(path), "@filter_test"))
                local K = assert(fn().PaneFilter, "plugin must export PaneFilter")

                -- hidden-file rule: dotfiles only; ".", ".." and plain names never
                assert(K.is_hidden(".git") == true, ".git hidden")
                assert(K.is_hidden(".x") == true, ".x hidden")
                assert(K.is_hidden("..") == false, ".. not hidden")
                assert(K.is_hidden(".") == false, ". not hidden")
                assert(K.is_hidden("a") == false, "plain not hidden")
                assert(K.is_hidden("a.txt") == false, "mid-dot not hidden")
                assert(K.is_hidden("") == false and K.is_hidden(nil) == false, "empty/nil")

                -- substring match: case-insensitive, plain (Lua magic chars safe)
                assert(K.matches("anything", nil) == true, "nil pattern matches")
                assert(K.matches("anything", "") == true, "empty pattern matches")
                assert(K.matches("Foo.TXT", ".txt") == true, "ci substring")
                assert(K.matches("a+b.log", "+") == true, "magic + is plain text")
                assert(K.matches("ab", "a.b") == false, "dot is not a class")
                assert(K.matches("readme", "EAD") == true, "ci middle")
                assert(K.matches(nil, "x") == false, "nil name never matches a pattern")

                -- apply: pinned "..", hidden dropped by default, filter applied,
                -- input never mutated, nil-safe
                local ents = {
                  { name = "..", is_dir = true },
                  { name = ".git", is_dir = true },
                  { name = "src", is_dir = true },
                  { name = "a.log" },
                  { name = "B.LOG" },
                  { name = ".hidden.log" },
                }
                local n_before = #ents
                local v = K.apply(ents, {})
                local names = {}
                for i, e in ipairs(v) do names[i] = e.name end
                assert(names[1] == "..", ".. pinned first")
                assert(#v == 4, "default view hides dotfiles")
                assert(names[2] == "src" and names[3] == "a.log" and names[4] == "B.LOG", "order kept")
                assert(#ents == n_before and ents[2].name == ".git", "input list untouched")

                local v2 = K.apply(ents, { show_hidden = true })
                assert(#v2 == 6, "show_hidden keeps dotfiles")
                local names2 = {}
                for i, e in ipairs(v2) do names2[i] = e.name end
                assert(names2[1] == ".." and names2[2] == ".git" and names2[6] == ".hidden.log", ".. still pinned; hidden kept")

                local v3 = K.apply(ents, { pattern = "log" })
                local names3 = {}
                for i, e in ipairs(v3) do names3[i] = e.name end
                assert(#v3 == 3 and names3[1] == "..", "filter keeps .. plus ci matches")
                assert(names3[2] == "a.log" and names3[3] == "B.LOG", "filter is ci substring")

                local v4 = K.apply(ents, { pattern = "log", show_hidden = true })
                local names4 = {}
                for i, e in ipairs(v4) do names4[i] = e.name end
                assert(#v4 == 4 and names4[4] == ".hidden.log", "filter + hidden together")

                local v5 = K.apply(ents, { pattern = "zzz" })
                assert(#v5 == 1 and v5[1].name == "..", "no match leaves only ..")
                local empty = K.apply(ents, { pattern = "zzz", show_hidden = true })
                assert(#empty == 1, ".. never filters out")
                local vnil = K.apply(nil, {})
                assert(type(vnil) == "table" and #vnil == 0, "nil entries -> empty list")
                local holes = K.apply({ { name = "a" }, nil, { name = "b" } }, {})
                assert(type(holes) == "table" and holes[1].name == "a", "nil hole stops ipairs, never crashes")

                -- no leading ".." (bare list) is filtered normally
                local v6 = K.apply({ { name = ".x" }, { name = "x" } }, {})
                assert(#v6 == 1 and v6[1].name == "x", "plain list: hidden dropped")

                -- title badge
                assert(K.badge({}) == "", "neutral badge")
                assert(K.badge({ pattern = "" }) == "", "empty pattern neutral")
                assert(K.badge({ pattern = "src" }) == " {src}", "filter badge")
                assert(K.badge({ show_hidden = true }) == " {hidden}", "hidden badge")
                assert(K.badge({ pattern = "log", show_hidden = true }) == " {log|hidden}", "both badge")

                -- status line
                assert(K.status_text({}) == nil, "neutral status")
                assert(K.status_text({ pattern = "log", shown = 3, total = 40 }) == "Filter 'log': 3/40", K.status_text({ pattern = "log", shown = 3, total = 40 }))
                assert(K.status_text({ pattern = "log", shown = 4, total = 41, show_hidden = true }) == "Filter 'log': 4/41  (hidden visible)", "status w/ hidden")
                assert(K.status_text({ pattern = "log" }) == "Filter 'log': 0/0", "missing counts -> 0/0")
                assert(K.status_text({ show_hidden = true }) == "Hidden files shown (Ctrl+H to hide)", "hidden-only status")
                assert(K.status_text(nil) == nil, "nil opts neutral")

                -- the tab wires the module: keys + full-list target lookups
                local src = pyro.fs.read_text(path)
                assert(src:find('bytes == "/"', 1, true), "slash opens the filter prompt")
                assert(src:find('bytes == "\\x08"', 1, true), "Ctrl+H toggles hidden")
                assert(src:find('sess.remote_all = psort.sort_entries', 1, true), "remote full list kept")
                assert(src:find('if mode == "upload" then sess.remote_all else sess.local_all', 1, true), "conflict lookups use full lists")
                return "ok"
                "#,
            )
            .call(tmp_dir.join("ftp_sftp_filter.moon").to_string_lossy().to_string())
            .unwrap();
        assert_eq!(res, "ok");
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_ftp_sftp_remote_edit_open_and_upload_back() {
        // sftp-12: open a remote file in the editor, upload back on save, with a
        // "changed on server?" check by mtime/size. Prove the pure RemoteEdit
        // module (scratch-path mapping, change detection, prompt) through mlua,
        // plus the new pyro.fs.mtime binding the save poller uses.
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        let tmp_dir = std::env::temp_dir().join(format!("pyro_remote_edit_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        crate::config::ensure_plugins_in_dir(&tmp_dir).unwrap();
        assert!(vm.load_plugins_dir(&tmp_dir).is_empty());
        std::fs::write(tmp_dir.join("ftp_sftp_edit.moon"), include_str!("../plugins/ftp_sftp.moon")).unwrap();
        std::fs::write(tmp_dir.join("mt.txt"), "x").unwrap();

        let res: String = vm
            .lua
            .load(
                r#"
                local ms = require("moonscript.base")
                local path, scratch, tmp = ...
                local src = pyro.fs.read_text(path)
                local fn = assert(ms.loadstring(src, "@remote_edit_test"))
                local K = assert(fn().RemoteEdit, "plugin must export RemoteEdit")

                -- scratch path: deterministic, collision-free flattening, host sanitising
                assert(K.local_path("/base", "host", "/srv/a.txt") == "/base/remote-edit/host/srv_a.txt", "flat path")
                assert(K.local_path("/base", "host", "/a/b") == K.local_path("/base", "host", "a/b"), "leading / collapses")
                assert(K.local_path("/base", "host", "a/b") ~= K.local_path("/base", "host", "a_b"), "a/b vs a_b distinct")
                assert(K.local_path("/base", "my host!", "/x.log") == "/base/remote-edit/my_host_/x.log", "host sanitized")
                local deep = "/" .. string.rep("dir_", 200) .. "file.txt"
                local lp = K.local_path("/base", "h", deep)
                local flatpart = lp:sub(#"/base/remote-edit/h/" + 1)
                assert(#flatpart <= 100 and flatpart:sub(-8) == "file.txt", "capped tail keeps the name")

                -- rejections: nil pieces and . / .. are never editable names
                assert(K.local_path(nil, "h", "/a") == nil, "no base")
                assert(K.local_path("/b", "h", nil) == nil, "no remote")
                assert(K.local_path("/b", "h", "/srv/..") == nil, ".. rejected")
                assert(K.local_path("/b", "h", "/srv/.") == nil, ". rejected")
                assert(K.local_path("/b", "h", "/srv/") == nil, "dir slash rejected")

                -- record + save detection
                local r = K.new_record("a.txt", "/srv/a.txt", "/tmp/ed/a.txt", 100, 500)
                assert(r.server_size == 100 and r.server_mtime == 500 and r.local_size == nil, "record defaults")
                assert(K.local_changed(r, 100, nil) == false, "never synced -> quiet")
                K.mark_synced(r, 100, 700)
                assert(K.local_changed(r, 100, 700) == false, "untouched")
                assert(K.local_changed(r, 101, 701) == true, "size changed")
                assert(K.local_changed(r, 100, 701) == true, "same size, mtime moved")
                assert(K.local_changed(r, 100, nil) == false, "no mtime info, same size")
                local r2 = K.new_record("b", "/srv/b", "/tmp/b", "55", nil)
                assert(r2.server_size == 55 and r2.server_mtime == 0, "string size, nil mtime")
                K.mark_synced(r2, 55, 0)
                assert(K.local_changed(r2, 55, 900) == false, "unknown local mtime: size decides")

                -- server-change check (mtime authoritative when known, size otherwise)
                local s = K.new_record("c", "/srv/c", "/tmp/c", 100, 500)
                assert(K.server_changed(s, 100, 500) == false, "same mtime same size")
                assert(K.server_changed(s, 100, 600) == true, "mtime advanced")
                assert(K.server_changed(s, 100, 400) == true, "mtime rewound")
                assert(K.server_changed(s, 101, 500) == true, "same mtime, size differs")
                assert(K.server_changed(s, 101, 0) == true, "no server mtime -> size rule")
                assert(K.server_changed(s, 100, nil) == false, "no server mtime, same size")
                assert(K.server_changed(nil, 1, 1) == true, "no record = assume changed")

                -- resync adopts the fresh listing row
                K.resync(s, 200, 800)
                assert(s.server_size == 200 and s.server_mtime == 800 and s.server_dirty == false, "resync")

                -- prompt + status lines
                local pt = K.prompt_text("a.txt", 3072)
                assert(pt:find("a.txt", 1, true) and pt:find("[y/N]", 1, true), "prompt asks y/N")
                assert(pt:find("now ", 1, true), "prompt shows current size")
                assert(K.prompt_text("a.txt", nil):find("now ", 1, true) == nil, "no size no clause")
                assert(K.opened_text("x"):find("save", 1, true), "open hint")
                assert(K.uploaded_text("x"):find("server", 1, true), "upload hint")

                -- the tab wires the module: e key, fetch-to-open, poller, prompt
                assert(src:find('bytes == "e" or bytes == "E"', 1, true), "e opens remote edit")
                assert(src:find('sess.edit_pending = rec', 1, true), "fetch-to-open tracked")
                assert(src:find('pyro.open_file ed.lpath', 1, true), "completed fetch opens editor")
                assert(src:find('check_edit_saves', 1, true), "save poller wired")
                assert(src:find('edit_timer = pyro.timer.every 1500', 1, true), "poller timer")
                assert(src:find('sess.prompt_mode = "confirm_edit_upload"', 1, true), "server-change prompt")
                assert(src:find('upload_edit rec, cur', 1, true), "unchanged server uploads directly")

                -- pyro.fs.mtime: seconds for files, nil for missing paths and dirs
                local m = pyro.fs.mtime(scratch)
                assert(type(m) == "number" and m > 1600000000, "file mtime, got: " .. tostring(m))
                assert(pyro.fs.mtime(scratch .. ".nope") == nil, "missing -> nil")
                assert(pyro.fs.mtime(tmp) == nil, "directory -> nil")
                return "ok"
                "#,
            )
            .call((
                tmp_dir.join("ftp_sftp_edit.moon").to_string_lossy().to_string(),
                tmp_dir.join("mt.txt").to_string_lossy().to_string(),
                tmp_dir.to_string_lossy().to_string(),
            ))
            .unwrap();
        assert_eq!(res, "ok");
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_ftp_sftp_transfer_log_panel_timestamps_and_errors() {
        // sftp-13: transfer log panel with timestamps; failed lines show the
        // error reason. Prove the pure TransferLog module (timestamps, ring
        // capacity, line/summary formatting) through mlua, plus the panel wiring.
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        let tmp_dir = std::env::temp_dir().join(format!("pyro_transfer_log_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        crate::config::ensure_plugins_in_dir(&tmp_dir).unwrap();
        assert!(vm.load_plugins_dir(&tmp_dir).is_empty());
        std::fs::write(tmp_dir.join("ftp_sftp_log.moon"), include_str!("../plugins/ftp_sftp.moon")).unwrap();

        let res: String = vm
            .lua
            .load(
                r#"
                local ms = require("moonscript.base")
                local path = ...
                local src = pyro.fs.read_text(path)
                local fn = assert(ms.loadstring(src, "@transfer_log_test"))
                local K = assert(fn().TransferLog, "plugin must export TransferLog")

                -- timestamps: UTC HH:MM:SS, deterministic from epoch seconds
                assert(K.fmt_time(0) == "--:--:--", "zero -> placeholder")
                assert(K.fmt_time(nil) == "--:--:--", "nil -> placeholder")
                assert(K.fmt_time(-5) == "--:--:--", "negative -> placeholder")
                assert(K.fmt_time(10) == "00:00:10", "10s")
                assert(K.fmt_time(3661) == "01:01:01", "1h1m1s")
                assert(K.fmt_time(86399) == "23:59:59", "last second of day")
                assert(K.fmt_time(90061) == "01:01:01", "next day wraps the clock")

                -- new: default + clamped capacity
                local log = K.new()
                assert(log.capacity == K.DEFAULT_CAPACITY and log.capacity >= 50, "default cap")
                assert(#log.entries == 0 and log.next_id == 1, "empty log")
                assert(K.new(0).capacity == 1 and K.new(-3).capacity == 1, "cap clamped to 1")
                assert(K.new("7").capacity == 7, "string cap")

                -- record: defaults, ids, retained error reason
                local e1 = K.record(log, { time = 100, name = "a.bin", size = 2048, status = "done" })
                assert(e1.id == 1 and e1.kind == "upload" and e1.status == "done", "defaults")
                assert(e1.time == 100 and e1.size == 2048 and e1.error == nil, "fields")
                local e2 = K.record(log, { time = 110, kind = "download", name = "b.log", status = "failed", error = "Permission denied" })
                assert(e2.id == 2 and e2.kind == "download" and e2.error == "Permission denied", "failed entry keeps reason")
                assert(log.next_id == 3, "ids advance")
                assert(K.record(log, nil).id == 3, "nil spec still records")

                -- line_text: timestamped; failed line shows the error reason
                local l1 = K.line_text(e1)
                assert(l1:find("^%[00:01:40%]", 1), "bracketed UTC time, got: " .. l1)
                assert(l1:find(" a.bin done %(2.0 KB%)", 1), "done + size, got: " .. l1)
                assert(l1:find("] ^ ", 1, true), "upload arrow")
                local l2 = K.line_text(e2)
                assert(l2:find("FAILED: Permission denied", 1, true), "failed shows reason, got: " .. l2)
                assert(l2:find(" v b%.log", 1), "download arrow")
                local l3 = K.line_text({ time = 0, name = "x", status = "failed" })
                assert(l3:find("FAILED: error", 1, true) and l3:find("%[%-%-:%-%-:%-%-", 1), "no reason -> generic, no time -> placeholder")
                local l4 = K.line_text({ time = 1, kind = "download", name = "y.bin", size = 512, status = "queued" })
                assert(l4:find("queued (512 B)", 1, true), "queued shows planned size")
                local l5 = K.line_text({ time = 1, name = "z", status = "cancelled" })
                assert(l5:find("cancelled", 1, true) and not l5:find("FAILED", 1, true), "cancelled line")
                assert(K.line_text(nil) == "", "nil line is empty")
                assert(K.fmt_bytes(1024) == "1.0 KB", "fmt_bytes shared with queue")

                -- ring capacity: oldest entries drop off, newest survive
                local small = K.new(3)
                for i = 1, 5 do K.record(small, { time = i, name = "f" .. i, status = "done" }) end
                assert(#small.entries == 3, "capped at 3")
                assert(small.entries[1].name == "f3" and small.entries[3].name == "f5", "newest kept")
                assert(small.entries[1].id == 3 and small.next_id == 6, "ids keep counting")

                -- tail: newest n, oldest first
                local t = K.tail(small, 2)
                assert(#t == 2 and t[1].name == "f4" and t[2].name == "f5", "tail order")
                assert(#K.tail(small, 99) == 3, "tail clamps")
                assert(#K.tail(small, 0) == 0 and #K.tail(K.new(), 5) == 0, "empty tails")

                -- summary counts for the panel header
                local s = K.new()
                K.record(s, { time = 1, status = "queued" })
                K.record(s, { time = 2, status = "done" })
                K.record(s, { time = 3, status = "failed", error = "Net" })
                K.record(s, { time = 4, status = "done" })
                local sum = K.summary(s)
                assert(sum:find("4 events", 1, true) and sum:find("2 done", 1, true) and sum:find("1 failed", 1, true), "summary: " .. sum)

                -- panel wiring: l opens the log view, transitions are recorded,
                -- the failure reason reaches the line via ev.message
                assert(src:find('bytes == "l" or bytes == "L" -- Transfer Log view', 1, true), "l opens log")
                assert(src:find('sess.log_view = true', 1, true), "log_view set")
                assert(src:find('Transfer Log  Up/Dn:Scroll c:Clear l:Back', 1, true), "log header keys")
                assert(src:find('l:Log', 1, true), "main header advertises l:Log")
                assert(src:find('log_transfer "queued"', 1, true), "queued recorded")
                assert(src:find('log_transfer "done"', 1, true), "done recorded")
                assert(src:find('log_transfer "failed"', 1, true), "failed recorded")
                assert(src:find('log_transfer "cancelled"', 1, true), "cancelled recorded")
                assert(src:find('error: tostring(ev.message or "error")', 1, true), "error reason captured")
                assert(src:find('error: "disconnected"', 1, true), "drop reason captured")
                assert(src:find('TransferLog.line_text(e)', 1, true), "panel renders lines")
                return "ok"
                "#,
            )
            .call(tmp_dir.join("ftp_sftp_log.moon").to_string_lossy().to_string())
            .unwrap();
        assert_eq!(res, "ok");
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_ftp_sftp_directory_comparison_highlight() {
        // sftp-14: directory comparison highlight between the panes. Prove the
        // pure Compare module (statuses, index, markers, counts, summary) through
        // mlua, plus the pane wiring.
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        let tmp_dir = std::env::temp_dir().join(format!("pyro_compare_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        crate::config::ensure_plugins_in_dir(&tmp_dir).unwrap();
        assert!(vm.load_plugins_dir(&tmp_dir).is_empty());
        std::fs::write(tmp_dir.join("ftp_sftp_cmp.moon"), include_str!("../plugins/ftp_sftp.moon")).unwrap();

        let res: String = vm
            .lua
            .load(
                r#"
                local ms = require("moonscript.base")
                local path = ...
                local src = pyro.fs.read_text(path)
                local fn = assert(ms.loadstring(src, "@compare_test"))
                local mod = fn()
                local K = mod.Compare
                if not K then
                  local names = {}
                  for k in pairs(mod) do names[#names + 1] = tostring(k) end
                  table.sort(names)
                  error("module keys: " .. table.concat(names, ","))
                end

                -- keys: case-sensitive by default, folded on request
                assert(K.key("Readme") == "Readme", "case sensitive by default")
                assert(K.key("Readme", { case_insensitive = true }) == "readme", "folded on request")
                assert(K.key(nil) == "" and K.key(nil, { case_insensitive = true }) == "", "nil key")
                assert(K.key(7) == "7", "numbers coerce")

                -- index: parents never enter, duplicates keep the first row
                local llist = {
                  { name = "..", is_dir = true },
                  { name = "a.txt", size = 10, mtime = 100 },
                  { name = "b.bin", size = 20, mtime = 200 },
                  { name = "gone.txt", size = 5, mtime = 50 },
                  { name = "sub", is_dir = true, size = 0 },
                  { name = "a.txt", size = 999, mtime = 1 },
                }
                local rlist = {
                  { name = "..", is_dir = true },
                  { name = "a.txt", size = 10, mtime = 100 },
                  { name = "b.bin", size = 21, mtime = 200 },
                  { name = "sub", size = 4, mtime = 9 },
                  { name = "newer.txt", size = 1, mtime = 1 },
                }
                local li = K.index(llist)
                local oi = K.index(rlist)
                assert(li[".."] == nil, ".. never indexed")
                assert(K.index({ { name = "." }, { name = "x" } })["."] == nil, ". never indexed")
                assert(next(K.index(nil)) == nil, "nil listing -> empty index")
                assert(li["a.txt"].size == 10, "duplicate name keeps the first row")
                assert(K.index(rlist, { case_insensitive = true })["a.txt"].size == 10, "folded index")

                -- status: every documented verdict
                assert(K.status(nil, oi) == "skip", "nil row")
                assert(K.status({ name = ".." }, oi) == "skip", "parent row never compares")
                assert(K.status({ name = "." }, oi) == "skip", "cwd row never compares")
                assert(K.status({ name = "a.txt", size = 1 }, nil) == "missing", "opposite pane not listed yet")
                assert(K.status(li["gone.txt"], oi) == "missing", "absent from the other pane")
                assert(K.status(li["sub"], oi) == "type", "dir vs file")
                assert(K.status(oi["sub"], li) == "type", "type mismatch reads the same both ways")
                assert(K.status(li["a.txt"], oi) == "match", "same kind, size and mtime")
                assert(K.status(li["b.bin"], oi) == "size", "size differs")
                assert(K.status({ name = "b.bin", size = 20, mtime = 999999 }, oi) == "size", "size outranks mtime")
                assert(K.status({ name = "a.txt", size = 10, mtime = 101 }, oi) == "newer", "same size, newer here")
                assert(K.status({ name = "a.txt", size = 10, mtime = 99 }, oi) == "older", "same size, older here")
                assert(K.status({ name = "a.txt", size = 10 }, oi) == "match", "no mtime here: no invented difference")
                assert(K.status({ name = "a.txt", size = 10, mtime = 5 }, K.index({ { name = "a.txt", size = 10 } })) == "match", "no mtime there either")
                assert(K.status({ name = "x" }, K.index({ { name = "x" } })) == "match", "unknown size both sides matches")
                assert(K.status({ name = "x", size = 4 }, K.index({ { name = "x" } })) == "size", "unknown size counts as 0")
                assert(K.status({ name = "x", size = 0 }, K.index({ { name = "x" } })) == "match", "explicit 0 equals unknown")
                assert(K.status({ name = "sub", is_dir = true, mtime = 7 }, K.index({ { name = "sub", is_dir = true, mtime = 1 } })) == "match", "dirs compare by presence only")
                assert(K.status({ name = "A.TXT", size = 10, mtime = 100 }, oi, { case_insensitive = true }) == "match", "folded lookup finds the twin")
                assert(K.status({ name = "A.TXT", size = 10, mtime = 100 }, oi) == "missing", "case-sensitive by default")

                -- markers / colours
                assert(K.marker("match") == " ", "identical rows carry no marker")
                assert(K.marker("skip") == " " and K.marker(nil) == " ", "nothing to mark")
                assert(K.marker("missing") == "!", "missing marker")
                assert(K.marker("size") == "~" and K.marker("newer") == ">" and K.marker("older") == "<" and K.marker("type") == "?", "diff markers")
                assert(K.color(nil) == "\x1b[37m" and K.color("nonsense") == "\x1b[37m", "unknown status -> default colour")
                for _, s in ipairs(K.STATUSES) do
                  local c = K.color(s)
                  assert(type(c) == "string" and c:sub(1, 1) == "\x1b", "colour per status: " .. s)
                  assert(type(K.marker(s)) == "string", "marker per status: " .. s)
                end
                assert(K.color("missing") ~= K.color("size"), "the two main verdicts read differently")

                -- mark_line: the marker takes the row's own first column (width-safe)
                local row = " a.txt          10B"
                assert(K.mark_line(row, "missing") == "!a.txt          10B", "marker replaces the leading space")
                assert(#K.mark_line(row, "size") == #row, "width preserved")
                assert(K.mark_line(row, "match") == row, "match leaves the row alone")
                assert(K.mark_line(row, nil) == row, "no status leaves the row alone")
                assert(K.mark_line(nil, "missing") == nil, "nil row stays nil")
                assert(K.legend():find("!=only here", 1, true) and K.legend():find("~=size", 1, true), "legend explains the markers")

                -- stats: counted per direction, parents excluded
                local st = K.stats(llist, oi)
                assert(st.total == 5, ".. excluded from the total, got: " .. st.total)
                assert(st.match == 1 and st.size == 2 and st.type == 1 and st.missing == 1, "counts: " .. st.total)
                assert(st.newer == 0 and st.older == 0, "zeroed categories stay 0, not nil")
                local acc = 0
                for _, s in ipairs(K.STATUSES) do acc = acc + st[s] end
                assert(acc == st.total, "categories add up to the total")
                assert(K.stats(nil, oi).total == 0, "empty pane")
                assert(K.stats(llist, nil).missing == 5, "nothing listed opposite -> everything missing")

                -- summary: zero categories drop, both labels show
                local both = K.summary(st, K.stats(rlist, li))
                assert(both:find("^Compare: same 1", 1), "starts with the same count: " .. both)
                assert(both:find("size 2", 1, true) and both:find("type 1", 1, true), "difference counts shown: " .. both)
                assert(both:find("only local 1", 1, true) and both:find("only remote 1", 1, true), "both directions: " .. both)
                assert(not both:find("newer", 1, true) and not both:find("older", 1, true), "zero categories drop: " .. both)
                local same_only = K.stats({ { name = "x", size = 1 } }, K.index({ { name = "x", size = 1 } }))
                assert(K.summary(same_only, nil, { a_label = "left" }) == "Compare: same 1  only left 0", "custom label: " .. K.summary(same_only, nil, { a_label = "left" }))
                assert(K.summary(nil, nil) == "Compare: nothing to compare", "nothing compared")
                assert(K.summary({ total = 0, match = 0 }, nil) == "Compare: nothing to compare", "empty listing")

                -- pane wiring: = toggles the highlight, rows colour from the status,
                -- the lookups run against the FULL opposite listing (sftp-11 rule)
                assert(src:find('compare_on: false', 1, true), "comparison starts off")
                assert(src:find('bytes == "=" or bytes == "+" -- sftp-14', 1, true), "= toggles the comparison")
                assert(src:find('sess.compare_on = not sess.compare_on', 1, true), "toggle flips the flag")
                assert(src:find('=:Cmp', 1, true), "header advertises the key")
                assert(src:find('Compare.legend!', 1, true), "legend shown while comparing")
                assert(src:find('sess.local_all else sess.remote_all', 1, true), "index built from full listings")
                assert(src:find('Compare.status(le, l_ref)', 1, true), "local rows compared against the remote dir")
                assert(src:find('Compare.status(re, r_ref)', 1, true), "remote rows compared against the local dir")
                assert(src:find('Compare.mark_line(l_txt, l_st)', 1, true), "left marker rendered")
                assert(src:find('Compare.mark_line(r_txt, r_st)', 1, true), "right marker rendered")
                assert(src:find('Compare.color l_st', 1, true), "left row coloured by status")
                assert(src:find('Compare.color r_st', 1, true), "right row coloured by status")
                assert(src:find('Compare.summary st, nil, { a_label: pane }', 1, true), "footer reports the comparison")
                return "ok"
                "#,
            )
            .call(tmp_dir.join("ftp_sftp_cmp.moon").to_string_lossy().to_string())
            .unwrap();
        assert_eq!(res, "ok");
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_ssh_terminal_disconnect_notice_and_reconnect_key() {
        // ssh-03: disconnect detection + "Press Enter to reconnect". Detection
        // is the Rust layer: pty_read_loop always emits SshEvent::Closed with a
        // reason once the ssh process exits (proven end-to-end by the PTY test
        // in src/ssh.rs) and a silently dead peer dies via the ssh keepalive
        // flags proven in test_build_ssh_command_options. The plugin side must
        // (1) print a banner naming that reason and (2) reconnect on Enter/r/R
        // — the pure Disconnect layer, proven through mlua here.
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        let tmp_dir = std::env::temp_dir().join(format!("pyro_ssh_disc_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        crate::config::ensure_plugins_in_dir(&tmp_dir).unwrap();
        assert!(vm.load_plugins_dir(&tmp_dir).is_empty());
        std::fs::write(tmp_dir.join("ssh_term_disc.moon"), include_str!("../plugins/ssh_terminal.moon")).unwrap();

        let res: String = vm
            .lua
            .load(
                r#"
                local ms = require("moonscript.base")
                local path = ...
                local src = assert(pyro.fs.read_text(path))
                local fn = assert(ms.loadstring(src, "@ssh_disc_test"))
                local D = assert(fn().Disconnect, "plugin must export Disconnect")

                -- banner: names the close reason, advertises the way back, and
                -- lands on its own line in yellow (reset after)
                local n = D.notice("exited (exit status: 255)")
                assert(n:find("[pyro] SSH session closed (exited (exit status: 255)).", 1, true), n)
                assert(n:find("Press [r] or [Enter] to reconnect.", 1, true), "reconnect hint")
                assert(n:sub(1, 2) == "\r\n" and n:sub(-2) == "\r\n", "own line")
                assert(n:find("\27[33m", 1, true) and n:find("\27[0m", 1, true), "yellow, reset")

                -- nil/empty reasons render as eof, never as an empty pair of parens
                assert(D.notice(nil):find("closed (eof)", 1, true), "nil -> eof")
                assert(D.notice(""):find("closed (eof)", 1, true), "empty -> eof")
                assert(D.notice("closed"):find("closed (closed)", 1, true), "plain reason kept")

                -- reconnect keys: Enter (CR), r, R — and nothing else
                assert(D.reconnect_key("\r"), "Enter reconnects")
                assert(D.reconnect_key("r") and D.reconnect_key("R"), "r/R reconnect")
                assert(not D.reconnect_key("\n"), "bare LF is not the Enter we emit")
                assert(not D.reconnect_key("x"), "plain key no-op")
                assert(not D.reconnect_key(""), "empty no-op")
                assert(not D.reconnect_key("rr"), "no substring matching")
                assert(not D.reconnect_key(nil), "nil no-op")

                -- wiring contract: the ssh close event shows the banner, the
                -- terminal input gate consults the key rule, and a reconnect
                -- attempt clears the disconnected flag before dialling
                assert(src:find("Disconnect.notice(reason)", 1, true), "on_close banner")
                assert(src:find("Disconnect.reconnect_key(bytes)", 1, true), "on_input gate")
                assert(src:find("disconnected = false", 1, true), "reconnect resets flag")
                assert(src:find("elseif disconnected and Disconnect.reconnect_key(bytes)", 1, true), "gate only when disconnected")
                -- scope: moonscript only makes `Disconnect` a local from its
                -- assignment on, so it must precede connect_host or the
                -- callbacks above read a nil global when a session drops
                local d_at = src:find("\nDisconnect =", 1, true)
                local c_at = src:find("\nconnect_host = ", 1, true)
                assert(d_at and c_at and d_at < c_at, "Disconnect must be defined before connect_host")
                return "ok"
                "#,
            )
            .call(tmp_dir.join("ssh_term_disc.moon").to_string_lossy().to_string())
            .unwrap();
        assert_eq!(res, "ok");
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_ssh_terminal_forwards_pure_layer() {
        // ssh-09b: the plugin-side per-site forwards layer. Forwards is the
        // pure on/off bookkeeping (no pyro.* calls): rows/toggle/
        // enabled_lists/summary, plus Auth.split_specs for the form input
        // and the serialize round-trip for all three forward lists.
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        let tmp_dir = std::env::temp_dir().join(format!("pyro_fw_layer_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        crate::config::ensure_plugins_in_dir(&tmp_dir).unwrap();
        assert!(vm.load_plugins_dir(&tmp_dir).is_empty());
        std::fs::write(
            tmp_dir.join("ssh_term_fw.moon"),
            include_str!("../plugins/ssh_terminal.moon"),
        )
        .unwrap();

        let res: String = vm
            .lua
            .load(
                r#"
                local ms = require("moonscript.base")
                local path = ...
                local src = assert(pyro.fs.read_text(path))
                local fn = assert(ms.loadstring(src, "@ssh_fw_test"))
                local M = assert(fn())
                local F = assert(M.Forwards, "plugin must export Forwards")
                local A = assert(M.Auth, "plugin must export Auth")

                -- a site with two -L and one -R, nothing switched off yet
                local e = { name = "db", host = "db.example",
                  local_forwards = { "8080:db:3306", "1080" },
                  remote_forwards = { "2080:api:80" } }

                -- rows: -L entries first, then -R, each with flag/spec/key/on
                local rows = F.rows(e)
                assert(#rows == 3, "three saved forwards")
                assert(rows[1].flag == "L" and rows[1].spec == "8080:db:3306", "L first")
                assert(rows[2].key == "L 1080", "key carries the flag")
                assert(rows[3].flag == "R" and rows[3].on, "R listed and on")

                -- toggle flips state, persists via forwards_off, flips back
                assert(F.toggle(e, "R 2080:api:80") == false, "toggle returns NEW state (off)")
                assert(F.is_off(e, "R 2080:api:80"), "off is remembered")
                assert(F.toggle(e, "L 1080") == false, "flip a -L off too")
                assert(F.toggle(e, "R 2080:api:80") == true, "flip back on")
                assert(not F.is_off(e, "R 2080:api:80"), "on again")

                -- unknown keys refuse and change nothing
                local before = #(e.forwards_off or {})
                assert(F.toggle(e, "L 9999") == nil, "unknown key -> nil")
                assert(F.toggle(e, "R 9999:x") == nil, "unknown -R key -> nil")
                assert(#(e.forwards_off or {}) == before, "unknown key changes nothing")

                -- enabled_lists: only the ON specs, split per flag, nil when empty
                local loc, rem = F.enabled_lists(e)
                assert(loc and #loc == 1 and loc[1] == "8080:db:3306", "only the one on -L")
                assert(rem and #rem == 1 and rem[1] == "2080:api:80", "R back on")
                F.toggle(e, "R 2080:api:80")
                F.toggle(e, "L 8080:db:3306")
                local l2, r2 = F.enabled_lists(e)
                assert(l2 == nil and r2 == nil, "all off -> nil lists (connect contract)")

                -- summary lines for the list rows / details pane
                local e2 = { local_forwards = { "1234:localhost:80" } }
                assert(F.summary(e2) == "1 on", "one on")
                F.toggle(e2, "L 1234:localhost:80")
                assert(F.summary(e2) == "1 off", "one off")
                e2.remote_forwards = { "2080:api:80", "9000:0.0.0.0:3000" }
                assert(F.summary(e2) == "2 on, 1 off", "mixed tally")
                F.toggle(e2, "L 1234:localhost:80")
                assert(F.summary(e2) == "3 on", "back to all on")
                assert(F.summary({}) == nil, "no forwards -> nil")

                -- Auth.split_specs: the form's semicolon-separated input
                local sp = A.split_specs(" 8080:db:3306; 9000:0.0.0.0:3000 ;; ")
                assert(sp and #sp == 2 and sp[2] == "9000:0.0.0.0:3000", "split + trim")
                assert(A.split_specs("") == nil, "empty -> nil")
                assert(A.split_specs(";  ;") == nil, "blanks -> nil")

                -- the three forward lists survive a serialize -> load round-trip
                local body = A.serialize({ { name = "x", host = "h", port = 22, user = "",
                  identity_file = "", use_agent = true,
                  local_forwards = { "8080:db:3306" },
                  remote_forwards = { "2080:api:80" },
                  forwards_off = { "R 2080:api:80" } } })
                local back = assert(ms.loadstring(body, "@roundtrip"))()
                local b1 = back[1]
                assert(b1.local_forwards[1] == "8080:db:3306", "-L round-trip")
                assert(b1.remote_forwards[1] == "2080:api:80", "-R round-trip")
                assert(b1.forwards_off[1] == "R 2080:api:80", "off-set round-trip")

                -- wiring contract: the dial consults enabled_lists, connect
                -- gets BOTH forward params, Ctrl+F opens the manager, and the
                -- quick input toggles the option scan.
                assert(src:find("Forwards.enabled_lists entry", 1, true), "dial uses enabled_lists")
                assert(src:find("local_forwards: loc_fw", 1, true), "connect -L param")
                assert(src:find("remote_forwards: rem_fw", 1, true), "connect -R param")
                assert(src:find('ctrl_ch == "f"', 1, true), "Ctrl+F opens the manager")
                assert(src:find("state.parse_local = not state.parse_local", 1, true), "Ctrl+P toggle")
                assert(src:find("state.parse_remote = not state.parse_remote", 1, true), "Ctrl+R toggle")
                -- scope: moonscript locals only bind from their assignment on,
                -- so Forwards must precede connect_host (closure capture).
                local f_at = src:find("\nForwards =", 1, true)
                local c_at = src:find("\nconnect_host = ", 1, true)
                assert(f_at and c_at and f_at < c_at, "Forwards must be defined before connect_host")
                return "ok"
                "#,
            )
            .call(tmp_dir.join("ssh_term_fw.moon").to_string_lossy().to_string())
            .unwrap();
        assert_eq!(res, "ok");
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_ssh_terminal_hostkey_gate_and_connect_wiring() {
        // ssh-04b: the plugin-side trust gate. HostKeyGate is the pure
        // decision table (no pyro.* calls) that the Popup TUI prompts act
        // on; the wiring contract below pins that a dial only happens after
        // probe + verify said yes, on first connect AND on reconnect.
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        let tmp_dir = std::env::temp_dir().join(format!("pyro_hkgate_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        crate::config::ensure_plugins_in_dir(&tmp_dir).unwrap();
        assert!(vm.load_plugins_dir(&tmp_dir).is_empty());
        std::fs::write(
            tmp_dir.join("ssh_term_gate.moon"),
            include_str!("../plugins/ssh_terminal.moon"),
        )
        .unwrap();

        let res: String = vm
            .lua
            .load(
                r#"
                local ms = require("moonscript.base")
                local path = ...
                local src = assert(pyro.fs.read_text(path))
                local fn = assert(ms.loadstring(src, "@ssh_gate_test"))
                local G = assert(fn().HostKeyGate, "plugin must export HostKeyGate")

                -- decision table: probe failure outranks everything (never dial blind)
                assert(G.action(false, nil) == "probe_failed", "probe down")
                assert(G.action(false, "trusted") == "probe_failed", "failed probe outranks")
                assert(G.action(true, "trusted") == "connect", "known key dials")
                assert(G.action(true, "unknown") == "ask", "new key asks once")
                for _, d in ipairs({ "changed", "revoked", "no_plain_key" }) do
                    assert(G.action(true, d) == "refuse", d .. " refuses")
                end

                -- refusal wording names the actual problem
                assert(G.fail_reason(false, nil, "keyscan timeout"):find("keyscan timeout", 1, true))
                assert(G.fail_reason(false, nil, nil):find("unknown error", 1, true))
                assert(G.fail_reason(true, "changed"):find("CHANGED", 1, true))
                assert(G.fail_reason(true, "changed"):find("man-in-the-middle", 1, true))
                assert(G.fail_reason(true, "revoked"):find("REVOKED", 1, true))
                assert(G.fail_reason(true, "no_plain_key"):find("cert-authority", 1, true))
                assert(G.fail_reason(true, "unknown"):find("not trusted", 1, true))

                -- first-connect answer: y/yes only, Enter is No (mirrors hostkey.rs)
                assert(G.answer_is_yes("y") and G.answer_is_yes("Y"), "y trusts")
                assert(G.answer_is_yes(" yes ") and G.answer_is_yes("Yes"), "yes trusts")
                assert(not G.answer_is_yes(""), "Enter is No")
                assert(not G.answer_is_yes("ye"), "half a word is not a word")
                assert(not G.answer_is_yes("n") and not G.answer_is_yes(nil), "n/nil refuse")

                -- mismatch override: full word yes ONLY, never a bare y
                assert(G.override_ok("yes") and G.override_ok(" YES "), "full yes overrides once")
                assert(not G.override_ok("y"), "a stray key must not walk into a MITM")
                assert(not G.override_ok("") and not G.override_ok(nil), "empty never overrides")
                assert(not G.override_ok("yes!"), "the word, the whole word")

                -- wiring: dial only after the gate; probe BEFORE verify;
                -- trust persisted via accept; both prompts are Popup TUIs
                local p_at = src:find("pyro.ssh.probe_host_key", 1, true)
                local v_at = src:find("pyro.hostkey.verify", 1, true)
                assert(p_at and v_at and p_at < v_at, "probe happens before verify")
                assert(src:find("pyro.hostkey.accept", 1, true), "accepted keys are saved")
                assert(src:find([[context: "popup.ssh_terminal.hostkey"]], 1, true), "Popup TUI prompts")
                assert(src:find("HostKeyPrompt.run entry", 1, true), "connect goes through the gate")
                -- exactly one dial site, inside the gate's success branch
                local calls = 0
                local rest = src
                while true do
                    local f = rest:find("start_ssh!", 1, true)
                    if not f then break end
                    calls = calls + 1
                    rest = rest:sub(f + 1)
                end
                assert(calls == 1, "start_ssh is called only from the gate, got " .. calls)
                assert(src:find("if ok\n        start_ssh!", 1, true), "dial only on a gate pass")
                -- reconnect retries the WHOLE check, not a blind redial
                assert(src:find("reconnect_key(bytes)\n        check_and_connect!", 1, true), "reconnect re-gates")
                -- a closed tab swallows late probe/prompt callbacks
                assert(src:find("closed = true", 1, true), "on_close marks the tab gone")
                assert(src:find("return if sess.closed", 1, true), "late callbacks are no-ops")
                return "ok"
                "#,
            )
            .call(tmp_dir.join("ssh_term_gate.moon").to_string_lossy().to_string())
            .unwrap();
        assert_eq!(res, "ok");
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_ssh_terminal_auth_never_persists_passwords() {
        // ssh-05: key file + ssh-agent are the persistable auth methods; the
        // plugin's pure Auth layer scrubs legacy passwords from loaded
        // configs, serializes WITHOUT a password field, and turns the
        // per-site agent toggle into ssh(1) args. Interactive password auth
        // still works (typed straight into the PTY, never stored).
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        let tmp_dir = std::env::temp_dir().join(format!("pyro_ssh_auth_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        crate::config::ensure_plugins_in_dir(&tmp_dir).unwrap();
        assert!(vm.load_plugins_dir(&tmp_dir).is_empty());
        std::fs::write(
            tmp_dir.join("ssh_term_auth.moon"),
            include_str!("../plugins/ssh_terminal.moon"),
        )
        .unwrap();

        let res: String = vm
            .lua
            .load(
                r#"
                local ms = require("moonscript.base")
                local path = ...
                local src = assert(pyro.fs.read_text(path))
                local fn = assert(ms.loadstring(src, "@ssh_auth_test"))
                local A = assert(fn().Auth, "plugin must export Auth")

                -- parse_flag: only explicit no-ish answers turn ssh-agent OFF
                assert(A.parse_flag(nil) == true, "missing flag -> agent ON")
                assert(A.parse_flag("") == true, "empty -> agent ON")
                assert(A.parse_flag("y") == true and A.parse_flag("YES") == true, "yes -> ON")
                assert(A.parse_flag("no") == false and A.parse_flag("N") == false, "no -> OFF")
                assert(A.parse_flag(" false ") == false, "padded false -> OFF")
                assert(A.parse_flag("0") == false and A.parse_flag("OFF") == false, "0/off -> OFF")
                assert(A.parse_flag(false) == false, "boolean false stays OFF")

                -- normalize: canonical shape, password DROPPED, scrub flagged
                local e, had = A.normalize({ host = "10.0.0.8", port = "2222", user = "bc", password = "hunter2" })
                assert(e.password == nil, "password dropped from the entry")
                assert(had == true, "legacy password noticed")
                assert(e.port == 2222 and e.use_agent == true, "port coerced; agent defaults ON")
                assert(e.name == "10.0.0.8", "name falls back to host")
                local e2, had2 = A.normalize({ host = "h", password = "", use_agent = "no" })
                assert(had2 == false, "an empty password field is not a secret")
                assert(e2.use_agent == false, "explicit no sticks")

                -- migrate: junk dropped, only REAL passwords counted
                local list, n = A.migrate({ { host = "a", password = "x" }, { host = "", password = "y" }, "junk", { host = "b", use_agent = false }, { host = "c", password = "" } })
                assert(n == 1, "count = entries that really carried a password, got " .. n)
                assert(#list == 3, "hostless + non-table entries skipped")
                assert(list[1].password == nil and list[1].use_agent == true, "secret gone, agent on")
                assert(list[2].use_agent == false, "agent OFF survives migration")

                -- notice: shown only when something was actually scrubbed
                assert(A.notice(nil) == nil and A.notice(0) == nil, "nothing scrubbed, no notice")
                assert(A.notice(1):find("1 saved password ", 1, true), "singular")
                assert(A.notice(2):find("2 saved passwords", 1, true), "plural")
                assert(A.notice(2):find("ssh_hosts.moon", 1, true), "names the file")

                -- serialize: round-trips through the same moon parser and
                -- a password field NEVER exists again
                local raw = A.serialize({ { name = 'Ni"na', host = "h", port = "2222", user = "u", identity_file = "~/k", use_agent = false }, { host = "x" } })
                assert(not raw:find("password", 1, true), "serialization never writes a password field")
                assert(raw:find("use_agent: false", 1, true), "agent OFF persists")
                assert(raw:find("use_agent: true", 1, true), "agent defaults ON on disk")
                local rf = assert(ms.loadstring(raw, "@roundtrip"))
                local okk, back = pcall(rf)
                assert(okk and type(back) == "table" and #back == 2, "file reparses")
                assert(back[1].name == 'Ni"na', "quote round-trip")
                assert(back[1].port == 2222 and back[1].identity_file == "~/k", "port + key path survive")
                assert(back[1].use_agent == false, "bool survives the file")
                assert(back[2].use_agent == true, "missing flag serializes as true")

                -- ssh-09a: local_forwards is a plain string list; normalize
                -- keeps it, serialize round-trips it through the file, and
                -- the connect passes it through untouched.
                local e3 = A.normalize({ host = "h", local_forwards = { "8080:db:3306", "", "[::1]:1:metrics:9" } })
                assert(e3.local_forwards and #e3.local_forwards == 2, "empty entries dropped")
                assert(e3.local_forwards[1] == "8080:db:3306" and e3.local_forwards[2] == "[::1]:1:metrics:9")
                assert(A.normalize({ host = "h" }).local_forwards == nil, "no forwards -> nil, not {}")
                assert(A.normalize({ host = "h", local_forwards = "8080:db:3306" }).local_forwards == nil, "not a table -> dropped")
                local raw2 = A.serialize({ { host = "a" }, { host = "b", local_forwards = { '8080:db:3306', "18080:m:9" } } })
                local rf2 = assert(ms.loadstring(raw2, "@fw_roundtrip"))
                local ok2, back2 = pcall(rf2)
                assert(ok2 and back2[1].local_forwards == nil, "forwardless entry serializes as before")
                assert(back2[2].local_forwards and #back2[2].local_forwards == 2 and back2[2].local_forwards[1] == '8080:db:3306', "forwards survive the file")
                -- ssh-09b: the dial asks Forwards.enabled_lists and passes BOTH
                -- filtered lists to pyro.ssh.connect (off forwards never dial).
                assert(src:find("Forwards.enabled_lists entry", 1, true), "connect gates through Forwards")
                assert(src:find('local_forwards: loc_fw', 1, true), "connect passes the ON -L list to pyro.ssh.connect")
                assert(src:find('remote_forwards: rem_fw', 1, true), "connect passes the ON -R list to pyro.ssh.connect")

                -- extra_args: the agent toggle is plain ssh(1) args
                local ea = A.extra_args({ use_agent = false })
                assert(ea[1] == "-o" and ea[2] == "IdentitiesOnly=yes" and #ea == 2, "identities only")
                assert(#A.extra_args({ use_agent = true }) == 0, "agent ON touches nothing")
                assert(#A.extra_args({}) == 0, "missing flag keeps agent ON")

                -- summary: honest about what a connect will try
                local s1 = A.summary({ identity_file = "~/id_ed", use_agent = true })
                assert(s1:find("key ~/id_ed", 1, true), "names the key file")
                assert(s1:find("ssh-agent", 1, true) and s1:find("password (interactive)", 1, true), "agent + live password")
                local s2 = A.summary({ use_agent = false })
                assert(not s2:find("ssh%-agent"), "agent OFF is not advertised")
                assert(not s2:find("key ", 1, true), "no key file, no key claim")
                assert(s2:find("password (interactive)", 1, true), "live password stays true")

                -- wiring: load migrates (and rewrites), save serializes,
                -- the flag reaches ssh(1), no auto-type sender survives
                assert(src:find("Auth.migrate res", 1, true), "load scrubs through Auth")
                assert(src:find("state.status_msg = Auth.notice scrubbed", 1, true), "scrub is reported")
                assert(src:find("Auth.serialize state.hosts", 1, true), "save uses the pure serializer")
                assert(src:find("extra_args: Auth.extra_args entry", 1, true), "agent toggle reaches ssh(1)")
                assert(src:find('state.status_msg = ""\n  load_hosts!', 1, true), "scrub notice survives the open_ui reset")
                assert(not src:find("saved_pw", 1, true), "no stored-password sender")
                assert(not src:find("password:%s*$", 1, true), "no password-prompt matcher")
                assert(not src:find('password: "', 1, true), "no password form/default field")
                return "ok"
                "#,
            )
            .call(tmp_dir.join("ssh_term_auth.moon").to_string_lossy().to_string())
            .unwrap();
        assert_eq!(res, "ok");
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_plugin_sources_are_lf_and_wiring_patterns_intact() {
        // win-fix-01: Windows CI checked plugins/ out with CRLF (no
        // .gitattributes + the runner-default core.autocrlf=true), and the
        // source-pinning wiring asserts in the ssh_terminal Lua tests match
        // EXACT "...\n..." sequences read through pyro.fs.read_text - the
        // stray \r made them die only on Windows. .gitattributes now forces
        // LF checkouts; this test keeps every plugin source CR-free on
        // every platform and pins the exact LF-sensitive wiring snippets
        // the asserts look for, so a regression names itself.
        let plugins_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins");
        let mut entries: Vec<_> = std::fs::read_dir(&plugins_dir)
            .expect("plugins/ dir must exist")
            .filter_map(|e| e.ok())
            .collect();
        entries.sort_by_key(|e| e.file_name());
        let mut checked = 0usize;
        for entry in entries {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("moon") {
                continue;
            }
            let text = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
            assert!(
                !text.contains('\r'),
                "{} contains a CR - plugin sources must checkout LF on Windows too (.gitattributes eol=lf, win-fix-01)",
                path.display()
            );
            checked += 1;
        }
        assert!(checked >= 4, "expected several .moon plugin sources, found {checked}");

        // the exact multi-line wiring patterns the Windows-failing asserts scan for
        let ssh = include_str!("../plugins/ssh_terminal.moon");
        for pat in [
            "if ok\n        start_ssh!",
            "reconnect_key(bytes)\n        check_and_connect!",
            "state.status_msg = \"\"\n  load_hosts!",
        ] {
            assert!(ssh.contains(pat), "ssh_terminal.moon lost wiring pattern {pat:?}");
        }
    }

    #[test]
    fn test_ssh_terminal_sessions_multiple_tabs_rename_and_close_confirm() {
        // ssh-06: any number of SSH tabs live side by side in the plugin's
        // Sessions registry (keyed by terminal id), F2 renames a tab through
        // a Popup TUI, and closing a tab ASKS first only while its session
        // is live (connected or still being established). The pure Sessions
        // layer is unit-tested; the popup/app wiring is pinned by source.
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        let tmp_dir = std::env::temp_dir().join(format!("pyro_ssh_sess_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        crate::config::ensure_plugins_in_dir(&tmp_dir).unwrap();
        assert!(vm.load_plugins_dir(&tmp_dir).is_empty());
        std::fs::write(
            tmp_dir.join("ssh_term_sess.moon"),
            include_str!("../plugins/ssh_terminal.moon"),
        )
        .unwrap();

        let res: String = vm
            .lua
            .load(
                r#"
                local ms = require("moonscript.base")
                local path = ...
                local src = assert(pyro.fs.read_text(path))
                local fn = assert(ms.loadstring(src, "@ssh_sess_test"))
                local S = assert(fn().Sessions, "plugin must export Sessions")

                -- multiple sessions: one entry per tab, found by terminal id
                local list = {}
                local a = S.add(list, 11, "ssh:web")
                local b = S.add(list, 12, "ssh:db")
                assert(#list == 2, "two tabs side by side")
                assert(S.find(list, 11) == a and S.find(list, 12) == b, "keyed by tid")
                assert(S.find(list, 13) == nil, "unknown tab is nil")
                assert(a.title == "ssh:web" and a.closed == false, "fresh entry")

                -- live gate: only connected-or-connecting earns a confirm
                assert(S.live(a) == false, "never-connected tab closes silently")
                b.conn_id = 77
                assert(S.live(b) == true, "connected tab is live")
                local c = S.add(list, 13, "ssh:gate")
                c.checking = true
                assert(S.live(c) == true, "host-key gate in flight is live too")
                b.closed = true
                assert(S.live(b) == false, "a dead tab never asks again")
                assert(S.live(nil) == false, "nil no-op")

                -- rename: trim + apply; blank keeps the old title; unknown tab nil
                assert(S.rename(list, 11, "  web-01  ") == "web-01", "trimmed")
                assert(a.title == "web-01", "entry carries the new title")
                assert(S.rename(list, 11, "   ") == nil, "blank keeps the current name")
                assert(a.title == "web-01", "blank changed nothing")
                assert(S.rename(list, 999, "x") == nil, "unknown tab renames nothing")

                -- confirm wording names the session and what closing does
                local msg = table.concat(S.confirm_text("web-01"), "\n")
                assert(msg:find("'web-01'", 1, true), "names the tab")
                assert(msg:find("KILLS", 1, true), "names the consequence")

                -- remove by tid leaves the other sessions untouched
                S.remove(list, 11)
                assert(S.find(list, 11) == nil and S.find(list, 12) == b, "only the closed one")
                assert(S.remove(list, 11) == nil, "remove is idempotent")

                -- wiring: the app consults the plugin BEFORE closing the tab
                assert(src:find("on_close_request: (tid) ->", 1, true), "close gate registered")
                assert(src:find("if s and Sessions.live s", 1, true), "ask only while live")
                assert(src:find("ClosePrompt.open s", 1, true), "live close opens the confirm")
                assert(src:find("pyro.term.close tid", 1, true), "Yes closes the tab itself")
                assert(src:find([[context: "popup.ssh_terminal.tabclose"]], 1, true), "confirm is a Popup TUI")
                -- F2 renames THIS tab through a Popup TUI and retitles it
                assert(src:find([[bytes == "\x1bOQ"]], 1, true), "F2 intercepted in on_input")
                assert(src:find("RenamePrompt.open sess", 1, true), "F2 opens the rename prompt")
                assert(src:find("Sessions.rename Sessions.list, tid, typed", 1, true), "rename goes through the registry")
                assert(src:find("pyro.term.set_title tid, applied", 1, true), "typed name becomes the tab title")
                assert(src:find([[context: "popup.ssh_terminal.rename"]], 1, true), "rename is a Popup TUI")
                -- every connection registers exactly one registry entry, and a
                -- close that was NOT asked (app quit, close-others) still cleans
                assert(src:find("Sessions.add Sessions.list", 1, true), "one entry per connected tab")
                assert(src:find("pyro.ssh.close conn_id", 1, true), "session closed with its tab")
                assert(src:find("Sessions.remove Sessions.list, tid", 1, true), "closed tabs leave the registry")
                return "ok"
                "#,
            )
            .call(tmp_dir.join("ssh_term_sess.moon").to_string_lossy().to_string())
            .unwrap();
        assert_eq!(res, "ok");
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_ssh_terminal_session_log_pure_layer_toggle_and_append_binding() {
        // ssh-07: F3 toggles a per-tab session log written to a timestamped
        // file under <config>/ssh-logs/. The pure SessionLog layer (safe
        // file naming, path joining, header/marker lines, path-in-notice)
        // is unit-tested; the toggle/append wiring is pinned by source; and
        // the new pyro.fs.append_text binding is exercised for real — it
        // appends (never truncates) and creates parent dirs on demand.
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        let tmp_dir = std::env::temp_dir().join(format!("pyro_ssh_log_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        crate::config::ensure_plugins_in_dir(&tmp_dir).unwrap();
        assert!(vm.load_plugins_dir(&tmp_dir).is_empty());
        std::fs::write(
            tmp_dir.join("ssh_term_log.moon"),
            include_str!("../plugins/ssh_terminal.moon"),
        )
        .unwrap();

        let log_file = tmp_dir.join("nested").join("ssh-logs").join("session.log");
        let res: String = vm
            .lua
            .load(
                r##"
                local ms = require("moonscript.base")
                local path, log_file = ...
                local src = assert(pyro.fs.read_text(path))
                local fn = assert(ms.loadstring(src, "@ssh_log_test"))
                local L = assert(fn().SessionLog, "plugin must export SessionLog")

                -- file_name: fixed stamp in, filesystem-safe timestamped name out
                assert(L.file_name("20261211-185704", "ssh:web-01") == "ssh-20261211-185704-ssh-web-01.log",
                    "stamp + sanitized label")
                assert(L.file_name("20261211-185704", "User@HOST:2222") == "ssh-20261211-185704-user-host-2222.log",
                    "lowercased, unsafe runs collapse to one dash")
                assert(L.file_name("s", nil) == "ssh-s-session.log", "nil label gets a name")
                assert(L.file_name("s", "  !!!  ") == "ssh-s-session.log", "garbage label gets a name")
                local trav = L.file_name("s", "../../etc/passwd")
                assert(not trav:find("/", 1, true), "never a path: slashes are gone")
                assert(trav:sub(1, 6) == "ssh-s-" and trav:sub(-4) == ".log", "stamp + ext shape")
                local long = L.file_name("s", string.rep("a", 100))
                assert(#long < 60, "label capped: #{long}")

                -- path_for: pure join, trailing slash tolerated, empty dir = bare name
                assert(L.path_for("/home/u/.config/pyro", "f.log") == "/home/u/.config/pyro/f.log")
                assert(L.path_for("/home/u/.config/pyro/", "f.log") == "/home/u/.config/pyro/f.log",
                    "trailing slash not doubled")
                assert(L.path_for("", "f.log") == "f.log", "no dir -> bare name")

                -- header/marker/notice: what lands in the file, what shows in the tab
                local head = L.header_text("ssh:web", "web.example:22", "20261211-185704")
                assert(head:find("# session: ssh:web", 1, true), "names the session")
                assert(head:find("# target: web.example:22", 1, true), "names the target")
                assert(head:find("# started: 20261211-185704", 1, true), "names the start")
                assert(L.marker_text("paused", "18:57:00") == "-- logging paused 18:57:00 --\r\n",
                    "boundary markers are exact")
                local on = L.notice_text(true, "/x/ssh-1.log")
                assert(on:find("/x/ssh-1.log", 1, true) and on:find("ON", 1, true), "ON notice shows the path")
                local off = L.notice_text(false, "/x/ssh-1.log")
                assert(off:find("/x/ssh-1.log", 1, true), "pause notice STILL shows the path")

                -- wiring: F3 toggles through toggle_log; on_data mirrors raw
                -- bytes to the log ONLY while enabled; notices reach the tab.
                assert(src:find([=[bytes == "\x1bOR"]=], 1, true), "F3 intercepted in on_input")
                assert(src:find("toggle_log sess", 1, true), "F3 routes to the toggle")
                assert(src:find("toggle_log = (s) ->", 1, true), "pure toggle helper exists")
                assert(src:find("pyro.fs.append_text(sess.log_path, bytes) if sess.log_on", 1, true),
                    "raw output mirrored only while enabled")
                assert(src:find("SessionLog.file_name(stamp, s.title)", 1, true), "timestamped per-tab file")
                assert(src:find([["ssh-logs")]], 1, true), "lives under <config>/ssh-logs/")
                assert(src:find("SessionLog.notice_text(s.log_on, s.log_path)", 1, true),
                    "path shown in the tab on every toggle")
                assert(src:find("pyro.fs.append_text(sess.log_path, notice) if sess.log_on", 1, true),
                    "disconnect notice lands in the log too")

                -- pyro.fs.append_text for real: creates parents, appends, never
                -- truncates, returns (true, nil) on success.
                local ok1, err1 = pyro.fs.append_text(log_file, "alpha\n")
                assert(ok1 and err1 == nil, "append creates parent dirs + file")
                assert(pyro.fs.append_text(log_file, "bravo\n"))
                assert(pyro.fs.read_text(log_file) == "alpha\nbravo\n", "append-only")
                return "ok"
                "##,
            )
            .call((tmp_dir.join("ssh_term_log.moon").to_string_lossy().to_string(), log_file.to_string_lossy().to_string()))
            .unwrap();
        assert_eq!(res, "ok");
        let written = std::fs::read_to_string(&log_file).unwrap();
        assert_eq!(written, "alpha\nbravo\n");
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_ssh10_cross_open_ssh_side_handoff_and_wiring() {
        // ssh-10: the SSH half of cross-open. Pure Handoff layer (host/dir
        // validation, shell-quoted cd, best-effort pwd-reply scan, payload ->
        // connect_host entry, latest-wins mailbox) is unit-tested; the F4
        // probe + connect-time cd + bus/mailbox drain are pinned by source.
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        let tmp_dir = std::env::temp_dir().join(format!("pyro_ssh10_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        crate::config::ensure_plugins_in_dir(&tmp_dir).unwrap();
        assert!(vm.load_plugins_dir(&tmp_dir).is_empty());
        std::fs::write(
            tmp_dir.join("ssh_term_fw10.moon"),
            include_str!("../plugins/ssh_terminal.moon"),
        )
        .unwrap();

        let res: String = vm
            .lua
            .load(
                r##"
                local ms = require("moonscript.base")
                local path = ...
                local src = assert(pyro.fs.read_text(path))
                local fn = assert(ms.loadstring(src, "@ssh10_test"))
                local L = assert(fn().Handoff, "plugin must export Handoff")

                -- validators: printable host, clean absolute dir, sane port
                assert(L.valid_host("files.example.org"))
                assert(not L.valid_host(""), "empty host")
                assert(not L.valid_host("bad host"), "spaces are out")
                assert(not L.valid_host("bad\rhost"), "control chars are out")
                assert(L.valid_dir("/srv/my app"), "spaces allowed in a dir")
                assert(L.valid_dir("/"))
                assert(not L.valid_dir("srv"), "relative dir")
                assert(not L.valid_dir("/bad\npath"), "LF could inject keystrokes")
                assert(not L.valid_dir("/bad\rpath"), "CR too")
                assert(L.clean_port("2222") == 2222)
                assert(L.clean_port(99999) == nil, "port out of range")
                assert(L.clean_port("ssh") == nil)

                -- cd_command: single-quoted, '\'' -escaped, CRLF terminated;
                -- anything not a clean absolute path is refused outright.
                assert(L.cd_command("/srv/my app") == "cd '/srv/my app'\r\n", "spaces survive")
                assert(L.cd_command("/tmp/it's") == "cd '/tmp/it'\\''s'\r\n", "quote escaped")
                assert(L.cd_command("/") == "cd '/'\r\n")
                assert(L.cd_command("etc") == nil, "no relative cd")
                assert(L.cd_command("") == nil, "no empty cd")
                assert(L.cd_command("/tmp/a\rb") == nil, "no CR smuggling")
                assert(L.cd_command("/x'; rm -rf /\r") == nil, "no injection at all")

                -- scan_pwd: the reply line stands alone, printable, no spaces;
                -- prompt echo and wrapped junk never win.
                assert(L.scan_pwd("/home/you\r\n") == "/home/you", "bare reply")
                assert(L.scan_pwd("u@h:~$ pwd\r\n/home/you\r\n") == "/home/you", "echo then reply")
                assert(L.scan_pwd("u@h:~$ pwd\r") == nil, "nothing yet")
                assert(L.scan_pwd("/tmp $ pwd\r\n") == nil, "prompt with spaces is not a reply")
                assert(L.scan_pwd("/tmp $ pwd\r\n/var/log\r\n") == "/var/log", "first clean line wins")
                assert(L.scan_pwd("x\r\n/a\tb\r\n") == nil, "tabbed path is beyond best effort")
                assert(L.scan_pwd("\027[0m/broken\r\n") == nil, "escape-polluted line skipped")
                assert(L.scan_pwd("") == nil, "empty buffer")
                assert(L.scan_pwd(nil) == nil, "nil buffer")

                -- ssh_entry: payload -> connect_host entry; bad host refuses,
                -- bad dir degrades to "connect without a cd".
                local e = assert(L.ssh_entry({ host = "h.example", dir = "/srv/app" }))
                assert(e.host == "h.example" and e.port == 22, "default port")
                assert(e.name == "h.example", "host labels the tab")
                assert(e.cd_dir == "/srv/app", "the folder rides along")
                local e2 = assert(L.ssh_entry({ host = "h", port = "2222", user = "bob",
                    identity_file = "/home/bob/.ssh/id", name = "Work", dir = "relative/x" }))
                assert(e2.port == 2222 and e2.user == "bob" and e2.identity_file == "/home/bob/.ssh/id")
                assert(e2.name == "Work")
                assert(e2.cd_dir == "", "junk dir never reaches the shell")
                local bad1 = { L.ssh_entry(nil) }
                assert(bad1[1] == nil and bad1[2] ~= nil, "no payload -> reason")
                local bad2 = { L.ssh_entry({ host = "" }) }
                assert(bad2[1] == nil, "no host -> refuse")

                -- mailbox: publish with no listener queues (latest wins),
                -- take drains exactly once.
                pyro._handoff = {}
                local p1 = { host = "a", dir = "/x" }
                assert(L.publish("test.ssh10.topic", p1) == "queued", "asleep receiver -> queued")
                local p2 = { host = "b", dir = "/y" }
                assert(L.publish("test.ssh10.topic", p2) == "queued", "latest payload wins")
                assert(pyro._handoff["test.ssh10.topic"] == p2, "never a burst")
                assert(L.take(pyro._handoff, "test.ssh10.topic") == p2, "take returns it once")
                assert(L.take(pyro._handoff, "test.ssh10.topic") == nil, "drained stays drained")

                -- bus: with a listener on the topic publish goes straight in.
                local got = nil
                pyro.on("test.ssh10.topic", function(pl) got = pl end)
                assert(L.publish("test.ssh10.topic", p1) == "sent", "awake receiver -> sent")
                assert(got == p1, "payload delivered by reference")
                assert(pyro._handoff["test.ssh10.topic"] == nil, "sent never queues")
                pyro._handoff = nil

                -- wiring: F4 injects the probe; on_data scans the raw stream;
                -- a handoff connect cds after settling; load drains the mailbox.
                assert(src:find([==[elseif bytes == "\x1bOS"]==], 1, true), "F4 intercepted in on_input")
                assert(src:find([==[pyro.ssh.send conn_id, "pwd\r"]==], 1, true), "pwd probe injected")
                assert(src:find("Handoff.scan_pwd sess.pwd_buf", 1, true), "reply scanned from on_data")
                assert(src:find([==[Handoff.publish "pyro.open_sftp_here"]==], 1, true), "answer shipped to SFTP")
                assert(src:find("cd_cmd = Handoff.cd_command entry.cd_dir", 1, true), "handoff dir -> quoted cd")
                assert(src:find("pyro.ssh.send sess.conn_id, cd_cmd", 1, true), "cd reaches the live shell")
                assert(src:find([==[pyro.on "pyro.open_ssh_here", open_from_handoff]==], 1, true), "bus listener")
                assert(src:find("connect_host entry", 1, true), "handoff opens the tab (gated dial path)")
                assert(src:find("Handoff.take(pyro._handoff", 1, true), "queued handoff drained at load")
                return "ok"
                "##,
            )
            .call(tmp_dir.join("ssh_term_fw10.moon").to_string_lossy().to_string())
            .unwrap();
        assert_eq!(res, "ok");
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_ssh10_cross_open_sftp_side_handoff_and_payload_round_trip() {
        // ssh-10: the SFTP half - Ctrl+E builds the payload from the live
        // session + remote pane folder; a received payload becomes a site
        // entry whose last_dir lands the pane there (via sftp-10 start_dir).
        // The cross-contract is proven end to end in one VM: ftp_sftp's
        // ssh_payload output must feed ssh_terminal's ssh_entry, and the F4
        // payload shape must feed back into sftp_site with the path intact.
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        let tmp_dir = std::env::temp_dir().join(format!("pyro_sftp10_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        crate::config::ensure_plugins_in_dir(&tmp_dir).unwrap();
        assert!(vm.load_plugins_dir(&tmp_dir).is_empty());
        std::fs::write(
            tmp_dir.join("sftp10_a.moon"),
            include_str!("../plugins/ftp_sftp.moon"),
        )
        .unwrap();
        std::fs::write(
            tmp_dir.join("sftp10_b.moon"),
            include_str!("../plugins/ssh_terminal.moon"),
        )
        .unwrap();

        let res: String = vm
            .lua
            .load(
                r##"
                local ms = require("moonscript.base")
                local ftp_path, ssh_path = ...
                local ftp_src = assert(pyro.fs.read_text(ftp_path))
                local ssh_src = assert(pyro.fs.read_text(ssh_path))
                local F = assert(ms.loadstring(ftp_src, "@sftp10_ftp")().Handoff, "ftp must export Handoff")
                local S = assert(ms.loadstring(ssh_src, "@sftp10_ssh")().Handoff, "ssh must export Handoff")
                local Fmods = ms.loadstring(ftp_src, "@sftp10_ftp2")()

                -- ssh_payload: connected site + pane folder -> SSH handoff
                local site = { name = "Work", host = "files.example", port = "2222",
                    user = "bob", identity_file = "/home/bob/.ssh/id" }
                local pl = assert(F.ssh_payload(site, "/srv/deploy"))
                assert(pl.host == "files.example" and pl.port == 2222, "exact dial target")
                assert(pl.user == "bob" and pl.identity_file == "/home/bob/.ssh/id", "auth travels")
                assert(pl.name == "Work" and pl.dir == "/srv/deploy", "label + folder")
                local nop = { F.ssh_payload(nil, "/x") }
                assert(nop[1] == nil and nop[2] ~= nil, "no site -> reason")
                assert(F.ssh_payload(site, "relative").dir == "", "junk folder dropped")

                -- sftp_site: payload -> open_transfer_tab site landing on last_dir
                local site2 = assert(F.sftp_site({ host = "h", port = 22, user = "u",
                    dir = "/var/log", name = "h" }))
                assert(site2.protocol == "sftp" and site2.last_dir == "/var/log", "lands via start_dir")
                assert(Fmods.Sites.start_dir(site2) == "/var/log", "sftp-10 start_dir consumes it")
                local bare = assert(F.sftp_site({ host = "h" }))
                assert(bare.port == 22 and bare.last_dir == "", "defaults: 22 + server default cwd")
                local junk = assert(F.sftp_site({ host = "h", dir = "not/absolute" }))
                assert(junk.last_dir == "", "junk dir never becomes a listing target")
                local bad = { F.sftp_site(nil) }
                assert(bad[1] == nil, "no payload -> refuse")

                -- cross-contract round trip, both directions, one VM:
                -- SFTP pane -> ssh_entry keeps host/port/user and the folder.
                local e = assert(S.ssh_entry(F.ssh_payload(site, "/srv/deploy")))
                assert(e.host == "files.example" and e.port == 2222 and e.user == "bob")
                assert(e.cd_dir == "/srv/deploy", "path handoff intact SFTP -> SSH")
                -- F4 payload shape -> sftp_site keeps the pwd'd folder.
                local s = assert(F.sftp_site({ host = "files.example", port = 2222,
                    user = "bob", identity_file = "/home/bob/.ssh/id", name = "Work", dir = "/home/bob" }))
                assert(s.last_dir == "/home/bob", "path handoff intact SSH -> SFTP")
                assert(s.identity_file == "/home/bob/.ssh/id", "the key travels too")

                -- mailbox on the shared pyro table, drained once by take
                pyro._handoff = {}
                assert(F.publish("test.sftp10.topic", { host = "h" }) == "queued")
                assert(F.take(pyro._handoff, "test.sftp10.topic") ~= nil, "take drains")
                assert(F.take(pyro._handoff, "test.sftp10.topic") == nil, "only once")
                pyro._handoff = nil

                -- wiring: Ctrl+E in a session tab hands the pane folder over;
                -- a payload (bus or queue) opens the Dual-Pane tab; the folder
                -- lands through the pre-existing sftp-10 start_dir path.
                assert(ftp_src:find([==[elseif bytes == "\x05"]==], 1, true), "Ctrl+E intercepted")
                assert(ftp_src:find("Handoff.ssh_payload entry, sess.remote_cwd", 1, true), "pane folder shipped")
                assert(ftp_src:find([==[Handoff.publish "pyro.open_ssh_here"]==], 1, true), "payload published")
                assert(ftp_src:find([==[pyro.on "pyro.open_sftp_here", open_from_handoff]==], 1, true), "bus listener")
                assert(ftp_src:find("Handoff.take(pyro._handoff", 1, true), "queued handoff drained at load")
                assert(ftp_src:find("open_transfer_tab site", 1, true), "handoff opens a Dual-Pane tab")
                assert(ftp_src:find("remembered = Sites.start_dir entry", 1, true), "folder lands on connect")
                return "ok"
                "##,
            )
            .call((tmp_dir.join("sftp10_a.moon").to_string_lossy().to_string(), tmp_dir.join("sftp10_b.moon").to_string_lossy().to_string()))
            .unwrap();
        assert_eq!(res, "ok");
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_term01_local_terminal_profiles_and_open() {
        // term-01: pyro.term_profiles.detect/default_profile/open are core
        // Lua API; rows are well-formed and id-unique, the default is one of
        // them, an unknown profile id is refused with a reason, and (on
        // unix) opening the default really launches a PTY shell session that
        // pyro.ssh.close tears down. Detection itself is unit-tested with a
        // fake probe in crate::term_profiles::tests.
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        let res: String = vm
            .lua
            .load(
                r#"
                local rows = pyro.term_profiles.detect()
                assert(type(rows) == "table", "detect() -> table")
                local seen = {}
                for i = 1, #rows do
                    local p = rows[i]
                    assert(type(p.id) == "string" and p.id ~= "", "profile id")
                    assert(type(p.name) == "string" and p.name ~= "", "display name")
                    assert(type(p.program) == "string" and p.program ~= "", "program path")
                    assert(type(p.args) == "table", "args is an array")
                    assert(not seen[p.id], "one row per id: " .. p.id)
                    seen[p.id] = true
                end
                local d = pyro.term_profiles.default_profile()
                if d == nil then
                    assert(#rows == 0, "default is nil only when nothing is detected")
                else
                    local hit = false
                    for i = 1, #rows do if rows[i].id == d.id then hit = true end end
                    assert(hit, "the default is one of the detected profiles")
                end
                assert(type(pyro.term_profiles.open) == "function", "open() registered")

                -- Unknown profile id: refused with a reason (no tab is opened).
                local bad, err = pyro.term_profiles.open("no-such-profile-xyz")
                assert(bad == nil, "unknown id -> nil")
                assert(tostring(err):find("no such terminal profile", 1, true), tostring(err))
                return "ok"
                "#,
            )
            .call(())
            .unwrap();
        assert_eq!(res, "ok");

        #[cfg(unix)]
        {
            // Real launch + teardown of the detected default profile.
            vm.lua
                .load(
                    r#"
                    assert(pyro.term_profiles.detect()[1], "CI hosts ship at least one profile")
                    _t01_tid, _t01_cid = pyro.term_profiles.open(nil)
                    assert(_t01_tid, tostring(_t01_cid))
                    assert(_t01_cid, "connect id returned")
                    "#,
                )
                .exec()
                .unwrap();
            let n = vm
                .lua
                .load("return #pyro.ssh.list()")
                .call::<usize>(())
                .unwrap();
            assert!(n >= 1, "the profile shell is a live session");

            vm.lua.load("pyro.ssh.close(_t01_cid)").exec().unwrap();
            let start = std::time::Instant::now();
            let mut gone = false;
            while start.elapsed() < std::time::Duration::from_secs(15) {
                vm.dispatch_pnt_events();
                let n = vm
                    .lua
                    .load("return #pyro.ssh.list()")
                    .call::<usize>(())
                    .unwrap();
                if n == 0 {
                    gone = true;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert!(gone, "closing the session tears the profile shell down");
        }
    }

    #[cfg(unix)]
    #[test]
    fn test_term_profiles_split_panes_launch_their_own_shells() {
        // term-02b2: the local-terminal tab opts into split panes.
        // on_pane_open launches its OWN PTY shell for the announced pane id,
        // a pane close reaps only that shell, and the tab close reaps the
        // rest (program-override connect per pane, keyed by session id).
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        vm.lua
            .load(
                r#"
                assert(pyro.term_profiles.detect()[1], "CI hosts ship at least one profile")
                _t02_tid = pyro.term_profiles.open(nil)
                assert(_t02_tid, "open() launches the tab shell")
                "#,
            )
            .exec()
            .unwrap();
        let tid = vm.lua.load("return _t02_tid").eval::<f64>().unwrap() as usize;
        assert!(vm.term_supports_panes(tid), "profile tabs opt into splits");

        // A group chord split pane 9001 into the tab: a SECOND shell launches
        // for it (the app announces the pane session id, the plugin connects).
        assert!(vm.emit_term_pane_open(tid, 9001, 40, 24), "on_pane_open fires");
        let n = vm
            .lua
            .load("return #pyro.ssh.list()")
            .call::<usize>(())
            .unwrap();
        assert_eq!(n, 2, "tab shell + pane shell are separate PTYs");

        // The pane dies (Ctrl+Shift+W): only its shell is reaped.
        vm.emit_term_pane_close(tid, 9001);
        let mut left = 2;
        let start = std::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_secs(15) {
            vm.dispatch_pnt_events();
            left = vm
                .lua
                .load("return #pyro.ssh.list()")
                .call::<usize>(())
                .unwrap();
            if left == 1 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(left, 1, "pane close reaps only the pane's shell");
        assert!(vm.term_supports_panes(tid), "tab callbacks survive a pane close");

        // The tab dies: every remaining shell goes with it.
        vm.emit_term_close(tid);
        let start = std::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_secs(15) {
            vm.dispatch_pnt_events();
            left = vm
                .lua
                .load("return #pyro.ssh.list()")
                .call::<usize>(())
                .unwrap();
            if left == 0 {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("tab close must reap every shell (left {left})");
    }

    #[test]
    fn test_pyro_hostkey_lua_bindings_round_trip() {
        // ssh-04b: the Lua face of src/hostkey.rs that the plugin gate sits
        // on: verify -> accept -> trusted -> changed, plus @revoked lines,
        // all through the real pyro.hostkey.* table (temp path override).
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        let kh = std::env::temp_dir().join(format!(
            "pyro_hklua_test_{}/known_hosts",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(kh.parent().unwrap());
        let _ = std::fs::remove_file(&kh);

        vm.lua
            .load(
                r#"
                local kh = ...
                local k1 = "QUJDRA=="  -- 'ABCD'
                local k2 = "QUVDRA=="  -- 'ACDE'
                local q = { host = "example", port = 2222, key_type = "ssh-ed25519" }

                -- empty store: Unknown, with the first-connect question and fp
                q.key_b64, q.path = k1, kh
                local d, i = pyro.hostkey.verify(q)
                assert(d == "unknown", d)
                assert(i.fingerprint:sub(1, 7) == "SHA256:", i.fingerprint)
                assert(i.text:find("Trust this key and connect%? %[y/N%]", 1), i.text)
                assert(i.text:find("%[example%]:2222", 1), "canonical host:port in text")
                assert(pyro.hostkey.fingerprint("ssh-ed25519", k1) == i.fingerprint, "same fp math")

                -- accept persists; the next verify is Trusted with no prompt
                local ok, err = pyro.hostkey.accept(q)
                assert(ok, tostring(err))
                d = pyro.hostkey.verify(q)
                assert(d == "trusted", d)

                -- a different key for the same host: hard warning text,
                -- with both fingerprints for the mismatch popup
                q.key_b64 = k2
                d, i = pyro.hostkey.verify(q)
                assert(d == "changed", d)
                assert(i.text:find("MISMATCH", 1), i.text)
                assert(i.stored_fingerprint ~= i.fingerprint, "stored vs received differ")
                assert(i.text:find("Type YES to override this once", 1), i.text)

                -- @revoked lines decide against the presented key
                local line = "@revoked [example]:2222 ssh-ed25519 " .. k1 .. "\n"
                assert(pyro.fs.write_text(kh, line))
                q.key_b64 = k1
                d = pyro.hostkey.verify(q)
                assert(d == "revoked", d)
                "#,
            )
            .call::<()>(kh.to_string_lossy().to_string())
            .unwrap();
        let _ = std::fs::remove_dir_all(kh.parent().unwrap());
    }

    #[test]
    fn test_load_plugins_dir_priority_local_over_installed_over_builtin() {
        let tmp_dir = std::env::temp_dir().join(format!("pyro_test_3tier_priority_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(tmp_dir.join("builtin/demo")).unwrap();
        std::fs::create_dir_all(tmp_dir.join("installed/demo")).unwrap();
        std::fs::create_dir_all(tmp_dir.join("local/demo")).unwrap();
        std::fs::create_dir_all(tmp_dir.join("builtin/core_only")).unwrap();
        std::fs::create_dir_all(tmp_dir.join("installed/core_only")).unwrap();

        std::fs::write(tmp_dir.join("builtin/demo/init.moon"), "export _tier_demo = 'builtin'").unwrap();
        std::fs::write(tmp_dir.join("installed/demo/init.moon"), "export _tier_demo = 'installed'").unwrap();
        std::fs::write(tmp_dir.join("local/demo/init.moon"), "export _tier_demo = 'local'").unwrap();
        std::fs::write(tmp_dir.join("builtin/core_only/init.moon"), "export _tier_core = 'builtin'").unwrap();
        std::fs::write(tmp_dir.join("installed/core_only/init.moon"), "export _tier_core = 'installed'").unwrap();

        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        let errs = vm.load_plugins_dir(&tmp_dir);
        let _ = std::fs::remove_dir_all(&tmp_dir);
        assert!(errs.is_empty(), "unexpected plugin errors: {errs:?}");
        assert_eq!(
            vm.get_or_create_plugin_env("demo")
                .unwrap()
                .get::<String>("_tier_demo")
                .unwrap(),
            "local"
        );
        assert_eq!(
            vm.get_or_create_plugin_env("core_only")
                .unwrap()
                .get::<String>("_tier_core")
                .unwrap(),
            "installed"
        );
    }

    #[test]
    fn test_bundled_builtin_wins_and_quarantines_legacy_local_flat_moon() {
        let base = std::env::temp_dir().join(format!("pyro_test_shadow_fix_{}", std::process::id()));
        let plugins_dir = base.join("plugins");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(plugins_dir.join("local/ssh_terminal")).unwrap();
        // Legacy flat local/*.moon colliding with builtin ftp_sftp
        std::fs::write(plugins_dir.join("local/ftp_sftp.moon"), "error('legacy ftp_sftp must not run')").unwrap();
        // Directory-style local plugin shadowing bundled ssh_terminal -> builtin still wins
        std::fs::write(plugins_dir.join("local/ssh_terminal/init.moon"), "export _shadow_ran = true").unwrap();

        crate::config::ensure_plugins_in_dir(&plugins_dir).unwrap();
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        let errs = vm.load_plugins_dir(&plugins_dir);
        assert!(errs.is_empty(), "unexpected errors: {errs:?}");
        // Flat local/ftp_sftp.moon moved to ../pyro_legacy_plugins/ftp_sftp.moon
        assert!(!plugins_dir.join("local/ftp_sftp.moon").exists());
        assert!(base.join("pyro_legacy_plugins/ftp_sftp.moon").is_file());
        // Builtin ftp_sftp and ssh_terminal won (local dir shadow did not run)
        let cmds = vm.list_plugin_commands();
        assert!(cmds.iter().any(|(id, _)| id.starts_with("ftp_sftp:")), "builtin ftp_sftp missing: {cmds:?}");
        assert!(cmds.iter().any(|(id, _)| id.starts_with("ssh_terminal:")), "builtin ssh_terminal missing: {cmds:?}");
        let ssh_env = vm.get_or_create_plugin_env("ssh_terminal").unwrap();
        assert!(ssh_env.get::<mlua::Value>("_shadow_ran").unwrap().is_nil());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn test_pnt_plugin_isolation_release_all_scoped_to_plugin_id() {
        use std::io::ErrorKind;
        use std::net::TcpListener;
        use std::sync::mpsc::{RecvTimeoutError, TryRecvError};
        use std::time::Duration;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (accepted_tx, accepted_rx) = std::sync::mpsc::channel::<()>();
        let (done_tx, done_rx) = std::sync::mpsc::sync_channel::<()>(1);
        let server = std::thread::spawn(move || {
            // Bounded-poll accept loop: this thread must never sit inside a
            // blocking accept(), because a pending PNT dial can be cancelled
            // before it reaches the listener (on Linux such half-open sockets
            // never enter the accept queue). The done channel doubles as the
            // stop signal, so teardown always joins in bounded time.
            listener.set_nonblocking(true).expect("nonblocking listener");
            let mut held = Vec::new();
            while held.len() < 2 {
                match done_rx.try_recv() {
                    Ok(()) | Err(TryRecvError::Disconnected) => return,
                    Err(TryRecvError::Empty) => {}
                }
                match listener.accept() {
                    Ok((s, _)) => {
                        held.push(s);
                        let _ = accepted_tx.send(());
                    }
                    Err(ref e) if e.kind() == ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    Err(_) => break,
                }
            }
            // Bounded wait for the test's release signal; a failed test drops
            // done_tx and disconnects immediately, so this thread still exits.
            let _ = done_rx.recv_timeout(Duration::from_secs(30));
        });

        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        vm.set_current_plugin(Some("alpha")).unwrap();
        vm.lua
            .load(format!(
                r#"
                pyro.bus.subscribe("alpha.*", function() end)
                pyro.net.connect({{ host = "127.0.0.1", port = {port}, framing = "line", lang = "lua", script = "return {{ on_receive = function() error('boom') end }}" }})
                "#
            ))
            .exec()
            .unwrap();
        vm.set_current_plugin(Some("beta")).unwrap();
        vm.lua
            .load(format!(
                r#"
                pyro.bus.subscribe("beta.*", function() end)
                pyro.net.connect({{ host = "127.0.0.1", port = {port}, framing = "line", lang = "lua", script = "return {{}}" }})
                "#
            ))
            .exec()
            .unwrap();
        vm.set_current_plugin(None).unwrap();

        // Synchronize with the listener before any release_plugin call: both
        // loopback connections must have completed their handshakes and been
        // accepted, so a release can never cancel a dial the server thread is
        // still waiting on. Bounded deadline (not sleeps) decides readiness.
        for n in 1..=2 {
            match accepted_rx.recv_timeout(Duration::from_secs(15)) {
                Ok(()) => {}
                Err(RecvTimeoutError::Timeout) => {
                    panic!("server did not accept loopback connection {n}/2 within 15s");
                }
                Err(RecvTimeoutError::Disconnected) => {
                    panic!("server thread exited before accepting both connections");
                }
            }
        }

        let (bus_before, pnt_before) = vm.audit_pnt_and_bus_counts();
        assert_eq!(bus_before, 2);
        assert_eq!(pnt_before.ledger_plugins, 2);
        assert_eq!(pnt_before.ledger_conns, 2);

        vm.release_plugin("alpha");
        let (bus_mid, pnt_mid) = vm.audit_pnt_and_bus_counts();
        assert_eq!(bus_mid, 1);
        assert_eq!(pnt_mid.ledger_plugins, 1);
        assert_eq!(pnt_mid.ledger_conns, 1);

        vm.release_plugin("beta");
        let (bus_end, pnt_end) = vm.audit_pnt_and_bus_counts();
        assert_eq!(bus_end, 0);
        assert_eq!(pnt_end.ledger_plugins, 0);
        assert_eq!(pnt_end.ledger_conns, 0);
        assert_eq!(pnt_end.handlers_count, 0);
        assert_eq!(pnt_end.writers_count, 0);
        let _ = done_tx.send(());
        let _ = server.join();
    }

    #[test]
    fn test_pnt_1000_cycle_activate_deactivate_zero_leak() {
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_c = std::sync::Arc::clone(&stop);
        let server = std::thread::spawn(move || {
            let _ = listener.set_nonblocking(true);
            while !stop_c.load(std::sync::atomic::Ordering::Relaxed) {
                match listener.accept() {
                    Ok((s, _)) => drop(s),
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                    Err(_) => break,
                }
            }
        });

        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        let cycle_script = format!(
            r#"
            pyro.bus.subscribe("leak.*", function() end)
            pyro.net.connect({{
                host = "127.0.0.1",
                port = {port},
                framing = "line",
                lang = "lua",
                script = "return {{ on_connect = function() end, on_receive = function() end, on_close = function() end }}",
            }})
            "#
        );

        // Warm up 1 cycle so lazy PNT VM + baseline registry slots are initialized
        let _ = vm.get_or_create_plugin_env("leak_probe").unwrap();
        vm.set_current_plugin(Some("leak_probe")).unwrap();
        vm.lua.load(&cycle_script).exec().unwrap();
        vm.set_current_plugin(None).unwrap();
        vm.release_plugin("leak_probe");
        let _ = vm.lua.gc_collect();
        vm.lua.expire_registry_values();

        let (bus_base, pnt_base) = vm.audit_pnt_and_bus_counts();
        let main_reg_base = crate::pnt::count_lua_registry_int_keys(&vm.lua);
        assert_eq!(bus_base, 0);
        assert_eq!(vm.main_plugin_envs_count(), 0);
        assert_eq!(pnt_base.ledger_plugins, 0);
        assert_eq!(pnt_base.ledger_conns, 0);
        assert_eq!(pnt_base.handlers_count, 0);
        assert_eq!(pnt_base.writers_count, 0);
        assert_eq!(pnt_base.plugin_envs_count, 0);

        for _ in 0..1000 {
            let _ = vm.get_or_create_plugin_env("leak_probe").unwrap();
            vm.set_current_plugin(Some("leak_probe")).unwrap();
            vm.lua.load(&cycle_script).exec().unwrap();
            vm.set_current_plugin(None).unwrap();
            vm.release_plugin("leak_probe");
        }
        let _ = vm.lua.gc_collect();
        vm.lua.expire_registry_values();

        let (bus_end, pnt_end) = vm.audit_pnt_and_bus_counts();
        let main_reg_end = crate::pnt::count_lua_registry_int_keys(&vm.lua);

        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = server.join();

        assert_eq!(bus_end, bus_base);
        assert_eq!(vm.main_plugin_envs_count(), 0);
        assert_eq!(pnt_end.ledger_plugins, 0);
        assert_eq!(pnt_end.ledger_conns, 0);
        assert_eq!(pnt_end.handlers_count, 0);
        assert_eq!(pnt_end.writers_count, 0);
        assert_eq!(pnt_end.plugin_envs_count, 0);
        assert_eq!(pnt_end.registry_int_keys, pnt_base.registry_int_keys);
        assert_eq!(main_reg_end, main_reg_base);
    }

    #[test]
    fn test_plugin_env_isolation_no_global_collision_and_ro_shared_globals() {
        let tmp_dir = std::env::temp_dir().join(format!("pyro_test_env_isolation_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(tmp_dir.join("local/p1")).unwrap();
        std::fs::create_dir_all(tmp_dir.join("local/p2")).unwrap();

        std::fs::write(
            tmp_dir.join("local/p1/init.moon"),
            "export SHARED_VAR = 'from_p1'\nexport collide = -> SHARED_VAR\npyro.command 'get', (-> _G_res = collide()), 'p1'",
        )
        .unwrap();
        std::fs::write(
            tmp_dir.join("local/p2/init.moon"),
            "export SHARED_VAR = 'from_p2'\nexport collide = -> SHARED_VAR\npyro.command 'get', (-> _G_res = collide()), 'p2'",
        )
        .unwrap();

        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        let errs = vm.load_plugins_dir(&tmp_dir);
        assert!(errs.is_empty(), "plugin load errors: {errs:?}");

        let env1 = vm.get_or_create_plugin_env("p1").unwrap();
        let env2 = vm.get_or_create_plugin_env("p2").unwrap();
        assert_eq!(env1.get::<String>("SHARED_VAR").unwrap(), "from_p1");
        assert_eq!(env2.get::<String>("SHARED_VAR").unwrap(), "from_p2");
        assert!(vm.lua.globals().get::<LuaValue>("SHARED_VAR").unwrap().is_nil());

        // Attempting to overwrite shared_globals from a plugin _ENV must fail
        let ro_err1 = vm
            .lua
            .load("string.sub = function() return 'hijack' end")
            .set_environment(env1.clone())
            .exec();
        assert!(ro_err1.is_err());

        let ro_err2 = vm
            .lua
            .load("pyro.command = function() end")
            .set_environment(env2.clone())
            .exec();
        assert!(ro_err2.is_err());

        // Releasing p1 removes its _ENV while leaving p2 intact
        vm.release_plugin("p1");
        assert_eq!(vm.main_plugin_envs_count(), 1);
        vm.release_plugin("p2");
        assert_eq!(vm.main_plugin_envs_count(), 0);

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_bundled_plugins_lazy_load_zero_compile_on_startup() {
        let tmp_dir = std::env::temp_dir().join(format!("pyro_test_lazy_bundled_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(tmp_dir.join("builtin/term_file_selector")).unwrap();
        std::fs::create_dir_all(tmp_dir.join("builtin/ssh_terminal")).unwrap();
        std::fs::create_dir_all(tmp_dir.join("builtin/ftp_sftp")).unwrap();

        std::fs::write(
            tmp_dir.join("builtin/term_file_selector/init.moon"),
            include_str!("../plugins/term_file_selector.moon"),
        )
        .unwrap();
        std::fs::write(
            tmp_dir.join("builtin/term_file_selector/pyro-plugin.moon"),
            include_str!("../plugins/term_file_selector.pyro-plugin.moon"),
        )
        .unwrap();
        std::fs::write(
            tmp_dir.join("builtin/ssh_terminal/init.moon"),
            include_str!("../plugins/ssh_terminal.moon"),
        )
        .unwrap();
        std::fs::write(
            tmp_dir.join("builtin/ssh_terminal/pyro-plugin.moon"),
            include_str!("../plugins/ssh_terminal.pyro-plugin.moon"),
        )
        .unwrap();
        std::fs::write(
            tmp_dir.join("builtin/ftp_sftp/init.moon"),
            include_str!("../plugins/ftp_sftp.moon"),
        )
        .unwrap();
        std::fs::write(
            tmp_dir.join("builtin/ftp_sftp/pyro-plugin.moon"),
            include_str!("../plugins/ftp_sftp.pyro-plugin.moon"),
        )
        .unwrap();

        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui.clone()).expect("LuaVm::new must succeed");

        let errs = vm.load_plugins_dir(&tmp_dir);
        assert!(errs.is_empty(), "lazy startup errors: {errs:?}");
        // Startup must NOT compile any of the 3 bundled .moon entry files
        assert_eq!(vm.compiled_plugin_count(), 0);

        // Yet all 6 command stubs must already be visible in Command Palette metadata
        let cmds = vm.list_plugin_commands();
        for expected in [
            "term_file_selector:open",
            "term_file_selector:open_window",
            "term_file_selector:open_folder",
            "ssh_terminal:open",
            "ssh_terminal:quick",
            "ftp_sftp:open",
        ] {
            assert!(
                cmds.iter().any(|(id, _)| id == expected),
                "missing lazy command stub: {expected}"
            );
        }

        // First invocation of ssh_terminal:open compiles ssh_terminal/init.moon once
        assert!(vm.run_command("ssh_terminal:open").unwrap());
        assert_eq!(vm.compiled_plugin_count(), 1);
        assert!(tui.borrow().active);
        vm.dispatch_tui_key(&tui, "Escape", None, false, false, false);
        assert!(!tui.borrow().active);

        // Second command from the same plugin reuses already-compiled module
        assert!(vm.run_command("ssh_terminal:quick").unwrap());
        assert_eq!(vm.compiled_plugin_count(), 1);
        assert!(tui.borrow().active);
        vm.dispatch_tui_key(&tui, "Escape", None, false, false, false);

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_scoped_require_namespace_isolation() {
        let tmp_dir = std::env::temp_dir().join(format!("pyro_test_scoped_require_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(tmp_dir.join("local/mod_a/lib")).unwrap();
        std::fs::create_dir_all(tmp_dir.join("local/mod_b/lib")).unwrap();

        std::fs::write(
            tmp_dir.join("local/mod_a/pyro-plugin.moon"),
            "{ name: 'mod_a', activation: { on_event: {'startup'} } }",
        )
        .unwrap();
        std::fs::write(
            tmp_dir.join("local/mod_a/lib/util.moon"),
            "{ tag: 'A' }",
        )
        .unwrap();
        std::fs::write(
            tmp_dir.join("local/mod_a/init.moon"),
            "u = require 'lib.util'\nexport GOT_TAG = u.tag",
        )
        .unwrap();

        std::fs::write(
            tmp_dir.join("local/mod_b/pyro-plugin.moon"),
            "{ name: 'mod_b', activation: { on_event: {'startup'} } }",
        )
        .unwrap();
        std::fs::write(
            tmp_dir.join("local/mod_b/lib/util.moon"),
            "{ tag: 'B' }",
        )
        .unwrap();
        std::fs::write(
            tmp_dir.join("local/mod_b/init.moon"),
            "u = require 'lib.util'\nexport GOT_TAG = u.tag",
        )
        .unwrap();

        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        let errs = vm.load_plugins_dir(&tmp_dir);
        let _ = std::fs::remove_dir_all(&tmp_dir);
        assert!(errs.is_empty(), "scoped require load errors: {errs:?}");

        assert_eq!(
            vm.get_or_create_plugin_env("mod_a")
                .unwrap()
                .get::<String>("GOT_TAG")
                .unwrap(),
            "A"
        );
        assert_eq!(
            vm.get_or_create_plugin_env("mod_b")
                .unwrap()
                .get::<String>("GOT_TAG")
                .unwrap(),
            "B"
        );

        let loaded: Table = vm
            .lua
            .globals()
            .get::<Table>("package")
            .unwrap()
            .get("loaded")
            .unwrap();
        assert!(!loaded.get::<LuaValue>("mod_a::lib.util").unwrap().is_nil());
        assert!(!loaded.get::<LuaValue>("mod_b::lib.util").unwrap().is_nil());

        vm.deactivate_plugin("mod_a");
        assert!(loaded.get::<LuaValue>("mod_a::lib.util").unwrap().is_nil());
        assert!(!loaded.get::<LuaValue>("mod_b::lib.util").unwrap().is_nil());
    }

    #[test]
    fn test_vm_both_lazy_pnt_entry_and_on_deactivate_cleanup() {
        let tmp_dir = std::env::temp_dir().join(format!("pyro_test_vm_both_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(tmp_dir.join("installed/live")).unwrap();

        std::fs::write(
            tmp_dir.join("installed/live/pyro-plugin.moon"),
            r#"{
              name: "live"
              version: "0.1.0"
              entry: "init.moon"
              pnt_entry: "pnt_worker.moon"
              vm: "both"
              activation: { on_command: {"live:open"} }
              commands: { { id: "live:open", desc: "Open Live App" } }
              permissions: { net: true }
            }"#,
        )
        .unwrap();
        std::fs::write(
            tmp_dir.join("installed/live/init.moon"),
            r#"
export MAIN_DEACTIVATED = false
pyro.bus.subscribe "live.ready", (t, v) ->
  export GOT_READY = v
pyro.command "open", (-> nil), "Open Live App"
{
  on_deactivate: ->
    export MAIN_DEACTIVATED = true
}
"#,
        )
        .unwrap();
        std::fs::write(
            tmp_dir.join("installed/live/pnt_worker.moon"),
            r#"
pyro.bus.publish "live.ready", "PNT_UP"
{
  on_deactivate: ->
    pyro.bus.publish "live.pnt_stopped", true
}
"#,
        )
        .unwrap();

        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        let errs = vm.load_plugins_dir(&tmp_dir);
        assert!(errs.is_empty(), "vm=both load errors: {errs:?}");
        assert_eq!(vm.compiled_plugin_count(), 0);
        assert!(!vm.pnt.borrow().is_active());

        assert!(vm.run_command("live:open").unwrap());
        assert_eq!(vm.compiled_plugin_count(), 1);
        assert!(vm.pnt.borrow().is_active());

        vm.dispatch_pnt_events();
        let live_env = vm.get_or_create_plugin_env("live").unwrap();
        assert_eq!(live_env.get::<String>("GOT_READY").unwrap(), "PNT_UP");
        assert!(!live_env.get::<bool>("MAIN_DEACTIVATED").unwrap());

        vm.deactivate_plugin("live");
        assert!(live_env.get::<bool>("MAIN_DEACTIVATED").unwrap());
        let (bus_end, pnt_end) = vm.audit_pnt_and_bus_counts();
        assert_eq!(bus_end, 0);
        assert_eq!(vm.main_plugin_envs_count(), 0);
        assert_eq!(pnt_end.ledger_plugins, 0);
        assert_eq!(pnt_end.plugin_envs_count, 0);

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_pnt_bus_publish_coalesce_10k_to_1_per_topic() {
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        vm.lua
            .load(
                r#"
                _seen_aapl = 0
                _seen_msft = 0
                _last_aapl = 0
                _last_msft = 0
                pyro.bus.subscribe("mkt.AAPL", function(t, v)
                    _seen_aapl = _seen_aapl + 1
                    _last_aapl = v
                end)
                pyro.bus.subscribe("mkt.MSFT", function(t, v)
                    _seen_msft = _seen_msft + 1
                    _last_msft = v
                end)
                for i = 1, 10000 do
                    pyro.bus.publish("mkt.AAPL", i, { coalesce = true })
                    pyro.bus.publish("mkt.MSFT", i * 2, { coalesce = true })
                end
                "#,
            )
            .exec()
            .unwrap();

        let dispatched = vm.dispatch_pnt_events();
        assert_eq!(dispatched, 2);
        assert_eq!(vm.lua.globals().get::<usize>("_seen_aapl").unwrap(), 1);
        assert_eq!(vm.lua.globals().get::<usize>("_seen_msft").unwrap(), 1);
        assert_eq!(vm.lua.globals().get::<i64>("_last_aapl").unwrap(), 10000);
        assert_eq!(vm.lua.globals().get::<i64>("_last_msft").unwrap(), 20000);
    }

    #[test]
    fn test_installed_plugin_runtime_permission_gate_ffi_and_process() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "pyro_perm_gate_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let inst_dir = tmp_dir.join("installed").join("sandboxed_p");
        let local_dir = tmp_dir.join("local").join("trusted_p");
        let builtin_dir = tmp_dir.join("builtin").join("core_p");
        std::fs::create_dir_all(&inst_dir).unwrap();
        std::fs::create_dir_all(&local_dir).unwrap();
        std::fs::create_dir_all(&builtin_dir).unwrap();

        std::fs::write(
            inst_dir.join("pyro-plugin.moon"),
            r#"{
              name: "sandboxed_p"
              version: "1.0.0"
              entry: "init.lua"
              activation: { on_command: {"sandboxed_p:check"} }
              commands: { { id: "sandboxed_p:check", desc: "Check" } }
              permissions: { ffi: false, process: false }
            }"#,
        )
        .unwrap();
        std::fs::write(
            inst_dir.join("init.lua"),
            r#"
            local ok_ffi, err_ffi = pcall(require, "ffi")
            local ok_exec, err_exec = pcall(os.execute, "echo hi")
            local ok_popen, err_popen = pcall(io.popen, "echo hi")
            local clock_ok = type(os.clock()) == "number"
            _G.__perm_gate_res = {
                ok_ffi = ok_ffi,
                err_ffi = tostring(err_ffi),
                ok_exec = ok_exec,
                err_exec = tostring(err_exec),
                ok_popen = ok_popen,
                err_popen = tostring(err_popen),
                clock_ok = clock_ok,
            }
            pyro.command("sandboxed_p:check", function() end, "Check")
            "#,
        )
        .unwrap();

        std::fs::write(
            local_dir.join("pyro-plugin.moon"),
            r#"{
              name: "trusted_p"
              version: "1.0.0"
              entry: "init.lua"
              activation: { on_command: {"trusted_p:check"} }
              commands: { { id: "trusted_p:check", desc: "Check" } }
              permissions: { ffi: false, process: false }
            }"#,
        )
        .unwrap();
        std::fs::write(
            local_dir.join("init.lua"),
            r#"
            local ok_ffi = pcall(require, "ffi")
            _G.__local_ffi_ok = ok_ffi
            pyro.command("trusted_p:check", function() end, "Check")
            "#,
        )
        .unwrap();

        std::fs::write(
            builtin_dir.join("pyro-plugin.moon"),
            r#"{
              name: "core_p"
              version: "1.0.0"
              entry: "init.lua"
              activation: { on_command: {"core_p:check"} }
              commands: { { id: "core_p:check", desc: "Check" } }
              permissions: { ffi: false, process: false }
            }"#,
        )
        .unwrap();
        std::fs::write(
            builtin_dir.join("init.lua"),
            r#"
            local ok_ffi = pcall(require, "ffi")
            _G.__builtin_ffi_ok = ok_ffi
            pyro.command("core_p:check", function() end, "Check")
            "#,
        )
        .unwrap();

        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");
        let errs = vm.load_plugins_dir(&tmp_dir);
        assert!(errs.is_empty(), "load errors: {errs:?}");

        assert!(vm.run_command("sandboxed_p:check").unwrap());
        let res: Table = vm.lua.globals().get("__perm_gate_res").unwrap();
        assert!(!res.get::<bool>("ok_ffi").unwrap());
        assert!(res.get::<String>("err_ffi").unwrap().contains("permission denied"));
        assert!(!res.get::<bool>("ok_exec").unwrap());
        assert!(res.get::<String>("err_exec").unwrap().contains("permission denied"));
        assert!(!res.get::<bool>("ok_popen").unwrap());
        assert!(res.get::<String>("err_popen").unwrap().contains("permission denied"));
        assert!(res.get::<bool>("clock_ok").unwrap());

        assert!(vm.run_command("trusted_p:check").unwrap());
        assert!(vm.lua.globals().get::<bool>("__local_ffi_ok").unwrap());

        assert!(vm.run_command("core_p:check").unwrap());
        assert!(vm.lua.globals().get::<bool>("__builtin_ffi_ok").unwrap());

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_installed_high_risk_permission_approval_prompt_and_persistence() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "pyro_perm_prompt_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let inst_dir = tmp_dir.join("installed").join("risky_p");
        std::fs::create_dir_all(&inst_dir).unwrap();
        std::fs::write(
            inst_dir.join("pyro-plugin.moon"),
            r#"{
              name: "risky_p"
              version: "1.2.3"
              entry: "init.lua"
              activation: { on_command: {"risky_p:run"} }
              commands: { { id: "risky_p:run", desc: "Run" } }
              permissions: { ffi: true, process: true }
            }"#,
        )
        .unwrap();
        std::fs::write(
            inst_dir.join("init.lua"),
            r#"
            local ok_ffi = pcall(require, "ffi")
            _G.__risky_ffi_ok = ok_ffi
            pyro.command("risky_p:run", function()
                _G.__risky_ran = true
            end, "Run")
            "#,
        )
        .unwrap();

        let make_vm = || {
            let ws = Rc::new(RefCell::new(Workspace::new(None)));
            let cfg = Rc::new(RefCell::new(PyroConfig::default()));
            let reload_flag = Rc::new(Cell::new(false));
            let tui = Rc::new(RefCell::new(PopupTui::new()));
            LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed")
        };

        // 1. First run: unapproved -> deferred, prompt queued
        let vm1 = make_vm();
        assert!(vm1.load_plugins_dir(&tmp_dir).is_empty());
        assert!(!vm1.run_command("risky_p:run").unwrap());
        let req = vm1
            .take_pending_permission_request()
            .expect("expected high-risk permission request");
        assert_eq!(req.plugin_id, "risky_p");
        assert!(req.permissions.ffi);
        assert!(req.permissions.process);
        assert_eq!(req.deferred_command.as_deref(), Some("risky_p:run"));

        // Approve & activate
        vm1.approve_plugin_permissions(&req.plugin_id, req.permissions)
            .unwrap();
        assert!(vm1.activate_plugin_by_name("risky_p").unwrap());
        assert!(vm1.run_command("risky_p:run").unwrap());
        assert!(vm1.lua.globals().get::<bool>("__risky_ffi_ok").unwrap());
        assert!(vm1.lua.globals().get::<bool>("__risky_ran").unwrap());
        assert!(crate::plugin_manifest::permission_approvals_path(&tmp_dir).exists());

        // 2. Second VM load from same dir: persisted approval -> no prompt, runs immediately
        let vm2 = make_vm();
        assert!(vm2.load_plugins_dir(&tmp_dir).is_empty());
        assert!(vm2.run_command("risky_p:run").unwrap());
        assert!(vm2.take_pending_permission_request().is_none());
        assert!(vm2.lua.globals().get::<bool>("__risky_ran").unwrap());

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_bus_visibility_grants_revoke_and_publisher_binding() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "pyro_bus_grants_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let broker_a = tmp_dir.join("installed").join("broker_a");
        let broker_b = tmp_dir.join("installed").join("broker_b");
        let viewer = tmp_dir.join("installed").join("viewer_p");
        std::fs::create_dir_all(&broker_a).unwrap();
        std::fs::create_dir_all(&broker_b).unwrap();
        std::fs::create_dir_all(&viewer).unwrap();

        // broker_a: exports account.* as restricted, secret.* as private; quote.* is undeclared -> default public
        std::fs::write(
            broker_a.join("pyro-plugin.moon"),
            r#"{
              name: "broker_a"
              version: "1.0.0"
              entry: "init.lua"
              activation: { on_command: {"broker_a:emit"} }
              commands: { { id: "broker_a:emit", desc: "Emit" } }
              bus: {
                publish: { "quote.*", "account.*", "secret.*" }
                exports: {
                  ["account.*"]: "restricted"
                  ["secret.*"]: "private"
                }
              }
            }"#,
        )
        .unwrap();
        std::fs::write(
            broker_a.join("init.lua"),
            r#"
            pyro.command("broker_a:emit", function()
                pyro.bus.publish("quote.aapl", 100)
                pyro.bus.publish("account.balance", 5000)
                pyro.bus.publish("secret.token", "xyz")
            end, "Emit")
            "#,
        )
        .unwrap();

        // broker_b: also publishes account.balance as restricted
        std::fs::write(
            broker_b.join("pyro-plugin.moon"),
            r#"{
              name: "broker_b"
              version: "1.0.0"
              entry: "init.lua"
              activation: { on_command: {"broker_b:emit"} }
              commands: { { id: "broker_b:emit", desc: "Emit B" } }
              bus: {
                publish: { "account.*" }
                exports: {
                  ["account.*"]: "restricted"
                }
              }
            }"#,
        )
        .unwrap();
        std::fs::write(
            broker_b.join("init.lua"),
            r#"
            pyro.command("broker_b:emit", function()
                pyro.bus.publish("account.balance", 9999)
            end, "Emit B")
            "#,
        )
        .unwrap();

        // viewer_p: subscribes to quote.*, account.*, secret.* (only account.* is in bus.subscribe)
        std::fs::write(
            viewer.join("pyro-plugin.moon"),
            r#"{
              name: "viewer_p"
              version: "1.0.0"
              entry: "init.lua"
              activation: { on_command: {"viewer_p:sub"} }
              commands: { { id: "viewer_p:sub", desc: "Sub" } }
              bus: {
                subscribe: { "account.*" }
              }
            }"#,
        )
        .unwrap();
        std::fs::write(
            viewer.join("init.lua"),
            r#"
            _G.__bus_quotes = {}
            _G.__bus_accounts = {}
            _G.__bus_secrets = {}
            pyro.command("viewer_p:sub", function()
                pyro.bus.subscribe("quote.*", function(_, v) table.insert(_G.__bus_quotes, v) end)
                pyro.bus.subscribe("account.*", function(_, v) table.insert(_G.__bus_accounts, v) end)
                pyro.bus.subscribe("secret.*", function(_, v) table.insert(_G.__bus_secrets, v) end)
            end, "Sub")
            "#,
        )
        .unwrap();

        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");
        assert!(vm.load_plugins_dir(&tmp_dir).is_empty());

        // Subscribe viewer_p
        assert!(vm.run_command("viewer_p:sub").unwrap());

        // 1 & 2: Without grant -> quote.aapl (default public) delivered; account.balance (restricted) & secret.token (private) blocked + strikes!
        assert!(vm.run_command("broker_a:emit").unwrap());
        vm.dispatch_pnt_events();
        let quotes: Table = vm.lua.globals().get("__bus_quotes").unwrap();
        let accounts: Table = vm.lua.globals().get("__bus_accounts").unwrap();
        let secrets: Table = vm.lua.globals().get("__bus_secrets").unwrap();
        assert_eq!(quotes.len().unwrap(), 1);
        assert_eq!(quotes.get::<i64>(1).unwrap(), 100);
        assert_eq!(accounts.len().unwrap(), 0, "unapproved restricted must not deliver");
        assert_eq!(secrets.len().unwrap(), 0, "private must not deliver");

        // Flush PNT command queue before reading stats
        let stats_before = vm.pnt_plugin_stats();
        let viewer_stats = stats_before
            .iter()
            .find(|s| s.plugin_id == "viewer_p")
            .expect("expected viewer_p strike stats");
        assert!(viewer_stats.strikes_in_window >= 2);
        let strikes_before = viewer_stats.strikes_in_window;

        // 3: Grant viewer_p <- account.* bound to broker_a
        vm.add_bus_grant(crate::plugin_manifest::BusGrant {
            subscriber: "viewer_p".into(),
            topic_pattern: "account.*".into(),
            publisher: "broker_a".into(),
            granted_at: 1700000000,
        })
        .unwrap();
        assert!(crate::plugin_manifest::bus_grants_path(&tmp_dir).exists());

        assert!(vm.run_command("broker_a:emit").unwrap());
        vm.dispatch_pnt_events();
        let accounts: Table = vm.lua.globals().get("__bus_accounts").unwrap();
        assert_eq!(accounts.len().unwrap(), 1, "granted restricted must deliver");
        assert_eq!(accounts.get::<i64>(1).unwrap(), 5000);

        // 5: Same topic from different publisher (broker_b) must NOT be auto-granted!
        assert!(vm.run_command("broker_b:emit").unwrap());
        vm.dispatch_pnt_events();
        let accounts: Table = vm.lua.globals().get("__bus_accounts").unwrap();
        assert_eq!(accounts.len().unwrap(), 1, "broker_b must NOT be auto-granted");
        let stats_after_b = vm.pnt_plugin_stats();
        let viewer_after_b = stats_after_b
            .iter()
            .find(|s| s.plugin_id == "viewer_p")
            .unwrap();
        assert!(viewer_after_b.strikes_in_window > strikes_before);

        // 4: Revoke grant -> immediately unsubscribes active account.* subscription
        let unsub_count = vm
            .revoke_bus_grant("viewer_p", "account.*", "broker_a")
            .unwrap();
        assert_eq!(unsub_count, 1);
        assert!(vm.list_bus_grants().is_empty());

        assert!(vm.run_command("broker_a:emit").unwrap());
        vm.dispatch_pnt_events();
        let accounts: Table = vm.lua.globals().get("__bus_accounts").unwrap();
        assert_eq!(accounts.len().unwrap(), 1, "revoked subscription must not receive");

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_bus_multi_subscriber_and_unsubscribe_during_dispatch() {
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).unwrap();

        vm.lua
            .load(
                r#"
                _G.__hits_a = 0
                _G.__hits_b = 0
                local id_a
                id_a = pyro.bus.subscribe("tick.*", function(t, v)
                    _G.__hits_a = _G.__hits_a + v.n
                    pyro.bus.unsubscribe(id_a)
                end)
                pyro.bus.subscribe("tick.*", function(t, v)
                    _G.__hits_b = _G.__hits_b + v.n
                end)
                pyro.bus.publish("tick.1", { n = 10 })
                pyro.bus.publish("tick.2", { n = 5 })
                "#,
            )
            .exec()
            .unwrap();

        let dispatched = vm.dispatch_pnt_events();
        // tick.1 hits both A & B (2), then A unsubscribes itself; tick.2 hits both snapshots or B (at least B gets 15, A gets 10 or 15; second dispatch after unsub hits only B)
        assert!(dispatched >= 3);
        assert_eq!(vm.lua.globals().get::<i64>("__hits_b").unwrap(), 15);

        vm.lua
            .load(r#"pyro.bus.publish("tick.3", { n = 7 })"#)
            .exec()
            .unwrap();
        let d2 = vm.dispatch_pnt_events();
        assert_eq!(d2, 1);
        assert_eq!(vm.lua.globals().get::<i64>("__hits_b").unwrap(), 22);
    }

    #[test]
    fn test_bundled_plugins_pad_right_zero_negative_and_deactivate() {
        let tmp = std::env::temp_dir().join(format!("pyro_builtin_r7_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        crate::config::ensure_plugins_in_dir(&tmp).unwrap();

        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui.clone()).unwrap();
        assert!(vm.load_plugins_dir(&tmp).is_empty());

        // Trigger lazy load for ssh_terminal and ftp_sftp, verify TUI opens and on_deactivate closes cleanly
        assert!(vm.run_command("ssh_terminal:open").unwrap());
        assert!(tui.borrow().active);
        vm.deactivate_plugin("ssh_terminal");
        assert!(!tui.borrow().active);

        assert!(vm.run_command("ftp_sftp:open").unwrap());
        assert!(tui.borrow().active);
        vm.deactivate_plugin("ftp_sftp");
        assert!(!tui.borrow().active);

        assert!(vm.run_command("term_file_selector:open").unwrap());
        assert!(tui.borrow().active);
        vm.deactivate_plugin("term_file_selector");
        assert!(!tui.borrow().active);

        // Verify pad_right handles width <= 0 without negative-index overflow
        let res: String = vm
            .lua
            .load(
                r#"
                local ms = require("moonscript.base")
                local fn = assert(ms.loadstring(pyro.fs.read_text(...), "@ssh_test"))
                local mod = fn()
                assert(mod.pad_right("abcdef", 0) == "")
                assert(mod.pad_right("abcdef", -3) == "")
                return mod.pad_right("ab", 4)
                "#,
            )
            .call(tmp.join("builtin").join("ssh_terminal").join("init.moon").to_string_lossy().to_string())
            .unwrap();
        assert_eq!(res, "ab  ");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_bundled_ftp_sftp_file_ops_plan_and_confirm() {
        let tmp = std::env::temp_dir().join(format!("pyro_fops_r1_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        crate::config::ensure_plugins_in_dir(&tmp).unwrap();

        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).unwrap();
        assert!(vm.load_plugins_dir(&tmp).is_empty());

        let pass: bool = vm
            .lua
            .load(
                r#"
                local ms = require("moonscript.base")
                local fn = assert(ms.loadstring(pyro.fs.read_text(...), "@fops_test"))
                local mod = fn()
                local f = assert(mod.fops, "fops export missing")
                -- parse_mode: 3-4 octal digits only
                assert(f.parse_mode("755") == 493, "755")
                assert(f.parse_mode("0644") == 420, "0644")
                assert(f.parse_mode(" 77 ") == nil, "padded 2-digit")
                assert(f.parse_mode("888") == nil, "non-octal")
                assert(f.parse_mode("0778") == nil, "4-digit non-octal")
                assert(f.parse_mode(nil) == nil, "nil")
                assert(f.mode_text(493) == "755")
                assert(f.mode_text(420) == "644")
                assert(f.mode_text(511) == "777")
                -- total_size skips dirs
                local items = { { name = "a", size = 1000 }, { name = "d", is_dir = true }, { name = "b", size = 536 } }
                assert(f.total_size(items) == 1536, "total")
                -- plan: remote delete/rename/mkdir/chmod via sftp api
                local c = f.plan("remote", "/srv", "delete", { name = "a.txt" })
                assert(c and c.api == "sftp" and c.fn == "remove" and c.path == "/srv/a.txt" and not c.is_dir, "remote delete")
                assert(f.plan("remote", "/srv", "delete", { name = ".." }) == nil, "dotdot delete")
                assert(f.plan("remote", "/srv", "delete", { name = "x", is_dir = true }).is_dir == true, "dir flag")
                local r = f.plan("remote", "/srv", "rename", { name = "old.txt" }, { new_name = " new.txt " })
                assert(r and r.fn == "rename" and r.from == "/srv/old.txt" and r.to == "/srv/new.txt", "remote rename")
                assert(f.plan("remote", "/srv", "rename", { name = "a" }, { new_name = "a" }) == nil, "unchanged")
                assert(f.plan("remote", "/srv", "rename", { name = "a" }, { new_name = "x/y" }) == nil, "slash name")
                assert(f.plan("remote", "/srv", "rename", { name = "a" }, { new_name = "" }) == nil, "empty name")
                local md = f.plan("remote", "/srv", "mkdir", nil, { name = "stuff" })
                assert(md and md.fn == "mkdir" and md.path == "/srv/stuff", "remote mkdir")
                assert(f.plan("remote", "/srv", "mkdir", nil, { name = "a/b" }) == nil, "mkdir slash")
                local cm = f.plan("remote", "/srv", "chmod", { name = "x" }, { mode = 511 })
                assert(cm and cm.fn == "chmod" and cm.mode == 511 and cm.path == "/srv/x", "remote chmod")
                assert(f.plan("remote", "/srv", "chmod", { name = "x" }, { mode = 999 }) == nil, "bad mode")
                assert(f.plan("weird", "/srv", "delete", { name = "x" }) == nil, "bad pane")
                -- plan: local delete uses fs api + pyro.fs.join paths
                local lc = f.plan("local", "/tmp/fopsroot", "delete", { name = "sub", is_dir = true })
                assert(lc and lc.api == "fs" and lc.fn == "remove" and lc.is_dir == true, "local delete")
                assert(lc.path == pyro.fs.join("/tmp/fopsroot", "sub"), "local join")
                -- confirm_text: count + total size + target path + [y/N]
                local t = f.confirm_text("delete", "remote", "/srv", items)
                assert(t:find("3 items", 1, true), "count: " .. t)
                assert(t:find("1.5K", 1, true), "size: " .. t)
                assert(t:find("/srv", 1, true), "path")
                assert(t:find("[y/N]", 1, true), "default-no")
                local one = f.confirm_text("delete", "local", "/d", { { name = "a", size = 5 } })
                assert(one:find("1 item ", 1, true), "singular: " .. one)
                assert(one:find("(empty dirs only)") == nil, "no dir note for file")
                local ddir = f.confirm_text("delete", "local", "/d", { { name = "a", is_dir = true } })
                assert(ddir:find("(empty dirs only)", 1, true) ~= nil, "dir note")
                local ct = f.confirm_text("chmod", "remote", "/srv", items, { mode = 493 })
                assert(ct:find("755", 1, true) and ct:find("3 items", 1, true), "chmod text")
                local rt = f.confirm_text("rename", "remote", "/srv", { { name = "old" } }, { new_name = "new" })
                assert(rt:find("'old'", 1, true) and rt:find("'new'", 1, true), "rename text")
                return true
                "#,
            )
            .call(tmp.join("builtin").join("ftp_sftp").join("init.moon").to_string_lossy().to_string())
            .unwrap();
        assert!(pass);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_lazy_event_command_no_match_and_drain_alerts_empty() {
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).unwrap();
        vm.emit_event("on_key", Some("a"));
        assert!(!vm.run_command("nonexistent.cmd").unwrap());
        assert_eq!(vm.compiled_plugin_count(), 0);

        // Empty _pending_alerts keeps the same table identity (no per-tick table allocation)
        let before: LuaValue = vm
            .lua
            .load("return pyro._pending_alerts")
            .eval()
            .unwrap();
        assert!(vm.drain_pending_alerts().is_empty());
        let same: bool = vm
            .lua
            .load("local prev = ...; return rawequal(prev, pyro._pending_alerts)")
            .call(before)
            .unwrap();
        assert!(same);

        // Non-empty _pending_alerts drains and resets
        vm.lua
            .load(r#"table.insert(pyro._pending_alerts, { title = "T", body = "B" })"#)
            .exec()
            .unwrap();
        assert_eq!(vm.drain_pending_alerts(), vec![("T".into(), "B".into())]);
        assert!(vm.drain_pending_alerts().is_empty());
    }

    #[test]
    fn test_bus_grant_add_dedup_and_revoke_persist() {
        let tmp = std::env::temp_dir().join(format!("pyro_bus_grant_r2_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).unwrap();
        assert!(vm.load_plugins_dir(&tmp).is_empty());

        let grant = crate::plugin_manifest::BusGrant {
            subscriber: "sub_a".into(),
            topic_pattern: "market.*".into(),
            publisher: "pub_x".into(),
            granted_at: 1_700_000_000,
        };
        vm.add_bus_grant(grant.clone()).unwrap();
        vm.add_bus_grant(grant).unwrap();
        assert_eq!(vm.list_bus_grants().len(), 1);
        assert_eq!(vm.revoke_bus_grant("sub_a", "market.*", "pub_x").unwrap(), 0);
        assert!(vm.list_bus_grants().is_empty());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    // --- TUI interval timers: pyro.tui.set_interval / clear_interval ---

    #[test]
    fn test_tui_timer_registration_clamping_and_clear() {
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        vm.lua
            .load(
                r#"
                id_small = pyro.tui.set_interval(1, function() end)
                id_big = pyro.tui.set_interval(100000000, function() end)
                assert(type(id_small) == "number")
                assert(type(id_big) == "number")
                assert(id_small ~= id_big)
            "#,
            )
            .exec()
            .expect("set_interval must accept (ms, fn)");
        assert_eq!(vm.tui_timer_count(), 2);
        // Intervals clamped into [16, 60000] ms.
        assert_eq!(vm.tui_timer_intervals_ms(), vec![16, 60_000]);
        assert!(vm.next_tui_timer_due().is_some());

        vm.lua
            .load(
                r#"
                assert(pyro.tui.clear_interval(id_small) == true)
                assert(pyro.tui.clear_interval(id_small) == false)
            "#,
            )
            .exec()
            .unwrap();
        assert_eq!(vm.tui_timer_count(), 1);

        vm.lua.load("assert(pyro.tui.clear_interval(id_big) == true)").exec().unwrap();
        assert_eq!(vm.tui_timer_count(), 0);
        assert!(vm.next_tui_timer_due().is_none());
    }

    #[test]
    fn test_tui_timer_dispatch_fires_repeats_and_clears_on_close() {
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui.clone()).expect("LuaVm::new must succeed");

        vm.lua
            .load(
                r#"
                counter = 0
                pyro.tui.open({ cols = 24, rows = 8 })
                pyro.tui.set_interval(5000, function() counter = counter + 100 end)
            "#,
            )
            .exec()
            .unwrap();
        assert!(tui.borrow().active);
        // Not yet due: dispatch must not fire or consume the timer.
        assert_eq!(vm.dispatch_tui_timers(&tui), 0);
        assert_eq!(vm.tui_timer_count(), 1);
        vm.lua.load("assert(counter == 0)").exec().unwrap();

        // Fast 16 ms timer: fires once per dispatch (missed ticks coalesce).
        vm.lua.load("pyro.tui.set_interval(16, function() counter = counter + 1 end)").exec().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(60));
        assert_eq!(vm.dispatch_tui_timers(&tui), 1);
        vm.lua.load("assert(counter == 1)").exec().unwrap();

        // Repeats on later dispatches without bursting.
        std::thread::sleep(std::time::Duration::from_millis(40));
        assert_eq!(vm.dispatch_tui_timers(&tui), 1);
        vm.lua.load("assert(counter == 2)").exec().unwrap();

        // Closing the TUI releases every timer instead of firing it.
        vm.lua.load("pyro.tui.close()").exec().unwrap();
        assert_eq!(vm.dispatch_tui_timers(&tui), 0);
        assert_eq!(vm.tui_timer_count(), 0);
        assert!(vm.next_tui_timer_due().is_none());
    }

    #[test]
    fn test_tui_timer_workarea_keeps_alive_and_warns_on_drop() {
        let _console_guard = crate::console::test_lock();
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui.clone()).expect("LuaVm::new must succeed");

        assert!(!tui.borrow().active);
        // Simulate an open workarea TUI tab without an active popup TUI.
        vm.workarea_callbacks.borrow_mut().insert(
            42,
            WorkareaTuiCallbacks {
                on_input: None,
                on_resize: None,
                on_close: None,
                on_close_request: None,
                on_pane_open: None,
                context: None,
                on_mouse: None,
                mouse_hover: false,
                mouse_err_reported: false,
                on_key: None,
                key_err_reported: false,
                owner_plugin: None,
                confirm_close: false,
                keep_alive: false,
            },
        );
        vm.lua
            .load(
                r#"
                wa_ticks = 0
                wa_tid = pyro.tui.set_interval(16, function() wa_ticks = wa_ticks + 1 end)
            "#,
            )
            .exec()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(60));
        assert_eq!(
            vm.dispatch_tui_timers(&tui),
            1,
            "tui_scoped timer must fire while a workarea TUI tab is active"
        );
        vm.lua.load("assert(wa_ticks == 1)").exec().unwrap();

        // Removing the workarea tab leaves neither popup nor workarea active:
        // timer must be dropped and a warning logged to the in-app Console.
        vm.workarea_callbacks.borrow_mut().remove(&42);
        assert_eq!(vm.dispatch_tui_timers(&tui), 0);
        assert_eq!(vm.tui_timer_count(), 0);
        let log = crate::console::format_all();
        assert!(
            log.contains("dropped tui_scoped timer"),
            "expected drop warning in console log, got:\n{log}"
        );
    }

    #[test]
    fn test_tui_timer_error_reports_once_and_stops() {
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui.clone()).expect("LuaVm::new must succeed");

        vm.lua
            .load(
                r#"
                pyro.tui.open({ cols = 24, rows = 8 })
                pyro.tui.set_interval(16, function() error("boom") end)
            "#,
            )
            .exec()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(40));
        assert_eq!(vm.dispatch_tui_timers(&tui), 1);
        // Stopped after the single report; exactly one queued alert.
        assert_eq!(vm.tui_timer_count(), 0);
        let alerts = vm.drain_pending_alerts();
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].0, "TUI Timer Error");
        assert!(alerts[0].1.contains("boom"), "alert body: {}", alerts[0].1);
        // Nothing left to fire on subsequent dispatches.
        std::thread::sleep(std::time::Duration::from_millis(40));
        assert_eq!(vm.dispatch_tui_timers(&tui), 0);
    }

    #[test]
    fn test_tui_timer_reentrant_set_interval_is_safe() {
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui.clone()).expect("LuaVm::new must succeed");

        vm.lua
            .load(
                r#"
                inner_added = false
                pyro.tui.open({ cols = 24, rows = 8 })
                pyro.tui.set_interval(16, function()
                    if not inner_added then
                        inner_added = true
                        pyro.tui.set_interval(16, function() end)
                    end
                end)
            "#,
            )
            .exec()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(40));
        assert_eq!(vm.dispatch_tui_timers(&tui), 1);
        // Outer timer re-armed + inner timer registered from inside the callback.
        assert_eq!(vm.tui_timer_count(), 2);
    }

    #[test]
    fn test_tui_timer_reopen_and_plugin_release_clear_stale() {
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui.clone()).expect("LuaVm::new must succeed");

        vm.lua.load("pyro.tui.open({ cols = 24, rows = 8 })").exec().unwrap();
        vm.set_current_plugin(Some("tickplug")).unwrap();
        vm.lua.load("pyro.tui.set_interval(5000, function() end)").exec().unwrap();
        vm.set_current_plugin(None).unwrap();
        vm.lua.load("assert(pyro.tui.set_interval(5000, function() end) ~= nil)").exec().unwrap();
        assert_eq!(vm.tui_timer_count(), 2);

        // Releasing the owning plugin drops only its timers.
        vm.release_plugin("tickplug");
        assert_eq!(vm.tui_timer_count(), 1);

        // Reopening the TUI drops all remaining TUI-scoped timers.
        vm.lua.load("pyro.tui.open({ cols = 30, rows = 10 })").exec().unwrap();
        assert_eq!(vm.tui_timer_count(), 0);
        assert!(tui.borrow().active);
    }

    #[test]
    fn test_app_timer_after_fires_once_without_active_tui() {
        // sftp-09: pyro.timer.after drives delayed reconnect attempts while
        // only a terminal tab is on screen (TUI window closed): it must fire
        // with no active TUI and must not repeat.
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui.clone()).expect("LuaVm::new must succeed");
        assert!(!tui.borrow().active);

        vm.lua
            .load(
                r#"
                fires = 0
                aid = pyro.timer.after(20, function() fires = fires + 1 end)
                assert(type(aid) == "number")
            "#,
            )
            .exec()
            .expect("pyro.timer.after must accept (ms, fn)");
        assert_eq!(vm.tui_timer_count(), 1);
        assert!(vm.next_tui_timer_due().is_some(), "event loop must arm a wake-up for it");

        std::thread::sleep(std::time::Duration::from_millis(60));
        assert_eq!(vm.dispatch_tui_timers(&tui), 1, "after fires with the TUI closed");
        vm.lua.load("assert(fires == 1)").exec().unwrap();

        // One-shot: consumed, never fires again.
        assert_eq!(vm.tui_timer_count(), 0);
        std::thread::sleep(std::time::Duration::from_millis(30));
        assert_eq!(vm.dispatch_tui_timers(&tui), 0);
        vm.lua.load("assert(fires == 1)").exec().unwrap();
    }

    #[test]
    fn test_app_timer_every_repeats_and_survives_tui_reopen() {
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui.clone()).expect("LuaVm::new must succeed");

        vm.lua
            .load(
                r#"
                ticks = 0
                eid = pyro.timer.every(16, function() ticks = ticks + 1 end)
                iid = pyro.tui.set_interval(16, function() end)
            "#,
            )
            .exec()
            .unwrap();
        assert_eq!(vm.tui_timer_count(), 2);

        // TUI-scoped timers are released while the TUI is closed; the app
        // timer keeps ticking (keepalive must survive a closed TUI window).
        std::thread::sleep(std::time::Duration::from_millis(40));
        assert_eq!(vm.dispatch_tui_timers(&tui), 1);
        vm.lua.load("assert(ticks >= 1)").exec().unwrap();
        assert_eq!(vm.tui_timer_count(), 1, "the set_interval entry was released, every stays");

        // Opening/reopening a TUI window must not drop the app-scoped timer.
        vm.lua.load("pyro.tui.open({ cols = 24, rows = 8 })").exec().unwrap();
        assert_eq!(vm.tui_timer_count(), 1);

        // pyro.timer.cancel stops it.
        vm.lua.load("assert(pyro.timer.cancel(eid) == true)").exec().unwrap();
        assert_eq!(vm.tui_timer_count(), 0);
    }

    #[test]
    fn test_tui_chart_demo_pure_data_scale_helpers() {
        // g-05a: the tui-chart-demo plugin's data/scale layer (fake tick
        // series, truecolor choice, pixel mappers, table rows, formatters)
        // is pure MoonScript. Prove it through mlua, no UI and no timers.
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        let tmp_dir = std::env::temp_dir().join(format!("pyro_chart_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        crate::config::ensure_plugins_in_dir(&tmp_dir).unwrap();
        assert!(vm.load_plugins_dir(&tmp_dir).is_empty());
        std::fs::write(tmp_dir.join("tui_chart_demo.moon"), include_str!("../plugins/tui_chart_demo.moon")).unwrap();

        let res: String = vm
            .lua
            .load(
                r##"
                local ms = require("moonscript.base")
                local fn = assert(ms.loadstring(pyro.fs.read_text(...), "@chart_test"))
                local Chart = assert(fn().Chart, "plugin must export Chart")

                -- deterministic PRNG: same seed -> same sequence, [0, 1), seeds differ
                local r1, r2 = Chart.rng(42), Chart.rng(42)
                for i = 1, 200 do
                  local a, b = r1.next(), r2.next()
                  assert(a == b, "rng seed replay differs at " .. i)
                  assert(a >= 0 and a < 1, "rng range")
                end
                assert(Chart.rng(42).next() ~= Chart.rng(43).next(), "distinct seeds")
                assert(Chart.rng(0).next() == Chart.rng(0).next(), "seed 0 still deterministic")
                assert(Chart.rng(nil).next() >= 0, "seedless rng works")

                -- fake series: byte-for-byte reproducible walk, sane fields
                local s1, s2 = Chart.new_series({ seed = 7, start = 100 }), Chart.new_series({ seed = 7, start = 100 })
                local t1, t2 = Chart.simulate(s1, 50), Chart.simulate(s2, 50)
                assert(#t1 == 50 and #t2 == 50, "simulate count")
                for i, tick in ipairs(t1) do
                  local o = t2[i]
                  assert(tick.price == o.price and tick.volume == o.volume, "series replay")
                  assert(tick.t == i, "tick numbering")
                  assert(tick.price > 0 and tick.price == tick.price, "positive finite price")
                  local base = (i == 1) and 100 or t1[i - 1].price
                  assert(tick.prev_price == base, "prev chains")
                  assert(math.abs(tick.change) <= tick.prev_price * 0.02 + 1e-9, "bounded walk")
                  assert(tick.volume >= 0, "volume")
                  local want = tick.change > 0 and 1 or (tick.change < 0 and -1 or 0)
                  assert(tick.dir == want, "dir sign")
                end
                assert(#Chart.simulate(Chart.new_series({ seed = 1 }), 0) == 0, "zero ticks")

                -- extents ignore holes, keys are selectable
                local mn, mx = Chart.ticks_extent(t1)
                local cmn, cmx = math.huge, -math.huge
                for _, t in ipairs(t1) do cmn = math.min(cmn, t.price); cmx = math.max(cmx, t.price) end
                assert(mn == cmn and mx == cmx, "price extent")
                local vmn, vmx = Chart.ticks_extent(t1, "volume")
                assert(vmn > 0 and vmx >= vmn, "volume extent")
                local n1, n2 = Chart.ticks_extent({ { price = 5 }, { price = 0 / 0 }, { }, { price = 5 } })
                assert(n1 == 5 and n2 == 5, "holes and NaN skipped")
                assert(Chart.ticks_extent({}) == nil, "empty extent nil")
                assert(Chart.ticks_extent(nil) == nil, "nil ticks nil")

                -- padded domain: 5% headroom each end, flat series gets a real band
                local lo, hi = Chart.pad_domain(10, 20)
                assert(math.abs(lo - 9.5) < 1e-9 and math.abs(hi - 20.5) < 1e-9, "pad 5%")
                lo, hi = Chart.pad_domain(10, 20, 0.1)
                assert(math.abs(lo - 9) < 1e-9 and math.abs(hi - 21) < 1e-9, "pad 10%")
                lo, hi = Chart.pad_domain(5, 5)
                assert(lo < 5 and hi > 5, "flat domain padded")
                assert(Chart.pad_domain(nil, nil) == nil, "nil passthrough")

                -- y scale: y_max -> top, y_min -> bottom, degenerate centers, junk nil
                assert(Chart.scale_y(15, 10, 20, 0, 100) == 50, "mid")
                assert(Chart.scale_y(20, 10, 20, 0, 100) == 0, "max at top")
                assert(Chart.scale_y(10, 10, 20, 0, 100) == 100, "min at bottom")
                assert(Chart.scale_y(12, 10, 20, 0, 100) == 80, "quarter")
                assert(Chart.scale_y(7, 5, 5, 0, 100) == 50, "degenerate centers")
                assert(Chart.scale_y(nil, 10, 20, 0, 100) == nil, "nil value")
                assert(Chart.scale_y(0 / 0, 10, 20, 0, 100) == nil, "NaN value")
                assert(Chart.scale_y(15, nil, 20, 0, 100) == nil, "nil domain")

                -- x scale: edge-to-edge, single point centers, empty nil
                assert(Chart.scale_x(1, 10, 0, 90) == 0, "first at left")
                assert(Chart.scale_x(10, 10, 0, 90) == 90, "last at right")
                assert(Chart.scale_x(5, 10, 0, 90) == 40, "spread")
                assert(Chart.scale_x(1, 1, 0, 90) == 45, "single centers")
                assert(Chart.scale_x(1, 0, 0, 90) == nil, "empty nil")

                -- line points: exact pixel geometry for a known triangle
                local tri = { { price = 10 }, { price = 20 }, { price = 15 } }
                local pts = Chart.line_points(tri, { left = 0, right = 90, top = 0, bottom = 100, y_min = 10, y_max = 20 })
                assert(#pts == 3, "three points")
                assert(pts[1].x == 0 and pts[1].y == 100, "p1 bottom-left")
                assert(pts[2].x == 45 and pts[2].y == 0, "p2 peak center")
                assert(pts[3].x == 90 and pts[3].y == 50, "p3 mid right")
                assert(#Chart.line_points(tri, { }) == 0, "no domain no points")
                assert(#Chart.line_points({ { }, tri[1] }, { left = 0, right = 10, top = 0, bottom = 10, y_min = 1, y_max = 2 }) == 1, "holes skipped")

                -- volume bars: bottom-anchored, proportional heights, w >= 1px
                local vb = Chart.volume_bars({ { volume = 10000 }, { volume = 5000 } }, { left = 0, right = 100, top = 0, bottom = 40, max_volume = 10000 })
                assert(#vb == 2, "two bars")
                assert(vb[1].h == 40 and vb[1].y == 0, "full-height bar")
                assert(vb[2].h == 20 and vb[2].y == 20, "half bar anchored to bottom")
                assert(vb[1].w >= 1 and vb[2].w >= 1, "bar width floor")
                assert(#Chart.volume_bars({ { volume = 5 } }, { left = 0, right = 10, max_volume = 0 }) == 0, "zero max no bars")
                assert(#Chart.volume_bars({ { }, { volume = 3 } }, { left = 0, right = 10, top = 0, bottom = 10, max_volume = 6 }) == 1, "holes skipped in bars")

                -- colors: truecolor strings, sign-driven, per-slot overrides
                assert(type(Chart.COLORS.up) == "string" and Chart.COLORS.up:match("^#[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]$"), "COLORS are #rrggbb")
                assert(Chart.pick_color(0.5) == Chart.COLORS.up, "up")
                assert(Chart.pick_color(-0.5) == Chart.COLORS.down, "down")
                assert(Chart.pick_color(0) == Chart.COLORS.flat, "flat")
                assert(Chart.pick_color(nil) == Chart.COLORS.flat, "nil flat")
                assert(Chart.pick_color(1, { up = "#abcdef" }) == "#abcdef", "custom up")
                assert(Chart.pick_color(-1, { up = "#abcdef" }) == Chart.COLORS.down, "partial override")

                -- formatters
                assert(Chart.fmt_price(123.4) == "123.40", "2dp default")
                assert(Chart.fmt_price(0.5) == "0.50", "half")
                assert(Chart.fmt_price(5, 0) == "5", "0dp")
                assert(Chart.fmt_price(5, 4) == "5.0000", "4dp")
                assert(Chart.fmt_price(nil) == "--.--", "nil placeholder")
                assert(Chart.fmt_price(nil, 0) == "--", "nil placeholder 0dp")
                assert(Chart.fmt_price(0 / 0) == "--.--", "NaN placeholder")
                assert(Chart.fmt_volume(999) == "999", "plain")
                assert(Chart.fmt_volume(1000) == "1.0K", "k")
                assert(Chart.fmt_volume(1234) == "1.2K", "k rounded")
                assert(Chart.fmt_volume(1500000) == "1.5M", "m")
                assert(Chart.fmt_volume(2.5e9) == "2.5B", "b")
                assert(Chart.fmt_volume(3e12) == "3.0T", "t")
                assert(Chart.fmt_volume(-2500) == "-2.5K", "negative")
                assert(Chart.fmt_volume(nil) == "-", "nil volume")
                assert(Chart.fmt_pct(101, 100) == "+1.00%", "up pct")
                assert(Chart.fmt_pct(99, 100) == "-1.00%", "down pct")
                assert(Chart.fmt_pct(100, 100) == "+0.00%", "flat pct signed")
                assert(Chart.fmt_pct(5, 0) == "--", "zero base")
                assert(Chart.fmt_pct(nil, 100) == "--", "nil price")
                assert(Chart.fmt_pct(5, nil) == "--", "nil base")

                -- table rows: newest first, capped, truecolor per row, texts set
                local s = Chart.new_series({ seed = 99, start = 51250 })
                Chart.simulate(s, 30)
                local rows = Chart.table_rows(s, { limit = 5 })
                assert(#rows == 5, "row cap")
                assert(rows[1].t == 30 and rows[5].t == 26, "newest first")
                local top = s.ticks[30]
                assert(rows[1].price_text == Chart.fmt_price(top.price), "price text")
                assert(rows[1].pct_text == Chart.fmt_pct(top.price, top.prev_price), "pct text")
                assert(rows[1].volume_text == Chart.fmt_volume(top.volume), "volume text")
                assert(rows[1].color == Chart.pick_color(top.change), "row color follows the tick")
                assert(Chart.table_rows(s, { limit = 100 })[30].t == 1, "cap above count keeps all")
                assert(#Chart.table_rows(Chart.new_series({ })) == 0, "no ticks no rows")
                local custom_rows = Chart.table_rows(s, { limit = 3, colors = { up = "#00ff00", down = "#ff0000" } })
                for _, row in ipairs(custom_rows) do
                  assert(row.color == Chart.pick_color(row.dir, { up = "#00ff00", down = "#ff0000" }), "custom palette threaded")
                end
                return "ok"
                "##,
            )
            .call(tmp_dir.join("tui_chart_demo.moon").to_string_lossy().to_string())
            .unwrap();
        assert_eq!(res, "ok");
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_tui_chart_demo_workarea_ui_helpers_and_wiring() {
        // g-05b: the Workarea TUI layer of the tui-chart-demo plugin — ANSI
        // truecolor row drawing, redraw coalescing, tick pacing, status text —
        // is pure MoonScript (mlua-tested), and the bundled registration +
        // command/context wiring is proven against the shipped files.
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        let tmp_dir = std::env::temp_dir().join(format!("pyro_chart_ui_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        crate::config::ensure_plugins_in_dir(&tmp_dir).unwrap();
        assert!(vm.load_plugins_dir(&tmp_dir).is_empty());

        // Bundled registration: ensure_plugins_in_dir ships the demo as a
        // builtin package, and the manifest exposes the single command.
        let init = tmp_dir.join("builtin/tui_chart_demo/init.moon");
        let manifest = tmp_dir.join("builtin/tui_chart_demo/pyro-plugin.moon");
        assert!(init.exists(), "bundled tui_chart_demo init.moon");
        let manifest_src = std::fs::read_to_string(&manifest).unwrap();
        assert!(manifest_src.contains("name: \"tui_chart_demo\""), "manifest name");
        assert!(
            manifest_src.contains("tui_chart_demo:open"),
            "manifest command"
        );

        let res: String = vm
            .lua
            .load(
                r##"
                local ms = require("moonscript.base")
                local src = pyro.fs.read_text(...)
                local Chart = assert(ms.loadstring(src, "@chart_ui_test")().Chart,
                  "plugin must export Chart")
                local esc = string.char(27)

                -- sgr_fg: g-01 "#rrggbb" -> 24-bit terminal fg; junk -> nil
                assert(Chart.sgr_fg("#2ea043") == esc .. "[38;2;46;160;67m", "sgr exact")
                assert(Chart.sgr_fg("#2EA043") == esc .. "[38;2;46;160;67m", "sgr case-insensitive")
                assert(Chart.sgr_fg("red") == nil, "sgr rejects words")
                assert(Chart.sgr_fg("#12345") == nil, "sgr rejects short hex")
                assert(Chart.sgr_fg(7) == nil, "sgr ignores palette numbers (terminal side)")
                assert(Chart.sgr_fg(nil) == nil, "sgr nil")

                -- pad: exact-width plain text
                assert(Chart.pad("abc", 5) == "abc  ", "pad right")
                assert(Chart.pad("abcdef", 3) == "abc", "pad truncates")
                assert(Chart.pad(nil, 4) == "    ", "pad nil")
                assert(Chart.pad("x", 0) == "", "pad zero width")

                -- render_row: SGR + fixed columns + reset, full width
                local row = { t = 7, price_text = "101.23", pct_text = "+1.23%",
                  volume_text = "1.2K", color = "#cf222e" }
                local sgr = Chart.sgr_fg("#cf222e")
                local reset = esc .. "[0m"
                local line = Chart.render_row(row, 40)
                assert(line:sub(1, #sgr) == sgr, "row starts with its color")
                assert(line:sub(-#reset) == reset, "row resets at the end")
                local body = line:sub(#sgr + 1, -#reset - 1)
                assert(#body == 40, "row padded to the exact width")
                assert(body:find("101.23", 1, true) and body:find("+1.23%", 1, true)
                  and body:find("1.2K", 1, true), "row carries price/chg/vol")
                local plain = Chart.render_row({ t = 1, price_text = "1.00",
                  pct_text = "0", volume_text = "5", color = "not-a-color" }, 20)
                assert(plain:sub(1, 1) ~= esc and #plain == 20, "unknown color stays uncolored")
                assert(Chart.render_row({}, 10) ~= nil, "empty row survives")

                -- frame_due: coalesce redraws to the frame budget (<= 30 fps)
                assert(Chart.frame_due(0, nil, 40) == true, "first frame is always due")
                assert(Chart.frame_due(40, 0, 40) == true, "exact interval is due")
                assert(Chart.frame_due(39, 0, 40) == false, "too early")
                assert(Chart.frame_due(100, 40, 40) == true, "late frame is due")
                assert(Chart.frame_due(nil, 10, 40) == false, "no clock never draws")

                -- ticks_to_advance: pacing + catch-up clamp
                assert(Chart.ticks_to_advance(40, 500, 8) == 0, "short frame adds nothing")
                assert(Chart.ticks_to_advance(500, 500, 8) == 1, "one full period")
                assert(Chart.ticks_to_advance(1100, 500, 8) == 2, "two periods")
                assert(Chart.ticks_to_advance(12000, 500, 8) == 8, "catch-up clamps")
                assert(Chart.ticks_to_advance(-5, 500, 8) == 0, "negative elapsed")
                assert(Chart.ticks_to_advance(500, 0, 8) == 0, "zero period guard")

                -- status_text: mode + fps cap + tick + price, padded when asked
                local s = Chart.status_text({ paused = true, min_frame_ms = 40, t = 12,
                  price = 100, base = 100, width = 30 })
                assert(s:find("PAUSED", 1, true) and s:find("25fps", 1, true), "paused status")
                assert(#s == 30, "status padded to width")
                local s2 = Chart.status_text({ paused = false, t = 3, price = 1, base = 2 })
                assert(s2:find("RUNNING", 1, true) and s2:find("q:close", 1, true), "running status")

                -- wiring contract: what the Rust-side audits and F1 rely on
                assert(src:find('kind: "workarea"', 1, true), "Workarea TUI kind is explicit")
                assert(src:find('context: "workarea.tui_chart_demo"', 1, true), "F1 help context")
                assert(src:find("pyro.timer.every MIN_FRAME_MS, step", 1, true), "coalesced redraw timer")
                assert(src:find('bytes == "p" or bytes == "P"', 1, true), "pause key")
                assert(src:find("pyro.term.close tid", 1, true), "close drops the tab")
                assert(src:find('pyro.command "open", open_ui', 1, true), "command registration")
                assert(src:find("if pyro and pyro.command", 1, true), "pure loads have no side effects")
                return "ok"
                "##,
            )
            .call(init.to_string_lossy().to_string())
            .unwrap();
        assert_eq!(res, "ok");
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_tui_chart_demo_pixel_chart_helpers() {
        // g-05b2: the tui-chart-demo pixel chart — pure pane split, chart
        // layout, axis grid, x labels, dir-colored volume bars, and
        // paint_chart() driving an injected px table (the pyro.term.px(id)
        // shape from g-04) — is deterministic MoonScript. Prove it with a
        // command recorder, plus the UI wiring contract for the pixel layer.
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        let plugin_path = concat!(env!("CARGO_MANIFEST_DIR"), "/plugins/tui_chart_demo.moon");
        let res: String = vm
            .lua
            .load(
                r##"
                local ms = require("moonscript.base")
                local src = pyro.fs.read_text(...)
                local Chart = assert(ms.loadstring(src, "@px_chart_test")().Chart,
                  "plugin must export Chart")

                -- pane_split: wide = chart pane + fixed table, narrow/short = table only
                local sp = Chart.pane_split(100, 30)
                assert(sp.chart and sp.chart_cols + sp.table_cols == 100, "split tiles the width")
                assert(sp.table_cols >= 40 and sp.chart_cols >= 44, "both panes usable")
                local sn = Chart.pane_split(80, 30)
                assert(not sn.chart and sn.chart_cols == 0 and sn.table_cols == 80, "narrow = table only")
                assert(not Chart.pane_split(100, 6).chart, "short = table only")
                assert(Chart.pane_split(84, 10).chart, "minimum size paints the chart")
                assert(not Chart.pane_split(83, 30).chart, "one column under the minimum")
                assert(not Chart.pane_split(nil, nil).chart, "junk safe")

                -- recent_ticks: newest window, order kept, clamps, no mutation
                local lst = {}
                for i = 1, 10 do table.insert(lst, { t = i }) end
                local rt = Chart.recent_ticks(lst, 4)
                assert(#rt == 4 and rt[1].t == 7 and rt[4].t == 10, "recent tail oldest->newest")
                assert(#Chart.recent_ticks(lst, 50) == 10, "window larger than feed")
                assert(#Chart.recent_ticks(lst, 0) == 0 and #Chart.recent_ticks(nil, 5) == 0, "clamps + nil")
                assert(#lst == 10, "input untouched")

                -- chart_layout: plot above the volume band inside the panel
                local lay = Chart.chart_layout(500, 300)
                assert(lay and lay.plot_left >= 40, "layout for panel size")
                assert(lay.plot_right < 500 and lay.plot_bottom < lay.vol_top, "plot rect + gap over volume")
                assert(lay.vol_top < lay.vol_bottom and lay.vol_bottom <= 300, "volume band above x labels")
                assert(Chart.chart_layout(150, 300) == nil, "too narrow -> no chart")
                assert(Chart.chart_layout(500, 60) == nil, "too short -> no chart")

                -- grid_lines: evenly spaced, min value at the bottom (y grows down)
                local gl = Chart.grid_lines(100, 200, 10, 110, 3)
                assert(#gl == 3 and gl[1].value == 100 and gl[3].value == 200, "values spread bottom->top")
                assert(gl[1].y == 110 and gl[3].y == 10, "min maps to bottom, max to top")
                assert(#Chart.grid_lines(0, 1, 0, 100, 0) == 1, "count clamped up")
                assert(#Chart.grid_lines(0, 1, 0, 100, 99) == 12, "count clamped down")
                local fg = Chart.grid_lines(50, 50, 0, 100, 5)
                assert(#fg == 1 and fg[1].y == 50, "flat domain: one centered line")
                assert(#Chart.grid_lines(nil, 1, 0, 10, 3) == 0, "no domain no lines")

                -- x_label_indices: ascending, starts at 1, stays inside the window
                local xi = Chart.x_label_indices(60, 4)
                assert(xi[1] == 1 and #xi >= 3, "spread starts at the first tick")
                local ascending = true
                for i = 2, #xi do ascending = ascending and xi[i] > xi[i - 1] end
                assert(ascending and xi[#xi] <= 60, "ascending inside the window")
                assert(#Chart.x_label_indices(0, 5) == 0, "no ticks no labels")
                local x3 = Chart.x_label_indices(3, 10)
                assert(x3[1] == 1 and x3[2] == 2 and x3[3] == 3, "dense window labels every tick")

                -- volume bars carry the tick-dir truecolor (g-01 hex, for px.fill_rect)
                local bars = Chart.volume_bars({ { volume = 100, dir = 1 },
                  { volume = 50, dir = -1 }, { volume = 9, dir = 0 } },
                  { left = 0, right = 30, top = 0, bottom = 20, max_volume = 100 })
                assert(#bars == 3, "three bars")
                assert(bars[1].color == Chart.COLORS.up and bars[2].color == Chart.COLORS.down
                  and bars[3].color == Chart.COLORS.flat, "bar color follows tick.dir")

                -- paint_chart drives an injected px table (recorder)
                local function recorder(into)
                  local px = {}
                  for _, name in ipairs({ "rect", "fill_rect", "line", "circle", "text" }) do
                    px[name] = function(...) table.insert(into, { n = name, a = { ... } }) end
                  end
                  return px
                end
                local function count(ops, name)
                  local c = 0
                  for _, o in ipairs(ops) do if o.n == name then c = c + 1 end end
                  return c
                end
                local ser = Chart.new_series { seed = 7, start = 100 }
                Chart.simulate(ser, 40)
                local ops = {}
                local painted = Chart.paint_chart(recorder(ops), Chart.recent_ticks(ser.ticks, 40),
                  { x0 = 0, y0 = 40, w = 500, h = 300 })
                assert(painted, "paints a frame")
                assert(ops[1].n == "fill_rect" and ops[1].a[2] == 40, "panel bg painted at the offset")
                assert(count(ops, "fill_rect") >= 1 + 39, "bg + one bar per tick")
                assert(count(ops, "line") >= 39, "price line from consecutive points")
                assert(count(ops, "text") >= 4, "axis + price labels")
                assert(count(ops, "circle") == 1, "last-price marker")
                local hex = "^#%x%x%x%x%x%x$"
                for _, o in ipairs(ops) do
                  if o.n ~= "text" then
                    for _, v in ipairs(o.a) do
                      assert(type(v) ~= "string" or v:match(hex),
                        o.n .. " shape color must be #rrggbb, got " .. tostring(v))
                    end
                  end
                end
                local labelled = false
                for _, o in ipairs(ops) do
                  if o.n == "text" and o.a[3]:match("^%d+%.%d%d$") then labelled = true end
                end
                assert(labelled, "price axis labels are formatted prices")
                -- stateless refusals emit no commands at all
                local none = {}
                assert(Chart.paint_chart(recorder(none), {}, { x0 = 0, y0 = 0, w = 500, h = 300 }) == false,
                  "no ticks no paint")
                assert(Chart.paint_chart(recorder(none), Chart.recent_ticks(ser.ticks, 40),
                  { x0 = 0, y0 = 0, w = 100, h = 50 }) == false, "tiny panel paints nothing")
                assert(#none == 0, "refusals record nothing")
                assert(Chart.paint_chart(nil, { { price = 1 } }, { w = 500, h = 300 }) == false,
                  "nil px table safe")

                -- wiring contract: the UI really uses the g-04 Workarea pixel layer
                assert(src:find("pyro.term.px app.term_id", 1, true), "pixel layer via pyro.term.px(id)")
                assert(src:find("px.clear!", 1, true), "px list cleared every frame")
                assert(src:find("Chart.paint_chart px", 1, true), "UI paints through the pure helper")
                assert(src:find("Chart.recent_ticks(app.series.ticks, CHART_TICKS)", 1, true), "bounded chart window")
                assert(not src:find("pixel chart: g-05b2", 1, true), "placeholder banner replaced")
                assert(src:find("pixel chart live", 1, true), "banner says live when the chart shows")
                return "ok"
                "##,
            )
            .call(plugin_path.to_string())
            .unwrap();
        assert_eq!(res, "ok");
    }
}

    #[cfg(test)]
    mod ssh08a_tests {
        use super::*;

        #[test]
        fn test_pyro_term_set_encoding_lua_binding() {
            let ws = Rc::new(RefCell::new(Workspace::new(None)));
            let cfg = Rc::new(RefCell::new(PyroConfig::default()));
            let reload_flag = Rc::new(Cell::new(false));
            let tui = Rc::new(RefCell::new(PopupTui::new()));
            let vm =
                LuaVm::new(ws.clone(), cfg, reload_flag, tui.clone()).expect("LuaVm::new");

            vm.lua
                .load(
                    r#"
                    local id = pyro.term.create({ title = "ssh:kr", cols = 40, rows = 4 })
                    _tid = id
                    pyro.term.set_encoding(id, "EUC_KR")
                    pyro.term.write(id, "\xc7\xd1\xb1\xb9\xbe\xee abc")
                    "#,
                )
                .exec()
                .expect("set_encoding + write must succeed");
            {
                let ws_ref = ws.borrow();
                let t = ws_ref.active_terminal().expect("terminal");
                assert_eq!(t.encoding, crate::terminal::TermEncoding::EucKr);
                let row: String = t
                    .visible_row(0)
                    .unwrap()
                    .iter()
                    .map(|c| c.ch)
                    .filter(|c| *c != '\0')
                    .collect();
                assert_eq!(row.trim_end(), "한국어 abc");
            }

            // unknown charset raises so the plugin can show it in the status
            let err = vm
                .lua
                .load("pyro.term.set_encoding(_tid, 'sjis')")
                .exec()
                .expect_err("unsupported encoding must raise");
            assert!(err.to_string().contains("unsupported encoding"));
            // unknown id is a silent no-op, like pyro.term.write
            vm.lua
                .load("pyro.term.set_encoding(999999, 'utf-8')")
                .exec()
                .expect("unknown id must not raise");
        }
    }

    #[cfg(test)]
    mod tui_mouse_tests {
        use super::*;
        use crate::tui_mouse::{Mods, MouseBtn, MouseEvent, MouseKind};

        fn vm() -> (LuaVm, Rc<RefCell<PopupTui>>) {
            let ws = Rc::new(RefCell::new(Workspace::new(None)));
            let cfg = Rc::new(RefCell::new(PyroConfig::default()));
            let tui = Rc::new(RefCell::new(PopupTui::new()));
            let vm = LuaVm::new(ws, cfg, Rc::new(Cell::new(false)), tui.clone()).expect("LuaVm::new");
            (vm, tui)
        }

        fn ev(kind: MouseKind, button: Option<MouseBtn>, col: usize, row: usize) -> MouseEvent {
            MouseEvent {
                kind,
                col,
                row,
                button,
                px: None,
                dx: if kind == MouseKind::Wheel { 0.5 } else { 0.0 },
                dy: if kind == MouseKind::Wheel { -2.0 } else { 0.0 },
                mods: Mods { shift: true, ctrl: false, alt: true },
            }
        }

        #[test]
        fn term_has_hover_capability_and_opt_in() {
            let (vm, _) = vm();
            let has_hover: bool = vm.lua.load("return pyro.term.has_hover").eval().unwrap();
            assert!(has_hover);

            let id: usize = vm
                .lua
                .load("return pyro.term.create({ cols = 20, rows = 5 })")
                .eval()
                .unwrap();
            assert!(!vm.term_has_hover(id), "hover off by default");

            // Subscribing without opts keeps hover off
            vm.lua
                .load(format!(
                    "_evs = {{}}; pyro.term.on_mouse({id}, function(ev) table.insert(_evs, ev) end)"
                ))
                .exec()
                .unwrap();
            assert!(vm.term_has_mouse(id));
            assert!(!vm.term_has_hover(id));

            // Opting in with { hover = true } enables hover
            vm.lua
                .load(format!(
                    "_evs = {{}}; pyro.term.on_mouse({id}, function(ev) table.insert(_evs, ev) end, {{ hover = true }})"
                ))
                .exec()
                .unwrap();
            assert!(vm.term_has_hover(id));

            let move_ev = MouseEvent {
                kind: MouseKind::Move,
                col: 4,
                row: 2,
                button: None,
                px: Some((25.5, 21.0)),
                dx: 0.0,
                dy: 0.0,
                mods: Mods::default(),
            };
            let leave_ev = MouseEvent {
                kind: MouseKind::Leave,
                col: 4,
                row: 2,
                button: None,
                px: None,
                dx: 0.0,
                dy: 0.0,
                mods: Mods::default(),
            };
            vm.emit_term_mouse(id, &move_ev);
            vm.emit_term_mouse(id, &leave_ev);

            let ok: bool = vm
                .lua
                .load(
                    r#"
                    local m, l = _evs[1], _evs[2]
                    return #_evs == 2
                      and m.type == "move" and m.col == 4 and m.row == 2
                      and m.px_x == 25.5 and m.px_y == 21.0 and m.button == nil
                      and l.type == "leave" and l.col == 4 and l.row == 2
                      and l.px_x == nil and l.px_y == nil
                    "#,
                )
                .eval()
                .unwrap();
            assert!(ok);

            // Replacing without { hover = true } turns hover back off
            vm.lua
                .load(format!("pyro.term.on_mouse({id}, function() end)"))
                .exec()
                .unwrap();
            assert!(vm.term_has_mouse(id));
            assert!(!vm.term_has_hover(id));

            // Unsubscribing clears hover too
            vm.lua
                .load(format!("pyro.term.on_mouse({id}, nil, {{ hover = true }})"))
                .exec()
                .unwrap();
            assert!(!vm.term_has_mouse(id));
            assert!(!vm.term_has_hover(id));
        }

        #[test]
        fn popup_on_mouse_receives_event_table() {
            let (vm, tui) = vm();
            assert!(!vm.tui_has_mouse(&tui));
            vm.lua
                .load(
                    r#"
                    pyro.tui.open({ cols = 40, rows = 12, on_mouse = function(ev, extra)
                      _n = (_n or 0) + 1
                      _extra = extra
                      _ev = ev
                    end })
                    "#,
                )
                .exec()
                .unwrap();
            assert!(vm.tui_has_mouse(&tui));
            vm.dispatch_tui_mouse(&tui, &ev(MouseKind::Press, Some(MouseBtn::Left), 3, 4));
            let ok: bool = vm
                .lua
                .load(
                    r#"
                    return _n == 1 and _extra == nil and _ev.type == "press" and _ev.col == 3
                      and _ev.row == 4 and _ev.button == "left" and _ev.dx == nil and _ev.dy == nil
                      and _ev.shift == true and _ev.ctrl == false and _ev.alt == true
                    "#,
                )
                .eval()
                .unwrap();
            assert!(ok, "press table shape");
            vm.dispatch_tui_mouse(&tui, &ev(MouseKind::Wheel, None, 1, 2));
            let ok: bool = vm
                .lua
                .load(r#"return _ev.type == "wheel" and _ev.button == nil and _ev.dx == 0.5 and _ev.dy == -2.0"#)
                .eval()
                .unwrap();
            assert!(ok, "wheel table shape");
            for (k, name) in [(MouseKind::Release, "release"), (MouseKind::Drag, "drag")] {
                vm.dispatch_tui_mouse(&tui, &ev(k, Some(MouseBtn::Middle), 2, 2));
                let got: String = vm.lua.load("return _ev.type .. ':' .. _ev.button").eval().unwrap();
                assert_eq!(got, format!("{name}:middle"));
            }
            // closing the popup drops the subscription
            tui.borrow_mut().close();
            assert!(!vm.tui_has_mouse(&tui));
            vm.dispatch_tui_mouse(&tui, &ev(MouseKind::Press, Some(MouseBtn::Left), 1, 1));
            let n: i64 = vm.lua.load("return _n").eval().unwrap();
            assert_eq!(n, 4);
        }

        #[test]
        fn popup_without_on_mouse_has_no_subscriber_and_reopen_resets() {
            let (vm, tui) = vm();
            vm.lua
                .load("pyro.tui.open({ on_key = function() end, on_mouse = function() end })")
                .exec()
                .unwrap();
            assert!(vm.tui_has_mouse(&tui));
            // a reopen WITHOUT on_mouse must not inherit the old subscriber
            vm.lua.load("pyro.tui.open({ on_key = function() end })").exec().unwrap();
            assert!(!vm.tui_has_mouse(&tui));
            // the positional callback is on_key, never on_mouse
            vm.lua.load("pyro.tui.open({}, function() end)").exec().unwrap();
            assert!(!vm.tui_has_mouse(&tui));
        }

        #[test]
        fn popup_on_mouse_error_alerts_once_and_session_survives() {
            let (vm, tui) = vm();
            vm.lua
                .load("pyro.tui.open({ on_mouse = function(ev) error('boom') end })")
                .exec()
                .unwrap();
            let e = ev(MouseKind::Drag, Some(MouseBtn::Left), 1, 1);
            vm.dispatch_tui_mouse(&tui, &e);
            vm.dispatch_tui_mouse(&tui, &e);
            vm.dispatch_tui_mouse(&tui, &e);
            let alerts = vm.drain_pending_alerts();
            assert_eq!(alerts.len(), 1, "error surfaced once: {alerts:?}");
            assert!(alerts[0].1.contains("boom"));
            assert!(tui.borrow().active, "session survives");
            assert!(vm.tui_has_mouse(&tui));
        }

        #[test]
        fn term_on_mouse_register_replace_unsubscribe() {
            let (vm, _tui) = vm();
            let id: usize = vm
                .lua
                .load("return pyro.term.create({ title = 'm', cols = 40, rows = 10 })")
                .eval()
                .unwrap();
            assert!(!vm.term_has_mouse(id), "unsubscribed by default");
            // no subscriber -> emit is a silent no-op
            vm.emit_term_mouse(id, &ev(MouseKind::Press, Some(MouseBtn::Left), 1, 1));
            let r: bool = vm
                .lua
                .load(format!("return pyro.term.on_mouse({id}, function(ev) _a = ev.type end)"))
                .eval()
                .unwrap();
            assert!(r);
            assert!(vm.term_has_mouse(id));
            vm.emit_term_mouse(id, &ev(MouseKind::Press, Some(MouseBtn::Right), 5, 6));
            let a: String = vm.lua.load("return _a").eval().unwrap();
            assert_eq!(a, "press");
            // replace
            vm.lua
                .load(format!("pyro.term.on_mouse({id}, function(ev) _a = 'second:' .. ev.col .. ',' .. ev.row end)"))
                .exec()
                .unwrap();
            vm.emit_term_mouse(id, &ev(MouseKind::Press, Some(MouseBtn::Left), 5, 6));
            let a: String = vm.lua.load("return _a").eval().unwrap();
            assert_eq!(a, "second:5,6");
            // unsubscribe with nil
            let r: bool = vm.lua.load(format!("return pyro.term.on_mouse({id}, nil)")).eval().unwrap();
            assert!(r);
            assert!(!vm.term_has_mouse(id));
            vm.lua.load("_a = 'untouched'").exec().unwrap();
            vm.emit_term_mouse(id, &ev(MouseKind::Press, Some(MouseBtn::Left), 1, 1));
            let a: String = vm.lua.load("return _a").eval().unwrap();
            assert_eq!(a, "untouched");
        }

        #[test]
        fn term_on_mouse_via_create_option_and_unknown_id_errors() {
            let (vm, _tui) = vm();
            let id: usize = vm
                .lua
                .load("return pyro.term.create({ cols = 20, rows = 5, on_mouse = function(ev) _b = ev.button end })")
                .eval()
                .unwrap();
            assert!(vm.term_has_mouse(id));
            vm.emit_term_mouse(id, &ev(MouseKind::Press, Some(MouseBtn::Middle), 1, 1));
            let b: String = vm.lua.load("return _b").eval().unwrap();
            assert_eq!(b, "middle");
            let err = vm
                .lua
                .load("pyro.term.on_mouse(987654, function() end)")
                .exec()
                .unwrap_err()
                .to_string();
            assert!(err.contains("pyro.term.on_mouse") && err.contains("unknown"), "{err}");
            // closing the tab drops the subscription
            vm.emit_term_close(id);
            assert!(!vm.term_has_mouse(id));
        }

        #[test]
        fn term_on_mouse_error_alerts_once() {
            let (vm, _tui) = vm();
            let id: usize = vm
                .lua
                .load("return pyro.term.create({ cols = 20, rows = 5, on_mouse = function() error('bad') end })")
                .eval()
                .unwrap();
            let e = ev(MouseKind::Press, Some(MouseBtn::Left), 1, 1);
            vm.emit_term_mouse(id, &e);
            vm.emit_term_mouse(id, &e);
            assert_eq!(vm.drain_pending_alerts().len(), 1);
            assert!(vm.term_has_mouse(id));
        }
    }

    #[cfg(test)]
    mod m2_command_meta_tests {
        use super::*;

        fn make_vm() -> LuaVm {
            let ws = Rc::new(RefCell::new(Workspace::new(None)));
            let cfg = Rc::new(RefCell::new(PyroConfig::default()));
            let reload_flag = Rc::new(std::cell::Cell::new(false));
            let tui = Rc::new(RefCell::new(PopupTui::new()));
            LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new")
        }

        #[test]
        fn list_plugin_commands_detailed_handles_plugin_id_legacy_plugin_and_missing() {
            let vm = make_vm();
            vm.lua
                .load(
                    r#"
                    pyro._command_meta = {
                        ["alpha:run"] = { id = "alpha:run", desc = "Run Alpha", plugin_id = "alpha" },
                        ["beta:open"] = { id = "beta:open", desc = "Open Beta", plugin = "beta" },
                        ["legacy:nop"] = { id = "legacy:nop", desc = "Legacy No Owner" },
                    }
                "#,
                )
                .exec()
                .unwrap();

            let detailed = vm.list_plugin_commands_detailed();
            assert_eq!(
                detailed,
                vec![
                    ("alpha:run".to_string(), "Run Alpha".to_string(), "alpha".to_string()),
                    ("beta:open".to_string(), "Open Beta".to_string(), "beta".to_string()),
                    ("legacy:nop".to_string(), "Legacy No Owner".to_string(), "".to_string()),
                ]
            );

            let basic = vm.list_plugin_commands();
            assert_eq!(
                basic,
                vec![
                    ("alpha:run".to_string(), "Run Alpha".to_string()),
                    ("beta:open".to_string(), "Open Beta".to_string()),
                    ("legacy:nop".to_string(), "Legacy No Owner".to_string()),
                ]
            );
        }
    }

    #[cfg(test)]
    mod clipboard_api_tests {
        use super::*;

        fn make_vm() -> LuaVm {
            let ws = Rc::new(RefCell::new(Workspace::new(None)));
            let cfg = Rc::new(RefCell::new(PyroConfig::default()));
            let reload_flag = Rc::new(std::cell::Cell::new(false));
            let tui = Rc::new(RefCell::new(PopupTui::new()));
            LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new")
        }

        #[test]
        fn pyro_clipboard_roundtrip_empty_and_error_paths() {
            let vm = make_vm();
            let (cb, state) = crate::clipboard::fake::fake_clipboard();
            vm.set_clipboard(Rc::new(cb));

            // Empty clipboard read returns (nil, err) without throwing.
            let (text, err): (Option<String>, Option<String>) = vm
                .lua
                .load("return pyro.clipboard.get_text()")
                .eval()
                .unwrap();
            assert!(text.is_none());
            assert!(err.as_deref().unwrap_or("").contains("empty"));

            // set_text + get_text round-trip.
            let (ok, err): (bool, Option<String>) = vm
                .lua
                .load(r#"return pyro.clipboard.set_text("hello pyro")"#)
                .eval()
                .unwrap();
            assert!(ok);
            assert!(err.is_none());

            let (text, err): (Option<String>, Option<String>) = vm
                .lua
                .load("return pyro.clipboard.get_text()")
                .eval()
                .unwrap();
            assert_eq!(text.as_deref(), Some("hello pyro"));
            assert!(err.is_none());

            // Empty string is allowed in set_text.
            let (ok, err): (bool, Option<String>) = vm
                .lua
                .load(r#"return pyro.clipboard.set_text("")"#)
                .eval()
                .unwrap();
            assert!(ok);
            assert!(err.is_none());
            let (text, err): (Option<String>, Option<String>) = vm
                .lua
                .load("return pyro.clipboard.get_text()")
                .eval()
                .unwrap();
            assert_eq!(text.as_deref(), Some(""));
            assert!(err.is_none());

            // Error paths return (false/nil, err) instead of throwing.
            state.borrow_mut().fail_write = true;
            let (ok, err): (bool, Option<String>) = vm
                .lua
                .load(r#"return pyro.clipboard.set_text("fail")"#)
                .eval()
                .unwrap();
            assert!(!ok);
            assert!(err.as_deref().unwrap_or("").contains("fake write failure"));

            state.borrow_mut().fail_read = true;
            let (text, err): (Option<String>, Option<String>) = vm
                .lua
                .load("return pyro.clipboard.get_text()")
                .eval()
                .unwrap();
            assert!(text.is_none());
            assert!(err.as_deref().unwrap_or("").contains("fake read failure"));
        }

        #[test]
        fn test_reload_picks_up_standalone_plugins_only() {
            let vm = make_vm();
            let tmp = std::env::temp_dir().join(format!(
                "pyro_standalone_test_{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&tmp);
            let installed = tmp.join("installed");

            let write_plugin = |dir: &str, name: &str, standalone: Option<bool>, cmds: &str| {
                let p = installed.join(dir);
                std::fs::create_dir_all(&p).unwrap();
                let sa = match standalone {
                    Some(true) => "standalone: true\n",
                    Some(false) => "standalone: false\n",
                    None => "",
                };
                std::fs::write(
                    p.join("pyro-plugin.moon"),
                    format!("{{\n  name: \"{name}\"\n  version: \"0.1.0\"\n  {sa}  commands: {{ {cmds} }}\n}}\n"),
                )
                .unwrap();
                std::fs::write(p.join("init.moon"), "nil\n").unwrap();
            };

            write_plugin("z_tetris", "Z-Tetris", Some(true), "{ id: \"tetris:open\", desc: \"Open Tetris\" }, { id: \"tetris:reset\", desc: \"Reset\" }");
            write_plugin("a_drawer", "ascii-drawer", Some(true), "{ id: \"drawer:open\", desc: \"Open Drawer\" }");
            write_plugin("helper", "helper", Some(false), "{ id: \"helper:run\", desc: \"Helper\" }");
            write_plugin("legacy", "legacy", None, "{ id: \"legacy:run\", desc: \"Legacy\" }");
            write_plugin("nocmd", "nocmd", Some(true), "");

            assert!(vm.list_standalone_plugins().is_empty());
            let errs = vm.reload_plugins_dir(&tmp);
            assert!(errs.is_empty(), "unexpected reload errors: {errs:?}");

            let listed = vm.list_standalone_plugins();
            assert_eq!(
                listed,
                vec![
                    ("ascii-drawer".to_string(), "drawer:open".to_string()),
                    ("Z-Tetris".to_string(), "tetris:open".to_string()),
                ]
            );
            let _ = std::fs::remove_dir_all(&tmp);
        }

        #[test]
        fn test_restart_pak_and_empty_dir_shadow_standalone() {
            let tmp = std::env::temp_dir().join(format!("pyro_pak_restart_{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&tmp);
            let installed = tmp.join("installed");
            std::fs::create_dir_all(installed.join("bequest")).unwrap();
            // Exact user reproduction: bequest/settings.lua exists without manifest or init.*
            std::fs::write(
                installed.join("bequest").join("settings.lua"),
                "return { music_vol = 80, sound_vol = 80, show_hints = true }\n",
            )
            .unwrap();
            let pak_path = installed.join("bequest.pak");
            {
                use std::io::Write;
                let file = std::fs::File::create(&pak_path).unwrap();
                let mut zip = zip::ZipWriter::new(file);
                let opts = zip::write::SimpleFileOptions::default();
                zip.start_file("pyro-plugin.moon", opts).unwrap();
                zip.write_all(
                    br#"{
  name: "bequest"
  version: "1.0.26"
  entry: "init.lua"
  vm: "main"
  standalone: true
  commands: {
    { id: "bequest:play", desc: "Bequest: Play" }
  }
}
"#,
                )
                .unwrap();
                zip.start_file("init.lua", opts).unwrap();
                zip.write_all(b"return { ok = true }\n").unwrap();
                zip.finish().unwrap();
            }

            // Simulate fresh Pyro restart with a brand-new LuaVm
            let vm = make_vm();
            let errs = vm.load_plugins_dir(&tmp);
            assert!(errs.is_empty(), "unexpected load errors on restart: {errs:?}");
            assert_eq!(
                vm.list_standalone_plugins(),
                vec![("bequest".to_string(), "bequest:play".to_string())]
            );
            let _ = std::fs::remove_dir_all(&tmp);
        }

        #[test]
        fn test_pyro_game_lazy_init_and_primitives() {
            let vm = make_vm();
            // Lazy: no surface allocated at startup
            assert!(vm.game_surface.borrow().is_none());
            let (is_open, w_nil, clear_err): (bool, LuaValue, bool) = vm
                .lua
                .load(
                    r#"
                    local ok_clear = pcall(pyro.game.clear, 0)
                    local w = pyro.game.size()
                    return pyro.game.is_open(), w, (not ok_clear)
                    "#,
                )
                .eval()
                .unwrap();
            assert!(!is_open);
            assert!(matches!(w_nil, LuaValue::Nil));
            assert!(clear_err, "clear before open must error");

            // Open default 640x480 and draw primitives
            let (ow, oh, open_after): (u32, u32, bool) = vm
                .lua
                .load(
                    r##"
                    local w, h = pyro.game.open({ title = "G1 Test", scale = 2, fps = 30 })
                    pyro.game.clear("#000000")
                    pyro.game.pixel(5, 6, "#ff0000")
                    pyro.game.fill(10, 10, 4, 4, "#00ff00")
                    pyro.game.rect(20, 20, 5, 5, "#0000ff")
                    pyro.game.line(0, 0, 3, 3, 15)
                    pyro.game.circle(40, 40, 5, "#ffff00")
                    pyro.game.fill_circle(60, 60, 3, "#ff00ff")
                    pyro.game.clip(2, 2, 2, 2)
                    pyro.game.fill(0, 0, 10, 10, "#123456")
                    pyro.game.clip()
                    pyro.game.present()
                    return w, h, pyro.game.is_open()
                    "##,
                )
                .eval()
                .unwrap();
            assert_eq!((ow, oh), (640, 480));
            assert!(open_after);
            assert!(vm.game_pending_open.borrow().is_some());
            assert!(vm.game_pending_present.get());

            {
                let guard = vm.game_surface.borrow();
                let s = guard.as_ref().expect("game surface must exist after open");
                assert_eq!(s.fb[6 * 640 + 5], 0xFF0000);
                assert_eq!(s.fb[10 * 640 + 10], 0x00FF00);
                assert_eq!(s.fb[20 * 640 + 20], 0x0000FF);
                assert_eq!(s.fb[60 * 640 + 60], 0xFF00FF);
                // Clip test: (2,2) overwritten by #123456, (1,1) stays white from line(0,0,3,3,15)
                assert_eq!(s.fb[2 * 640 + 2], 0x123456);
                assert_eq!(s.fb[1 * 640 + 1], crate::game::pack_rgb(240, 246, 252));
            }

            // Close drops surface
            vm.lua.load("pyro.game.close()").exec().unwrap();
            assert!(vm.game_surface.borrow().is_none());
            assert!(vm.game_pending_close.get());
        }

        #[test]
        fn test_pyro_game_sprites_blend_and_tilemap() {
            let tmp = std::env::temp_dir().join(format!(
                "pyro_game_g2_test_{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&tmp);
            std::fs::create_dir_all(&tmp).unwrap();

            // Write a 4x2 PNG tileset (2 tiles per row, each 2x2 px):
            // tile 1 = red, tile 2 = green
            let png_path = tmp.join("tiles.png");
            let mut img = image::RgbaImage::new(4, 2);
            for y in 0..2 {
                for x in 0..2 {
                    img.put_pixel(x, y, image::Rgba([255, 0, 0, 255]));
                    img.put_pixel(x + 2, y, image::Rgba([0, 255, 0, 255]));
                }
            }
            img.save(&png_path).unwrap();

            let vm = make_vm();
            *vm.plugins_root.borrow_mut() = Some(tmp.clone());

            let png_abs = png_path.to_string_lossy().replace('\\', "/");
            let script = format!(
                r##"
                pyro.game.open({{ w = 16, h = 16, title = "G2 Test" }})
                pyro.game.clear("#000000")
                local h, sw, sh = pyro.game.load_sprite("{png_abs}")
                assert(h and sw == 4 and sh == 2, "load_sprite failed")

                -- Blend none/add/mul/alpha check
                pyro.game.fill(0, 0, 4, 2, "#102030")
                pyro.game.blend("add")
                pyro.game.sprite(h, 0, 0, {{ alpha = 1.0 }})

                -- Tilemap check: 2x2 tileset, 2x1 map = {{2, 1}} at (0, 6)
                pyro.game.blend("none")
                pyro.game.alpha(1.0)
                local tm = pyro.game.tilemap({{ tileset = h, tile_w = 2, tile_h = 2, cols = 2, rows = 1 }})
                pyro.game.tiles(tm, {{ 2, 1 }}, 0, -6)

                -- Failure case returns nil, err
                local bad, err = pyro.game.load_sprite("missing.png")
                assert(bad == nil and type(err) == "string", "expected nil, err")
                pyro.game.free_sprite(h)
            "##
            );
            vm.lua.load(&script).exec().unwrap();

            {
                let guard = vm.game_surface.borrow();
                let s = guard.as_ref().unwrap();
                // Add blend at (0,0): #102030 + #ff0000 = #ff2030
                assert_eq!(s.fb[0], 0xFF2030);
                // Add blend at (2,0): #102030 + #00ff00 = #10ff30
                assert_eq!(s.fb[2], 0x10FF30);
                // Tilemap at y=6: tile 2 (green) at x=0..2, tile 1 (red) at x=2..4
                assert_eq!(s.fb[6 * 16 + 0], 0x00FF00);
                assert_eq!(s.fb[6 * 16 + 2], 0xFF0000);
            }

            let _ = std::fs::remove_dir_all(&tmp);
        }

        #[test]
        fn test_pyro_game_loop_and_input() {
            let vm = make_vm();
            vm.lua
                .load(
                    r#"
                    frames = 0
                    acc_dt = 0
                    keys = {}
                    clicks = {}
                    pyro.game.start({
                        w = 32,
                        h = 24,
                        fps = 60,
                        title = "G4 Test",
                        on_frame = function(dt)
                            frames = frames + 1
                            acc_dt = acc_dt + dt
                        end,
                        on_key = function(key, mods, pressed)
                            keys[#keys + 1] = { key = key, ctrl = mods.ctrl, pressed = pressed }
                        end,
                        on_mouse = function(x, y, btn, pressed)
                            clicks[#clicks + 1] = { x = x, y = y, btn = btn, pressed = pressed }
                        end,
                    })
                    assert(pyro.game.is_open(), "start should open surface")
                    assert(pyro.game.key_mode() == false)
                    assert(pyro.game.key_mode(true) == true)
                    assert(pyro.game.key_mode() == true)
                    "#,
                )
                .exec()
                .unwrap();

            // Step 2 frames at 60 fps
            for _ in 0..2 {
                let dt = vm
                    .game_loop
                    .borrow_mut()
                    .step(1.0 / 60.0)
                    .expect("frame should fire at 1/60s");
                assert!(vm.dispatch_game_frame(dt));
            }
            assert!(vm.dispatch_game_key("ArrowLeft", false, false, false, true));
            assert!(vm.dispatch_game_key("k", true, false, false, false));
            assert!(vm.dispatch_game_mouse(10, 12, "left", true));

            let (frames, acc_dt, kcount, k1, ccount, cx, cy, cbtn): (
                i64,
                f64,
                i64,
                String,
                i64,
                i64,
                i64,
                String,
            ) = vm
                .lua
                .load(
                    r#"
                    pyro.game.stop()
                    return frames, acc_dt, #keys, keys[1].key, #clicks, clicks[1].x, clicks[1].y, clicks[1].btn
                    "#,
                )
                .eval()
                .unwrap();
            assert_eq!(frames, 2);
            assert!((acc_dt - 2.0 / 60.0).abs() < 1e-6);
            assert_eq!(kcount, 2);
            assert_eq!(k1, "ArrowLeft");
            assert_eq!(ccount, 1);
            assert_eq!((cx, cy), (10, 12));
            assert_eq!(cbtn, "left");
            assert!(vm.game_loop.borrow_mut().step(1.0 / 60.0).is_none());
        }

        #[test]
        fn test_pyro_game_sprite_tint_src_and_hover_cursor() {
            let tmp = std::env::temp_dir().join(format!(
                "pyro_game_tint_test_{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&tmp);
            std::fs::create_dir_all(&tmp).unwrap();
            let png_path = tmp.join("tiles.png");
            let mut img = image::RgbaImage::new(4, 2);
            for y in 0..2 {
                for x in 0..4 {
                    let c = if x < 2 {
                        image::Rgba([255, 0, 0, 255])
                    } else {
                        image::Rgba([0, 255, 0, 255])
                    };
                    img.put_pixel(x, y, c);
                }
            }
            img.save(&png_path).unwrap();

            let vm = make_vm();
            *vm.plugins_root.borrow_mut() = Some(tmp.clone());
            let png_abs = png_path.to_string_lossy().replace('\\', "/");
            let script = format!(
                r##"
                assert(pyro.game.has_sprite_tint == true)
                assert(pyro.game.has_sprite_src == true)
                pyro.game.open({{ w = 16, h = 16, title = "Tint Test" }})
                pyro.game.clear("#000000")
                local h = pyro.game.load_sprite("{png_abs}")
                -- src = left 2x2 half, tinted blue + gain 0.5
                pyro.game.sprite(h, 0, 0, {{ src = {{ x = 0, y = 0, w = 2, h = 2 }}, tint = "#0000ff", gain = 0.5 }})
                -- identity path unchanged: full sprite, no tint
                pyro.game.sprite(h, 4, 0, {{ src = {{ x = 2, y = 0, w = 2, h = 2 }} }})
                -- gain only on the green half
                pyro.game.sprite(h, 8, 0, {{ src = {{ x = 2, y = 0, w = 2, h = 2 }}, gain = 0.5 }})
                moves = {{}}
                pyro.game.on_mouse_move(function(x, y, inside)
                  moves[#moves + 1] = {{ x = x, y = y, inside = inside }}
                end)
                pyro.game.set_cursor("pointer")
                pyro.game.set_cursor("hidden")
                pyro.game.set_cursor(nil)
                pyro.game.free_sprite(h)
                "##
            );
            vm.lua.load(&script).exec().unwrap();
            {
                let guard = vm.game_surface.borrow();
                let s = guard.as_ref().unwrap();
                // Tinted blue half gain 0.5: red pixel * blue = black
                assert_eq!(s.fb[0], 0x000000);
                // Unmodified region at x=4: green
                assert_eq!(s.fb[4], 0x00FF00);
                // Gain 0.5 on green half at x=8: (0,128,0)
                assert_eq!(s.fb[8], 0x008000);
            }
            assert!(vm.dispatch_game_mouse_move(3, 4, true));
            assert!(vm.dispatch_game_mouse_move(3, 4, false));
            let (mcount, mx, my, inside1): (i64, i64, i64, bool) = vm
                .lua
                .load("return #moves, moves[1].x, moves[1].y, moves[1].inside")
                .eval()
                .unwrap();
            assert_eq!((mcount, mx, my), (2, 3, 4));
            assert!(inside1);
            // Cursor spec reset by nil
            assert!(vm.game_cursor_spec.borrow().is_none());
            assert!(vm.game_cursor_icon.borrow().is_none());
            vm.lua.load("pyro.game.set_cursor('pointer')").exec().unwrap();
            assert_eq!(vm.game_cursor_icon.borrow().as_deref(), Some("pointer"));
            vm.lua.load("pyro.game.set_cursor('hidden')").exec().unwrap();
            assert!(vm.game_cursor_spec.borrow().is_some());
            let _ = std::fs::remove_dir_all(&tmp);
        }

        #[test]
        fn test_pyro_plugin_read_text_exists_list_pakstack_3_layers() {
            use std::io::Write;
            let tmp = std::env::temp_dir().join(format!(
                "pyro_plugin_pak3_{}_{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let _ = std::fs::create_dir_all(&tmp);
            let make_pak = |filename: &str, entries: &[(&str, &str)]| -> PathBuf {
                let p = tmp.join(filename);
                let f = std::fs::File::create(&p).unwrap();
                let mut z = zip::ZipWriter::new(f);
                let opts = zip::write::SimpleFileOptions::default();
                for (k, v) in entries {
                    z.start_file(*k, opts).unwrap();
                    z.write_all(v.as_bytes()).unwrap();
                }
                z.finish().unwrap();
                p
            };
            let assets_p = make_pak("demo.assets.pak", &[
                ("data/only_assets.json", "{\"layer\":\"assets\"}"),
                ("data/override.txt", "from_assets"),
            ]);
            let code_p = make_pak("demo.code.pak", &[
                ("data/override.txt", "from_code"),
                ("data/code_only.txt", "code"),
            ]);
            let patch_p = make_pak("demo.patch.pak", &[
                ("data/override.txt", "from_patch"),
                ("data/patch_only.txt", "patch"),
            ]);
            let stack = std::sync::Arc::new(crate::pak::PakStack::new(
                "demo",
                vec![
                    std::sync::Arc::new(crate::pak::PakArchive::open(&assets_p).unwrap()),
                    std::sync::Arc::new(crate::pak::PakArchive::open(&code_p).unwrap()),
                    std::sync::Arc::new(crate::pak::PakArchive::open(&patch_p).unwrap()),
                ],
            ));
            crate::pak::register_stack(stack);

            let vm = make_vm();
            with_plugin_scope(&vm.lua, Some("demo"), || {
                vm.lua
                    .load(
                        r##"
                        assert(pyro.plugin.exists("data/only_assets.json") == true)
                        assert(pyro.plugin.exists("data/missing.txt") == false)
                        local s1, e1 = pyro.plugin.read_text("data/only_assets.json")
                        assert(e1 == nil and s1 == '{"layer":"assets"}')
                        local s2, e2 = pyro.plugin.read_text("data/override.txt")
                        assert(e2 == nil and s2 == "from_patch")
                        local list, el = pyro.plugin.list("data")
                        assert(el == nil)
                        assert(#list == 4)
                        "##,
                    )
                    .exec()
                    .unwrap();
            });
            crate::pak::unregister_stack("demo");
            let _ = std::fs::remove_dir_all(&tmp);
        }

        #[test]
        fn test_pyro_plugin_dev_folder_and_path_rejection() {
            let tmp = std::env::temp_dir().join(format!(
                "pyro_plugin_dev_{}_{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let pdir = tmp.join("devdemo");
            std::fs::create_dir_all(pdir.join("dialog")).unwrap();
            std::fs::write(
                pdir.join("pyro-plugin.moon"),
                "{\n  name: \"devdemo\"\n  version: \"0.1.0\"\n  entry: \"init.lua\"\n}\n",
            )
            .unwrap();
            std::fs::write(pdir.join("init.lua"), "return true\n").unwrap();
            std::fs::write(pdir.join("dialog/ko.txt"), "안녕 파이로").unwrap();

            let vm = make_vm();
            let _ = vm.load_plugins_dir(&tmp);
            with_plugin_scope(&vm.lua, Some("devdemo"), || {
                vm.lua
                    .load(
                        r##"
                        assert(pyro.plugin.exists("dialog/ko.txt") == true)
                        assert(pyro.plugin.exists("../outside.txt") == false)
                        assert(pyro.plugin.exists("/etc/passwd") == false)
                        assert(pyro.plugin.exists("C:\\Windows\\win.ini") == false)
                        local txt, err = pyro.plugin.read_text("dialog/ko.txt")
                        assert(err == nil and txt == "안녕 파이로")
                        local t2, e2 = pyro.plugin.read_text("../secret")
                        assert(t2 == nil and e2 ~= nil)
                        local t3, e3 = pyro.plugin.read_text("/etc/passwd")
                        assert(t3 == nil and e3 ~= nil)
                        local t4, e4 = pyro.plugin.read_text("C:/foo.txt")
                        assert(t4 == nil and e4 ~= nil)
                        local t5, e5 = pyro.plugin.read_text("")
                        assert(t5 == nil and e5 ~= nil)
                        local list, el = pyro.plugin.list("dialog")
                        assert(el == nil and #list == 1 and list[1] == "dialog/ko.txt")
                        "##,
                    )
                    .exec()
                    .unwrap();
            });
            let _ = std::fs::remove_dir_all(&tmp);
        }

        #[test]
        fn test_plugin_dependencies_load_order_and_mismatch_warnings() {
            let tmp = std::env::temp_dir().join(format!(
                "pyro_plugin_deps_{}_{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            // Alphabetically 'a_game' comes before 'z_adm', so without topo sort it would load first!
            let game_dir = tmp.join("a_game");
            let adm_dir = tmp.join("z_adm");
            let bad_dir = tmp.join("b_bad");
            std::fs::create_dir_all(&game_dir).unwrap();
            std::fs::create_dir_all(&adm_dir).unwrap();
            std::fs::create_dir_all(&bad_dir).unwrap();

            std::fs::write(
                game_dir.join("pyro-plugin.moon"),
                "{\n  name: \"a_game\"\n  version: \"0.1.0\"\n  entry: \"init.lua\"\n  activation: { on_event: {\"startup\"} }\n  dependencies: { z_adm: \">=1.0.0\" }\n}\n",
            )
            .unwrap();
            std::fs::write(
                game_dir.join("init.lua"),
                "_G.__ORDER = (_G.__ORDER or '') .. 'game,'\n",
            )
            .unwrap();

            std::fs::write(
                adm_dir.join("pyro-plugin.moon"),
                "{\n  name: \"z_adm\"\n  version: \"1.2.0\"\n  entry: \"init.lua\"\n  activation: { on_event: {\"startup\"} }\n}\n",
            )
            .unwrap();
            std::fs::write(
                adm_dir.join("init.lua"),
                "_G.__ORDER = (_G.__ORDER or '') .. 'adm,'\n",
            )
            .unwrap();

            std::fs::write(
                bad_dir.join("pyro-plugin.moon"),
                "{\n  name: \"b_bad\"\n  version: \"0.1.0\"\n  entry: \"init.lua\"\n  dependencies: { ghost: \">=1.0.0\", z_adm: \">=9.0.0\" }\n}\n",
            )
            .unwrap();
            std::fs::write(bad_dir.join("init.lua"), "return true\n").unwrap();

            let vm = make_vm();
            let errs = vm.load_plugins_dir(&tmp);
            let order: String = vm.lua.globals().get("__ORDER").unwrap();
            assert_eq!(order, "adm,game,", "dependency z_adm must load before dependent a_game");
            assert!(
                errs.iter().any(|(_, e)| e.contains("missing dependency 'ghost'")),
                "expected missing dependency warning, got {errs:?}"
            );
            assert!(
                errs.iter().any(|(_, e)| e.contains("requires 'z_adm' >=9.0.0")),
                "expected version mismatch warning, got {errs:?}"
            );
            let _ = std::fs::remove_dir_all(&tmp);
        }

        #[test]
        fn test_pyro_game_sprite_filter_api() {
            let vm = make_vm();
            vm.lua
                .load(
                    r##"
                    assert(pyro.game.sprite_filter() == "smooth")
                    pyro.game.open({ w = 32, h = 32 })
                    assert(pyro.game.sprite_filter() == "smooth")
                    assert(pyro.game.set_sprite_filter("crisp") == "crisp")
                    assert(pyro.game.sprite_filter() == "crisp")
                    assert(pyro.game.set_sprite_filter("smooth") == "smooth")
                    local ok = pcall(function() pyro.game.set_sprite_filter("bicubic") end)
                    assert(not ok)
                    pyro.game.open({ w = 32, h = 32, sprite_filter = "crisp" })
                    assert(pyro.game.sprite_filter() == "crisp")
                    "##,
                )
                .exec()
                .unwrap();
        }

        #[test]
        fn test_pyro_game_compositor_api_and_default_cpu() {
            let vm = make_vm();
            vm.lua
                .load(
                    r##"
                    assert(pyro.game.has_gpu_compositor == true)
                    -- Before open, reports "cpu"
                    assert(pyro.game.compositor() == "cpu")
                    pyro.game.open({ w = 64, h = 64, title = "Comp Test" })
                    -- Default after open without opt-in is strictly "cpu"
                    assert(pyro.game.compositor() == "cpu")
                    -- Invalid value rejected
                    local ok = pcall(function() pyro.game.set_compositor("invalid") end)
                    assert(not ok)
                    -- Requesting "gpu" or "auto" without an active GPU backend falls back cleanly to "cpu"
                    assert(pyro.game.set_compositor("gpu") == "cpu")
                    assert(pyro.game.set_compositor("auto") == "cpu")
                    assert(pyro.game.set_compositor("cpu") == "cpu")
                    "##,
                )
                .exec()
                .unwrap();

            // Verify default open() stays strictly on Cpu and keeps draw_list empty
            vm.lua
                .load(
                    r##"
                    pyro.game.open({ w = 32, h = 32 })
                    pyro.game.clear("#101018")
                    pyro.game.fill(1, 1, 8, 8, "#ff0000")
                    "##,
                )
                .exec()
                .unwrap();
            {
                let guard = vm.game_surface.borrow();
                let surf = guard.as_ref().unwrap();
                assert_eq!(surf.compositor_requested, crate::game::CompositorMode::Cpu);
                assert!(surf.draw_list.is_empty());
            }

            // Verify explicit open({ compositor = "gpu" }) records DrawList cleanly
            vm.lua
                .load(
                    r##"
                    pyro.game.open({ w = 32, h = 32, compositor = "gpu" })
                    pyro.game.clear("#000000")
                    pyro.game.fill(2, 2, 10, 10, "#00ff00")
                    pyro.game.rect(4, 4, 12, 12, "#ffffff")
                    pyro.game.line(0, 0, 31, 31, "#ff00ff")
                    "##,
                )
                .exec()
                .unwrap();
            let guard = vm.game_surface.borrow();
            let surf = guard.as_ref().unwrap();
            assert_eq!(surf.compositor_requested, crate::game::CompositorMode::Gpu);
            assert!(!surf.draw_list.is_empty());
            assert!(!surf.draw_list.has_cpu_fallback);
        }

        #[test]
        fn test_pyro_game_prof_breakdown_headless() {
            let tmp = std::env::temp_dir().join(format!(
                "pyro_prof_breakdown_{}_{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let _ = std::fs::create_dir_all(&tmp);
            let png_path = tmp.join("sp.png");
            let mut img = image::RgbaImage::new(8, 8);
            for p in img.pixels_mut() {
                *p = image::Rgba([200, 120, 40, 255]);
            }
            img.save(&png_path).unwrap();

            let vm = make_vm();
            *vm.plugins_root.borrow_mut() = Some(tmp.clone());
            let png_abs = png_path.to_string_lossy().replace('\\', "/");

            let prev = crate::game::loop_state::is_profile_enabled();
            // When off, draw calls must not accumulate.
            crate::game::loop_state::set_profile_enabled(false);
            crate::game::loop_state::clear_frame_draw_breakdown();
            vm.lua
                .load(format!(
                    r##"
                    pyro.game.open({{ w = 64, h = 64, title = "Prof Test" }})
                    local sp = pyro.game.load_sprite("{png_abs}")
                    assert(sp ~= nil)
                    pyro.game.palette({{ "#000000", "#ffffff" }})
                    pyro.game.on_frame(function(dt)
                        local acc = 0
                        for i = 1, 200 do acc = acc + i end
                        pyro.game.clear("#101018")
                        pyro.game.fill(2, 2, 16, 16, "#ff0000")
                        pyro.game.rect(4, 4, 20, 20, "#00ff00")
                        pyro.game.pixel(1, 1, "#ffffff")
                        pyro.game.line(0, 0, 63, 63, "#ffff00")
                        pyro.game.circle(32, 32, 10, "#00ffff")
                        pyro.game.sprite(sp, 8, 8)
                        pyro.game.text(2, 2, "HI", "#ffffff")
                        pyro.game.palette_apply()
                        pyro.game.present()
                    end)
                    "##
                ))
                .exec()
                .unwrap();
            assert!(vm.dispatch_game_frame(0.016));
            let off_draws = crate::game::loop_state::take_frame_draw_breakdown();
            assert_eq!(off_draws.total_calls(), 0);

            // When on, all 6 categories must be populated cleanly.
            crate::game::loop_state::set_profile_enabled(true);
            crate::game::loop_state::clear_frame_draw_breakdown();
            let t0 = std::time::Instant::now();
            assert!(vm.dispatch_game_frame(0.016));
            let cb_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let on_draws = crate::game::loop_state::take_frame_draw_breakdown();
            crate::game::loop_state::set_profile_enabled(prev);

            use crate::game::loop_state::DrawKind;
            assert_eq!(on_draws.kinds[DrawKind::Sprite as usize].count, 1);
            assert_eq!(on_draws.kinds[DrawKind::Fill as usize].count, 4); // clear, fill, rect, pixel
            assert_eq!(on_draws.kinds[DrawKind::Line as usize].count, 1);
            assert_eq!(on_draws.kinds[DrawKind::Text as usize].count, 1);
            assert_eq!(on_draws.kinds[DrawKind::Dither as usize].count, 1); // palette_apply (present skips)
            assert_eq!(on_draws.kinds[DrawKind::Other as usize].count, 1); // circle
            assert_eq!(on_draws.total_calls(), 9);

            let mut prof = crate::game::loop_state::FrameProfiler::new();
            prof.record_callback(cb_ms, on_draws);
            let summary = prof.format_summary();
            assert!(summary.contains("frames=1"));
            assert!(summary.contains("draw(calls=9 "));
            assert!(summary.contains("sprite(n=1 "));
            assert!(summary.contains("fill(n=4 "));
            assert!(summary.contains("line(n=1 "));
            assert!(summary.contains("text(n=1 "));
            assert!(summary.contains("dither(n=1 "));
            assert!(summary.contains("other(n=1 "));

            let _ = std::fs::remove_dir_all(&tmp);
        }

        #[test]
        fn test_pyro_game_palette_dither() {
            let tmp = std::env::temp_dir().join(format!(
                "pyro_palette_test_{}_{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let _ = std::fs::create_dir_all(&tmp);
            let png_path = tmp.join("pal.png");
            let mut img = image::RgbaImage::new(4, 1);
            img.put_pixel(0, 0, image::Rgba([0, 0, 0, 255]));
            img.put_pixel(1, 0, image::Rgba([255, 0, 0, 255]));
            img.put_pixel(2, 0, image::Rgba([0, 255, 0, 255]));
            img.put_pixel(3, 0, image::Rgba([255, 255, 255, 255]));
            img.save(&png_path).unwrap();

            let vm = make_vm();
            *vm.plugins_root.borrow_mut() = Some(tmp.clone());
            let png_abs = png_path.to_string_lossy().replace('\\', "/");
            let script = format!(
                r##"
                assert(pyro.game.has_palette == true)
                pyro.game.open({{ w = 16, h = 16, title = "Palette Test" }})
                local info0 = pyro.game.palette_info()
                assert(info0.enabled == false)
                assert(info0.colors == 64)
                assert(info0.lut_size == 32)

                -- Enable default 64-color palette
                pyro.game.palette(true)
                assert(pyro.game.palette_enabled() == true)
                assert(pyro.game.palette_dither() == 1.0)
                pyro.game.palette_dither(0.5)
                assert(pyro.game.palette_dither() == 0.5)

                -- Set custom hex array palette (black & white)
                local n = pyro.game.palette({{ "#000000", "#ffffff" }})
                assert(n == 2)
                pyro.game.palette_dither(1.0)

                -- Apply to scene, then draw UI pixel that must NOT be filtered on present()
                pyro.game.clear("#808080")
                pyro.game.palette_apply()
                assert(pyro.game.palette_info().applied == true)
                pyro.game.pixel(0, 0, "#ffc82a")
                pyro.game.present()
                assert(pyro.game.palette_info().applied == false)

                -- Switch palette from PNG (room change)
                local n2 = pyro.game.palette("{png_abs}")
                assert(n2 == 4)

                -- Disable via nil
                pyro.game.palette(nil)
                assert(pyro.game.palette_enabled() == false)

                -- Options table form
                pyro.game.palette({{ colors = {{ "#000000", "#ffffff" }}, dither = false, auto = true }})
                local info1 = pyro.game.palette_info()
                assert(info1.enabled == true)
                assert(info1.colors == 2)
                assert(info1.strength == 0.0)
                assert(info1.auto == true)
                "##
            );
            vm.lua.load(&script).exec().unwrap();
            {
                let guard = vm.game_surface.borrow();
                let surf = guard.as_ref().unwrap();
                // Verify UI pixel written after palette_apply() was NOT overwritten by present()
                assert_eq!(surf.fb[0], crate::game::pack_rgb(0xff, 0xc8, 0x2a));
            }
            let _ = std::fs::remove_dir_all(&tmp);
        }

        #[test]
        fn test_pyro_game_apng_load_anim_and_sprite_frame() {
            let tmp = std::env::temp_dir().join(format!("pyro_lua_apng_{}", std::process::id()));
            let _ = std::fs::create_dir_all(&tmp);
            let apng_path = tmp.join("walk.png");
            {
                let mut out = Vec::new();
                {
                    let mut enc = png::Encoder::new(&mut out, 2, 2);
                    enc.set_color(png::ColorType::Indexed);
                    enc.set_depth(png::BitDepth::Eight);
                    enc.set_palette(vec![0, 0, 0, 255, 0, 0, 0, 255, 0]);
                    enc.set_trns(vec![0, 255, 255]);
                    enc.set_animated(2, 0).unwrap();
                    enc.set_frame_delay(50, 1000).unwrap();
                    let mut w = enc.write_header().unwrap();
                    w.write_image_data(&[1, 1, 1, 1]).unwrap();
                    w.set_frame_delay(100, 1000).unwrap();
                    w.write_image_data(&[2, 2, 2, 2]).unwrap();
                    w.finish().unwrap();
                }
                std::fs::write(&apng_path, out).unwrap();
            }

            let vm = make_vm();
            *vm.plugins_root.borrow_mut() = Some(tmp.clone());
            let abs = apng_path.to_string_lossy().replace('\\', "/");
            let script = format!(
                r##"
                assert(pyro.game.has_apng == true)
                pyro.game.open({{ w = 8, h = 8, title = "APNG" }})
                local h, w, ht, fc, delays = pyro.game.load_anim("{abs}")
                assert(h ~= nil, tostring(w))
                assert(w == 2 and ht == 2 and fc == 2)
                assert(delays[1] == 50 and delays[2] == 100)
                pyro.game.clear("#000000")
                pyro.game.sprite(h, 0, 0, {{ frame = 0 }})
                pyro.game.sprite(h, 4, 0, {{ frame = 1, sx = 2, sy = 2, flip_x = true }})
                pyro.game.free_anim(h)
                "##
            );
            vm.lua.load(&script).exec().unwrap();
            {
                let guard = vm.game_surface.borrow();
                let s = guard.as_ref().unwrap();
                assert_eq!(s.fb[0], crate::game::pack_rgb(255, 0, 0)); // frame 0 red
                assert_eq!(s.fb[4], crate::game::pack_rgb(0, 255, 0)); // frame 1 green
            }
            let _ = std::fs::remove_dir_all(&tmp);
        }

        #[test]
        fn test_pyro_game_fullscreen_api() {
            let vm = make_vm();
            vm.lua
                .load(
                    r#"
                    assert(pyro.game.has_fullscreen == true)
                    assert(pyro.game.is_fullscreen() == false)
                    pyro.game.open({ w = 1280, h = 720, fullscreen = true })
                    assert(pyro.game.is_fullscreen() == true)
                    pyro.game.set_fullscreen(false)
                    assert(pyro.game.is_fullscreen() == false)
                    pyro.game.start({ w = 640, h = 480, fullscreen = true })
                    assert(pyro.game.is_fullscreen() == true)
                    "#,
                )
                .exec()
                .unwrap();
            assert_eq!(vm.game_pending_open.borrow().as_ref().unwrap().fullscreen, true);
        }

        #[test]
        fn test_pyro_game_scale_auto_option() {
            let vm = make_vm();
            vm.lua
                .load(r#"pyro.game.open({ w = 1280, h = 720, scale = "auto" })"#)
                .exec()
                .unwrap();
            {
                let req = vm.game_pending_open.borrow();
                let req = req.as_ref().unwrap();
                assert!(req.scale_auto);
                assert_eq!(req.scale, 1);
            }
            vm.lua
                .load(r#"pyro.game.open({ w = 1280, h = 720, scale = 2 })"#)
                .exec()
                .unwrap();
            {
                let req = vm.game_pending_open.borrow();
                let req = req.as_ref().unwrap();
                assert!(!req.scale_auto);
                assert_eq!(req.scale, 2);
            }
            vm.lua
                .load(r#"pyro.game.start({ w = 640, h = 480, scale = "auto" })"#)
                .exec()
                .unwrap();
            {
                let req = vm.game_pending_open.borrow();
                let req = req.as_ref().unwrap();
                assert!(req.scale_auto);
            }
            assert!(vm
                .lua
                .load(r#"pyro.game.open({ w = 640, h = 480, scale = "huge" })"#)
                .exec()
                .is_err());
        }

        #[test]
        fn test_pyro_game_memory_info_reports_indexed_and_rgba() {
            let tmp = std::env::temp_dir().join(format!("pyro_meminfo_{}", std::process::id()));
            let _ = std::fs::create_dir_all(&tmp);
            // Indexed 8x8 PNG (color type 3, 2 colors + tRNS)
            let idx_path = tmp.join("idx.png");
            {
                let mut out = Vec::new();
                {
                    let mut enc = png::Encoder::new(&mut out, 8, 8);
                    enc.set_color(png::ColorType::Indexed);
                    enc.set_depth(png::BitDepth::Eight);
                    enc.set_palette(vec![0, 0, 0, 255, 0, 0]);
                    enc.set_trns(vec![0, 255]);
                    let mut w = enc.write_header().unwrap();
                    w.write_image_data(&vec![1u8; 64]).unwrap();
                }
                std::fs::write(&idx_path, out).unwrap();
            }
            // Explicit RGBA (color type 6) 8x8 PNG
            let rgba_path = tmp.join("rgba.png");
            {
                let mut out = Vec::new();
                {
                    let mut enc = png::Encoder::new(&mut out, 8, 8);
                    enc.set_color(png::ColorType::Rgba);
                    enc.set_depth(png::BitDepth::Eight);
                    let mut w = enc.write_header().unwrap();
                    w.write_image_data(&[0, 255, 0, 255].repeat(64)).unwrap();
                }
                std::fs::write(&rgba_path, out).unwrap();
            }
            let vm = make_vm();
            *vm.plugins_root.borrow_mut() = Some(tmp.clone());
            let idx_abs = idx_path.to_string_lossy().replace('\\', "/");
            let rgba_abs = rgba_path.to_string_lossy().replace('\\', "/");
            let script = format!(
                r#"
                    pyro.game.open({{ w = 32, h = 16, title = "Mem" }})
                    local h1, e1 = pyro.game.load_sprite("{idx_abs}")
                    assert(h1 ~= nil, tostring(e1))
                    local h2, e2 = pyro.game.load_sprite("{rgba_abs}")
                    assert(h2 ~= nil, tostring(e2))
                    local m = pyro.game.memory_info(true)
                    assert(m.sprite_count == 2, "count=" .. tostring(m.sprite_count))
                    assert(m.indexed_count == 1, "idx=" .. tostring(m.indexed_count))
                    assert(m.rgba_count == 1, "rgba=" .. tostring(m.rgba_count))
                    assert(m.index_bytes == 64)
                    assert(m.palette_bytes == 8)
                    assert(m.rgba_bytes == 256)
                    assert(m.total_sprite_bytes == 328)
                    assert(m.fb_bytes == 32 * 16 * 4)
                    pyro.game.free_sprite(h1)
                    pyro.game.free_sprite(h2)
                    local m2 = pyro.game.memory_info()
                    assert(m2.sprite_count == 0 and m2.total_sprite_bytes == 0)
                "#
            );
            vm.lua.load(&script).exec().unwrap();
            let _ = std::fs::remove_dir_all(&tmp);
        }

        #[test]
        fn test_pyro_game_custom_ttf_font_api() {
            let tmp = std::env::temp_dir().join(format!("pyro_lua_font_{}", std::process::id()));
            let _ = std::fs::create_dir_all(&tmp);
            let font_path = tmp.join("test.ttf");
            std::fs::write(&font_path, include_bytes!("../assets/fonts/FiraCode-Regular.ttf"))
                .unwrap();

            let vm = make_vm();
            *vm.plugins_root.borrow_mut() = Some(tmp.clone());
            let script = r##"
                assert(pyro.game.has_custom_font == true)
                pyro.game.open({ w = 160, h = 64, title = "Font Test" })
                pyro.game.clear("#000000")

                -- Built-in bitmap font default unchanged
                local w_builtin = pyro.game.text_width("Hello")
                assert(w_builtin == 40)

                -- Reject traversal outside plugin dir
                local bad, err = pyro.game.load_font("../secret.ttf", 12)
                assert(bad == nil and type(err) == "string")

                -- Load custom TTF
                local fh, lh = pyro.game.load_font("test.ttf", 14, { threshold = true })
                assert(fh ~= nil and lh >= 14)

                -- Active custom font
                pyro.game.set_font(fh)
                local w_ttf = pyro.game.text_width("Hello")
                local adv = pyro.game.text(4, 4, "Hello", "#ffffff")
                assert(adv == w_ttf and w_ttf > 0)

                -- Per-call override works even after clearing active font
                pyro.game.set_font(nil)
                assert(pyro.game.text_width("Hello") == 40)
                assert(pyro.game.text_width("Hello", { font = fh }) == w_ttf)

                -- Freeing handle cleans up cleanly
                pyro.game.free_font(fh)
                assert(pyro.game.text_width("Hello") == 40)
            "##;
            vm.lua.load(script).exec().unwrap();
            let _ = std::fs::remove_dir_all(&tmp);
        }

        #[test]
        fn test_pyro_game_bitmap_text() {
            let vm = make_vm();
            let (w_hello, w_mix1, w_mix2, adv): (u32, u32, u32, u32) = vm
                .lua
                .load(
                    r##"
                    pyro.game.open({ w = 128, h = 64, title = "G5 Test" })
                    pyro.game.clear("#000000")
                    local adv = pyro.game.text(4, 4, "가A", "#ffffff", { scale = 1 })
                    return pyro.game.text_width("Hello"),
                           pyro.game.text_width("삼국지1"),
                           pyro.game.text_width("삼국지1", { scale = 2 }),
                           adv
                    "##,
                )
                .eval()
                .unwrap();
            assert_eq!(w_hello, 40);
            assert_eq!(w_mix1, 56);
            assert_eq!(w_mix2, 112);
            assert_eq!(adv, 24);

            let guard = vm.game_surface.borrow();
            let s = guard.as_ref().unwrap();
            let mut hangul_px = 0usize;
            let mut ascii_px = 0usize;
            for y in 4..20 {
                for x in 4..20 {
                    if s.fb[(y * 128 + x) as usize] != 0 {
                        hangul_px += 1;
                    }
                }
                for x in 20..28 {
                    if s.fb[(y * 128 + x) as usize] != 0 {
                        ascii_px += 1;
                    }
                }
            }
            assert!(hangul_px > 10, "Hangul glyph '가' should render pixels (got {hangul_px})");
            assert!(ascii_px > 5, "ASCII glyph 'A' should render pixels (got {ascii_px})");
        }
    }

mod sound_api_tests {
    use super::*;

    fn make_vm() -> LuaVm {
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(std::cell::Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new")
    }

    #[test]
    fn pyro_sound_api_exists_and_is_fail_open() {
        let vm = make_vm();
        // The whole table exists and every function is callable without panicking.
        let (avail, play_ok, stop_ok, vol_ok, vol_err): (bool, bool, bool, bool, Option<String>) = vm
            .lua
            .load(
                r#"
                local a = pyro.sound.available()
                local ok = pyro.sound.play("does_not_exist")
                pyro.sound.stop("sfx")
                local vok, verr = pyro.sound.volume("sfx", 0.5)
                return a, ok, true, vok, verr
                "#,
            )
            .eval()
            .unwrap();
        let _ = avail; // device presence depends on the host; must not throw either way
        assert!(!play_ok, "unknown id must fail-open with false");
        assert!(stop_ok);
        assert!(vol_ok, "valid channel volume must succeed");
        assert!(vol_err.is_none());
    }

    #[test]
    fn pyro_sound_rejects_bad_args_and_path_traversal() {
        let vm = make_vm();
        let (load_ok, load_err, vol_ok, vol_err, bad_chan): (
            bool,
            Option<String>,
            bool,
            Option<String>,
            Option<String>,
        ) = vm
            .lua
            .load(
                r#"
                local lok, lerr = pyro.sound.load("x", "../../etc/passwd")
                local vok, verr = pyro.sound.volume("sfx", 0/0)
                local _, cerr = pyro.sound.volume("nope", 0.5)
                return lok, lerr, vok, verr, cerr
                "#,
            )
            .eval()
            .unwrap();
        assert!(!load_ok, "path traversal must be rejected");
        assert!(load_err.unwrap_or_default().len() > 0);
        assert!(!vol_ok, "NaN volume must be rejected");
        assert!(vol_err.unwrap_or_default().len() > 0);
        assert!(bad_chan.unwrap_or_default().len() > 0, "unknown channel must error");
    }

    #[test]
    fn pyro_sound_load_without_plugin_dir_fails_closed() {
        // Outside a plugin context there is no sandbox root: load must return false, err
        // (never panic, never read an arbitrary path).
        let vm = make_vm();
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/audio/mono_44100.wav");
        let (ok, err): (bool, Option<String>) = vm
            .lua
            .load(&format!(r#"return pyro.sound.load("fx", {:?})"#, path))
            .eval()
            .unwrap();
        assert!(!ok, "load without a plugin directory must fail closed");
        assert!(err.unwrap_or_default().contains("plugin directory"));
    }
    #[test]
    fn cursor_release_clears_hidden_and_bumps_gen_and_popup_id() {
        let vm = make_vm();
        vm.term_cursors.borrow_mut().insert(
            1,
            crate::cursor_api::CursorSpec::Hidden {
                owner_plugin: Some("plug_a".to_string()),
            },
        );
        vm.term_cursors.borrow_mut().insert(
            2,
            crate::cursor_api::CursorSpec::Hidden {
                owner_plugin: Some("plug_b".to_string()),
            },
        );
        vm.popup_cursors.borrow_mut().insert(
            7,
            crate::cursor_api::CursorSpec::Hidden {
                owner_plugin: Some("plug_a".to_string()),
            },
        );
        assert_eq!(
            vm.active_popup_cursor_spec().and_then(|s| s.owner_plugin().map(str::to_string)),
            Some("plug_a".to_string())
        );

        let gen_before = vm.cursor_cache_generation();
        vm.release_plugin("plug_a");
        assert!(vm.term_cursor_spec(1).is_none());
        assert!(vm.term_cursor_spec(2).is_some());
        assert!(vm.popup_cursor_spec(7).is_none());
        assert!(vm.active_popup_cursor_spec().is_none());
        assert!(vm.cursor_cache_generation() > gen_before);
    }

    #[test]
    fn pyro_sound_extended_api_and_duck_defaults() {
        let vm = make_vm();
        let (dur_nil, pos_nil, playing, duck_ok, bad_duck_ok, used, limit): (
            bool,
            bool,
            bool,
            bool,
            bool,
            usize,
            usize,
        ) = vm
            .lua
            .load(
                r#"
                local d = pyro.sound.duration("nope")
                local p = pyro.sound.position("voice")
                local pl = pyro.sound.is_playing("voice")
                local dok = pyro.sound.duck({ enabled = true, gain = 0.35, attack = 0.15, release = 0.35, channels = { "music" } })
                local bdok = pyro.sound.duck({ attack = -1 })
                -- reset back to default OFF
                pyro.sound.duck({ enabled = false })
                local cs = pyro.sound.cache_stats()
                return d == nil, p == nil, pl, dok, bdok, cs.used_bytes, cs.limit_bytes
                "#,
            )
            .eval()
            .unwrap();
        assert!(dur_nil);
        assert!(pos_nil);
        assert!(!playing);
        assert!(duck_ok);
        assert!(!bad_duck_ok);
        let _ = used;
        assert!(limit > 0);
    }

    #[test]
    fn pyro_music_api_and_game_on_close() {
        let vm = make_vm();
        let (has_funcs, close_fired, seek_ok, seek_err): (bool, bool, bool, String) = vm
            .lua
            .load(
                r#"
                local m = pyro.music
                local ok = type(m) == "table"
                    and type(m.register) == "function"
                    and type(m.unregister) == "function"
                    and type(m.preload) == "function"
                    and type(m.set_playlist) == "function"
                    and type(m.play) == "function"
                    and type(m.queue_next) == "function"
                    and type(m.stop) == "function"
                    and type(m.pause) == "function"
                    and type(m.resume) == "function"
                    and type(m.seek) == "function"
                    and type(m.volume) == "function"
                    and type(m.set_duck) == "function"
                    and type(m.current) == "function"
                    and type(m.on_end) == "function"
                local pl_ok = m.set_playlist({ "t1", "t2" })
                local q_ok = m.queue_next("t2", { loop = "one" })
                local dk_ok = m.set_duck({ enabled = false, level = 0.35 })
                local s_ok, s_err = m.seek(1.0)
                _G.__closed_flag = false
                pyro.game.on_close(function() _G.__closed_flag = true end)
                return ok and pl_ok and q_ok and dk_ok, _G.__closed_flag, s_ok, tostring(s_err)
                "#,
            )
            .eval()
            .unwrap();
        assert!(has_funcs);
        assert!(!close_fired);
        assert!(!seek_ok);
        assert!(seek_err.contains("no active voice"), "unexpected seek err: {seek_err}");
        assert!(vm.dispatch_game_close());
        let after: bool = vm.lua.load("return _G.__closed_flag").eval().unwrap();
        assert!(after);
    }

    #[test]
    fn pyro_debug_output_open_sets_pending_flag() {
        let vm = make_vm();
        assert!(!vm.debug_output_pending_open.get());
        let ok: bool = vm.lua.load("return pyro.debug_output.open()").eval().unwrap();
        assert!(ok);
        assert!(vm.debug_output_pending_open.get());
        assert!(vm.debug_output_pending_title.borrow().is_none());

        vm.debug_output_pending_open.set(false);
        let ok2: bool = vm
            .lua
            .load(r#"return pyro.debug_output.open({ title = "Debug Output: PYRO DANMAKU" })"#)
            .eval()
            .unwrap();
        assert!(ok2);
        assert!(vm.debug_output_pending_open.get());
        assert_eq!(
            vm.debug_output_pending_title.borrow().as_deref(),
            Some("Debug Output: PYRO DANMAKU")
        );
    }

    #[test]
    fn pyro_debug_output_log_writes_to_console_ring() {
        let _g = crate::console::test_lock();
        let vm = make_vm();
        let before = crate::console::latest_seq();
        vm.lua
            .load(
                r#"
                assert(pyro.debug_output.log("info", "acm-info-line"))
                assert(pyro.debug_output.log("warn", "acm-warn-line"))
                assert(pyro.debug_output.log("error", "acm-err-line"))
                assert(pyro.debug_output.log("print", "acm-print-line"))
                "#,
            )
            .exec()
            .unwrap();
        let after = crate::console::latest_seq();
        assert!(after >= before + 4);
        let entries = crate::console::entries_since(before);
        assert!(entries.iter().any(|e| e.text == "acm-info-line" && e.stream == crate::console::LogStream::Info));
        assert!(entries.iter().any(|e| e.text == "[WARN] acm-warn-line" && e.stream == crate::console::LogStream::Stderr));
        assert!(entries.iter().any(|e| e.text == "acm-err-line" && e.stream == crate::console::LogStream::Stderr));
        assert!(entries.iter().any(|e| e.text == "acm-print-line" && e.stream == crate::console::LogStream::Stdout));
    }

    #[test]
    fn pyro_console_open_sets_pending_flag() {
        let vm = make_vm();
        assert!(!vm.console_repl_pending_open.get());
        let ok: bool = vm.lua.load("return pyro.console.open()").eval().unwrap();
        assert!(ok);
        assert!(vm.console_repl_pending_open.get());
    }

    #[test]
    fn eval_console_lua_expr_stmt_print_and_error() {
        let vm = make_vm();
        let (out, res) = vm.eval_console_lua("1 + 2");
        assert!(out.is_empty());
        assert_eq!(res, Ok(Some("3".into())));

        let (out, res) = vm.eval_console_lua("x = 42");
        assert!(out.is_empty());
        assert_eq!(res, Ok(None));
        let (_, res2) = vm.eval_console_lua("x * 2");
        assert_eq!(res2, Ok(Some("84".into())));

        let (out, res) = vm.eval_console_lua(r#"print("hello", 7)"#);
        assert_eq!(out, vec!["hello\t7".to_string()]);
        assert_eq!(res, Ok(None));

        // Runtime error does not panic and restores _G.print.
        let (_, err) = vm.eval_console_lua(r#"error("boom")"#);
        assert!(err.is_err());
        assert!(err.unwrap_err().contains("boom"));
        let (out2, _) = vm.eval_console_lua(r#"print("still-ok")"#);
        assert_eq!(out2, vec!["still-ok".to_string()]);
    }

    #[test]
    fn test_pyro_game_backend_option_and_info() {
        let vm = make_vm();
        // Default request is "gpu"
        let (req, active, bad_ok): (String, String, bool) = vm
            .lua
            .load(
                r#"
                pyro.game.start({ w = 320, h = 200 })
                local info = pyro.game.backend_info()
                local ok = pcall(pyro.game.start, { backend = "vulkan" })
                return info.requested, pyro.game.backend(), ok
                "#,
            )
            .eval()
            .unwrap();
        assert_eq!(req, "gpu");
        assert!(active == "cpu" || active == "gpu");
        assert!(!bad_ok);

        // Explicit CPU selection
        let (req2, act2): (String, String) = vm
            .lua
            .load(
                r#"
                pyro.game.open({ w = 320, h = 200, backend = "cpu" })
                local info = pyro.game.backend_info()
                return info.requested, info.active
                "#,
            )
            .eval()
            .unwrap();
        assert_eq!(req2, "cpu");
        assert_eq!(act2, "cpu");
    }

    #[test]
    fn test_workarea_term_on_key_ctrl_digits_and_consume() {
        let vm = make_vm();

        let tid: usize = vm
            .lua
            .load(
                r#"
                _G.__keys = {}
                local id = pyro.tui.open({
                  kind = "workarea",
                  title = "viewer",
                  on_key = function(ev)
                    table.insert(_G.__keys, ev)
                    if ev.ctrl and (ev.text == "0" or ev.text == "-" or ev.text == "+" or ev.text == "9") then
                      return true
                    end
                    return false
                  end
                })
                return id
                "#,
            )
            .eval()
            .unwrap();

        assert!(vm.dispatch_term_key(tid, "Char", Some("0"), true, false, false, true));
        assert!(vm.dispatch_term_key(tid, "Char", Some("-"), true, false, false, true));
        assert!(vm.dispatch_term_key(tid, "Char", Some("+"), true, true, false, true));
        assert!(vm.dispatch_term_key(tid, "Char", Some("9"), true, false, false, true));
        assert!(!vm.dispatch_term_key(tid, "Char", Some("a"), false, false, false, true));

        let count: usize = vm.lua.load("return #_G.__keys").eval().unwrap();
        assert_eq!(count, 5);

        // Unsubscribe via pyro.term.on_key(id, nil)
        vm.lua
            .load(format!("pyro.term.on_key({tid}, nil)"))
            .exec()
            .unwrap();
        assert!(!vm.dispatch_term_key(tid, "Char", Some("0"), true, false, false, true));
    }

    #[test]
    fn test_on_filetype_scopes_plugin_id_and_allows_fs_load_image() {
        let vm = make_vm();
        // Write a tiny valid 1x1 PNG outside plugins_dir and cwd.
        let dir = std::env::temp_dir().join(format!("pyro_fs_scope_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let png_path = dir.join("outside.png");
        let img = image::RgbaImage::from_pixel(1, 1, image::Rgba([255, 0, 0, 255]));
        img.save(&png_path).unwrap();
        let png_s = png_path.to_string_lossy().replace('\\', "/");

        // Mark "fs_viewer" as having manifest permissions.fs = true (no approval file).
        vm.mark_plugin_fs_allowed("fs_viewer");

        let ok: bool = vm
            .lua
            .load(format!(
                r#"
                _G.__fs_ok = false
                _G.__nofs_denied = false
                _G.__seen_owner = nil
                local tid = pyro.tui.open({{ kind = "workarea", title = "img" }})
                return tid ~= nil
                "#
            ))
            .eval()
            .unwrap();
        assert!(ok);

        // Register fs_viewer listener under authoritative Rust scope.
        vm.set_current_plugin(Some("fs_viewer")).unwrap();
        vm.lua
            .load(
                r#"
                pyro.on("on_filetype", function(ext, path)
                  _G.__seen_owner = pyro._current_plugin
                  local px = pyro.term.px(1)
                  local h, w, ht = px.load_image(path)
                  _G.__fs_ok = (type(h) == "number" and w == 1 and ht == 1)
                end)
                "#,
            )
            .exec()
            .unwrap();

        // Register no_fs_viewer listener under authoritative Rust scope.
        vm.set_current_plugin(Some("no_fs_viewer")).unwrap();
        vm.lua
            .load(
                r#"
                pyro.on("on_filetype", function(ext, path)
                  local px = pyro.term.px(1)
                  local h, err = px.load_image(path)
                  _G.__nofs_denied = (h == nil and type(err) == "string" and err:find("permission denied") ~= nil)
                end)
                "#,
            )
            .exec()
            .unwrap();

        vm.set_current_plugin(None).unwrap();
        let ok: bool = vm
            .lua
            .load(format!(
                r#"
                pyro.emit("on_filetype", "png", "{png_s}")
                return _G.__fs_ok and _G.__nofs_denied and _G.__seen_owner == "fs_viewer" and pyro._current_plugin == nil
                "#
            ))
            .eval()
            .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(ok, "fs_viewer must load outside PNG in on_filetype; no_fs_viewer must remain denied");
    }

    #[test]
    fn test_anti_spoofing_and_workarea_callbacks_keep_fs_scope() {
        let vm = make_vm();
        let dir = std::env::temp_dir().join(format!("pyro_scope_all_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let png_path = dir.join("outside.png");
        image::RgbaImage::from_pixel(1, 1, image::Rgba([0, 255, 0, 255]))
            .save(&png_path)
            .unwrap();
        let png_s = png_path.to_string_lossy().replace('\\', "/");

        vm.mark_plugin_fs_allowed("admex");

        // 1. Spoofing pyro._current_plugin directly from Lua must NOT grant fs permission.
        vm.set_current_plugin(Some("evil")).unwrap();
        let spoof_denied: bool = vm
            .lua
            .load(format!(
                r#"
                local tid = pyro.tui.open({{ kind = "workarea", title = "evil" }})
                pyro._current_plugin = "admex"
                local px = pyro.term.px(tid)
                local h, err = px.load_image("{png_s}")
                return h == nil and type(err) == "string" and err:find("permission denied") ~= nil
                "#
            ))
            .eval()
            .unwrap();
        assert!(spoof_denied, "spoofing pyro._current_plugin must NOT grant fs access");

        // 2. Workarea on_input / on_resize / on_key / on_close and pyro.timer.after
        //    must all preserve admex's Rust scope and allow loading outside PNG.
        vm.set_current_plugin(Some("admex")).unwrap();
        let tid: usize = vm
            .lua
            .load(format!(
                r#"
                _G.__ok_input = false
                _G.__ok_resize = false
                _G.__ok_key = false
                _G.__ok_close = false
                local id
                local function try_load()
                  local px = pyro.term.px(id)
                  local h, w, ht = px.load_image("{png_s}")
                  return type(h) == "number" and w == 1 and ht == 1
                end
                id = pyro.tui.open({{
                  kind = "workarea",
                  title = "admex",
                  on_input = function() _G.__ok_input = try_load() end,
                  on_resize = function() _G.__ok_resize = try_load() end,
                  on_key = function() _G.__ok_key = try_load(); return true end,
                  on_close = function() _G.__ok_close = try_load() end,
                }})
                return id
                "#
            ))
            .eval()
            .unwrap();
        vm.set_current_plugin(None).unwrap();

        vm.emit_term_input_as(tid, tid, b"a");
        vm.emit_term_resize_as(tid, tid, 80, 24);
        assert!(vm.dispatch_term_key(tid, "Char", Some("a"), false, false, false, true));
        vm.emit_term_close(tid);

        let all_ok: bool = vm
            .lua
            .load("return _G.__ok_input and _G.__ok_resize and _G.__ok_key and _G.__ok_close and pyro._current_plugin == nil")
            .eval()
            .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(all_ok, "all Workarea callbacks must keep admex Rust fs scope and restore afterward");
    }

    #[test]
    fn test_pyro_command_valid_registration_and_type_checks() {
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).expect("LuaVm::new must succeed");

        // Valid registration with desc
        vm.lua
            .load(r#"pyro.command("demo.with_desc", function() _G.__ran = true end, "Demo command")"#)
            .exec()
            .expect("valid pyro.command with desc must succeed");

        // Valid registration with nil/omitted desc
        vm.lua
            .load(r#"pyro.command("demo.no_desc", function() end)"#)
            .exec()
            .expect("valid pyro.command without desc must succeed");

        let cmds = vm.list_plugin_commands();
        assert!(cmds.iter().any(|(id, desc)| id == "demo.with_desc" && desc == "Demo command"));
        assert!(cmds.iter().any(|(id, desc)| id == "demo.no_desc" && desc == ""));

        // Invalid argument types must raise Lua runtime errors
        let err_name = vm
            .lua
            .load(r#"pyro.command(123, function() end, "bad name")"#)
            .exec()
            .expect_err("non-string name must error");
        assert!(
            err_name.to_string().contains("argument #1 (name)"),
            "unexpected error for bad name: {err_name}"
        );

        let err_fn = vm
            .lua
            .load(r#"pyro.command("demo.swapped", "Title before fn", function() end)"#)
            .exec()
            .expect_err("non-function fn (e.g. swapped args) must error");
        assert!(
            err_fn.to_string().contains("argument #2 (fn)"),
            "unexpected error for bad fn: {err_fn}"
        );

        let err_desc = vm
            .lua
            .load(r#"pyro.command("demo.bad_desc", function() end, 42)"#)
            .exec()
            .expect_err("non-string non-nil desc must error");
        assert!(
            err_desc.to_string().contains("argument #3 (desc)"),
            "unexpected error for bad desc: {err_desc}"
        );

        // Failed registrations must not pollute _commands or _command_meta
        let cmds_after = vm.list_plugin_commands();
        assert!(!cmds_after.iter().any(|(id, _)| id == "demo.swapped"));
        assert!(!cmds_after.iter().any(|(id, _)| id == "demo.bad_desc"));
    }
}
