use std::cell::RefCell;
use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use mlua::{Function, Lua, Table};

use crate::{plugins_dir_path, GpuState, ModalDialog, PyroApp};

struct GifSession {
    w: u16,
    h: u16,
    frames: Vec<(u16, Vec<u8>)>,
}

struct ShotState {
    repo_root: PathBuf,
    app: Option<PyroApp>,
    gif: Option<GifSession>,
}

pub(crate) fn run_shot_cli(path: &Path) -> Result<(), String> {
    let repo_root = std::env::current_dir().map_err(|e| e.to_string())?;
    prepare_clean_demo_env(&repo_root)?;
    if path.is_dir() {
        let mut scripts: Vec<PathBuf> = std::fs::read_dir(path)
            .map_err(|e| format!("read_dir {}: {e}", path.display()))?
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension()
                    .and_then(|s| s.to_str())
                    .map(|s| s.eq_ignore_ascii_case("moon"))
                    .unwrap_or(false)
            })
            .collect();
        scripts.sort();
        for s in scripts {
            println!("[pyro-shot] running {}", s.display());
            run_single_script(&s, &repo_root)?;
        }
        Ok(())
    } else {
        run_single_script(path, &repo_root)
    }
}

fn prepare_clean_demo_env(repo_root: &Path) -> Result<(), String> {
    let demo_dir = Path::new("/tmp/pyro-demo");
    let _ = std::fs::remove_dir_all(demo_dir);
    std::fs::create_dir_all(demo_dir).map_err(|e| e.to_string())?;
    let archive_out = std::process::Command::new("git")
        .args(["archive", "--format=tar", "HEAD"])
        .current_dir(repo_root)
        .output()
        .map_err(|e| format!("git archive failed: {e}"))?;
    if !archive_out.status.success() {
        return Err(format!(
            "git archive exited with {}: {}",
            archive_out.status,
            String::from_utf8_lossy(&archive_out.stderr)
        ));
    }
    let mut tar_child = std::process::Command::new("tar")
        .args(["-x", "-C"])
        .arg(demo_dir)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("tar spawn failed: {e}"))?;
    if let Some(mut stdin) = tar_child.stdin.take() {
        use std::io::Write;
        stdin
            .write_all(&archive_out.stdout)
            .map_err(|e| format!("tar write failed: {e}"))?;
    }
    let tar_status = tar_child.wait().map_err(|e| e.to_string())?;
    if !tar_status.success() {
        return Err(format!("tar extract failed: {tar_status}"));
    }

    let remote_dir = Path::new("/tmp/pyro-demo-remote");
    let _ = std::fs::remove_dir_all(remote_dir);
    std::fs::create_dir_all(remote_dir.join("src")).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(remote_dir.join("logs")).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(remote_dir.join("releases")).map_err(|e| e.to_string())?;
    let _ = std::fs::write(remote_dir.join("README.md"), "# Demo Remote Server\n");
    let _ = std::fs::write(remote_dir.join("config.toml"), "port = 8080\nworkers = 4\n");
    let _ = std::fs::write(remote_dir.join("deploy.sh"), "#!/bin/sh\necho deploying\n");
    let _ = std::fs::write(remote_dir.join("src/server.rs"), "fn main() {}\n");
    let _ = std::fs::write(remote_dir.join("logs/app.log"), "ready on :8080\n");
    Ok(())
}

fn run_single_script(script_path: &Path, repo_root: &Path) -> Result<(), String> {
    let _ = std::env::set_current_dir(repo_root);
    let src = std::fs::read_to_string(script_path)
        .map_err(|e| format!("failed to read {}: {e}", script_path.display()))?;
    let lua = Lua::new();
    crate::lua_vm::register_moonscript_on(&lua).map_err(|e| e.to_string())?;

    let state = Rc::new(RefCell::new(ShotState {
        repo_root: repo_root.to_path_buf(),
        app: None,
        gif: None,
    }));

    install_shot_api(&lua, &state).map_err(|e| e.to_string())?;

    let ms: Table = lua
        .load("return require('moonscript.base')")
        .eval()
        .map_err(|e| e.to_string())?;
    let loadstring: Function = ms.get("loadstring").map_err(|e| e.to_string())?;
    let chunk_name = format!("@{}", script_path.display());
    let (fn_opt, err_opt): (Option<Function>, Option<String>) =
        loadstring.call((src, chunk_name)).map_err(|e| e.to_string())?;
    let func = fn_opt.ok_or_else(|| {
        err_opt.unwrap_or_else(|| "Unknown MoonScript compile error".to_string())
    })?;
    func.call::<()>(()).map_err(|e| e.to_string())?;
    Ok(())
}

fn install_shot_api(lua: &Lua, state: &Rc<RefCell<ShotState>>) -> mlua::Result<()> {
    let shot_tbl = lua.create_table()?;

    // shot.init({ width, height, scale, project, file })
    {
        let st = Rc::clone(state);
        shot_tbl.set(
            "init",
            lua.create_function(move |_, opts: Option<Table>| {
                let (w, h, scale, project, file) = if let Some(t) = opts {
                    (
                        t.get::<Option<u32>>("width")?.unwrap_or(1600),
                        t.get::<Option<u32>>("height")?.unwrap_or(1000),
                        t.get::<Option<f32>>("scale")?.unwrap_or(2.0),
                        t.get::<Option<String>>("project")?.map(PathBuf::from),
                        t.get::<Option<String>>("file")?.map(PathBuf::from),
                    )
                } else {
                    (1600, 1000, 2.0, None, None)
                };
                let mut app = PyroApp::new(project, file, None);
                app.gpu = Some(GpuState::new_headless(w, h, scale));
                app.apply_active_themes();
                app.render_current_frame();
                let mut guard = st.borrow_mut();
                guard.app = Some(app);
                guard.gif = None;
                Ok(())
            })?,
        )?;
    }

    // shot.open_file(path)
    {
        let st = Rc::clone(state);
        shot_tbl.set(
            "open_file",
            lua.create_function(move |_, path: String| {
                let mut guard = st.borrow_mut();
                let app = guard
                    .app
                    .as_mut()
                    .ok_or_else(|| mlua::Error::RuntimeError("shot.init not called".into()))?;
                let p = PathBuf::from(&path);
                if !app.open_file_or_dispatch(p, false) {
                    return Err(mlua::Error::RuntimeError(format!(
                        "failed to open file: {path}"
                    )));
                }
                app.ensure_cursor_visible = true;
                app.render_current_frame();
                Ok(())
            })?,
        )?;
    }

    // shot.set_cursor(line, col) (0-indexed)
    {
        let st = Rc::clone(state);
        shot_tbl.set(
            "set_cursor",
            lua.create_function(move |_, (line, col): (usize, usize)| {
                let mut guard = st.borrow_mut();
                let app = guard
                    .app
                    .as_mut()
                    .ok_or_else(|| mlua::Error::RuntimeError("shot.init not called".into()))?;
                if let Some(buf) = app.workspace.borrow_mut().active_buffer_mut() {
                    buf.set_cursor_clamped(line, col);
                }
                app.ensure_cursor_visible = true;
                app.render_current_frame();
                Ok(())
            })?,
        )?;
    }

    // shot.scroll_to(y)
    {
        let st = Rc::clone(state);
        shot_tbl.set(
            "scroll_to",
            lua.create_function(move |_, y: f32| {
                let mut guard = st.borrow_mut();
                let app = guard
                    .app
                    .as_mut()
                    .ok_or_else(|| mlua::Error::RuntimeError("shot.init not called".into()))?;
                if let Some(buf) = app.workspace.borrow_mut().active_buffer_mut() {
                    buf.scroll_y = y.max(0.0);
                }
                app.ensure_cursor_visible = false;
                app.render_current_frame();
                Ok(())
            })?,
        )?;
    }

    // shot.snap_scroll() - align active buffer scroll_y to exact line_height multiple
    {
        let st = Rc::clone(state);
        shot_tbl.set(
            "snap_scroll",
            lua.create_function(move |_, ()| {
                let mut guard = st.borrow_mut();
                let app = guard
                    .app
                    .as_mut()
                    .ok_or_else(|| mlua::Error::RuntimeError("shot.init not called".into()))?;
                let lh = app.config.borrow().line_height.max(1.0);
                if let Some(buf) = app.workspace.borrow_mut().active_buffer_mut() {
                    if buf.scroll_y > 8.0 {
                        buf.scroll_y = ((buf.scroll_y - 8.0) / lh).ceil() * lh + 8.0;
                    } else {
                        buf.scroll_y = 0.0;
                    }
                }
                app.ensure_cursor_visible = false;
                app.render_current_frame();
                Ok(())
            })?,
        )?;
    }

    // shot.set_theme(ui_theme, color_scheme)
    {
        let st = Rc::clone(state);
        shot_tbl.set(
            "set_theme",
            lua.create_function(move |_, (ui_theme, color_scheme): (Option<String>, Option<String>)| {
                let mut guard = st.borrow_mut();
                let app = guard
                    .app
                    .as_mut()
                    .ok_or_else(|| mlua::Error::RuntimeError("shot.init not called".into()))?;
                {
                    let mut cfg = app.config.borrow_mut();
                    if let Some(t) = ui_theme {
                        cfg.theme = t;
                    }
                    if let Some(cs) = color_scheme {
                        cfg.color_scheme = cs;
                    }
                }
                app.apply_active_themes();
                if let Some(gpu) = &mut app.gpu {
                    gpu.editor_cache_key.0 = 0;
                    gpu.cached_status_key.0.clear();
                }
                app.render_current_frame();
                Ok(())
            })?,
        )?;
    }

    // shot.command(cmd_id)
    {
        let st = Rc::clone(state);
        shot_tbl.set(
            "command",
            lua.create_function(move |_, cmd: String| {
                let mut guard = st.borrow_mut();
                let app = guard
                    .app
                    .as_mut()
                    .ok_or_else(|| mlua::Error::RuntimeError("shot.init not called".into()))?;
                let ok = app.execute_command(&cmd, None);
                app.flush_lua_effects();
                app.render_current_frame();
                Ok(ok)
            })?,
        )?;
    }

    // shot.palette(query)
    {
        let st = Rc::clone(state);
        shot_tbl.set(
            "palette",
            lua.create_function(move |_, query: String| {
                let mut guard = st.borrow_mut();
                let app = guard
                    .app
                    .as_mut()
                    .ok_or_else(|| mlua::Error::RuntimeError("shot.init not called".into()))?;
                app.open_command_palette();
                if let Some(pal) = &mut app.palette {
                    pal.query = query;
                    pal.refilter();
                }
                app.render_current_frame();
                Ok(())
            })?,
        )?;
    }

    // shot.type_text(text) - types into active buffer, palette, or terminal
    {
        let st = Rc::clone(state);
        shot_tbl.set(
            "type_text",
            lua.create_function(move |_, text: String| {
                let mut guard = st.borrow_mut();
                let app = guard
                    .app
                    .as_mut()
                    .ok_or_else(|| mlua::Error::RuntimeError("shot.init not called".into()))?;
                if app.tui.borrow().active {
                    for ch in text.chars() {
                        let s = ch.to_string();
                        app.lua_vm.dispatch_tui_key(&app.tui, &s, Some(&s), false, false, false);
                    }
                    app.flush_lua_effects();
                } else if let Some(pal) = &mut app.palette {
                    pal.query.push_str(&text);
                    pal.refilter();
                } else {
                    let active_tid = app.workspace.borrow().active_terminal().map(|t| t.id);
                    if let Some(tid) = active_tid {
                        app.emit_term_input_focused(tid, text.as_bytes());
                    } else if let Some(buf) = app.workspace.borrow_mut().active_buffer_mut() {
                        buf.insert_typing_str(&text);
                    }
                }
                app.ensure_cursor_visible = true;
                app.render_current_frame();
                Ok(())
            })?,
        )?;
    }

    // shot.tui_key(key, ctrl, shift, alt)
    {
        let st = Rc::clone(state);
        shot_tbl.set(
            "tui_key",
            lua.create_function(
                move |_, (key, ctrl, shift, alt): (String, Option<bool>, Option<bool>, Option<bool>)| {
                    let mut guard = st.borrow_mut();
                    let app = guard
                        .app
                        .as_mut()
                        .ok_or_else(|| mlua::Error::RuntimeError("shot.init not called".into()))?;
                    app.lua_vm.dispatch_tui_key(
                        &app.tui,
                        &key,
                        None,
                        alt.unwrap_or(false),
                        ctrl.unwrap_or(false),
                        shift.unwrap_or(false),
                    );
                    app.flush_lua_effects();
                    app.render_current_frame();
                    Ok(())
                },
            )?,
        )?;
    }

    // shot.term_input(text) - send raw bytes to active terminal
    {
        let st = Rc::clone(state);
        shot_tbl.set(
            "term_input",
            lua.create_function(move |_, text: String| {
                let mut guard = st.borrow_mut();
                let app = guard
                    .app
                    .as_mut()
                    .ok_or_else(|| mlua::Error::RuntimeError("shot.init not called".into()))?;
                let active_tid = app.workspace.borrow().active_terminal().map(|t| t.id);
                if let Some(tid) = active_tid {
                    app.emit_term_input_focused(tid, text.as_bytes());
                }
                app.render_current_frame();
                Ok(())
            })?,
        )?;
    }

    // shot.wait_ms(ms)
    {
        let st = Rc::clone(state);
        shot_tbl.set(
            "wait_ms",
            lua.create_function(move |_, ms: u64| {
                let mut elapsed = 0u64;
                while elapsed < ms {
                    let step = (ms - elapsed).min(20);
                    std::thread::sleep(std::time::Duration::from_millis(step));
                    elapsed += step;
                    let mut guard = st.borrow_mut();
                    if let Some(app) = guard.app.as_mut() {
                        app.lua_vm.dispatch_pnt_events();
                        app.flush_lua_effects();
                    }
                }
                let mut guard = st.borrow_mut();
                if let Some(app) = guard.app.as_mut() {
                    app.render_current_frame();
                }
                Ok(())
            })?,
        )?;
    }

    // shot.wait_until(fn, timeout_ms)
    {
        let st = Rc::clone(state);
        shot_tbl.set(
            "wait_until",
            lua.create_function(move |_, (pred, timeout_ms): (Function, Option<u64>)| {
                let limit = timeout_ms.unwrap_or(5000);
                let mut elapsed = 0u64;
                loop {
                    {
                        let mut guard = st.borrow_mut();
                        if let Some(app) = guard.app.as_mut() {
                            app.lua_vm.dispatch_pnt_events();
                            app.flush_lua_effects();
                            app.render_current_frame();
                        }
                    }
                    if pred.call::<bool>(())? {
                        return Ok(true);
                    }
                    if elapsed >= limit {
                        return Ok(false);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(25));
                    elapsed += 25;
                }
            })?,
        )?;
    }

    // shot.tui_text()
    {
        let st = Rc::clone(state);
        shot_tbl.set(
            "tui_text",
            lua.create_function(move |_, ()| {
                let guard = st.borrow();
                let app = guard
                    .app
                    .as_ref()
                    .ok_or_else(|| mlua::Error::RuntimeError("shot.init not called".into()))?;
                let tui = app.tui.borrow();
                let mut out = String::new();
                for r in 0..tui.rows {
                    for c in 0..tui.cols {
                        out.push(tui.cells.get(r * tui.cols + c).map_or(' ', |cell| cell.ch));
                    }
                    out.push('\n');
                }
                Ok(out)
            })?,
        )?;
    }

    // shot.term_text()
    {
        let st = Rc::clone(state);
        shot_tbl.set(
            "term_text",
            lua.create_function(move |_, ()| {
                let guard = st.borrow();
                let app = guard
                    .app
                    .as_ref()
                    .ok_or_else(|| mlua::Error::RuntimeError("shot.init not called".into()))?;
                let ws = app.workspace.borrow();
                let Some(term) = ws.active_terminal() else {
                    return Ok(String::new());
                };
                let mut out = String::new();
                for r in 0..term.rows {
                    if let Some(row) = term.visible_row(r) {
                        for cell in row {
                            out.push(cell.ch);
                        }
                    }
                    out.push('\n');
                }
                Ok(out)
            })?,
        )?;
    }

    // shot.mask_term(pattern, replacement) - sanitize sensitive prompt/host strings in active terminal grid
    {
        let st = Rc::clone(state);
        shot_tbl.set(
            "mask_term",
            lua.create_function(move |_, (from, to): (String, String)| {
                let mut guard = st.borrow_mut();
                let app = guard
                    .app
                    .as_mut()
                    .ok_or_else(|| mlua::Error::RuntimeError("shot.init not called".into()))?;
                if let Some(term) = app.workspace.borrow_mut().active_terminal_mut() {
                    let from_chars: Vec<char> = from.chars().collect();
                    let to_chars: Vec<char> = to.chars().collect();
                    if !from_chars.is_empty() {
                        for row in &mut term.grid {
                            let mut i = 0;
                            while i + from_chars.len() <= row.len() {
                                let matches = from_chars
                                    .iter()
                                    .enumerate()
                                    .all(|(k, &ch)| row[i + k].ch == ch);
                                if matches {
                                    for k in 0..from_chars.len() {
                                        row[i + k].ch = to_chars.get(k).copied().unwrap_or(' ');
                                    }
                                    i += from_chars.len();
                                } else {
                                    i += 1;
                                }
                            }
                        }
                    }
                }
                app.render_current_frame();
                Ok(())
            })?,
        )?;
    }

    // shot.mask_tui(pattern, replacement) - sanitize sensitive user/host strings in active TUI cells
    {
        let st = Rc::clone(state);
        shot_tbl.set(
            "mask_tui",
            lua.create_function(move |_, (from, to): (String, String)| {
                let mut guard = st.borrow_mut();
                let app = guard
                    .app
                    .as_mut()
                    .ok_or_else(|| mlua::Error::RuntimeError("shot.init not called".into()))?;
                {
                    let mut tui = app.tui.borrow_mut();
                    let from_chars: Vec<char> = from.chars().collect();
                    let to_chars: Vec<char> = to.chars().collect();
                    if !from_chars.is_empty() && tui.cols > 0 {
                        for r in 0..tui.rows {
                            let base = r * tui.cols;
                            let mut c = 0;
                            while c + from_chars.len() <= tui.cols {
                                let matches = from_chars
                                    .iter()
                                    .enumerate()
                                    .all(|(k, &ch)| tui.cells[base + c + k].ch == ch);
                                if matches {
                                    for k in 0..from_chars.len() {
                                        tui.cells[base + c + k].ch = to_chars.get(k).copied().unwrap_or(' ');
                                    }
                                    c += from_chars.len();
                                } else {
                                    c += 1;
                                }
                            }
                        }
                    }
                }
                app.render_current_frame();
                Ok(())
            })?,
        )?;
    }

    // shot.show_update_modal({ kind, tag, progress, status, downloaded_mb, total_mb })
    {
        let st = Rc::clone(state);
        shot_tbl.set(
            "show_update_modal",
            lua.create_function(move |_, opts: Table| {
                let mut guard = st.borrow_mut();
                let app = guard
                    .app
                    .as_mut()
                    .ok_or_else(|| mlua::Error::RuntimeError("shot.init not called".into()))?;
                let kind: String = opts.get::<Option<String>>("kind")?.unwrap_or_else(|| "prompt".into());
                let tag: String = opts.get::<Option<String>>("tag")?.unwrap_or_else(|| "v0.6.0".into());
                let current = env!("CARGO_PKG_VERSION");
                if kind == "prompt" {
                    app.available_update = Some(tag.clone());
                    app.modal = Some(ModalDialog::update_prompt(&tag, current));
                } else if kind == "progress" {
                    let pct: f32 = opts.get::<Option<f32>>("progress")?.unwrap_or(0.5);
                    let status: String = opts
                        .get::<Option<String>>("status")?
                        .unwrap_or_else(|| format!("Downloading {tag}..."));
                    let dl: f64 = opts.get::<Option<f64>>("downloaded_mb")?.unwrap_or(4.2);
                    let tot: f64 = opts.get::<Option<f64>>("total_mb")?.unwrap_or(8.4);
                    let mut m = ModalDialog::update_progress(&tag);
                    m.body = format!("{status}\n\n{dl:.2} MB / {tot:.2} MB");
                    m.progress = Some(pct.clamp(0.0, 1.0));
                    app.modal = Some(m);
                } else {
                    app.modal = Some(ModalDialog::new(
                        "Update Ready",
                        format!("Downloaded {tag} successfully.\nRestarting pyro to apply the update..."),
                    ));
                }
                app.render_current_frame();
                Ok(())
            })?,
        )?;
    }

    // shot.close_modal()
    {
        let st = Rc::clone(state);
        shot_tbl.set(
            "close_modal",
            lua.create_function(move |_, ()| {
                let mut guard = st.borrow_mut();
                let app = guard
                    .app
                    .as_mut()
                    .ok_or_else(|| mlua::Error::RuntimeError("shot.init not called".into()))?;
                app.modal = None;
                app.render_current_frame();
                Ok(())
            })?,
        )?;
    }

    // shot.open_menu(title_or_idx)
    {
        let st = Rc::clone(state);
        shot_tbl.set(
            "open_menu",
            lua.create_function(move |_, target: mlua::Value| {
                let mut guard = st.borrow_mut();
                let app = guard
                    .app
                    .as_mut()
                    .ok_or_else(|| mlua::Error::RuntimeError("shot.init not called".into()))?;
                let idx = match target {
                    mlua::Value::Integer(i) => Some(i as usize),
                    mlua::Value::String(s) => {
                        let name = s.to_str()?;
                        crate::menu::TOP_MENUS.iter().position(|m| m.title.eq_ignore_ascii_case(&name))
                    }
                    _ => None,
                };
                app.open_menu = idx;
                app.hover_dropdown = None;
                app.render_current_frame();
                Ok(())
            })?,
        )?;
    }

    // shot.lua_eval(code) - helper for setting up mock hosts or plugin state in shot workspace
    {
        let st = Rc::clone(state);
        shot_tbl.set(
            "lua_eval",
            lua.create_function(move |_, code: String| {
                let guard = st.borrow();
                let app = guard
                    .app
                    .as_ref()
                    .ok_or_else(|| mlua::Error::RuntimeError("shot.init not called".into()))?;
                app.lua_vm
                    .lua
                    .load(&code)
                    .exec()
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
                Ok(())
            })?,
        )?;
    }

    // shot.config_dir() / shot.plugins_dir() / shot.env_user()
    shot_tbl.set(
        "config_dir",
        lua.create_function(|_, ()| {
            let p = plugins_dir_path();
            Ok(p.parent()
                .unwrap_or(&p)
                .to_string_lossy()
                .to_string())
        })?,
    )?;
    shot_tbl.set(
        "plugins_dir",
        lua.create_function(|_, ()| Ok(plugins_dir_path().to_string_lossy().to_string()))?,
    )?;
    shot_tbl.set(
        "env_user",
        lua.create_function(|_, ()| {
            Ok(std::env::var("USER")
                .or_else(|_| std::env::var("USERNAME"))
                .unwrap_or_else(|_| "user".into()))
        })?,
    )?;

    // shot.set_cwd(dir)
    shot_tbl.set(
        "set_cwd",
        lua.create_function(|_, dir: String| {
            std::env::set_current_dir(&dir).map_err(|e| mlua::Error::RuntimeError(e.to_string()))
        })?,
    )?;

    // shot.capture_png(out_path)
    {
        let st = Rc::clone(state);
        shot_tbl.set(
            "capture_png",
            lua.create_function(move |_, out_path: String| {
                let mut guard = st.borrow_mut();
                let repo_root = guard.repo_root.clone();
                let app = guard
                    .app
                    .as_mut()
                    .ok_or_else(|| mlua::Error::RuntimeError("shot.init not called".into()))?;
                app.render_current_frame();
                assert_no_sensitive_text(app).map_err(mlua::Error::RuntimeError)?;
                let gpu = app
                    .gpu
                    .as_ref()
                    .ok_or_else(|| mlua::Error::RuntimeError("headless gpu missing".into()))?;
                let pixels = gpu
                    .headless_pixels()
                    .ok_or_else(|| mlua::Error::RuntimeError("not headless target".into()))?;
                let resolved = resolve_out_path(&repo_root, &out_path);
                save_optimized_png(&resolved, pixels, gpu.width, gpu.height)
                    .map_err(mlua::Error::RuntimeError)?;
                Ok(())
            })?,
        )?;
    }

    // shot.gif_begin(width, height)
    {
        let st = Rc::clone(state);
        shot_tbl.set(
            "gif_begin",
            lua.create_function(move |_, (w, h): (u16, u16)| {
                st.borrow_mut().gif = Some(GifSession {
                    w,
                    h,
                    frames: Vec::new(),
                });
                Ok(())
            })?,
        )?;
    }

    // shot.gif_frame(delay_ms)
    {
        let st = Rc::clone(state);
        shot_tbl.set(
            "gif_frame",
            lua.create_function(move |_, delay_ms: u32| {
                let mut guard = st.borrow_mut();
                let (rgba, sw, sh) = {
                    let app = guard
                        .app
                        .as_mut()
                        .ok_or_else(|| mlua::Error::RuntimeError("shot.init not called".into()))?;
                    app.render_current_frame();
                    assert_no_sensitive_text(app).map_err(mlua::Error::RuntimeError)?;
                    let gpu = app.gpu.as_ref().unwrap();
                    let px = gpu.headless_pixels().unwrap();
                    (u32_to_rgba(px), gpu.width, gpu.height)
                };
                let gif = guard
                    .gif
                    .as_mut()
                    .ok_or_else(|| mlua::Error::RuntimeError("gif_begin not called".into()))?;
                let scaled = downscale_rgba_box(&rgba, sw, sh, gif.w as u32, gif.h as u32);
                let delay_cs = ((delay_ms + 5) / 10).max(2) as u16;
                gif.frames.push((delay_cs, scaled));
                Ok(())
            })?,
        )?;
    }

    // shot.gif_end(out_path)
    {
        let st = Rc::clone(state);
        shot_tbl.set(
            "gif_end",
            lua.create_function(move |_, out_path: String| {
                let mut guard = st.borrow_mut();
                let resolved = resolve_out_path(&guard.repo_root, &out_path);
                let gif = guard
                    .gif
                    .take()
                    .ok_or_else(|| mlua::Error::RuntimeError("gif_begin not called".into()))?;
                encode_gif(&resolved, gif.w, gif.h, gif.frames)
                    .map_err(mlua::Error::RuntimeError)?;
                Ok(())
            })?,
        )?;
    }

    // shot.collage_png(paths, out_path) - side-by-side comparison collage
    shot_tbl.set(
        "collage_png",
        lua.create_function(move |_, (paths, out_path): (Vec<String>, String)| {
            build_collage_png(&paths, Path::new(&out_path)).map_err(mlua::Error::RuntimeError)
        })?,
    )?;

    lua.globals().set("shot", shot_tbl)?;
    Ok(())
}

fn u32_to_rgba(pixels: &[u32]) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(pixels.len() * 4);
    for &px in pixels {
        rgba.push(((px >> 16) & 0xFF) as u8);
        rgba.push(((px >> 8) & 0xFF) as u8);
        rgba.push((px & 0xFF) as u8);
        rgba.push(255);
    }
    rgba
}

fn save_optimized_png(path: &Path, pixels: &[u32], w: u32, h: u32) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let rgba = u32_to_rgba(pixels);
    let mut raw_png = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new(&mut raw_png);
    use image::ImageEncoder;
    encoder
        .write_image(&rgba, w, h, image::ExtendedColorType::Rgba8)
        .map_err(|e| e.to_string())?;
    let opts = oxipng::Options::from_preset(3);
    let optimized = oxipng::optimize_from_memory(&raw_png, &opts).map_err(|e| e.to_string())?;
    std::fs::write(path, &optimized).map_err(|e| e.to_string())?;
    Ok(())
}

fn downscale_rgba_box(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    if sw == dw && sh == dh {
        return src.to_vec();
    }
    let img = image::RgbaImage::from_raw(sw, sh, src.to_vec())
        .expect("RGBA dimensions must match buffer");
    let resized = image::imageops::resize(&img, dw, dh, image::imageops::FilterType::Triangle);
    resized.into_raw()
}

fn encode_gif(
    path: &Path,
    w: u16,
    h: u16,
    frames: Vec<(u16, Vec<u8>)>,
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let file = File::create(path).map_err(|e| e.to_string())?;
    let writer = BufWriter::new(file);
    let mut encoder = gif::Encoder::new(writer, w, h, &[]).map_err(|e| e.to_string())?;
    encoder
        .set_repeat(gif::Repeat::Infinite)
        .map_err(|e| e.to_string())?;
    for (delay_cs, mut rgba) in frames {
        let mut frame = gif::Frame::from_rgba_speed(w, h, &mut rgba, 10);
        frame.delay = delay_cs;
        encoder.write_frame(&frame).map_err(|e| e.to_string())?;
    }
    drop(encoder);
    dump_gif_key_frames(path)?;
    Ok(())
}

fn dump_gif_key_frames(gif_path: &Path) -> Result<(), String> {
    let out_dir = Path::new("/tmp/pyro_gif_check");
    std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    let file = File::open(gif_path).map_err(|e| e.to_string())?;
    let mut opts = gif::DecodeOptions::new();
    opts.set_color_output(gif::ColorOutput::RGBA);
    let mut decoder = opts.read_info(file).map_err(|e| e.to_string())?;
    let w = decoder.width() as u32;
    let h = decoder.height() as u32;
    let mut all_frames: Vec<Vec<u8>> = Vec::new();
    while let Some(frame) = decoder.read_next_frame().map_err(|e| e.to_string())? {
        all_frames.push(frame.buffer.to_vec());
    }
    if all_frames.is_empty() {
        return Ok(());
    }
    let stem = gif_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("gif");
    let picks = [
        ("first", 0usize),
        ("mid", all_frames.len() / 2),
        ("last", all_frames.len() - 1),
    ];
    for (tag, idx) in picks {
        let out = out_dir.join(format!("{stem}_{tag}.png"));
        let _ = image::save_buffer_with_format(
            &out,
            &all_frames[idx],
            w,
            h,
            image::ColorType::Rgba8,
            image::ImageFormat::Png,
        );
    }
    Ok(())
}

fn build_collage_png(paths: &[String], out_path: &Path) -> Result<(), String> {
    if paths.is_empty() {
        return Err("collage_png requires at least 1 input".into());
    }
    let mut imgs = Vec::with_capacity(paths.len());
    for p in paths {
        let im = image::open(p)
            .map_err(|e| format!("open {p}: {e}"))?
            .to_rgba8();
        imgs.push(im);
    }
    let n = imgs.len() as u32;
    let total_w = imgs[0].width();
    let total_h = imgs[0].height();
    let gap = 4u32;
    let slice_w = (total_w.saturating_sub(gap * (n - 1))) / n;
    let mut canvas = image::RgbaImage::from_pixel(total_w, total_h, image::Rgba([16, 20, 26, 255]));
    for (i, im) in imgs.iter().enumerate() {
        let dst_x = (i as u32) * (slice_w + gap);
        let copy_w = slice_w.min(im.width()).min(total_w.saturating_sub(dst_x));
        let copy_h = total_h.min(im.height());
        for y in 0..copy_h {
            for x in 0..copy_w {
                canvas.put_pixel(dst_x + x, y, *im.get_pixel(x, y));
            }
        }
    }
    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut raw_png = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new(&mut raw_png);
    use image::ImageEncoder;
    encoder
        .write_image(canvas.as_raw(), total_w, total_h, image::ExtendedColorType::Rgba8)
        .map_err(|e| e.to_string())?;
    let opts = oxipng::Options::from_preset(3);
    let optimized = oxipng::optimize_from_memory(&raw_png, &opts).map_err(|e| e.to_string())?;
    std::fs::write(out_path, &optimized).map_err(|e| e.to_string())?;
    Ok(())
}

fn resolve_out_path(repo_root: &Path, out_path: &str) -> PathBuf {
    let p = Path::new(out_path);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        repo_root.join(p)
    }
}

fn check_text_clean(source: &str, text: &str, extra_forbidden: &[String]) -> Result<(), String> {
    let lower = text.to_ascii_lowercase();
    const FORBIDDEN: &[&str] = &[
        concat!("ge", "mi", "ni"),
        concat!("anti", "gra", "vity"),
        concat!("cl", "au", "de"),
        concat!("co", "de", "x"),
        concat!("duck", "dns"),
        concat!("ku", "an", "ta"),
        "aidoc",
        "testdoc",
    ];
    for word in FORBIDDEN {
        if lower.contains(word) {
            return Err(format!(
                "Sensitive/forbidden token '{word}' detected in {source}"
            ));
        }
    }
    for word in extra_forbidden {
        if !word.is_empty() && lower.contains(&word.to_ascii_lowercase()) {
            return Err(format!(
                "Sensitive user/path token '{word}' detected in {source}"
            ));
        }
    }
    Ok(())
}

fn assert_no_sensitive_text(app: &PyroApp) -> Result<(), String> {
    let mut extra = Vec::new();
    if let Ok(u) = std::env::var("USER").or_else(|_| std::env::var("USERNAME")) {
        if u.len() >= 3 && u != "demo" && u != "root" {
            extra.push(format!("/home/{u}"));
            extra.push(format!("/Users/{u}"));
            extra.push(u);
        }
    }

    let ws = app.workspace.borrow();
    for item in &ws.sidebar_items {
        check_text_clean("sidebar item", &item.name, &extra)?;
        check_text_clean("sidebar path", &item.path.to_string_lossy(), &extra)?;
    }
    for (title, _, _) in ws.tab_titles() {
        check_text_clean("tab title", &title, &extra)?;
    }
    if let Some(term) = ws.active_terminal() {
        let mut ttxt = String::new();
        for r in 0..term.rows {
            if let Some(row) = term.visible_row(r) {
                for cell in row {
                    ttxt.push(cell.ch);
                }
            }
            ttxt.push('\n');
        }
        check_text_clean("terminal grid", &ttxt, &extra)?;
    }
    drop(ws);

    {
        let tui = app.tui.borrow();
        if tui.active {
            let mut ttxt = String::new();
            for r in 0..tui.rows {
                for c in 0..tui.cols {
                    ttxt.push(tui.cells.get(r * tui.cols + c).map_or(' ', |cell| cell.ch));
                }
                ttxt.push('\n');
            }
            check_text_clean("TUI grid", &ttxt, &extra)?;
        }
    }

    if let Some(m) = &app.modal {
        check_text_clean("modal title", &m.title, &extra)?;
        check_text_clean("modal body", &m.body, &extra)?;
    }
    if let Some(p) = &app.palette {
        check_text_clean("palette query", &p.query, &extra)?;
        for item in &p.filtered {
            check_text_clean("palette item", &item.label, &extra)?;
        }
    }
    if let Some(n) = &app.pnt_status_notice {
        check_text_clean("status notice", n, &extra)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::check_text_clean;

    #[test]
    fn test_shot_sensitive_text_guard() {
        assert!(check_text_clean("sidebar", "Cargo.toml\nsrc\nplugins", &["/home/alice".into()]).is_ok());
        assert!(check_text_clean("sidebar", "aidoc", &[]).is_err());
        assert!(check_text_clean("sidebar", concat!("GE", "MI", "NI.md"), &[]).is_err());
        assert!(check_text_clean("terminal", "cd /home/alice/work", &["/home/alice".into()]).is_err());
        assert!(check_text_clean("terminal", concat!(".duck", "dns/key"), &[]).is_err());
    }
}
