#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod audio;
mod canvas;
mod clipboard;
mod console;
mod console_repl;
mod config;
mod editor;
#[cfg_attr(not(test), allow(dead_code))] // m2-01b/m2-01c grow the runtime use of this
mod glyph_cache;
mod gpu_backend;
mod harness;
#[cfg_attr(not(test), allow(dead_code))] // ssh-04b wires the dialer to this
mod hostkey;
mod instance_ipc;
mod keymap;
mod lua_vm;
mod menu;
mod package_mgr;
mod pak;
mod pixel_layer;
mod cursor_api;
mod plugin_manifest;
mod pnt;
mod portforward;
mod sftp;
#[cfg(feature = "shot")]
mod shot;
mod ssh;
mod syntax;
mod term_profiles;
mod term_group;
mod term_split;
mod terminal;
mod theme;
mod game;
mod tui;
mod tui_mouse;

/// Resets wrap mode and buffer size before setting text on a shared
/// `dropdown_buffers` slot so a prior modal/palette resize cannot wrap or
/// truncate subsequent single-line labels.
fn prepare_single_line_buffer(
    buf: &mut TextBuffer,
    font_system: &mut FontSystem,
    width: f32,
    height: f32,
    text: &str,
) {
    buf.set_wrap(font_system, Wrap::None);
    buf.set_size(font_system, Some(width), Some(height));
    buf.set_text(
        font_system,
        text,
        Attrs::new().family(Family::Name("Fira Code")),
        Shaping::Advanced,
    );
    buf.shape_until_scroll(font_system, false);
}

#[derive(Debug, Clone)]
enum UserEvent {
    PntWake,
    UpdateChecked { latest: Option<String>, manual: bool },
    UpdateProgress { downloaded: u64, total: Option<u64>, status: String },
    UpdateReadyToRelaunch { staged_bin: PathBuf },
    UpdateFailed { error: String },
    IndexRefreshed {
        result: Result<crate::package_mgr::RefreshReport, String>,
        manual: bool,
    },
    PluginUpdateAllIndexReady {
        result: Result<crate::package_mgr::RefreshReport, String>,
    },
    PluginUpdateAllProgress {
        current: usize,
        total_plugins: usize,
        plugin_name: String,
        downloaded: u64,
        total_bytes: Option<u64>,
        status: String,
    },
    PluginUpdateAllFinished {
        updated: Vec<(String, String, String)>,
        failed: Vec<(String, String)>,
    },
    ExternalOpenFile(PathBuf),
}

use canvas::{draw_text_buffer, fill_rect, linear_to_srgb_u8, rgba_to_u32, ClipBounds, Rect};
use config::{
    default_keybindings_map, ensure_default_plugins, ensure_keybindings_file, ensure_settings_file,
    keybindings_file_path, legacy_keybindings_lua_path, legacy_settings_lua_path, load_window_geometry, merge_window_geometry, plugins_dir_path, save_project_file, save_session_file, save_settings_file,
    save_window_geometry, session_file_path, settings_file_path, syntax_dir_path, themes_dir_path,
    fit_to_monitors, popup_tui_position, window_geometry_save_due, MonitorGeometry, PyroConfig, WindowGeometry,
};
use cosmic_text::{
    fontdb, Attrs, Buffer as TextBuffer, Color as TextColor, Family, FontSystem, Metrics, Shaping,
    SwashCache, Wrap,
};
use editor::workspace::{SidebarItem, TabKind, Workspace};
use glyph_cache::{draw_cell_glyph, plan_row_glyphs, GlyphCache, GlyphStyle};
use terminal::TerminalSession;
use lua_vm::LuaVm;
use menu::{
    dropdown_origin, editor_top, hit_collapsed_menu_btn, hit_collapsed_root_item,
    hit_dropdown_item, hit_top_menu, tab_bar_top, tab_start_x, MenuAction, COLLAPSED_BTN_W,
    COLLAPSED_BTN_X, COLLAPSED_ROOT_W, DROPDOWN_ITEM_HEIGHT, DROPDOWN_WIDTH, MENU_BAR_HEIGHT,
    TAB_BAR_HEIGHT, TOP_MENUS,
};
use softbuffer::{Context as SoftContext, Surface as SoftSurface};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use syntax::{IncrementalHighlightCache, SyntaxEngine};
use theme::{discover_color_schemes, discover_ui_themes, ensure_default_themes, UiTheme};
use tui::{dos_color, PopupTui};
use winit::application::ApplicationHandler;
use winit::event::{ElementState, Ime, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, ModifiersState, NamedKey};
#[cfg(target_os = "windows")]
use winit::platform::windows::{WindowAttributesExtWindows, WindowExtWindows};
#[cfg(target_os = "windows")]
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{Icon, Window, WindowId};

const SIDEBAR_WIDTH: f32 = 220.0;
/// ed-17b2b: how close (logical px) to a split divider a press must land
/// to grab it for drag-resize instead of focusing a pane.
const SPLIT_DIVIDER_GRAB_PX: u32 = 4;
const SIDEBAR_ROW_H: f32 = 22.0;
const SCROLLBAR_W: f32 = 10.0;
const STATUS_BAR_HEIGHT: f32 = 24.0;

fn compute_line_starts_and_indents(
    body_text: &str,
    line_count_hint: usize,
    tab_size: usize,
) -> (Vec<usize>, Vec<usize>) {
    let cap = line_count_hint.max(1);
    let mut starts = Vec::with_capacity(cap);
    let mut indents = Vec::with_capacity(cap);
    starts.push(0);
    let mut in_indent = true;
    let mut indent_cols = 0_usize;
    for (idx, b) in body_text.bytes().enumerate() {
        if b == b'\n' {
            indents.push(indent_cols);
            starts.push(idx + 1);
            in_indent = true;
            indent_cols = 0;
        } else if in_indent {
            if b == b' ' {
                indent_cols += 1;
            } else if b == b'\t' {
                indent_cols += tab_size;
            } else {
                in_indent = false;
            }
        }
    }
    indents.push(indent_cols);
    (starts, indents)
}

fn build_chord_prefixes(bindings: &HashMap<String, String>) -> std::collections::HashSet<String> {
    let mut prefixes = std::collections::HashSet::new();
    for key in bindings.keys() {
        if let Some((first, _)) = key.split_once(' ') {
            prefixes.insert(first.to_string());
        }
    }
    prefixes
}

enum RenderTarget {
    Window {
        _context: SoftContext<Arc<Window>>,
        surface: SoftSurface<Arc<Window>, Arc<Window>>,
    },
    #[cfg(feature = "shot")]
    Headless {
        pixels: Vec<u32>,
    },
}

enum FrameGuard<'a> {
    Window(softbuffer::Buffer<'a, Arc<Window>, Arc<Window>>),
    #[cfg(feature = "shot")]
    Headless(&'a mut [u32]),
}

struct GpuState {
    target: RenderTarget,
    width: u32,
    height: u32,
    scale_factor: f32,
    font_system: FontSystem,
    swash_cache: SwashCache,
    system_fonts_loaded: bool,
    menu_buffers: Vec<TextBuffer>,
    collapsed_btn_buffer: TextBuffer,
    collapsed_root_buffers: Vec<TextBuffer>,
    dropdown_buffers: Vec<TextBuffer>,
    tab_buffers: Vec<TextBuffer>,
    cached_tab_titles: Vec<String>,
    sidebar_buffer: TextBuffer,
    cached_sidebar_key: (u64, u32),
    status_buffer: TextBuffer,
    cached_status_key: (String, u32),
    gutter_buffer: TextBuffer,
    editor_buffer: TextBuffer,
    editor_cache_key: (usize, u64, u64, Option<PathBuf>, u32, String, u32, u32),
    cached_visual_runs: Vec<VisualRunInfo>,
    cached_line_starts: Vec<usize>,
    cached_line_indents: Vec<usize>,
    cached_content_h: f32,
    cached_max_line_w: f32,
    highlight_cache: IncrementalHighlightCache,
    last_content_h: f32,
    last_viewport_h: f32,
    /// ed-17b2c: wrap width of the ACTIVE split pane (None = unsplit). Set by
    /// the App each frame BEFORE the cache key is compared, and read by both
    /// compute_cache_key and render so the two can never disagree.
    split_wrap_w: Option<f32>,
    tui_buffer: TextBuffer,
    /// g-02: rasterized-once glyph bitmaps for the fixed TUI/terminal grids.
    glyph_cache: GlyphCache,
    syntax_engine: SyntaxEngine,
    ui_theme: UiTheme,
}

#[derive(Clone, Debug)]
struct VisualRunInfo {
    line_i: usize,
    start: usize,
    end: usize,
    last_start: usize,
    line_top: f32,
    line_height: f32,
    glyphs: Vec<(usize, usize, f32, f32)>,
}

/// ed-17b2c: what the renderer needs to paint a split editor.
struct SplitDraw {
    layout: editor::split::SplitLayout,
    /// One entry per NON-active pane (the active pane is drawn from the
    /// live Buffer state).
    panes: Vec<InactivePane>,
}

/// ed-17b2c: an unfocused pane's own caret/selection/scroll, already
/// resolved to the renderer's coordinates (render bytes, line-relative).
#[derive(Clone, Debug, PartialEq)]
struct InactivePane {
    pane: u32,
    caret_line: usize,
    caret_byte_in_line: usize,
    /// Selection in render bytes of the whole body (like the active one).
    sel: Option<(usize, usize)>,
    scroll_y: f32,
    scroll_x: f32,
}

/// ed-17b2c: where one pane's text lives on screen (logical px).
#[derive(Clone, Copy, Debug)]
struct PaneGeom {
    left: f32,
    top: f32,
    clip_l: f32,
    clip_r: f32,
    clip_t: f32,
    clip_b: f32,
    scroll_x: f32,
    scroll_y: f32,
}

/// ed-17b2c: deferred text draw of one unfocused pane:
/// (x, y, clip_left, clip_top, clip_right, clip_bottom) in logical px.
struct PaneTextDraw {
    gutter: Option<(f32, f32, f32, f32, f32, f32)>,
    text: (f32, f32, f32, f32, f32, f32),
}

/// ed-17b2c: container (w, h) in whole px for the split layout: the editor
/// area to the right of the sidebar (gutter included), left of the scrollbar,
/// below the tab bar, above the status bar.
fn split_container_px(logical_w: f32, content_bottom: f32, tab_bottom: f32, sb_w: f32) -> (u32, u32) {
    let w = (logical_w - SCROLLBAR_W - sb_w).max(0.0).max(1.0) as u32;
    let h = (content_bottom - tab_bottom).max(0.0).max(1.0) as u32;
    (w, h)
}

/// ed-17b2c: selection + dimmed caret rects of an UNFOCUSED pane, clipped to
/// its rect. Pure: visual runs in, logical-px rects out.
fn pane_overlay_rects(
    runs: &[VisualRunInfo],
    line_starts: &[usize],
    st: &InactivePane,
    g: &PaneGeom,
    body_is_empty: bool,
    cursor_rgb: [f32; 3],
) -> Vec<Rect> {
    let mut out = Vec::new();
    let draw_x = g.left - g.scroll_x;
    let first = runs.partition_point(|r| g.top + r.line_top - g.scroll_y + r.line_height <= g.clip_t);
    let mut caret: Option<Rect> = None;
    for run in &runs[first..] {
        let line_y = g.top + run.line_top - g.scroll_y;
        let line_h = run.line_height;
        if line_y >= g.clip_b {
            break;
        }
        if line_y + line_h <= g.clip_t {
            continue;
        }
        let cy = line_y.max(g.clip_t);
        let ch = ((line_y + line_h).min(g.clip_b) - cy).max(0.0);
        let line_base = line_starts.get(run.line_i).copied().unwrap_or(0);
        if let Some((s0, s1)) = st.sel {
            let mut xs: Option<f32> = None;
            let mut xe: Option<f32> = None;
            for &(gs, ge, gx, gw) in &run.glyphs {
                if line_base + ge > s0 && line_base + gs < s1 {
                    let x0 = draw_x + gx;
                    xs = Some(xs.map_or(x0, |v| v.min(x0)));
                    xe = Some(xe.map_or(x0 + gw, |v| v.max(x0 + gw)));
                }
            }
            if let (Some(xs), Some(xe)) = (xs, xe) {
                let cl = xs.max(g.clip_l);
                let cr = (xs + (xe - xs).max(4.0)).min(g.clip_r);
                if cr > cl && ch > 0.0 {
                    out.push(Rect { x: cl, y: cy, w: cr - cl, h: ch, color: [0.22, 0.38, 0.62, 0.40] });
                }
            }
        }
        if run.line_i == st.caret_line && (caret.is_none() || st.caret_byte_in_line >= run.start) {
            let mut cx = draw_x;
            for &(gs, _, gx, gw) in &run.glyphs {
                if st.caret_byte_in_line <= gs {
                    cx = draw_x + gx;
                    break;
                }
                cx = draw_x + gx + gw;
            }
            caret = if cx >= g.clip_l && cx < g.clip_r && ch > 0.0 {
                Some(Rect { x: cx, y: cy, w: 2.0, h: ch, color: [cursor_rgb[0], cursor_rgb[1], cursor_rgb[2], 0.40] })
            } else {
                None
            };
        }
    }
    match caret {
        Some(c) => out.push(c),
        None if body_is_empty => {
            let y = g.top - g.scroll_y;
            let cy = y.max(g.clip_t);
            let ch = ((y + 20.0).min(g.clip_b) - cy).max(0.0);
            if ch > 0.0 {
                out.push(Rect { x: g.left, y: cy, w: 2.0, h: ch, color: [cursor_rgb[0], cursor_rgb[1], cursor_rgb[2], 0.40] });
            }
        }
        None => {}
    }
    out
}

/// Editor shaping dispatch.
///
/// cosmic-text 0.12.1's `Shaping::Basic` path (`shape_skip`) emits glyph byte
/// offsets that restart at every word/chunk boundary instead of line-absolute
/// ones — for plain text *and* rich spans, on any line containing spaces. That
/// corrupts caret x, one-character selection and click hit-testing (`Right`
/// jumps, right-margin clicks resolve to byte 3, etc.), so editor buffers must
/// use `Shaping::Advanced`. Regression: `test_rich_span_shaping_caret_geometry`.
fn editor_shaping() -> Shaping {
    Shaping::Advanced
}

impl GpuState {
    fn new(window: Arc<Window>) -> Self {
        let size = window.inner_size();
        let width = size.width.max(1);
        let height = size.height.max(1);
        let scale_factor = window.scale_factor() as f32;

        let context = SoftContext::new(window.clone()).expect("Failed to create softbuffer context");
        let mut surface = SoftSurface::new(&context, window).expect("Failed to create softbuffer surface");
        if let (Some(w), Some(h)) = (NonZeroU32::new(width), NonZeroU32::new(height)) {
            let _ = surface.resize(w, h);
        }
        Self::init_with_target(
            RenderTarget::Window {
                _context: context,
                surface,
            },
            width,
            height,
            scale_factor,
            false,
        )
    }

    #[cfg(feature = "shot")]
    fn new_headless(width: u32, height: u32, scale_factor: f32) -> Self {
        let w = width.max(1);
        let h = height.max(1);
        Self::init_with_target(
            RenderTarget::Headless {
                pixels: vec![0; (w as usize).saturating_mul(h as usize)],
            },
            w,
            h,
            scale_factor.max(0.5),
            true,
        )
    }

    #[cfg(feature = "shot")]
    fn headless_pixels(&self) -> Option<&[u32]> {
        match &self.target {
            RenderTarget::Headless { pixels } => Some(pixels.as_slice()),
            RenderTarget::Window { .. } => None,
        }
    }

    fn init_with_target(
        target: RenderTarget,
        width: u32,
        height: u32,
        scale_factor: f32,
        bundled_fonts_only: bool,
    ) -> Self {
        // Load only embedded fonts + 1 OS CJK fallback font (skip full system font scan at startup)
        let mut db = fontdb::Database::new();
        db.load_font_data(include_bytes!("../assets/fonts/FiraCode-Regular.ttf").to_vec());
        db.load_font_data(include_bytes!("../assets/fonts/Hack-Regular.ttf").to_vec());
        db.load_font_data(include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf").to_vec());
        db.set_monospace_family("JetBrains Mono");
        if bundled_fonts_only {
            // Headless shot mode loads no OS fonts (deterministic output). An
            // explicit PYRO_SHOT_CJK_FONT=<file> opts one fallback face in, so
            // CJK glyphs can be proven in screenshots.
            if let Ok(p) = std::env::var("PYRO_SHOT_CJK_FONT") {
                let _ = db.load_font_file(p);
            }
        } else {
            for fallback_path in [
                r"C:\Windows\Fonts\malgun.ttf",
                "/System/Library/Fonts/AppleSDGothicNeo.ttc",
                "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
                "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
                "/usr/share/fonts/truetype/nanum/NanumGothic.ttf",
            ] {
                let p = Path::new(fallback_path);
                if p.exists() {
                    let _ = db.load_font_file(p);
                    break;
                }
            }
        }
        let mut font_system = FontSystem::new_with_locale_and_db("en-US".to_string(), db);
        let swash_cache = SwashCache::new();

        let mut menu_buffers = Vec::with_capacity(TOP_MENUS.len());
        for m in TOP_MENUS {
            let mut buf = TextBuffer::new(&mut font_system, Metrics::new(14.0, 20.0));
            buf.set_size(&mut font_system, Some(m.w), Some(MENU_BAR_HEIGHT));
            buf.set_text(
                &mut font_system,
                m.title,
                Attrs::new().family(Family::Name("Fira Code")),
                Shaping::Advanced,
            );
            buf.shape_until_scroll(&mut font_system, false);
            menu_buffers.push(buf);
        }

        let mut collapsed_btn_buffer = TextBuffer::new(&mut font_system, Metrics::new(15.0, 20.0));
        collapsed_btn_buffer.set_size(&mut font_system, Some(COLLAPSED_BTN_W), Some(28.0));
        collapsed_btn_buffer.set_text(
            &mut font_system,
            "\u{2261}",
            Attrs::new().family(Family::Name("Fira Code")),
            Shaping::Advanced,
        );
        collapsed_btn_buffer.shape_until_scroll(&mut font_system, false);

        let mut collapsed_root_buffers = Vec::with_capacity(TOP_MENUS.len());
        for m in TOP_MENUS {
            let mut buf = TextBuffer::new(&mut font_system, Metrics::new(14.0, 20.0));
            buf.set_size(&mut font_system, Some(COLLAPSED_ROOT_W - 12.0), Some(DROPDOWN_ITEM_HEIGHT));
            buf.set_text(
                &mut font_system,
                &format!("{:<8} >", m.title),
                Attrs::new().family(Family::Name("Fira Code")),
                Shaping::Advanced,
            );
            buf.shape_until_scroll(&mut font_system, false);
            collapsed_root_buffers.push(buf);
        }

        let ed_top = editor_top(true);
        let mut sidebar_buffer = TextBuffer::new(&mut font_system, Metrics::new(13.0, SIDEBAR_ROW_H));
        sidebar_buffer.set_size(
            &mut font_system,
            Some(SIDEBAR_WIDTH - 16.0),
            Some(((height as f32 / scale_factor) - ed_top).max(100.0)),
        );

        let mut status_buffer = TextBuffer::new(&mut font_system, Metrics::new(12.5, 18.0));
        status_buffer.set_size(
            &mut font_system,
            Some((width as f32 / scale_factor).max(200.0)),
            Some(STATUS_BAR_HEIGHT),
        );

        let mut gutter_buffer = TextBuffer::new(&mut font_system, Metrics::new(16.0, 24.0));
        gutter_buffer.set_size(&mut font_system, Some(64.0), None);

        let mut editor_buffer = TextBuffer::new(&mut font_system, Metrics::new(16.0, 24.0));
        editor_buffer.set_size(
            &mut font_system,
            Some(((width as f32 / scale_factor) - 32.0).max(100.0)),
            None,
        );

        let tui_buffer = TextBuffer::new(&mut font_system, Metrics::new(14.0, 20.0));

        let syntax_engine = SyntaxEngine::new(&syntax_dir_path());

        Self {
            target,
            width,
            height,
            scale_factor,
            font_system,
            swash_cache,
            system_fonts_loaded: false,
            menu_buffers,
            collapsed_btn_buffer,
            collapsed_root_buffers,
            dropdown_buffers: Vec::new(),
            tab_buffers: Vec::new(),
            cached_tab_titles: Vec::new(),
            sidebar_buffer,
            cached_sidebar_key: (0, 0),
            status_buffer,
            cached_status_key: (String::new(), 0),
            gutter_buffer,
            editor_buffer,
            editor_cache_key: (0, 0, 0, None, 0, String::new(), 0, 0),
            cached_visual_runs: Vec::new(),
            cached_line_starts: vec![0],
            cached_line_indents: vec![0],
            cached_content_h: 24.0,
            cached_max_line_w: 0.0,
            highlight_cache: IncrementalHighlightCache::default(),
            last_content_h: 0.0,
            last_viewport_h: 100.0,
            split_wrap_w: None,
            tui_buffer,
            glyph_cache: GlyphCache::new(TUI_FONT_FAMILY),
            syntax_engine,
            ui_theme: UiTheme::pyro_dark(),
        }
    }

    fn apply_config(&mut self, cfg: &PyroConfig) {
        let lower = cfg.font_family.trim().to_ascii_lowercase();
        let is_builtin = matches!(
            lower.as_str(),
            "monospace" | "mono" | "hack" | "fira-code" | "firacode" | "fira code"
        );
        if !is_builtin && !self.system_fonts_loaded {
            self.font_system.db_mut().load_system_fonts();
            self.system_fonts_loaded = true;
        }
        self.gutter_buffer.set_metrics(
            &mut self.font_system,
            Metrics::new(cfg.font_size, cfg.line_height),
        );
        self.editor_buffer.set_metrics(
            &mut self.font_system,
            Metrics::new(cfg.font_size, cfg.line_height),
        );
    }

    fn hit_test_editor(
        &self,
        phys_x: f32,
        phys_y: f32,
        show_line_numbers: bool,
        show_menu_bar: bool,
        show_sidebar: bool,
        scroll_y: f32,
        scroll_x: f32,
        line_count: usize,
        ends_with_newline: bool,
        for_drag: bool,
        // ed-17b2c: active split pane's paint rect (x, y, w, h); text maps
        // through ITS origin/bounds. None = whole editor (unchanged).
        pane: Option<(f32, f32, f32, f32)>,
    ) -> Option<(usize, usize)> {
        let raw_x = phys_x / self.scale_factor;
        let raw_y = phys_y / self.scale_factor;
        let mut ed_top = editor_top(show_menu_bar);
        let mut sb_w = if show_sidebar { SIDEBAR_WIDTH } else { 0.0 };
        let mut logical_w = self.width as f32 / self.scale_factor;
        let logical_h = self.height as f32 / self.scale_factor;
        let mut content_bottom = (logical_h - STATUS_BAR_HEIGHT).max(ed_top + 1.0);
        if let Some((px, py, pw, ph)) = pane {
            // Same bounds the unsplit maths use, shifted to the pane rect.
            ed_top = py + 8.0;
            sb_w = px;
            logical_w = px + pw + SCROLLBAR_W;
            content_bottom = (py + ph).max(ed_top + 1.0);
        }
        if !for_drag
            && (raw_y < ed_top
                || raw_y >= content_bottom
                || raw_x < sb_w
                || raw_x >= logical_w - SCROLLBAR_W)
        {
            return None;
        }
        let x = raw_x.clamp(sb_w, (logical_w - SCROLLBAR_W).max(sb_w));
        let y = raw_y.clamp(ed_top, (content_bottom - 1.0).max(ed_top));
        let editor_left = sb_w + editor_left_offset(show_line_numbers, line_count);
        let rel_y = (y - ed_top) + scroll_y;
        if self.cached_visual_runs.is_empty() {
            return Some((0, 0));
        }
        let idx = self
            .cached_visual_runs
            .partition_point(|r| r.line_top + r.line_height < rel_y);
        if idx < self.cached_visual_runs.len() {
            let run = &self.cached_visual_runs[idx];
            let target_x = (x - editor_left + scroll_x).max(0.0);
            let mut best_byte = run.start;
            for &(gs, ge, gx, gw) in &run.glyphs {
                if target_x < gx + gw * 0.5 {
                    return Some((run.line_i, gs));
                }
                best_byte = ge;
            }
            Some((run.line_i, best_byte))
        } else {
            let last = self.cached_visual_runs.last().unwrap();
            let best_byte = last.glyphs.last().map_or(last.start, |&(_, ge, _, _)| ge);
            if ends_with_newline && last.line_i + 1 < line_count {
                Some((last.line_i + 1, 0))
            } else {
                Some((last.line_i, best_byte))
            }
        }
    }

    fn collect_visual_runs(
        &self,
        line_count: usize,
        ends_with_newline: bool,
        line_height: f32,
    ) -> Vec<VisualRunInfo> {
        let mut runs: Vec<VisualRunInfo> = self
            .editor_buffer
            .layout_runs()
            .map(|run| {
                let start = run.glyphs.first().map(|g| g.start).unwrap_or(0);
                let end = run.glyphs.last().map(|g| g.end).unwrap_or(0);
                let last_start = run.glyphs.last().map(|g| g.start).unwrap_or(start);
                let glyphs = run
                    .glyphs
                    .iter()
                    .map(|g| (g.start, g.end, g.x, g.w))
                    .collect();
                VisualRunInfo {
                    line_i: run.line_i,
                    start,
                    end,
                    last_start,
                    line_top: run.line_top,
                    line_height: run.line_height,
                    glyphs,
                }
            })
            .collect();
        if runs.is_empty() {
            runs.push(VisualRunInfo {
                line_i: 0,
                start: 0,
                end: 0,
                last_start: 0,
                line_top: 0.0,
                line_height,
                glyphs: Vec::new(),
            });
        } else if ends_with_newline {
            if let Some(last) = runs.last() {
                if last.line_i + 1 < line_count {
                    runs.push(VisualRunInfo {
                        line_i: line_count - 1,
                        start: 0,
                        end: 0,
                        last_start: 0,
                        line_top: last.line_top + last.line_height,
                        line_height,
                        glyphs: Vec::new(),
                    });
                }
            }
        }
        runs
    }

    fn find_visual_cursor(
        runs: &[VisualRunInfo],
        cursor_line: usize,
        cursor_byte_in_line: usize,
    ) -> Option<(usize, f32)> {
        let mut found_idx = None;
        let mut found_x = 0.0_f32;
        let start = runs.partition_point(|r| r.line_i < cursor_line);
        for (offset, run) in runs[start..].iter().enumerate() {
            if run.line_i > cursor_line {
                break;
            }
            if found_idx.is_none() || cursor_byte_in_line >= run.start {
                let mut cx = 0.0_f32;
                for &(gs, _, gx, gw) in &run.glyphs {
                    if cursor_byte_in_line <= gs {
                        cx = gx;
                        break;
                    }
                    cx = gx + gw;
                }
                found_idx = Some(start + offset);
                found_x = cx;
            }
        }
        found_idx.map(|i| (i, found_x))
    }

    fn pick_byte_at_x(run: &VisualRunInfo, target_x: f32, has_next_same_line: bool) -> usize {
        let mut best_byte = run.start;
        for &(gs, ge, gx, gw) in &run.glyphs {
            if target_x < gx + gw * 0.5 {
                return gs;
            }
            best_byte = if has_next_same_line { gs } else { ge };
        }
        best_byte
    }

    fn visual_move_vertical_runs(
        runs: &[VisualRunInfo],
        cursor_line: usize,
        cursor_byte_in_line: usize,
        delta: isize,
        preferred_x: Option<f32>,
    ) -> Option<(usize, usize, f32)> {
        let (cur_idx, cur_x) = Self::find_visual_cursor(runs, cursor_line, cursor_byte_in_line)?;
        let target_idx = cur_idx as isize + delta;
        if target_idx < 0 || target_idx >= runs.len() as isize {
            return None;
        }
        let t_idx = target_idx as usize;
        let target_x = preferred_x.unwrap_or(cur_x);
        let target_run = &runs[t_idx];
        let has_next_same_line = runs.get(t_idx + 1).map_or(false, |r| r.line_i == target_run.line_i);
        let best_byte = Self::pick_byte_at_x(target_run, target_x, has_next_same_line);
        Some((target_run.line_i, best_byte, target_x))
    }

    fn visual_move_vertical(
        &self,
        _line_count: usize,
        _ends_with_newline: bool,
        _line_height: f32,
        cursor_line: usize,
        cursor_byte_in_line: usize,
        delta: isize,
        preferred_x: Option<f32>,
    ) -> Option<(usize, usize, f32)> {
        Self::visual_move_vertical_runs(
            &self.cached_visual_runs,
            cursor_line,
            cursor_byte_in_line,
            delta,
            preferred_x,
        )
    }

    fn visual_page_move_runs(
        runs: &[VisualRunInfo],
        viewport_h: f32,
        line_height: f32,
        cursor_line: usize,
        cursor_byte_in_line: usize,
        down: bool,
        preferred_x: Option<f32>,
    ) -> Option<(usize, usize, f32, f32)> {
        let (cur_idx, cur_x) = Self::find_visual_cursor(runs, cursor_line, cursor_byte_in_line)?;
        let page_h = (viewport_h - line_height).max(line_height);
        let cur_top = runs[cur_idx].line_top;
        let target_y = if down {
            cur_top + page_h
        } else {
            (cur_top - page_h).max(0.0)
        };
        let target_idx = if down {
            let mut best = cur_idx;
            for (i, r) in runs.iter().enumerate().skip(cur_idx + 1) {
                best = i;
                if r.line_top >= target_y {
                    break;
                }
            }
            best
        } else {
            let mut best = cur_idx;
            for (i, r) in runs.iter().enumerate().take(cur_idx).rev() {
                best = i;
                if r.line_top <= target_y {
                    break;
                }
            }
            best
        };
        let target_x = preferred_x.unwrap_or(cur_x);
        let target_run = &runs[target_idx];
        let has_next_same_line = runs.get(target_idx + 1).map_or(false, |r| r.line_i == target_run.line_i);
        let best_byte = Self::pick_byte_at_x(target_run, target_x, has_next_same_line);
        let scroll_delta = target_run.line_top - cur_top;
        Some((target_run.line_i, best_byte, target_x, scroll_delta))
    }

    fn visual_page_move(
        &self,
        _line_count: usize,
        _ends_with_newline: bool,
        line_height: f32,
        cursor_line: usize,
        cursor_byte_in_line: usize,
        down: bool,
        preferred_x: Option<f32>,
    ) -> Option<(usize, usize, f32, f32)> {
        Self::visual_page_move_runs(
            &self.cached_visual_runs,
            self.last_viewport_h,
            line_height,
            cursor_line,
            cursor_byte_in_line,
            down,
            preferred_x,
        )
    }

    fn visual_home_runs(
        runs: &[VisualRunInfo],
        cursor_line: usize,
        cursor_byte_in_line: usize,
        line_text: &str,
    ) -> Option<(usize, usize)> {
        let (cur_idx, _) = Self::find_visual_cursor(runs, cursor_line, cursor_byte_in_line)?;
        let run = &runs[cur_idx];
        let is_first_run_of_line = cur_idx == 0 || runs[cur_idx - 1].line_i != cursor_line;
        let indent_byte = line_text
            .char_indices()
            .find(|&(_, ch)| ch != ' ' && ch != '\t')
            .map(|(i, _)| i)
            .unwrap_or(0);
        if !is_first_run_of_line {
            if cursor_byte_in_line != run.start {
                return Some((cursor_line, run.start));
            }
        }
        // Smart Home: toggle between first non-whitespace char and column 0
        if indent_byte > 0 && cursor_byte_in_line != indent_byte {
            Some((cursor_line, indent_byte))
        } else {
            Some((cursor_line, 0))
        }
    }

    fn visual_home(&self, _line_count: usize, _ends_with_newline: bool, _line_height: f32, cursor_line: usize, cursor_byte_in_line: usize, line_text: &str) -> Option<(usize, usize)> {
        Self::visual_home_runs(&self.cached_visual_runs, cursor_line, cursor_byte_in_line, line_text)
    }

    fn visual_end_runs(
        runs: &[VisualRunInfo],
        cursor_line: usize,
        cursor_byte_in_line: usize,
    ) -> Option<(usize, usize, bool)> {
        let (cur_idx, _) = Self::find_visual_cursor(runs, cursor_line, cursor_byte_in_line)?;
        let run = &runs[cur_idx];
        let has_next_same_line = runs.get(cur_idx + 1).map_or(false, |r| r.line_i == cursor_line);
        if !has_next_same_line {
            return Some((cursor_line, run.end, true));
        }
        let visual_end_byte = if run.last_start > run.start { run.last_start } else { run.end };
        if cursor_byte_in_line == visual_end_byte || cursor_byte_in_line >= run.end {
            Some((cursor_line, run.end, true))
        } else {
            Some((cursor_line, visual_end_byte, false))
        }
    }

    fn visual_end(&self, _line_count: usize, _ends_with_newline: bool, _line_height: f32, cursor_line: usize, cursor_byte_in_line: usize) -> Option<(usize, usize, bool)> {
        Self::visual_end_runs(&self.cached_visual_runs, cursor_line, cursor_byte_in_line)
    }

    fn resize(&mut self, width: u32, height: u32) {
        if width > 0 && height > 0 {
            self.width = width;
            self.height = height;
            match &mut self.target {
                RenderTarget::Window { surface, .. } => {
                    if let (Some(w), Some(h)) = (NonZeroU32::new(width), NonZeroU32::new(height)) {
                        let _ = surface.resize(w, h);
                    }
                }
                #[cfg(feature = "shot")]
                RenderTarget::Headless { pixels } => {
                    pixels.resize((width as usize).saturating_mul(height as usize), 0);
                }
            }
            // Invalidate editor/gutter shaping cache so the next render() re-shapes
            // with the exact wrap_w and unbounded height (None), preventing tail clipping.
            self.editor_cache_key.0 = 0;
        }
    }

    fn compute_cache_key(
        &self,
        buf_id: usize,
        edit_version: u64,
        preedit_hash: u64,
        file_path: Option<&Path>,
        line_count: usize,
        cfg: &PyroConfig,
    ) -> (usize, u64, u64, Option<PathBuf>, u32, String, u32, u32) {
        let s = self.scale_factor;
        let logical_w = self.width as f32 / s;
        let sb_w = if cfg.show_sidebar { SIDEBAR_WIDTH } else { 0.0 };
        let editor_left = sb_w + editor_left_offset(cfg.show_line_numbers, line_count);
        let editor_w = if cfg.word_wrap {
            self.split_wrap_w
                .unwrap_or_else(|| (logical_w - editor_left - SCROLLBAR_W - 12.0).max(100.0))
        } else {
            0.0
        };
        let flags = if cfg.show_line_numbers { 0x8000_0000 } else { 0 }
            | if cfg.word_wrap { 0x4000_0000 } else { 0 };
        (
            buf_id,
            edit_version,
            preedit_hash,
            file_path.map(|p| p.to_path_buf()),
            (editor_w * 10.0) as u32,
            cfg.font_family.clone(),
            (cfg.font_size * 10.0) as u32,
            ((cfg.line_height * 10.0) as u32) ^ flags,
        )
    }

    fn render(
        &mut self,
        tabs: &[(String, bool, bool)],
        sidebar_items: &[SidebarItem],
        selected_sidebar_idx: Option<usize>,
        sidebar_scroll_y: f32,
        buf_id: usize,
        edit_version: u64,
        preedit_hash: u64,
        body_text: &str,
        line_count: usize,
        body_is_empty: bool,
        ends_with_newline: bool,
        file_path: Option<&Path>,
        cursor_line: usize,
        cursor_col: usize,
        cursor_byte_in_line: usize,
        selection: Option<(usize, usize)>,
        selected_chars: usize,
        is_crlf: bool,
        encoding_label: &str,
        bracket_bytes: Option<(usize, usize)>,
        extra_cursors: &[(usize, usize, Option<(usize, usize)>)],
        bookmarks: &std::collections::BTreeSet<usize>,
        find_highlights: &[(usize, usize)],
        // ed-17b2c: split view. Each pane's gutter + text are drawn inside
        // its own rect (clipped), 1px divider bars sit on the child
        // boundaries; the active pane comes from the live Buffer state,
        // the others from their PaneView. None = single pane (unchanged).
        split: Option<&SplitDraw>,
        scroll_y: &mut f32,
        scroll_x: &mut f32,
        ensure_cursor_visible: bool,
        open_menu: Option<usize>,
        collapsed_menu_open: bool,
        hover_top_menu: Option<usize>,
        hover_dropdown: Option<usize>,
        plugins_submenu_open: bool,
        hover_submenu: Option<usize>,
        standalone_plugins: &[(String, String)],
        modal: Option<&ModalDialog>,
        palette: Option<&CommandPalette>,
        search_bar: Option<&SearchBar>,
        // ed-19b: autocomplete popup anchored at the caret (None = closed).
        completion: Option<&CompletionPopup>,
        pending_chord: Option<&str>,
        available_update: Option<&str>,
        pnt_notice: Option<&str>,
        context_menu: Option<&SidebarContextMenu>,
        tab_fm: Option<&TabFloatingMenu>,
        hover_tab_fm: Option<usize>,
        editor_fm: Option<&EditorFloatingMenu>,
        hover_editor_fm: Option<usize>,
        tui: &PopupTui,
        active_terminal: Option<&TerminalSession>,
        // term-02b2: split-pane terminal tabs — every pane's session with its
        // `(x, y, w, h)` cell rect inside the tab's grid (empty = the normal
        // single-session paint of `active_terminal`).
        term_panes: &[(&TerminalSession, u32, u32, u32, u32)],
        ime_preedit: &str,
        screenshot_out: Option<&Path>,
        cfg: &PyroConfig,
    ) {
        let s = self.scale_factor;
        let logical_w = self.width as f32 / s;
        let tbar_top = tab_bar_top(cfg.show_menu_bar);
        let ed_top = editor_top(cfg.show_menu_bar);
        let sb_w = if cfg.show_sidebar { SIDEBAR_WIDTH } else { 0.0 };
        let sb_top = if cfg.show_menu_bar { MENU_BAR_HEIGHT } else { 0.0 };
        let mut rects = Vec::new();

        // 1. Menu bar background (only when expanded)
        if cfg.show_menu_bar {
            rects.push(Rect {
                x: 0.0,
                y: 0.0,
                w: logical_w,
                h: MENU_BAR_HEIGHT,
                color: [0.006, 0.007, 0.009, 1.0],
            });
            for (idx, m) in TOP_MENUS.iter().enumerate() {
                if open_menu == Some(idx) || hover_top_menu == Some(idx) {
                    rects.push(Rect {
                        x: m.x,
                        y: 2.0,
                        w: m.w,
                        h: MENU_BAR_HEIGHT - 4.0,
                        color: [0.030, 0.035, 0.045, 1.0],
                    });
                }
            }
        }

        // 2. Tab bar background (starts to the right of sidebar)
        rects.push(Rect {
            x: sb_w,
            y: tbar_top,
            w: (logical_w - sb_w).max(0.0),
            h: TAB_BAR_HEIGHT,
            color: [0.008, 0.009, 0.011, 1.0],
        });

        // Collapsed menu button at top-left of tab bar
        if !cfg.show_menu_bar {
            let btn_col = if collapsed_menu_open {
                [0.05, 0.14, 0.28, 1.0]
            } else {
                [0.018, 0.022, 0.028, 1.0]
            };
            rects.push(Rect {
                x: sb_w + COLLAPSED_BTN_X,
                y: 4.0,
                w: COLLAPSED_BTN_W,
                h: TAB_BAR_HEIGHT - 8.0,
                color: btn_col,
            });
        }

        while self.tab_buffers.len() < tabs.len() {
            let mut buf = TextBuffer::new(&mut self.font_system, Metrics::new(14.0, 20.0));
            buf.set_size(&mut self.font_system, Some(150.0), Some(28.0));
            self.tab_buffers.push(buf);
        }
        self.cached_tab_titles.resize(tabs.len(), String::new());

        let tab_w = 148.0_f32;
        let mut tab_positions = Vec::with_capacity(tabs.len());
        let mut tx = sb_w + tab_start_x(cfg.show_menu_bar);
        for (idx, (title, active, preview)) in tabs.iter().enumerate() {
            let display_title: std::borrow::Cow<'_, str> = if *preview {
                std::borrow::Cow::Owned(format!("~ {title}"))
            } else {
                std::borrow::Cow::Borrowed(title.as_str())
            };
            if self.cached_tab_titles[idx] != display_title.as_ref() {
                let buf = &mut self.tab_buffers[idx];
                buf.set_text(
                    &mut self.font_system,
                    display_title.as_ref(),
                    Attrs::new().family(Family::Name("Fira Code")),
                    Shaping::Advanced,
                );
                buf.shape_until_scroll(&mut self.font_system, false);
                self.cached_tab_titles[idx] = display_title.into_owned();
            }

            if *active {
                rects.push(Rect {
                    x: tx,
                    y: tbar_top + 4.0,
                    w: tab_w,
                    h: 32.0,
                    color: self.ui_theme.tab_active_bg,
                });
                rects.push(Rect {
                    x: tx,
                    y: tbar_top + 4.0,
                    w: tab_w,
                    h: 2.0,
                    color: if *preview { [0.45, 0.72, 0.95, 1.0] } else { self.ui_theme.accent },
                });
            } else {
                rects.push(Rect {
                    x: tx,
                    y: tbar_top + 6.0,
                    w: tab_w,
                    h: 28.0,
                    color: self.ui_theme.tab_inactive_bg,
                });
            }
            tab_positions.push(tx);
            tx += tab_w + 4.0;
        }

        let local_editor_left = editor_left_offset(cfg.show_line_numbers, line_count);
        let editor_left = sb_w + local_editor_left;
        let editor_top_val = ed_top;
        let line_height = cfg.line_height;
        let logical_h = self.height as f32 / s;
        let content_bottom = (logical_h - STATUS_BAR_HEIGHT).max(ed_top + line_height);

        // ed-17b2c: per-pane geometry. Container = whole editor area (gutter
        // included, scrollbar excluded); the active pane's rect replaces the
        // full-width values below. Unsplit values are bit-identical to before.
        let tab_bottom = tbar_top + TAB_BAR_HEIGHT;
        let split_plans: Vec<editor::split::PanePlan> = match split {
            Some(sd) => {
                let (cw, ch) = split_container_px(logical_w, content_bottom, tab_bottom, sb_w);
                editor::split::plan_panes(&sd.layout, cw, ch, local_editor_left, 8.0, 1)
            }
            None => Vec::new(),
        };
        let active_plan = split_plans.iter().find(|p| p.active).copied();
        let (editor_left, editor_top_val, ed_bottom, ed_right, ed_gutter_x, clip_top_y) = match active_plan {
            Some(pl) => {
                let px0 = sb_w + pl.clip.0 as f32;
                let py0 = tab_bottom + pl.clip.1 as f32;
                (
                    px0 + local_editor_left,
                    py0 + 8.0,
                    py0 + pl.clip.3 as f32,
                    px0 + pl.clip.2 as f32,
                    px0,
                    py0,
                )
            }
            None => (editor_left, editor_top_val, content_bottom, logical_w - SCROLLBAR_W, sb_w, tab_bottom),
        };
        let editor_w = match (active_plan, self.split_wrap_w) {
            (Some(_), Some(w)) => w,
            _ => (logical_w - editor_left - SCROLLBAR_W - 12.0).max(100.0),
        };
        let cache_key = self.compute_cache_key(buf_id, edit_version, preedit_hash, file_path, line_count, cfg);
        let editor_family = resolve_font_family(&cfg.font_family);
        let editor_reshaped = active_terminal.is_none() && cache_key != self.editor_cache_key;
        if editor_reshaped {
            self.editor_cache_key = cache_key;
            let wrap_w = if cfg.word_wrap { Some(editor_w) } else { None };
            self.editor_buffer.set_size(&mut self.font_system, wrap_w, None);

            let default_attrs = Attrs::new().family(editor_family);
            let hl_spans = self.syntax_engine.highlight(body_text, file_path, &mut self.highlight_cache);
            let shaping = editor_shaping();
            if hl_spans.is_empty() {
                self.editor_buffer.set_text(
                    &mut self.font_system,
                    body_text,
                    default_attrs,
                    shaping,
                );
            } else {
                let rich: Vec<(&str, Attrs)> = hl_spans
                    .into_iter()
                    .map(|(slice, col)| (slice, default_attrs.color(col)))
                    .collect();
                // Shaping::Advanced here: Basic glyph offsets are word-relative
                // in cosmic-text 0.12.1 and break caret geometry (see
                // editor_shaping). Plain branch above uses the same dispatch.
                self.editor_buffer.set_rich_text(
                    &mut self.font_system,
                    rich,
                    default_attrs,
                    shaping,
                );
            }
            self.editor_buffer
                .shape_until_scroll(&mut self.font_system, false);

            self.cached_visual_runs = self.collect_visual_runs(line_count, ends_with_newline, line_height);
            let (l_starts, l_indents) =
                compute_line_starts_and_indents(body_text, line_count, cfg.tab_size);
            self.cached_line_starts = l_starts;
            self.cached_line_indents = l_indents;
            let mut ch = line_height;
            let mut max_w = 0.0_f32;
            for r in &self.cached_visual_runs {
                ch = ch.max(r.line_top + r.line_height);
                if let Some(&(_, _, gx, gw)) = r.glyphs.last() {
                    max_w = max_w.max(gx + gw);
                }
            }
            self.cached_content_h = ch;
            self.cached_max_line_w = max_w;
        }

        if cfg.show_sidebar {
            rects.push(Rect {
                x: 0.0,
                y: sb_top,
                w: SIDEBAR_WIDTH,
                h: (content_bottom - sb_top).max(0.0),
                color: [0.009, 0.011, 0.014, 1.0],
            });
            if let Some(sel_idx) = selected_sidebar_idx {
                if sel_idx < sidebar_items.len() {
                    let item_y = sb_top + 8.0 + (sel_idx as f32 * SIDEBAR_ROW_H) - sidebar_scroll_y;
                    if item_y + SIDEBAR_ROW_H > sb_top && item_y < content_bottom {
                        let clipped_y = item_y.max(sb_top);
                        let clipped_h = (item_y + SIDEBAR_ROW_H - clipped_y).min(content_bottom - clipped_y).max(0.0);
                        rects.push(Rect {
                            x: 2.0,
                            y: clipped_y,
                            w: SIDEBAR_WIDTH - 5.0,
                            h: clipped_h,
                            color: [0.045, 0.12, 0.24, 1.0],
                        });
                    }
                }
            }
            rects.push(Rect {
                x: SIDEBAR_WIDTH - 1.0,
                y: sb_top,
                w: 1.0,
                h: (content_bottom - sb_top).max(0.0),
                color: [0.035, 0.042, 0.055, 1.0],
            });
            let sb_h = (logical_h - sb_top - 8.0).max(100.0);
            let sb_key = {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                sidebar_items.len().hash(&mut h);
                for item in sidebar_items {
                    item.name.hash(&mut h);
                    item.depth.hash(&mut h);
                    item.is_dir.hash(&mut h);
                    item.expanded.hash(&mut h);
                }
                (h.finish(), (sb_h * 10.0) as u32)
            };
            if self.cached_sidebar_key != sb_key {
                self.cached_sidebar_key = sb_key;
                let mut sb_text = String::new();
                for (i, item) in sidebar_items.iter().enumerate() {
                    if i > 0 {
                        sb_text.push('\n');
                    }
                    let indent = "  ".repeat(item.depth);
                    let prefix = if item.is_dir {
                        if item.expanded { "\u{25BE} " } else { "\u{25B8} " }
                    } else {
                        "  "
                    };
                    sb_text.push_str(&format!("{indent}{prefix}{}", item.name));
                }
                self.sidebar_buffer.set_size(
                    &mut self.font_system,
                    Some(SIDEBAR_WIDTH - 16.0),
                    Some(sb_h),
                );
                self.sidebar_buffer.set_text(
                    &mut self.font_system,
                    &sb_text,
                    Attrs::new().family(Family::Name("Fira Code")),
                    Shaping::Advanced,
                );
                self.sidebar_buffer.shape_until_scroll(&mut self.font_system, false);
            }
        }

        if cfg.show_line_numbers {
            let gutter_w = local_editor_left - 12.0;
            rects.push(Rect {
                x: ed_gutter_x,
                y: clip_top_y,
                w: gutter_w,
                h: (ed_bottom - clip_top_y).max(0.0),
                color: [0.011, 0.013, 0.016, 1.0],
            });
            rects.push(Rect {
                x: ed_gutter_x + gutter_w,
                y: clip_top_y,
                w: 1.0,
                h: (ed_bottom - clip_top_y).max(0.0),
                color: [0.035, 0.042, 0.055, 1.0],
            });
            if editor_reshaped {
                let digits = line_count.to_string().len().max(2);
                let mut gutter_text = String::new();
                let mut prev_line: Option<usize> = None;
                let mut visual_idx = 0_usize;
                for run in self.editor_buffer.layout_runs() {
                    if visual_idx > 0 {
                        gutter_text.push('\n');
                    }
                    if prev_line != Some(run.line_i) {
                        let ln = run.line_i + 1;
                        gutter_text.push_str(&format!("{ln:>digits$}"));
                        prev_line = Some(run.line_i);
                    }
                    visual_idx += 1;
                }
                if visual_idx == 0 {
                    gutter_text.push_str(&format!("{:>digits$}", 1));
                }
                self.gutter_buffer.set_size(
                    &mut self.font_system,
                    Some(gutter_w),
                    None,
                );
                self.gutter_buffer.set_text(
                    &mut self.font_system,
                    &gutter_text,
                    Attrs::new().family(editor_family),
                    Shaping::Basic,
                );
                self.gutter_buffer.shape_until_scroll(&mut self.font_system, false);
            }
        }
        let viewport_h = (ed_bottom - editor_top_val - 8.0).max(line_height);
        let content_h = self.cached_content_h.max(line_height);
        let mut cursor_local_y: Option<(f32, f32)> = None;
        let mut cursor_local_x: Option<f32> = None;
        let start_run_idx = self.cached_visual_runs.partition_point(|r| r.line_i < cursor_line);
        for run in &self.cached_visual_runs[start_run_idx..] {
            if run.line_i > cursor_line {
                break;
            }
            if cursor_local_y.is_none() || cursor_byte_in_line >= run.start {
                cursor_local_y = Some((run.line_top, run.line_height));
                let mut cx = 0.0_f32;
                for &(gs, _, gx, gw) in &run.glyphs {
                    if cursor_byte_in_line <= gs {
                        cx = gx;
                        break;
                    }
                    cx = gx + gw;
                }
                cursor_local_x = Some(cx);
            }
        }
        let max_scroll = (content_h - viewport_h + line_height).max(0.0);
        self.last_content_h = content_h;
        self.last_viewport_h = viewport_h;
        if ensure_cursor_visible {
            if let Some((cy, ch)) = cursor_local_y {
                if cy < *scroll_y {
                    *scroll_y = cy;
                } else if cy + ch > *scroll_y + viewport_h {
                    *scroll_y = cy + ch - viewport_h;
                }
            }
        }
        *scroll_y = scroll_y.clamp(0.0, max_scroll);
        let cur_scroll_y = *scroll_y;

        if cfg.word_wrap {
            *scroll_x = 0.0;
        } else {
            let max_scroll_x = (self.cached_max_line_w - editor_w + 24.0).max(0.0);
            if ensure_cursor_visible {
                if let Some(cx) = cursor_local_x {
                    if cx < *scroll_x {
                        *scroll_x = (cx - 16.0).max(0.0);
                    } else if cx + 12.0 > *scroll_x + editor_w {
                        *scroll_x = cx + 12.0 - editor_w;
                    }
                }
            }
            *scroll_x = scroll_x.clamp(0.0, max_scroll_x);
        }
        let cur_scroll_x = *scroll_x;
        let editor_draw_x = editor_left - cur_scroll_x;
        let editor_clip_left = (editor_left - 4.0).max(ed_gutter_x);
        let editor_clip_right = ed_right.max(editor_clip_left);

        let mut cursor_rect: Option<Rect> = None;
        // ed-17b2c: text of the other split panes, drawn in the frame pass.
        let mut pane_text_draws: Vec<PaneTextDraw> = Vec::new();

        if active_terminal.is_none() {
        // ed-17b1/c: split dividers on the child boundaries (container-relative
        // bars) + every OTHER pane's gutter, selection, dim caret and text.
        if let Some(sd) = split {
            let (cw, ch) = split_container_px(logical_w, content_bottom, tab_bottom, sb_w);
            for (dx, dy, dw_px, dh_px) in sd.layout.dividers(cw, ch, 1) {
                rects.push(Rect {
                    x: sb_w + dx as f32,
                    y: tab_bottom + dy as f32,
                    w: dw_px as f32,
                    h: dh_px as f32,
                    color: self.ui_theme.modal_border,
                });
            }
            for pl in split_plans.iter().filter(|p| !p.active) {
                let Some(st) = sd.panes.iter().find(|st| st.pane == pl.pane) else {
                    continue;
                };
                let px0 = sb_w + pl.clip.0 as f32;
                let py0 = tab_bottom + pl.clip.1 as f32;
                let (pw, ph) = (pl.clip.2 as f32, pl.clip.3 as f32);
                let pane_left = px0 + local_editor_left;
                let pane_top = py0 + 8.0;
                let pane_view_h = (py0 + ph - pane_top - 8.0).max(line_height);
                let pane_view_w = (pw - local_editor_left - 12.0).max(100.0);
                let (sy, sx) = editor::split::clamp_pane_scroll(
                    st.scroll_y,
                    st.scroll_x,
                    content_h,
                    self.cached_max_line_w,
                    pane_view_h,
                    pane_view_w,
                    line_height,
                    cfg.word_wrap,
                );
                if cfg.show_line_numbers {
                    let gw = local_editor_left - 12.0;
                    rects.push(Rect { x: px0, y: py0, w: gw, h: ph, color: [0.011, 0.013, 0.016, 1.0] });
                    rects.push(Rect { x: px0 + gw, y: py0, w: 1.0, h: ph, color: [0.035, 0.042, 0.055, 1.0] });
                }
                let geom = PaneGeom {
                    left: pane_left,
                    top: pane_top,
                    clip_l: (pane_left - 4.0).max(px0),
                    clip_r: px0 + pw,
                    clip_t: py0,
                    clip_b: py0 + ph,
                    scroll_x: sx,
                    scroll_y: sy,
                };
                rects.extend(pane_overlay_rects(
                    &self.cached_visual_runs,
                    &self.cached_line_starts,
                    st,
                    &geom,
                    body_is_empty,
                    [cfg.cursor_color[0], cfg.cursor_color[1], cfg.cursor_color[2]],
                ));
                pane_text_draws.push(PaneTextDraw {
                    gutter: if cfg.show_line_numbers {
                        Some((px0 + 10.0, pane_top - sy, px0, py0, pane_left - 12.0, py0 + ph))
                    } else {
                        None
                    },
                    text: (pane_left - sx, pane_top - sy, geom.clip_l, py0, geom.clip_r, py0 + ph),
                });
            }
        }
        // Subtle current-line highlight (when no multi-char selection is active)
        if selection.is_none() {
            if let Some((cy, ch)) = cursor_local_y {
                let hl_y = editor_top_val + cy - cur_scroll_y;
                if hl_y + ch > clip_top_y && hl_y < ed_bottom {
                    let clipped_y = hl_y.max(clip_top_y);
                    let clipped_h = ((hl_y + ch).min(ed_bottom) - clipped_y).max(0.0);
                    let hl_x = (editor_left - 4.0).max(ed_gutter_x);
                    let hl_w = (ed_right - hl_x).max(0.0);
                    if hl_w > 0.0 && clipped_h > 0.0 {
                        rects.push(Rect {
                            x: hl_x,
                            y: clipped_y,
                            w: hl_w,
                            h: clipped_h,
                            color: self.ui_theme.current_line_bg,
                        });
                    }
                }
            }
        }

        let first_vis_run = self.cached_visual_runs.partition_point(|r| {
            editor_top_val + r.line_top - cur_scroll_y + r.line_height <= clip_top_y
        });
        for run in &self.cached_visual_runs[first_vis_run..] {
            let line_y = editor_top_val + run.line_top - cur_scroll_y;
            let line_h = run.line_height;
            if line_y >= ed_bottom {
                break;
            }
            if line_y + line_h <= clip_top_y {
                continue;
            }
            if cfg.show_line_numbers && run.start == 0 && bookmarks.contains(&run.line_i) {
                let bm_y = line_y + (line_h - 8.0) * 0.5;
                if bm_y + 8.0 > clip_top_y && bm_y < ed_bottom {
                    rects.push(Rect {
                        x: ed_gutter_x + 4.0,
                        y: bm_y.max(clip_top_y),
                        w: 5.0,
                        h: 8.0_f32.min(ed_bottom - bm_y.max(clip_top_y)),
                        color: [0.25, 0.72, 0.98, 0.90],
                    });
                }
            }
            let line_base = self.cached_line_starts.get(run.line_i).copied().unwrap_or(0);
            if run.start == 0 && cfg.tab_size > 0 {
                let indent_cols = self.cached_line_indents.get(run.line_i).copied().unwrap_or(0);
                if indent_cols > cfg.tab_size {
                    let space_w = run.glyphs.first().map(|g| g.3).filter(|&w| w > 1.0).unwrap_or(cfg.font_size * 0.6);
                    let mut level = cfg.tab_size;
                    while level < indent_cols {
                        let gx = editor_draw_x + (level as f32 * space_w);
                        if gx >= editor_clip_left && gx < editor_clip_right {
                            let clipped_y = line_y.max(clip_top_y);
                            let clipped_h = ((line_y + line_h).min(ed_bottom) - clipped_y).max(0.0);
                            if clipped_h > 0.0 {
                                rects.push(Rect {
                                    x: gx,
                                    y: clipped_y,
                                    w: 1.0,
                                    h: clipped_h,
                                    color: [0.045, 0.055, 0.075, 0.85],
                                });
                            }
                        }
                        level += cfg.tab_size;
                    }
                }
            }

            if let Some((b1, b2)) = bracket_bytes {
                for &(gs, _, gx, gw) in &run.glyphs {
                    let g_start = line_base + gs;
                    if g_start == b1 || g_start == b2 {
                        let clipped_y = line_y.max(clip_top_y);
                        let clipped_h = ((line_y + line_h).min(ed_bottom) - clipped_y).max(0.0);
                        let raw_x = editor_draw_x + gx;
                        let cl = raw_x.max(editor_clip_left);
                        let cr = (raw_x + gw.max(6.0)).min(editor_clip_right);
                        if clipped_h > 0.0 && cr > cl {
                            rects.push(Rect {
                                x: cl,
                                y: clipped_y,
                                w: cr - cl,
                                h: clipped_h,
                                color: [0.16, 0.28, 0.42, 0.45],
                            });
                        }
                    }
                }
            }
            for &(fh_start, fh_end) in find_highlights {
                let mut x_start: Option<f32> = None;
                let mut x_end: Option<f32> = None;
                for &(gs, ge, gx, gw) in &run.glyphs {
                    let g_start = line_base + gs;
                    let g_end = line_base + ge;
                    if g_end > fh_start && g_start < fh_end {
                        let gx = editor_draw_x + gx;
                        let gx2 = gx + gw;
                        x_start = Some(x_start.map_or(gx, |v| v.min(gx)));
                        x_end = Some(x_end.map_or(gx2, |v| v.max(gx2)));
                    }
                }
                if let (Some(xs), Some(xe)) = (x_start, x_end) {
                    let clipped_y = line_y.max(clip_top_y);
                    let clipped_h = ((line_y + line_h).min(ed_bottom) - clipped_y).max(0.0);
                    let cl = xs.max(editor_clip_left);
                    let cr = (xs + (xe - xs).max(4.0)).min(editor_clip_right);
                    if cr > cl && clipped_h > 0.0 {
                        rects.push(Rect {
                            x: cl,
                            y: clipped_y,
                            w: cr - cl,
                            h: clipped_h,
                            color: [0.42, 0.32, 0.10, 0.45],
                        });
                    }
                }
            }
            if let Some((sel_start, sel_end)) = selection {
                let mut x_start: Option<f32> = None;
                let mut x_end: Option<f32> = None;
                for &(gs, ge, gx, gw) in &run.glyphs {
                    let g_start = line_base + gs;
                    let g_end = line_base + ge;
                    if g_end > sel_start && g_start < sel_end {
                        let gx = editor_draw_x + gx;
                        let gx2 = gx + gw;
                        x_start = Some(x_start.map_or(gx, |v| v.min(gx)));
                        x_end = Some(x_end.map_or(gx2, |v| v.max(gx2)));
                    }
                }
                if let (Some(xs), Some(xe)) = (x_start, x_end) {
                    let clipped_y = line_y.max(clip_top_y);
                    let clipped_h = ((line_y + line_h).min(ed_bottom) - clipped_y).max(0.0);
                    let cl = xs.max(editor_clip_left);
                    let cr = (xs + (xe - xs).max(4.0)).min(editor_clip_right);
                    if cr > cl && clipped_h > 0.0 {
                        rects.push(Rect {
                            x: cl,
                            y: clipped_y,
                            w: cr - cl,
                            h: clipped_h,
                            color: [0.22, 0.38, 0.62, 0.75],
                        });
                    }
                }
            }

            if run.line_i == cursor_line {
                if cursor_rect.is_none() || cursor_byte_in_line >= run.start {
                    let mut cx = editor_draw_x;
                    for &(gs, _, gx, gw) in &run.glyphs {
                        if cursor_byte_in_line <= gs {
                            cx = editor_draw_x + gx;
                            break;
                        }
                        cx = editor_draw_x + gx + gw;
                    }
                    let clipped_y = line_y.max(clip_top_y);
                    let clipped_h = ((line_y + line_h).min(ed_bottom) - clipped_y).max(0.0);
                    if cx >= editor_clip_left && cx < editor_clip_right {
                        cursor_rect = Some(Rect {
                            x: cx,
                            y: clipped_y,
                            w: 2.0,
                            h: clipped_h,
                            color: [cfg.cursor_color[0], cfg.cursor_color[1], cfg.cursor_color[2], 1.0],
                        });
                    }
                }
            }

            for &(ex_line, ex_cbyte_in_line, ex_sel) in extra_cursors {
                if let Some((sel_start, sel_end)) = ex_sel {
                    let mut x_start: Option<f32> = None;
                    let mut x_end: Option<f32> = None;
                    for &(gs, ge, gx, gw) in &run.glyphs {
                        let g_start = line_base + gs;
                        let g_end = line_base + ge;
                        if g_end > sel_start && g_start < sel_end {
                            let gx = editor_draw_x + gx;
                            let gx2 = gx + gw;
                            x_start = Some(x_start.map_or(gx, |v| v.min(gx)));
                            x_end = Some(x_end.map_or(gx2, |v| v.max(gx2)));
                        }
                    }
                    if let (Some(xs), Some(xe)) = (x_start, x_end) {
                        let clipped_y = line_y.max(clip_top_y);
                        let clipped_h = ((line_y + line_h).min(ed_bottom) - clipped_y).max(0.0);
                        let cl = xs.max(editor_clip_left);
                        let cr = (xs + (xe - xs).max(4.0)).min(editor_clip_right);
                        if cr > cl && clipped_h > 0.0 {
                            rects.push(Rect {
                                x: cl,
                                y: clipped_y,
                                w: cr - cl,
                                h: clipped_h,
                                color: [0.22, 0.38, 0.62, 0.75],
                            });
                        }
                    }
                }
                if run.line_i == ex_line && ex_cbyte_in_line >= run.start {
                    let mut cx = editor_draw_x;
                    for &(gs, _, gx, gw) in &run.glyphs {
                        if ex_cbyte_in_line <= gs {
                            cx = editor_draw_x + gx;
                            break;
                        }
                        cx = editor_draw_x + gx + gw;
                    }
                    let clipped_y = line_y.max(clip_top_y);
                    let clipped_h = ((line_y + line_h).min(ed_bottom) - clipped_y).max(0.0);
                    if cx >= editor_clip_left && cx < editor_clip_right {
                        rects.push(Rect {
                            x: cx,
                            y: clipped_y,
                            w: 2.0,
                            h: clipped_h,
                            color: [cfg.cursor_color[0], cfg.cursor_color[1], cfg.cursor_color[2], 1.0],
                        });
                    }
                }
            }
        }

        if let Some(cr) = cursor_rect {
            rects.push(cr);
        } else if cursor_local_y.is_some() || body_is_empty {
            let y = if body_is_empty {
                editor_top_val - cur_scroll_y
            } else {
                editor_top_val + cursor_local_y.map_or(0.0, |(cy, _)| cy) - cur_scroll_y
            };
            if y + line_height > clip_top_y && y < ed_bottom {
                let clipped_y = y.max(clip_top_y);
                let clipped_h = ((y + line_height).min(ed_bottom) - clipped_y).max(0.0);
                rects.push(Rect {
                    x: editor_left,
                    y: clipped_y,
                    w: 2.0,
                    h: clipped_h,
                    color: [cfg.cursor_color[0], cfg.cursor_color[1], cfg.cursor_color[2], 1.0],
                });
            }
        }

        // Right-side vertical scrollbar track & thumb
        let sb_track_x = (logical_w - SCROLLBAR_W).max(0.0);
        let sb_track_y = tab_bottom;
        let sb_track_h = (content_bottom - sb_track_y).max(1.0);
        rects.push(Rect {
            x: sb_track_x,
            y: sb_track_y,
            w: SCROLLBAR_W,
            h: sb_track_h,
            color: [0.009, 0.011, 0.014, 1.0],
        });
        let total_h = content_h.max(viewport_h);
        let thumb_h = ((viewport_h / total_h) * sb_track_h).clamp(24.0_f32.min(sb_track_h), sb_track_h);
        let thumb_y = if max_scroll > 0.0 {
            sb_track_y + (cur_scroll_y / max_scroll) * (sb_track_h - thumb_h)
        } else {
            sb_track_y
        };
        rects.push(Rect {
            x: sb_track_x + 2.0,
            y: thumb_y + 1.0,
            w: SCROLLBAR_W - 4.0,
            h: (thumb_h - 2.0).max(8.0),
            color: if max_scroll > 0.0 {
                [0.10, 0.14, 0.20, 1.0]
            } else {
                [0.03, 0.04, 0.05, 1.0]
            },
        });

        // Bottom horizontal scrollbar thumb (when word_wrap is off and content overflows)
        if !cfg.word_wrap && self.cached_max_line_w > editor_w {
            let max_scroll_x = (self.cached_max_line_w - editor_w + 24.0).max(1.0);
            let h_track_x = editor_clip_left;
            let h_track_w = (editor_clip_right - h_track_x).max(20.0);
            let h_total_w = (self.cached_max_line_w + 24.0).max(editor_w);
            let h_thumb_w = ((editor_w / h_total_w) * h_track_w).clamp(24.0_f32.min(h_track_w), h_track_w);
            let h_thumb_x = h_track_x + (cur_scroll_x / max_scroll_x) * (h_track_w - h_thumb_w);
            rects.push(Rect {
                x: h_thumb_x + 1.0,
                y: ed_bottom - 6.0,
                w: (h_thumb_w - 2.0).max(12.0),
                h: 4.0,
                color: [0.12, 0.17, 0.24, 0.85],
            });
        }
        }

        // Bottom Status Bar
        let status_y = content_bottom;
        rects.push(Rect {
            x: 0.0,
            y: status_y,
            w: logical_w,
            h: STATUS_BAR_HEIGHT,
            color: [0.007, 0.009, 0.012, 1.0],
        });
        rects.push(Rect {
            x: 0.0,
            y: status_y,
            w: logical_w,
            h: 1.0,
            color: [0.035, 0.042, 0.055, 1.0],
        });
        let syntax_label = self.syntax_engine.syntax_name(file_path);
        let sel_info = if !extra_cursors.is_empty() {
            format!(" ({} cursors)", 1 + extra_cursors.len())
        } else if selected_chars > 0 {
            format!(" ({selected_chars} selected)")
        } else {
            String::new()
        };
        let eol_label = if is_crlf { "CRLF" } else { "LF" };
        let enc_label = encoding_label;
        let wrap_label = if cfg.word_wrap { "Wrap" } else { "NoWrap" };
        let update_suffix = available_update
            .map(|tag| format!("   |   Update: {tag}"))
            .unwrap_or_default();
        let pnt_suffix = pnt_notice
            .map(|msg| format!("   |   [!] {msg}"))
            .unwrap_or_default();
        let status_text = if let Some(chord_prefix) = pending_chord {
            format!("({chord_prefix}) waiting for second key...  [Esc to cancel]")
        } else if let Some(term) = active_terminal {
            let sb_info = if term.scroll_offset > 0 {
                format!("   |   Scroll: -{}", term.scroll_offset)
            } else {
                String::new()
            };
            format!(
                "TERM   |   {}x{}   |   {}{}{}{}",
                term.cols, term.rows, term.title, sb_info, update_suffix, pnt_suffix
            )
        } else {
            format!(
                "Ln {}, Col {}{}   |   Lines: {}   |   Spaces: {}   |   {}   |   {}   |   {}   |   {}{}{}",
                cursor_line + 1,
                cursor_col + 1,
                sel_info,
                line_count,
                cfg.tab_size,
                eol_label,
                enc_label,
                wrap_label,
                syntax_label,
                update_suffix,
                pnt_suffix
            )
        };
        let status_w = (logical_w - 24.0).max(100.0);
        let status_key = (status_text, (status_w * 10.0) as u32);
        if self.cached_status_key != status_key {
            self.status_buffer.set_size(&mut self.font_system, Some(status_w), Some(STATUS_BAR_HEIGHT));
            let status_shaping = if status_key.0.is_ascii() { Shaping::Basic } else { Shaping::Advanced };
            self.status_buffer.set_text(
                &mut self.font_system,
                &status_key.0,
                Attrs::new().family(Family::Name("Fira Code")),
                status_shaping,
            );
            self.status_buffer.shape_until_scroll(&mut self.font_system, false);
            self.cached_status_key = status_key;
        }

        for r in &mut rects {
            r.x *= s;
            r.y *= s;
            r.w *= s;
            r.h *= s;
        }
        let scaled_rects = rects;

        let mut overlay_rects_scaled: Vec<Rect> = Vec::new();
        let mut overlay_draws: Vec<(usize, f32, f32, TextColor, ClipBounds)> = Vec::new();

        // Single source of truth for overlay paint order == mouse Z-order.
        // PopupTui is rendered after `overlay_draws` below (top-most layer).
        let overlay_layer = active_top_overlay(
            false,
            palette.is_some(),
            search_bar.is_some(),
            modal.is_some(),
            context_menu.is_some(),
            tab_fm.is_some(),
            editor_fm.is_some(),
            collapsed_menu_open,
            cfg.show_menu_bar,
            open_menu.is_some(),
            completion.is_some(),
        );
        match overlay_layer {
        Some(TopOverlay::PopupTui) | None => {}
        Some(TopOverlay::Palette) => {
            let pal = palette.unwrap();
            let visible_count = pal.filtered.len().min(10);
            let box_w = 560.0_f32.min(logical_w - 40.0);
            let row_h = 26.0_f32;
            let input_h = 34.0_f32;
            let box_h = input_h + (visible_count as f32 * row_h) + 8.0;
            let bx = ((logical_w - box_w) * 0.5).max(16.0);
            let by = 44.0_f32;

            let mut orects = vec![
                Rect { x: bx - 1.0, y: by - 1.0, w: box_w + 2.0, h: box_h + 2.0, color: [0.20, 0.55, 0.85, 0.9] },
                Rect { x: bx, y: by, w: box_w, h: box_h, color: [0.012, 0.014, 0.019, 0.98] },
                Rect { x: bx + 6.0, y: by + 5.0, w: box_w - 12.0, h: input_h - 8.0, color: [0.022, 0.026, 0.034, 1.0] },
            ];
            if visible_count > 0 && pal.selected < visible_count {
                orects.push(Rect {
                    x: bx + 4.0,
                    y: by + input_h + (pal.selected as f32 * row_h),
                    w: box_w - 8.0,
                    h: row_h - 2.0,
                    color: [0.05, 0.14, 0.28, 1.0],
                });
            }
            for r in orects {
                overlay_rects_scaled.push(Rect { x: r.x * s, y: r.y * s, w: r.w * s, h: r.h * s, color: r.color });
            }

            let needed = 1 + visible_count;
            while self.dropdown_buffers.len() < needed {
                let mut buf = TextBuffer::new(&mut self.font_system, Metrics::new(14.0, 20.0));
                buf.set_size(&mut self.font_system, Some(box_w - 24.0), Some(row_h));
                self.dropdown_buffers.push(buf);
            }
            let input_line = match pal.mode {
                PaletteMode::Files => format!("File: {}|", pal.query),
                PaletteMode::Symbols => format!("@ {}|", pal.query),
                PaletteMode::Commands => format!("> {}|", pal.query),
                PaletteMode::ColorSchemes => format!("Color Scheme: {}|", pal.query),
                PaletteMode::UiThemes => format!("UI Theme: {}|", pal.query),
                PaletteMode::RenameTab(_) => format!("Rename Tab: {}|", pal.query),
                PaletteMode::FindInFiles | PaletteMode::ReplaceInFiles => {
                    let prefix = if pal.mode == PaletteMode::FindInFiles {
                        "Find in Files"
                    } else {
                        "Replace in Files"
                    };
                    match &pal.header {
                        // ed-15b2: results header rides on the input line so
                        // the count is visible while every row still is.
                        Some(h) => format!("{prefix}: {}|   {h}", pal.query),
                        None => format!("{prefix}: {}|", pal.query),
                    }
                }
                PaletteMode::ReplaceWith => match &pal.header {
                    Some(h) => format!("{h}{}|", pal.query),
                    None => format!("Replace with: {}|", pal.query),
                },
                // ed-16b2: same header-as-prompt trick as ReplaceWith.
                PaletteMode::TreeName => match &pal.header {
                    Some(h) => format!("{h}{}|", pal.query),
                    None => format!("Name: {}|", pal.query),
                },
                PaletteMode::BusGrants => format!("Revoke Bus Grant: {}|", pal.query),
                PaletteMode::PackageInstall => format!("Install Plugin: {}|", pal.query),
                PaletteMode::PackageUpdate => format!("Update Plugin: {}|", pal.query),
                PaletteMode::PackageRemove => format!("Remove Plugin: {}|", pal.query),
                PaletteMode::PackageOpenPlugin => format!("Open Plugin: {}|", pal.query),
                PaletteMode::PackagePluginCommands => format!("Plugin Command: {}|", pal.query),
            };
            prepare_single_line_buffer(
                &mut self.dropdown_buffers[0],
                &mut self.font_system,
                box_w - 24.0,
                input_h,
                &input_line,
            );

            for i in 0..visible_count {
                let item = &pal.filtered[i];
                prepare_single_line_buffer(
                    &mut self.dropdown_buffers[i + 1],
                    &mut self.font_system,
                    box_w - 24.0,
                    row_h,
                    &item.label,
                );
            }

            overlay_draws.push((
                0,
                (bx + 12.0) * s,
                (by + 8.0) * s,
                TextColor::rgb(245, 248, 255),
                ClipBounds { left: (bx * s) as i32, top: (by * s) as i32, right: ((bx + box_w) * s) as i32, bottom: ((by + input_h) * s) as i32 },
            ));
            for i in 0..visible_count {
                let y_item = by + input_h + (i as f32 * row_h) + 3.0;
                overlay_draws.push((
                    i + 1,
                    (bx + 12.0) * s,
                    y_item * s,
                    if i == pal.selected { TextColor::rgb(255, 255, 255) } else { TextColor::rgb(195, 205, 218) },
                    ClipBounds { left: (bx * s) as i32, top: ((by + input_h) * s) as i32, right: ((bx + box_w) * s) as i32, bottom: ((by + box_h) * s) as i32 },
                ));
            }
        }
        Some(TopOverlay::SearchBar) => {
            let sbar = search_bar.unwrap();
            let is_replace = sbar.mode == SearchMode::Replace;
            let box_w = 360.0_f32.min((logical_w - sb_w - 24.0).max(180.0));
            let box_h = if is_replace { 64.0_f32 } else { 34.0_f32 };
            let bx = (logical_w - SCROLLBAR_W - box_w - 10.0).max(sb_w + 8.0);
            let by = ed_top + 4.0;
            let orects = vec![
                Rect { x: bx - 1.0, y: by - 1.0, w: box_w + 2.0, h: box_h + 2.0, color: [0.16, 0.45, 0.72, 0.95] },
                Rect { x: bx, y: by, w: box_w, h: box_h, color: [0.014, 0.018, 0.025, 0.98] },
            ];
            for r in orects {
                overlay_rects_scaled.push(Rect { x: r.x * s, y: r.y * s, w: r.w * s, h: r.h * s, color: r.color });
            }
            while self.dropdown_buffers.len() < 2 {
                let mut buf = TextBuffer::new(&mut self.font_system, Metrics::new(14.0, 20.0));
                buf.set_size(&mut self.font_system, Some(box_w - 16.0), Some(30.0));
                self.dropdown_buffers.push(buf);
            }
            let find_cursor = if !is_replace || !sbar.focus_replace { "|" } else { "" };
            let case_tag = if sbar.case_sensitive { "[Aa]" } else { "[aa]" };
            let opt_tags = format!(
                "{}{}",
                if sbar.whole_word { " [W]" } else { "" },
                if sbar.regex { " [*]" } else { "" }
            );
            let note = if sbar.status_note.is_empty() {
                String::new()
            } else {
                format!(" ({})", sbar.status_note)
            };
            let label = match sbar.mode {
                SearchMode::Find | SearchMode::Replace => {
                    if sbar.query.is_empty() {
                        format!("{case_tag}{opt_tags} Find: {find_cursor}  (Alt+C/W/R)")
                    } else if sbar.match_pos.1 == 0 {
                        format!("{case_tag}{opt_tags} Find: {}{}  (0/0){note}", sbar.query, find_cursor)
                    } else {
                        format!(
                            "{case_tag}{opt_tags} Find: {}{}  ({}/{}){note}",
                            sbar.query, find_cursor, sbar.match_pos.0, sbar.match_pos.1
                        )
                    }
                }
                SearchMode::GotoLine => format!("Go to Line: {}|", sbar.query),
            };
            prepare_single_line_buffer(
                &mut self.dropdown_buffers[0],
                &mut self.font_system,
                box_w - 16.0,
                30.0,
                &label,
            );
            overlay_draws.push((
                0,
                (bx + 10.0) * s,
                (by + 7.0) * s,
                TextColor::rgb(240, 245, 252),
                ClipBounds {
                    left: (bx * s) as i32,
                    top: (by * s) as i32,
                    right: ((bx + box_w) * s) as i32,
                    bottom: ((by + 32.0) * s) as i32,
                },
            ));
            if is_replace {
                let rep_cursor = if sbar.focus_replace { "|" } else { "" };
                let rep_label = format!("Replace: {}{}  [Enter:1 / Alt+Enter:All]", sbar.replace_query, rep_cursor);
                prepare_single_line_buffer(
                    &mut self.dropdown_buffers[1],
                    &mut self.font_system,
                    box_w - 16.0,
                    30.0,
                    &rep_label,
                );
                overlay_draws.push((
                    1,
                    (bx + 10.0) * s,
                    (by + 35.0) * s,
                    TextColor::rgb(220, 230, 242),
                    ClipBounds {
                        left: (bx * s) as i32,
                        top: ((by + 32.0) * s) as i32,
                        right: ((bx + box_w) * s) as i32,
                        bottom: ((by + box_h) * s) as i32,
                    },
                ));
            }
        }
        Some(TopOverlay::Modal) => {
            let m_dlg = modal.unwrap();
            let (box_w, box_h) = modal_box_dims(logical_w, logical_h);
            let bx = ((logical_w - box_w) * 0.5).max(16.0);
            let by = ((logical_h - box_h) * 0.5).max(40.0);

            let mut orects = vec![
                Rect { x: 0.0, y: 0.0, w: logical_w, h: logical_h, color: [0.0, 0.0, 0.0, 0.55] },
                Rect { x: bx - 1.0, y: by - 1.0, w: box_w + 2.0, h: box_h + 2.0, color: [0.20, 0.55, 0.85, 0.9] },
                Rect { x: bx, y: by, w: box_w, h: box_h, color: [0.014, 0.016, 0.022, 0.98] },
                Rect { x: bx, y: by, w: box_w, h: 34.0, color: [0.022, 0.028, 0.038, 1.0] },
            ];
            let is_close_confirm = m_dlg.close_action.is_some();
            let is_update_prompt = m_dlg.update_prompt_tag.is_some();
            let is_perm_prompt = m_dlg.permission_prompt.is_some();
            let is_reload_prompt = m_dlg.reload_prompt.is_some();
            let is_paste_prompt = m_dlg.paste_prompt.is_some();
            let is_replace_prompt = m_dlg.replace_prompt.is_some();
            // ed-16b2: sidebar Delete reuses the two-button [Delete][Cancel]
            // layout of the other destructive confirms.
            let is_tree_delete_prompt = m_dlg.tree_delete_prompt.is_some();
            let is_workarea_close_prompt = m_dlg.workarea_close_prompt.is_some();
            let update_progress = m_dlg.progress;
            if is_close_confirm {
                let btn_y = by + box_h - 40.0;
                orects.push(Rect { x: bx + box_w - 270.0, y: btn_y, w: 72.0, h: 28.0, color: [0.12, 0.35, 0.62, 1.0] });
                orects.push(Rect { x: bx + box_w - 190.0, y: btn_y, w: 96.0, h: 28.0, color: [0.42, 0.14, 0.16, 1.0] });
                orects.push(Rect { x: bx + box_w - 86.0, y: btn_y, w: 70.0, h: 28.0, color: [0.12, 0.15, 0.20, 1.0] });
            } else if is_update_prompt || is_perm_prompt || is_reload_prompt || is_paste_prompt || is_replace_prompt || is_tree_delete_prompt || is_workarea_close_prompt {
                let btn_y = by + box_h - 40.0;
                orects.push(Rect { x: bx + box_w - 202.0, y: btn_y, w: 106.0, h: 28.0, color: [0.12, 0.42, 0.72, 1.0] });
                orects.push(Rect { x: bx + box_w - 88.0, y: btn_y, w: 72.0, h: 28.0, color: [0.12, 0.15, 0.20, 1.0] });
            } else if let Some(pct) = update_progress {
                let bar_x = bx + 16.0;
                let bar_y = by + box_h - 54.0;
                let bar_w = (box_w - 32.0).max(40.0);
                let bar_h = 16.0;
                orects.push(Rect { x: bar_x - 1.0, y: bar_y - 1.0, w: bar_w + 2.0, h: bar_h + 2.0, color: [0.18, 0.36, 0.56, 1.0] });
                orects.push(Rect { x: bar_x, y: bar_y, w: bar_w, h: bar_h, color: [0.04, 0.06, 0.09, 1.0] });
                let fill_w = (bar_w * pct.clamp(0.0, 1.0)).max(2.0);
                orects.push(Rect { x: bar_x, y: bar_y, w: fill_w, h: bar_h, color: [0.22, 0.62, 0.96, 1.0] });
            } else {
                // Copy-to-clipboard icon button
                orects.push(Rect { x: bx + box_w - 132.0, y: by + box_h - 40.0, w: 32.0, h: 28.0, color: if m_dlg.copied_feedback { [0.08, 0.34, 0.20, 1.0] } else { [0.06, 0.14, 0.24, 1.0] } });
                // OK button
                orects.push(Rect { x: bx + box_w - 92.0, y: by + box_h - 40.0, w: 76.0, h: 28.0, color: [0.12, 0.35, 0.62, 1.0] });
            }
            for r in orects {
                overlay_rects_scaled.push(Rect { x: r.x * s, y: r.y * s, w: r.w * s, h: r.h * s, color: r.color });
            }
            if !is_close_confirm && !is_update_prompt && !is_perm_prompt && !is_reload_prompt && !is_paste_prompt && !is_replace_prompt && !is_tree_delete_prompt && !is_workarea_close_prompt && update_progress.is_none() {
                // Crisp pixel-art clipboard icon inside Copy button
                let cbx = bx + box_w - 132.0;
                let cby = by + box_h - 40.0;
                let icon_col = if m_dlg.copied_feedback { [0.45, 0.95, 0.62, 1.0] } else { [0.78, 0.88, 0.98, 1.0] };
                let icon_rects = [
                    // Back sheet
                    Rect { x: cbx + 9.0, y: cby + 6.0, w: 10.0, h: 1.0, color: icon_col },
                    Rect { x: cbx + 9.0, y: cby + 6.0, w: 1.0, h: 12.0, color: icon_col },
                    // Front sheet
                    Rect { x: cbx + 12.0, y: cby + 9.0, w: 11.0, h: 1.0, color: icon_col },
                    Rect { x: cbx + 12.0, y: cby + 21.0, w: 11.0, h: 1.0, color: icon_col },
                    Rect { x: cbx + 12.0, y: cby + 9.0, w: 1.0, h: 13.0, color: icon_col },
                    Rect { x: cbx + 22.0, y: cby + 9.0, w: 1.0, h: 13.0, color: icon_col },
                ];
                for r in icon_rects {
                    overlay_rects_scaled.push(Rect { x: r.x * s, y: r.y * s, w: r.w * s, h: r.h * s, color: r.color });
                }
            }

            while self.dropdown_buffers.len() < 5 {
                let mut buf = TextBuffer::new(&mut self.font_system, Metrics::new(14.0, 20.0));
                buf.set_size(&mut self.font_system, Some(box_w - 32.0), Some(box_h));
                self.dropdown_buffers.push(buf);
            }
            prepare_single_line_buffer(
                &mut self.dropdown_buffers[0],
                &mut self.font_system,
                box_w - 32.0,
                30.0,
                &m_dlg.title,
            );

            self.dropdown_buffers[1].set_wrap(&mut self.font_system, Wrap::Word);
            self.dropdown_buffers[1].set_size(&mut self.font_system, Some(box_w - 32.0), None);
            self.dropdown_buffers[1].set_text(&mut self.font_system, &m_dlg.body, Attrs::new().family(Family::Name("Fira Code")), Shaping::Advanced);
            self.dropdown_buffers[1].shape_until_scroll(&mut self.font_system, false);

            let mut modal_content_h = 0.0_f32;
            for run in self.dropdown_buffers[1].layout_runs() {
                modal_content_h = modal_content_h.max(run.line_top + run.line_height);
            }
            let body_vp_h = (box_h - 90.0).max(40.0);
            let max_modal_scroll = (modal_content_h - body_vp_h).max(0.0);
            let m_scroll = m_dlg.scroll_y.clamp(0.0, max_modal_scroll);
            if max_modal_scroll > 0.0 {
                let track_x = bx + box_w - 10.0;
                let track_y = by + 40.0;
                let track_h = (box_h - 86.0).max(20.0);
                let thumb_h = ((body_vp_h / modal_content_h) * track_h).clamp(20.0_f32.min(track_h), track_h);
                let thumb_y = track_y + (m_scroll / max_modal_scroll) * (track_h - thumb_h);
                overlay_rects_scaled.push(Rect {
                    x: track_x * s,
                    y: thumb_y * s,
                    w: 5.0 * s,
                    h: thumb_h * s,
                    color: [0.18, 0.30, 0.45, 0.90],
                });
            }

            // Selection highlight in modal body
            if let Some((sel_s, sel_e)) = m_dlg.selection_range() {
                let line_starts = line_byte_offsets(&m_dlg.body);
                let body_x = bx + 14.0;
                let body_y = by + 46.0 - m_scroll;
                let min_y = by + 34.0;
                let max_y = by + box_h - 44.0;
                for run in self.dropdown_buffers[1].layout_runs() {
                    let base = *line_starts.get(run.line_i).unwrap_or(&m_dlg.body.len());
                    let r_start = base + run.glyphs.first().map(|g| g.start).unwrap_or(0);
                    let r_end = base + run.glyphs.last().map(|g| g.end).unwrap_or(0);
                    if sel_e > r_start && sel_s < r_end {
                        let mut xs = body_x;
                        let mut xe = body_x;
                        let mut set_s = false;
                        for g in run.glyphs.iter() {
                            let gs = base + g.start;
                            let ge = base + g.end;
                            if ge > sel_s && gs < sel_e {
                                if !set_s {
                                    xs = body_x + g.x;
                                    set_s = true;
                                }
                                xe = body_x + g.x + g.w;
                            }
                        }
                        let ry = body_y + run.line_top;
                        if ry + run.line_height > min_y && ry < max_y && xe > xs {
                            let cy = ry.max(min_y);
                            let h = ((ry + run.line_height).min(max_y) - cy).max(1.0);
                            overlay_rects_scaled.push(Rect {
                                x: xs * s, y: cy * s, w: (xe - xs) * s, h: h * s,
                                color: [0.22, 0.44, 0.72, 0.85],
                            });
                        }
                    }
                }
            }

            overlay_draws.push((0, (bx + 14.0) * s, (by + 7.0) * s, TextColor::rgb(235, 242, 250), ClipBounds { left: (bx * s) as i32, top: (by * s) as i32, right: ((bx + box_w) * s) as i32, bottom: ((by + 34.0) * s) as i32 }));
            overlay_draws.push((1, (bx + 14.0) * s, (by + 46.0 - m_scroll) * s, TextColor::rgb(205, 214, 224), ClipBounds { left: (bx * s) as i32, top: ((by + 34.0) * s) as i32, right: ((bx + box_w - 14.0) * s) as i32, bottom: ((by + box_h - 44.0) * s) as i32 }));
            if is_close_confirm {
                prepare_single_line_buffer(&mut self.dropdown_buffers[2], &mut self.font_system, 72.0, 28.0, "Save");
                prepare_single_line_buffer(&mut self.dropdown_buffers[3], &mut self.font_system, 96.0, 28.0, "Don't Save");
                prepare_single_line_buffer(&mut self.dropdown_buffers[4], &mut self.font_system, 70.0, 28.0, "Cancel");

                let btn_y = by + box_h - 36.0;
                overlay_draws.push((2, (bx + box_w - 252.0) * s, btn_y * s, TextColor::rgb(245, 248, 255), ClipBounds { left: ((bx + box_w - 270.0) * s) as i32, top: ((by + box_h - 40.0) * s) as i32, right: ((bx + box_w - 198.0) * s) as i32, bottom: ((by + box_h - 12.0) * s) as i32 }));
                overlay_draws.push((3, (bx + box_w - 183.0) * s, btn_y * s, TextColor::rgb(248, 225, 225), ClipBounds { left: ((bx + box_w - 190.0) * s) as i32, top: ((by + box_h - 40.0) * s) as i32, right: ((bx + box_w - 94.0) * s) as i32, bottom: ((by + box_h - 12.0) * s) as i32 }));
                overlay_draws.push((4, (bx + box_w - 75.0) * s, btn_y * s, TextColor::rgb(225, 232, 242), ClipBounds { left: ((bx + box_w - 86.0) * s) as i32, top: ((by + box_h - 40.0) * s) as i32, right: ((bx + box_w - 16.0) * s) as i32, bottom: ((by + box_h - 12.0) * s) as i32 }));
            } else if is_update_prompt || is_perm_prompt || is_reload_prompt || is_paste_prompt || is_replace_prompt || is_tree_delete_prompt || is_workarea_close_prompt {
                let (lbl_ok, lbl_cancel) = if is_perm_prompt {
                    ("Allow", "Deny")
                } else if is_reload_prompt {
                    ("Reload", "Keep Mine")
                } else if is_paste_prompt {
                    ("Paste", "Cancel")
                } else if is_replace_prompt {
                    ("Replace", "Cancel")
                } else if is_tree_delete_prompt {
                    ("Delete", "Cancel")
                } else if is_workarea_close_prompt {
                    ("Close", "Cancel")
                } else {
                    ("Update Now", "Later")
                };
                prepare_single_line_buffer(&mut self.dropdown_buffers[2], &mut self.font_system, 106.0, 28.0, lbl_ok);
                prepare_single_line_buffer(&mut self.dropdown_buffers[3], &mut self.font_system, 72.0, 28.0, lbl_cancel);

                let btn_y = by + box_h - 36.0;
                overlay_draws.push((2, (bx + box_w - 190.0) * s, btn_y * s, TextColor::rgb(245, 248, 255), ClipBounds { left: ((bx + box_w - 202.0) * s) as i32, top: ((by + box_h - 40.0) * s) as i32, right: ((bx + box_w - 96.0) * s) as i32, bottom: ((by + box_h - 12.0) * s) as i32 }));
                overlay_draws.push((3, (bx + box_w - 72.0) * s, btn_y * s, TextColor::rgb(225, 232, 242), ClipBounds { left: ((bx + box_w - 88.0) * s) as i32, top: ((by + box_h - 40.0) * s) as i32, right: ((bx + box_w - 16.0) * s) as i32, bottom: ((by + box_h - 12.0) * s) as i32 }));
            } else if let Some(pct) = update_progress {
                let pct_txt = format!("{:.0}%", (pct.clamp(0.0, 1.0) * 100.0).round());
                prepare_single_line_buffer(&mut self.dropdown_buffers[2], &mut self.font_system, 120.0, 24.0, &pct_txt);
                overlay_draws.push((2, (bx + 16.0) * s, (by + box_h - 32.0) * s, TextColor::rgb(190, 215, 240), ClipBounds { left: ((bx + 16.0) * s) as i32, top: ((by + box_h - 36.0) * s) as i32, right: ((bx + box_w - 16.0) * s) as i32, bottom: ((by + box_h - 8.0) * s) as i32 }));
            } else {
                prepare_single_line_buffer(&mut self.dropdown_buffers[2], &mut self.font_system, 76.0, 28.0, "OK");
                overlay_draws.push((2, (bx + box_w - 64.0) * s, (by + box_h - 36.0) * s, TextColor::rgb(245, 248, 255), ClipBounds { left: ((bx + box_w - 92.0) * s) as i32, top: ((by + box_h - 40.0) * s) as i32, right: ((bx + box_w - 16.0) * s) as i32, bottom: ((by + box_h - 12.0) * s) as i32 }));
            }
        }
        Some(TopOverlay::ContextMenu) => {
            let cm = context_menu.unwrap();
            // ed-16b2: multi-item sidebar row menu (content decision lives in
            // sidebar_context_entries; the click handler maps rows by index).
            let cw = 168.0_f32;
            let ch = DROPDOWN_ITEM_HEIGHT;
            let mh = cm.entries.len().max(1) as f32 * ch;
            let cx = cm.x.min((logical_w - cw - 4.0).max(0.0));
            let cy = cm.y.min((logical_h - mh - 4.0).max(0.0));
            let orects = vec![
                Rect { x: cx - 1.0, y: cy - 1.0, w: cw + 2.0, h: mh + 2.0, color: [0.14, 0.30, 0.50, 1.0] },
                Rect { x: cx, y: cy, w: cw, h: mh, color: [0.016, 0.020, 0.028, 0.98] },
            ];
            for r in orects {
                overlay_rects_scaled.push(Rect { x: r.x * s, y: r.y * s, w: r.w * s, h: r.h * s, color: r.color });
            }
            while self.dropdown_buffers.len() < cm.entries.len().max(1) {
                let mut buf = TextBuffer::new(&mut self.font_system, Metrics::new(14.0, 20.0));
                buf.set_size(&mut self.font_system, Some(cw - 16.0), Some(ch));
                self.dropdown_buffers.push(buf);
            }
            for (i, label) in cm.entries.iter().enumerate() {
                let ry = cy + i as f32 * ch;
                prepare_single_line_buffer(&mut self.dropdown_buffers[i], &mut self.font_system, cw - 16.0, ch, label);
                overlay_draws.push((
                    i,
                    (cx + 10.0) * s,
                    (ry + 3.0) * s,
                    TextColor::rgb(235, 240, 248),
                    ClipBounds {
                        left: (cx * s) as i32,
                        top: (ry * s) as i32,
                        right: ((cx + cw) * s) as i32,
                        bottom: ((ry + ch) * s) as i32,
                    },
                ));
            }
        }
        Some(TopOverlay::TabFloatingMenu) | Some(TopOverlay::EditorFloatingMenu) => {
            let (fx, fy, cw, entries, hover_idx) = if let Some(tfm) = tab_fm {
                (tfm.x, tfm.y, TAB_FM_W, TAB_FM_ENTRIES, hover_tab_fm)
            } else {
                let efm = editor_fm.unwrap();
                (efm.x, efm.y, EDITOR_FM_W, EDITOR_FM_ENTRIES, hover_editor_fm)
            };
            let (cx, cy, ch, row_ys, sep_ys, item_labels) =
                floating_menu_layout(fx, fy, cw, entries, logical_w, logical_h);
            let mut orects = vec![
                Rect { x: cx - 1.0, y: cy - 1.0, w: cw + 2.0, h: ch + 2.0, color: [0.14, 0.30, 0.50, 1.0] },
                Rect { x: cx, y: cy, w: cw, h: ch, color: [0.016, 0.020, 0.028, 0.98] },
            ];
            if let Some(h_idx) = hover_idx {
                if let Some(&ry) = row_ys.get(h_idx) {
                    orects.push(Rect {
                        x: cx + 2.0,
                        y: ry + 1.0,
                        w: cw - 4.0,
                        h: DROPDOWN_ITEM_HEIGHT - 2.0,
                        color: [0.05, 0.12, 0.24, 1.0],
                    });
                }
            }
            for sy in sep_ys {
                orects.push(Rect {
                    x: cx + 8.0,
                    y: sy,
                    w: cw - 16.0,
                    h: 1.0,
                    color: [0.16, 0.22, 0.30, 1.0],
                });
            }
            for r in orects {
                overlay_rects_scaled.push(Rect { x: r.x * s, y: r.y * s, w: r.w * s, h: r.h * s, color: r.color });
            }
            while self.dropdown_buffers.len() < item_labels.len() {
                let mut buf = TextBuffer::new(&mut self.font_system, Metrics::new(14.0, 20.0));
                buf.set_size(&mut self.font_system, Some(cw - 16.0), Some(DROPDOWN_ITEM_HEIGHT));
                self.dropdown_buffers.push(buf);
            }
            for (i, label) in item_labels.iter().enumerate() {
                let ry = row_ys[i];
                prepare_single_line_buffer(
                    &mut self.dropdown_buffers[i],
                    &mut self.font_system,
                    cw - 16.0,
                    DROPDOWN_ITEM_HEIGHT,
                    label,
                );
                overlay_draws.push((
                    i,
                    (cx + 10.0) * s,
                    (ry + 3.0) * s,
                    TextColor::rgb(235, 240, 248),
                    ClipBounds { left: (cx * s) as i32, top: (ry * s) as i32, right: ((cx + cw) * s) as i32, bottom: ((ry + DROPDOWN_ITEM_HEIGHT) * s) as i32 },
                ));
            }
        }
        Some(TopOverlay::CollapsedMenu) => {
            // Vertical root menu (`File >`, `Edit >`, `Project >`, `Config >`, `About >`) below tab bar's `≡` button
            let rx = sb_w + COLLAPSED_BTN_X;
            let ry = TAB_BAR_HEIGHT;
            let root_h = TOP_MENUS.len() as f32 * DROPDOWN_ITEM_HEIGHT;
            let mut orects = vec![
                Rect { x: rx - 1.0, y: ry - 1.0, w: COLLAPSED_ROOT_W + 2.0, h: root_h + 2.0, color: [0.06, 0.08, 0.11, 1.0] },
                Rect { x: rx, y: ry, w: COLLAPSED_ROOT_W, h: root_h, color: [0.012, 0.014, 0.018, 0.98] },
            ];
            if let Some(m_idx) = open_menu {
                orects.push(Rect {
                    x: rx + 2.0,
                    y: ry + m_idx as f32 * DROPDOWN_ITEM_HEIGHT + 1.0,
                    w: COLLAPSED_ROOT_W - 4.0,
                    h: DROPDOWN_ITEM_HEIGHT - 2.0,
                    color: [0.05, 0.12, 0.24, 1.0],
                });
                if let Some(menu) = TOP_MENUS.get(m_idx) {
                    let (dx, dy) = (sb_w + COLLAPSED_BTN_X + COLLAPSED_ROOT_W + 2.0, TAB_BAR_HEIGHT + (m_idx as f32 * DROPDOWN_ITEM_HEIGHT));
                    let total_h = menu.items.len() as f32 * DROPDOWN_ITEM_HEIGHT;
                    orects.push(Rect { x: dx - 1.0, y: dy - 1.0, w: DROPDOWN_WIDTH + 2.0, h: total_h + 2.0, color: [0.06, 0.08, 0.11, 1.0] });
                    orects.push(Rect { x: dx, y: dy, w: DROPDOWN_WIDTH, h: total_h, color: [0.012, 0.014, 0.018, 0.98] });
                    if let Some(h_idx) = hover_dropdown {
                        orects.push(Rect {
                            x: dx + 2.0,
                            y: dy + h_idx as f32 * DROPDOWN_ITEM_HEIGHT + 1.0,
                            w: DROPDOWN_WIDTH - 4.0,
                            h: DROPDOWN_ITEM_HEIGHT - 2.0,
                            color: [0.05, 0.12, 0.24, 1.0],
                        });
                    }
                    while self.dropdown_buffers.len() < menu.items.len() {
                        let mut buf = TextBuffer::new(&mut self.font_system, Metrics::new(14.0, 20.0));
                        buf.set_size(&mut self.font_system, Some(DROPDOWN_WIDTH - 16.0), Some(DROPDOWN_ITEM_HEIGHT));
                        self.dropdown_buffers.push(buf);
                    }
                    for (i, item) in menu.items.iter().enumerate() {
                        prepare_single_line_buffer(
                            &mut self.dropdown_buffers[i],
                            &mut self.font_system,
                            DROPDOWN_WIDTH - 16.0,
                            DROPDOWN_ITEM_HEIGHT,
                            item.label,
                        );
                        overlay_draws.push((
                            i,
                            (dx + 10.0) * s,
                            (dy + i as f32 * DROPDOWN_ITEM_HEIGHT + 3.0) * s,
                            TextColor::rgb(225, 232, 240),
                            ClipBounds { left: (dx * s) as i32, top: (dy * s) as i32, right: ((dx + DROPDOWN_WIDTH) * s) as i32, bottom: ((dy + total_h) * s) as i32 },
                        ));
                    }
                    if plugins_submenu_open {
                        if let Some(parent_idx) = crate::menu::plugins_submenu_index(m_idx) {
                            let (sx_raw, sy) = crate::menu::submenu_origin(m_idx, parent_idx, false);
                            let sx = sb_w + sx_raw;
                            let row_count = standalone_plugins.len().max(1);
                            let sub_h = row_count as f32 * DROPDOWN_ITEM_HEIGHT;
                            orects.push(Rect { x: sx - 1.0, y: sy - 1.0, w: crate::menu::SUBMENU_WIDTH + 2.0, h: sub_h + 2.0, color: [0.06, 0.08, 0.11, 1.0] });
                            orects.push(Rect { x: sx, y: sy, w: crate::menu::SUBMENU_WIDTH, h: sub_h, color: [0.012, 0.014, 0.018, 0.98] });
                            if !standalone_plugins.is_empty() {
                                if let Some(sh_idx) = hover_submenu {
                                    orects.push(Rect {
                                        x: sx + 2.0,
                                        y: sy + sh_idx as f32 * DROPDOWN_ITEM_HEIGHT + 1.0,
                                        w: crate::menu::SUBMENU_WIDTH - 4.0,
                                        h: DROPDOWN_ITEM_HEIGHT - 2.0,
                                        color: [0.05, 0.12, 0.24, 1.0],
                                    });
                                }
                            }
                            let base = menu.items.len();
                            while self.dropdown_buffers.len() < base + row_count {
                                let mut buf = TextBuffer::new(&mut self.font_system, Metrics::new(14.0, 20.0));
                                buf.set_size(&mut self.font_system, Some(crate::menu::SUBMENU_WIDTH - 16.0), Some(DROPDOWN_ITEM_HEIGHT));
                                self.dropdown_buffers.push(buf);
                            }
                            if standalone_plugins.is_empty() {
                                prepare_single_line_buffer(
                                    &mut self.dropdown_buffers[base],
                                    &mut self.font_system,
                                    crate::menu::SUBMENU_WIDTH - 16.0,
                                    DROPDOWN_ITEM_HEIGHT,
                                    "(No standalone plugins)",
                                );
                                overlay_draws.push((
                                    base,
                                    (sx + 10.0) * s,
                                    (sy + 3.0) * s,
                                    TextColor::rgb(130, 140, 155),
                                    ClipBounds { left: (sx * s) as i32, top: (sy * s) as i32, right: ((sx + crate::menu::SUBMENU_WIDTH) * s) as i32, bottom: ((sy + sub_h) * s) as i32 },
                                ));
                            } else {
                                for (j, (label, _)) in standalone_plugins.iter().enumerate() {
                                    prepare_single_line_buffer(
                                        &mut self.dropdown_buffers[base + j],
                                        &mut self.font_system,
                                        crate::menu::SUBMENU_WIDTH - 16.0,
                                        DROPDOWN_ITEM_HEIGHT,
                                        label,
                                    );
                                    overlay_draws.push((
                                        base + j,
                                        (sx + 10.0) * s,
                                        (sy + j as f32 * DROPDOWN_ITEM_HEIGHT + 3.0) * s,
                                        TextColor::rgb(225, 232, 240),
                                        ClipBounds { left: (sx * s) as i32, top: (sy * s) as i32, right: ((sx + crate::menu::SUBMENU_WIDTH) * s) as i32, bottom: ((sy + sub_h) * s) as i32 },
                                    ));
                                }
                            }
                        }
                    }
                }
            }
            for r in orects {
                overlay_rects_scaled.push(Rect { x: r.x * s, y: r.y * s, w: r.w * s, h: r.h * s, color: r.color });
            }
        }
        Some(TopOverlay::OpenMenu) => {
            let menu_idx = open_menu.unwrap();
            if let Some(menu) = TOP_MENUS.get(menu_idx) {
                let (dx, dy) = dropdown_origin(menu_idx, true);
                let total_h = menu.items.len() as f32 * DROPDOWN_ITEM_HEIGHT;
                let mut orects = vec![
                    Rect { x: dx - 1.0, y: dy - 1.0, w: DROPDOWN_WIDTH + 2.0, h: total_h + 2.0, color: [0.06, 0.08, 0.11, 1.0] },
                    Rect { x: dx, y: dy, w: DROPDOWN_WIDTH, h: total_h, color: [0.012, 0.014, 0.018, 0.98] },
                ];
                if let Some(h_idx) = hover_dropdown {
                    orects.push(Rect {
                        x: dx + 2.0,
                        y: dy + h_idx as f32 * DROPDOWN_ITEM_HEIGHT + 1.0,
                        w: DROPDOWN_WIDTH - 4.0,
                        h: DROPDOWN_ITEM_HEIGHT - 2.0,
                        color: [0.05, 0.12, 0.24, 1.0],
                    });
                }
                if plugins_submenu_open {
                    if let Some(parent_idx) = crate::menu::plugins_submenu_index(menu_idx) {
                        let (sx, sy) = crate::menu::submenu_origin(menu_idx, parent_idx, true);
                        let row_count = standalone_plugins.len().max(1);
                        let sub_h = row_count as f32 * DROPDOWN_ITEM_HEIGHT;
                        orects.push(Rect { x: sx - 1.0, y: sy - 1.0, w: crate::menu::SUBMENU_WIDTH + 2.0, h: sub_h + 2.0, color: [0.06, 0.08, 0.11, 1.0] });
                        orects.push(Rect { x: sx, y: sy, w: crate::menu::SUBMENU_WIDTH, h: sub_h, color: [0.012, 0.014, 0.018, 0.98] });
                        if !standalone_plugins.is_empty() {
                            if let Some(sh_idx) = hover_submenu {
                                orects.push(Rect {
                                    x: sx + 2.0,
                                    y: sy + sh_idx as f32 * DROPDOWN_ITEM_HEIGHT + 1.0,
                                    w: crate::menu::SUBMENU_WIDTH - 4.0,
                                    h: DROPDOWN_ITEM_HEIGHT - 2.0,
                                    color: [0.05, 0.12, 0.24, 1.0],
                                });
                            }
                        }
                    }
                }
                for r in orects {
                    overlay_rects_scaled.push(Rect { x: r.x * s, y: r.y * s, w: r.w * s, h: r.h * s, color: r.color });
                }

                while self.dropdown_buffers.len() < menu.items.len() {
                    let mut buf = TextBuffer::new(&mut self.font_system, Metrics::new(14.0, 20.0));
                    buf.set_size(&mut self.font_system, Some(DROPDOWN_WIDTH - 16.0), Some(DROPDOWN_ITEM_HEIGHT));
                    self.dropdown_buffers.push(buf);
                }
                for (i, item) in menu.items.iter().enumerate() {
                    prepare_single_line_buffer(
                        &mut self.dropdown_buffers[i],
                        &mut self.font_system,
                        DROPDOWN_WIDTH - 16.0,
                        DROPDOWN_ITEM_HEIGHT,
                        item.label,
                    );
                    overlay_draws.push((
                        i,
                        (dx + 10.0) * s,
                        (dy + i as f32 * DROPDOWN_ITEM_HEIGHT + 3.0) * s,
                        TextColor::rgb(225, 232, 240),
                        ClipBounds { left: (dx * s) as i32, top: (dy * s) as i32, right: ((dx + DROPDOWN_WIDTH) * s) as i32, bottom: ((dy + total_h) * s) as i32 },
                    ));
                }
                if plugins_submenu_open {
                    if let Some(parent_idx) = crate::menu::plugins_submenu_index(menu_idx) {
                        let (sx, sy) = crate::menu::submenu_origin(menu_idx, parent_idx, true);
                        let row_count = standalone_plugins.len().max(1);
                        let sub_h = row_count as f32 * DROPDOWN_ITEM_HEIGHT;
                        let base = menu.items.len();
                        while self.dropdown_buffers.len() < base + row_count {
                            let mut buf = TextBuffer::new(&mut self.font_system, Metrics::new(14.0, 20.0));
                            buf.set_size(&mut self.font_system, Some(crate::menu::SUBMENU_WIDTH - 16.0), Some(DROPDOWN_ITEM_HEIGHT));
                            self.dropdown_buffers.push(buf);
                        }
                        if standalone_plugins.is_empty() {
                            prepare_single_line_buffer(
                                &mut self.dropdown_buffers[base],
                                &mut self.font_system,
                                crate::menu::SUBMENU_WIDTH - 16.0,
                                DROPDOWN_ITEM_HEIGHT,
                                "(No standalone plugins)",
                            );
                            overlay_draws.push((
                                base,
                                (sx + 10.0) * s,
                                (sy + 3.0) * s,
                                TextColor::rgb(130, 140, 155),
                                ClipBounds { left: (sx * s) as i32, top: (sy * s) as i32, right: ((sx + crate::menu::SUBMENU_WIDTH) * s) as i32, bottom: ((sy + sub_h) * s) as i32 },
                            ));
                        } else {
                            for (j, (label, _)) in standalone_plugins.iter().enumerate() {
                                prepare_single_line_buffer(
                                    &mut self.dropdown_buffers[base + j],
                                    &mut self.font_system,
                                    crate::menu::SUBMENU_WIDTH - 16.0,
                                    DROPDOWN_ITEM_HEIGHT,
                                    label,
                                );
                                overlay_draws.push((
                                    base + j,
                                    (sx + 10.0) * s,
                                    (sy + j as f32 * DROPDOWN_ITEM_HEIGHT + 3.0) * s,
                                    TextColor::rgb(225, 232, 240),
                                    ClipBounds { left: (sx * s) as i32, top: (sy * s) as i32, right: ((sx + crate::menu::SUBMENU_WIDTH) * s) as i32, bottom: ((sy + sub_h) * s) as i32 },
                                ));
                            }
                        }
                    }
                }
            }
        }
        Some(TopOverlay::Completion) => {
            let cmp = completion.unwrap();
            // ed-19b: autocomplete candidates anchored right below the caret
            // they were built for (flipped above when near the bottom edge),
            // clamped to the editor area; rows reuse the dropdown pool.
            if let (Some((caret_line_top, run_h)), Some(caret_x_glyph)) = (cursor_local_y, cursor_local_x) {
                let row_h = 22.0_f32;
                let pad = 9.0_f32;
                let max_chars = cmp
                    .candidates
                    .iter()
                    .map(|c| c.word.chars().count())
                    .max()
                    .unwrap_or(0)
                    .max(6) as f32;
                let box_w = (max_chars * MODAL_MONO_CHAR_PX + 2.0 * pad)
                    .clamp(120.0, 340.0)
                    .min((logical_w - 32.0).max(80.0));
                let box_h = row_h * cmp.candidates.len() as f32 + 6.0;
                let caret_x = editor_draw_x + caret_x_glyph;
                let caret_top = editor_top_val + caret_line_top - cur_scroll_y;
                let mut bx = caret_x;
                if bx + box_w > editor_clip_right - 4.0 {
                    bx = (editor_clip_right - 4.0 - box_w).max(8.0);
                }
                bx = bx.max(editor_clip_left + 4.0);
                let mut by = caret_top + run_h + 2.0;
                if by + box_h > content_bottom - 4.0 {
                    by = (caret_top - box_h - 2.0).max(clip_top_y + 4.0);
                }
                let sel = cmp.selected.min(cmp.candidates.len().saturating_sub(1));
                let mut orects = vec![
                    Rect { x: bx - 1.0, y: by - 1.0, w: box_w + 2.0, h: box_h + 2.0, color: [0.20, 0.55, 0.85, 0.9] },
                    Rect { x: bx, y: by, w: box_w, h: box_h, color: [0.012, 0.014, 0.019, 0.98] },
                ];
                if !cmp.candidates.is_empty() {
                    orects.push(Rect {
                        x: bx + 2.0,
                        y: by + 3.0 + sel as f32 * row_h,
                        w: box_w - 4.0,
                        h: row_h - 2.0,
                        color: [0.05, 0.14, 0.28, 1.0],
                    });
                }
                for r in orects {
                    overlay_rects_scaled.push(Rect { x: r.x * s, y: r.y * s, w: r.w * s, h: r.h * s, color: r.color });
                }
                while self.dropdown_buffers.len() < cmp.candidates.len() {
                    let mut buf = TextBuffer::new(&mut self.font_system, Metrics::new(14.0, 20.0));
                    buf.set_size(&mut self.font_system, Some(box_w - 2.0 * pad + 4.0), Some(row_h));
                    self.dropdown_buffers.push(buf);
                }
                for (i, cand) in cmp.candidates.iter().enumerate() {
                    prepare_single_line_buffer(
                        &mut self.dropdown_buffers[i],
                        &mut self.font_system,
                        box_w - 2.0 * pad + 4.0,
                        row_h,
                        &cand.word,
                    );
                    overlay_draws.push((
                        i,
                        (bx + pad) * s,
                        (by + 3.0 + i as f32 * row_h + 1.0) * s,
                        if i == sel { TextColor::rgb(255, 255, 255) } else { TextColor::rgb(195, 205, 218) },
                        ClipBounds { left: (bx * s) as i32, top: (by * s) as i32, right: ((bx + box_w) * s) as i32, bottom: ((by + box_h) * s) as i32 },
                    ));
                }
            }
        }
        }

        let bw = self.width;
        let bh = self.height;
        let mut guard = match &mut self.target {
            RenderTarget::Window { surface, .. } => {
                let Ok(b) = surface.buffer_mut() else {
                    return;
                };
                FrameGuard::Window(b)
            }
            #[cfg(feature = "shot")]
            RenderTarget::Headless { pixels } => {
                let need = (bw as usize).saturating_mul(bh as usize);
                if pixels.len() != need {
                    pixels.resize(need, 0);
                }
                FrameGuard::Headless(pixels.as_mut_slice())
            }
        };
        let mut frame: &mut [u32] = match &mut guard {
            FrameGuard::Window(b) => &mut *b,
            #[cfg(feature = "shot")]
            FrameGuard::Headless(p) => p,
        };
        let bg_u32 = rgba_to_u32(
            linear_to_srgb_u8(self.ui_theme.editor_bg[0]),
            linear_to_srgb_u8(self.ui_theme.editor_bg[1]),
            linear_to_srgb_u8(self.ui_theme.editor_bg[2]),
        );
        frame.fill(bg_u32);

        for r in &scaled_rects {
            fill_rect(&mut frame, bw, bh, r);
        }

        if cfg.show_menu_bar {
            for (idx, m) in TOP_MENUS.iter().enumerate() {
                draw_text_buffer(
                    &mut frame, bw, bh, &mut self.font_system, &mut self.swash_cache,
                    &self.menu_buffers[idx], (m.x + 8.0) * s, 4.0 * s, s,
                    TextColor::rgb(210, 218, 228),
                    ClipBounds { left: (m.x * s) as i32, top: 0, right: ((m.x + m.w) * s) as i32, bottom: (MENU_BAR_HEIGHT * s) as i32 },
                );
            }
        } else {
            draw_text_buffer(
                &mut frame, bw, bh, &mut self.font_system, &mut self.swash_cache,
                &self.collapsed_btn_buffer, (sb_w + COLLAPSED_BTN_X + 9.0) * s, 7.0 * s, s,
                TextColor::rgb(220, 228, 238),
                ClipBounds { left: ((sb_w + COLLAPSED_BTN_X) * s) as i32, top: 0, right: ((sb_w + COLLAPSED_BTN_X + COLLAPSED_BTN_W) * s) as i32, bottom: (TAB_BAR_HEIGHT * s) as i32 },
            );
        }
        for (idx, &x) in tab_positions.iter().enumerate() {
            let active = tabs[idx].1;
            draw_text_buffer(
                &mut frame, bw, bh, &mut self.font_system, &mut self.swash_cache,
                &self.tab_buffers[idx], (x + 12.0) * s, (tbar_top + 8.0) * s, s,
                if active { TextColor::rgb(235, 240, 248) } else { TextColor::rgb(140, 150, 165) },
                ClipBounds { left: (x * s) as i32, top: (tbar_top * s) as i32, right: ((x + tab_w - 6.0) * s) as i32, bottom: ((tbar_top + TAB_BAR_HEIGHT) * s) as i32 },
            );
        }
        let content_bottom_px = (content_bottom * s) as i32;
        if cfg.show_sidebar {
            draw_text_buffer(
                &mut frame, bw, bh, &mut self.font_system, &mut self.swash_cache,
                &self.sidebar_buffer, 8.0 * s, (sb_top + 8.0 - sidebar_scroll_y) * s, s,
                TextColor::rgb(185, 196, 210),
                ClipBounds { left: 0, top: (sb_top * s) as i32, right: ((SIDEBAR_WIDTH - 4.0) * s) as i32, bottom: content_bottom_px },
            );
        }
        if let Some(term) = active_terminal {
            let term_x = sb_w + 8.0;
            let term_y = tbar_top + TAB_BAR_HEIGHT + 4.0;
            let term_w = (logical_w - term_x - 8.0).max(40.0);
            let term_h = (content_bottom - term_y).max(20.0);
            if term_panes.is_empty() {
                render_terminal_to_frame(
                    &mut frame,
                    bw,
                    bh,
                    s,
                    term_x,
                    term_y,
                    term_w,
                    term_h,
                    term,
                    &self.ui_theme,
                    &mut self.font_system,
                    &mut self.swash_cache,
                    &mut self.tui_buffer,
                    &mut self.glyph_cache,
                    ime_preedit,
                );
            } else {
                // term-02b2: split tab — stamp every pane at its rect; the
                // 1-cell gutters between rects keep the divider color so the
                // split reads at a glance (same cells compose_grid reserves).
                fill_rect(
                    frame,
                    bw,
                    bh,
                    &Rect {
                        x: term_x * s,
                        y: term_y * s,
                        w: term_w * s,
                        h: term_h * s,
                        color: self.ui_theme.sidebar_bg,
                    },
                );
                let cell_w = crate::tui::PX_CELL_W;
                let cell_h = crate::tui::PX_CELL_H;
                for (pane, px, py, pw, ph) in term_panes {
                    render_terminal_to_frame(
                        &mut frame,
                        bw,
                        bh,
                        s,
                        term_x + *px as f32 * cell_w,
                        term_y + *py as f32 * cell_h,
                        *pw as f32 * cell_w,
                        *ph as f32 * cell_h,
                        pane,
                        &self.ui_theme,
                        &mut self.font_system,
                        &mut self.swash_cache,
                        &mut self.tui_buffer,
                        &mut self.glyph_cache,
                        ime_preedit,
                    );
                }
            }
        } else {
            if cfg.show_line_numbers {
                draw_text_buffer(
                    &mut frame, bw, bh, &mut self.font_system, &mut self.swash_cache,
                    &self.gutter_buffer, (ed_gutter_x + 10.0) * s, (editor_top_val - cur_scroll_y) * s, s,
                    TextColor::rgb(105, 118, 138),
                    ClipBounds { left: (ed_gutter_x * s) as i32, top: (clip_top_y * s) as i32, right: ((editor_left - 12.0) * s) as i32, bottom: (ed_bottom * s) as i32 },
                );
            }
            draw_text_buffer(
                &mut frame, bw, bh, &mut self.font_system, &mut self.swash_cache,
                &self.editor_buffer, editor_draw_x * s, (editor_top_val - cur_scroll_y) * s, s,
                TextColor::rgb(225, 230, 238),
                ClipBounds { left: (editor_clip_left * s) as i32, top: (clip_top_y * s) as i32, right: (editor_clip_right * s) as i32, bottom: (ed_bottom * s) as i32 },
            );
            // ed-17b2c: the other panes' own gutter + text (same shaped
            // layout, own scroll), each clipped to its rect.
            for d in &pane_text_draws {
                if let Some((gx, gy, cl, ct, cr, cb)) = d.gutter {
                    draw_text_buffer(
                        &mut frame, bw, bh, &mut self.font_system, &mut self.swash_cache,
                        &self.gutter_buffer, gx * s, gy * s, s,
                        TextColor::rgb(105, 118, 138),
                        ClipBounds { left: (cl * s) as i32, top: (ct * s) as i32, right: (cr * s) as i32, bottom: (cb * s) as i32 },
                    );
                }
                let (tx, ty, cl, ct, cr, cb) = d.text;
                draw_text_buffer(
                    &mut frame, bw, bh, &mut self.font_system, &mut self.swash_cache,
                    &self.editor_buffer, tx * s, ty * s, s,
                    TextColor::rgb(225, 230, 238),
                    ClipBounds { left: (cl * s) as i32, top: (ct * s) as i32, right: (cr * s) as i32, bottom: (cb * s) as i32 },
                );
            }
        }
        draw_text_buffer(
            &mut frame, bw, bh, &mut self.font_system, &mut self.swash_cache,
            &self.status_buffer, 12.0 * s, (status_y + 3.0) * s, s,
            TextColor::rgb(175, 188, 206),
            ClipBounds { left: 0, top: (status_y * s) as i32, right: bw as i32, bottom: bh as i32 },
        );

        for r in &overlay_rects_scaled {
            fill_rect(&mut frame, bw, bh, r);
        }
        if !cfg.show_menu_bar && collapsed_menu_open {
            let rx = sb_w + COLLAPSED_BTN_X;
            for (idx, _) in TOP_MENUS.iter().enumerate() {
                let ry = TAB_BAR_HEIGHT + (idx as f32 * DROPDOWN_ITEM_HEIGHT);
                draw_text_buffer(
                    &mut frame, bw, bh, &mut self.font_system, &mut self.swash_cache,
                    &self.collapsed_root_buffers[idx], (rx + 10.0) * s, (ry + 3.0) * s, s,
                    TextColor::rgb(225, 232, 240),
                    ClipBounds { left: (rx * s) as i32, top: (TAB_BAR_HEIGHT * s) as i32, right: ((rx + COLLAPSED_ROOT_W) * s) as i32, bottom: ((TAB_BAR_HEIGHT + TOP_MENUS.len() as f32 * DROPDOWN_ITEM_HEIGHT) * s) as i32 },
                );
            }
        }
        for (buf_idx, left, top, col, clip) in overlay_draws {
            draw_text_buffer(
                &mut frame, bw, bh, &mut self.font_system, &mut self.swash_cache,
                &self.dropdown_buffers[buf_idx], left, top, s, col, clip,
            );
        }

        if tui.active && !tui.is_window && !modal.map_or(false, |m| m.help_dialog) {
            let cell_w = crate::tui::PX_CELL_W;
            let cell_h = crate::tui::PX_CELL_H;
            let tui_w = tui.cols as f32 * cell_w;
            let tui_h = tui.rows as f32 * cell_h;
            let logical_h = bh as f32 / s;
            let tx0 = ((logical_w - tui_w) * 0.5).max(8.0);
            let ty0 = ((logical_h - tui_h) * 0.5).max(8.0);

            fill_rect(&mut frame, bw, bh, &Rect {
                x: (tx0 + 6.0) * s, y: (ty0 + 6.0) * s, w: tui_w * s, h: tui_h * s,
                color: [0.0, 0.0, 0.0, 0.55],
            });
            render_tui_to_frame(
                &mut frame, bw, bh, s, tx0, ty0, cell_w, cell_h, tui,
                &mut self.font_system, &mut self.swash_cache, &mut self.tui_buffer,
                &mut self.glyph_cache,
            );
        }

        if let Some(out_path) = screenshot_out {
            if let Some(parent) = out_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let mut rgba = Vec::with_capacity((bw as usize) * (bh as usize) * 4);
            for &px in frame.iter() {
                rgba.push(((px >> 16) & 0xFF) as u8);
                rgba.push(((px >> 8) & 0xFF) as u8);
                rgba.push((px & 0xFF) as u8);
                rgba.push(255);
            }
            let _ = image::save_buffer_with_format(
                out_path,
                &rgba,
                bw,
                bh,
                image::ColorType::Rgba8,
                image::ImageFormat::Png,
            );
        }

        match guard {
            FrameGuard::Window(b) => {
                let _ = b.present();
            }
            #[cfg(feature = "shot")]
            FrameGuard::Headless(_) => {}
        }
    }
}

fn render_tui_to_frame(
    frame: &mut [u32],
    bw: u32,
    bh: u32,
    s: f32,
    tx0: f32,
    ty0: f32,
    cell_w: f32,
    cell_h: f32,
    tui: &PopupTui,
    font_system: &mut FontSystem,
    swash_cache: &mut SwashCache,
    tui_buffer: &mut TextBuffer,
    glyph_cache: &mut GlyphCache,
) {
    paint_tui_cells(frame, bw, bh, s, tx0, ty0, cell_w, cell_h, tui);
    paint_tui_text(
        frame, bw, bh, s, tx0, ty0, cell_w, cell_h, tui,
        font_system, swash_cache, tui_buffer, glyph_cache,
    );
    // g-03b: the per-TUI pixel draw pass — after the cell backgrounds, lines
    // and glyphs, clipped to the TUI rect
    // `(tx0, ty0, cols * cell_w, rows * cell_h)` in logical px (scale `s`).
    paint_tui_pixel_layer(
        frame, bw, bh, s, tx0, ty0, cell_w, cell_h, tui,
        font_system, swash_cache, tui_buffer,
    );
}

/// Font the fixed grids draw with (the glyph cache is built for this family).
const TUI_FONT_FAMILY: &str = "Fira Code";
const TUI_FONT_SIZE: f32 = 14.0;
const TUI_LINE_H: f32 = 20.0;

/// Cell backgrounds, boxes and lines of a Popup TUI (everything below the text).
fn paint_tui_cells(
    frame: &mut [u32],
    bw: u32,
    bh: u32,
    s: f32,
    tx0: f32,
    ty0: f32,
    cell_w: f32,
    cell_h: f32,
    tui: &PopupTui,
) {
    for row in 0..tui.rows {
        let mut col = 0;
        while col < tui.cols {
            let bg_idx = tui.cells[row * tui.cols + col].bg;
            let start = col;
            while col < tui.cols && tui.cells[row * tui.cols + col].bg == bg_idx {
                col += 1;
            }
            let rgb = bg_idx.rgb();
            fill_rect(frame, bw, bh, &Rect {
                x: (tx0 + start as f32 * cell_w) * s,
                y: (ty0 + row as f32 * cell_h) * s,
                w: ((col - start) as f32 * cell_w).ceil() * s,
                h: cell_h * s,
                color: [rgb[0] as f32 / 255.0, rgb[1] as f32 / 255.0, rgb[2] as f32 / 255.0, 1.0],
            });
        }
    }
    let draw_seg = |frame: &mut [u32], x: f32, y: f32, w: f32, h: f32, rgb: [u8; 3]| {
        fill_rect(frame, bw, bh, &Rect {
            x: x * s, y: y * s, w: (w * s).max(1.0), h: (h * s).max(1.0),
            color: [rgb[0] as f32 / 255.0, rgb[1] as f32 / 255.0, rgb[2] as f32 / 255.0, 1.0],
        });
    };
    for b in &tui.boxes {
        let rgb = b.fg.rgb();
        let bx = tx0 + b.x as f32 * cell_w + cell_w * 0.5;
        let by = ty0 + b.y as f32 * cell_h + cell_h * 0.5;
        let rx = tx0 + (b.x + b.w - 1) as f32 * cell_w + cell_w * 0.5;
        let boty = ty0 + (b.y + b.h - 1) as f32 * cell_h + cell_h * 0.5;
        let lw = rx - bx;
        let lh = boty - by;
        draw_seg(frame, bx, by, lw, 1.0, rgb);
        draw_seg(frame, bx, boty, lw, 1.0, rgb);
        draw_seg(frame, bx, by, 1.0, lh, rgb);
        draw_seg(frame, rx, by, 1.0, lh + 1.0, rgb);
        if b.double_line {
            draw_seg(frame, bx + 3.0, by + 3.0, (lw - 6.0).max(1.0), 1.0, rgb);
            draw_seg(frame, bx + 3.0, boty - 3.0, (lw - 6.0).max(1.0), 1.0, rgb);
            draw_seg(frame, bx + 3.0, by + 3.0, 1.0, (lh - 6.0).max(1.0), rgb);
            draw_seg(frame, rx - 3.0, by + 3.0, 1.0, (lh - 5.0).max(1.0), rgb);
        }
    }
    for l in &tui.lines {
        let rgb = l.fg.rgb();
        if l.horizontal {
            let lx = tx0 + l.x as f32 * cell_w;
            let ly = ty0 + l.y as f32 * cell_h + cell_h * 0.5;
            draw_seg(frame, lx, ly, l.len as f32 * cell_w, 1.0, rgb);
            if l.double_line {
                draw_seg(frame, lx, ly + 3.0, l.len as f32 * cell_w, 1.0, rgb);
            }
        } else {
            let lx = tx0 + l.x as f32 * cell_w + cell_w * 0.5;
            let ly = ty0 + l.y as f32 * cell_h;
            draw_seg(frame, lx, ly, 1.0, l.len as f32 * cell_h, rgb);
            if l.double_line {
                draw_seg(frame, lx + 3.0, ly, 1.0, l.len as f32 * cell_h, rgb);
            }
        }
    }
}

/// g-02: Popup TUI text. One glyph per cell from the glyph cache - no
/// per-frame shaping. Wide (CJK) chars own two cells; palette colours resolve
/// at paint time (`TuiColor::rgb`), RGB colours are literal (g-01 semantics).
fn paint_tui_text(
    frame: &mut [u32],
    bw: u32,
    bh: u32,
    s: f32,
    tx0: f32,
    ty0: f32,
    cell_w: f32,
    cell_h: f32,
    tui: &PopupTui,
    font_system: &mut FontSystem,
    swash_cache: &mut SwashCache,
    shaper: &mut TextBuffer,
    glyph_cache: &mut GlyphCache,
) {
    let tui_clip = ClipBounds {
        left: (tx0 * s) as i32,
        top: (ty0 * s) as i32,
        right: ((tx0 + tui.cols as f32 * cell_w) * s) as i32,
        bottom: ((ty0 + tui.rows as f32 * cell_h) * s) as i32,
    };
    for row in 0..tui.rows {
        let cells = &tui.cells[row * tui.cols..(row + 1) * tui.cols];
        let oy = (ty0 + row as f32 * cell_h + 1.0) * s;
        for g in plan_row_glyphs(cells.iter().map(|c| c.ch)) {
            draw_cell_glyph(
                glyph_cache, font_system, swash_cache, shaper, frame, bw, bh, &tui_clip,
                g.ch, GlyphStyle::Regular, TUI_FONT_SIZE, TUI_LINE_H, s,
                (tx0 + g.col as f32 * cell_w) * s, oy,
                cells[g.col].fg.rgb(),
            );
        }
    }
}

/// g-03b/g-04: the pixel layer on top of the cells (charts over tables).
/// Commands are recorded in LOGICAL px; [`crate::tui::layout_px_cmds`]
/// clips them to the TUI bounds, resolves colors, and scales to physical
/// px — DPI is handled there, once — then [`crate::pixel_layer::paint_prims`]
/// rasterizes shapes anti-aliased through tiny-skia and composites them
/// over the frame (text prims are shaped here, in command order). An empty
/// list returns before anything is laid out or allocated.
fn paint_tui_pixel_layer(
    frame: &mut [u32],
    bw: u32,
    bh: u32,
    s: f32,
    tx0: f32,
    ty0: f32,
    cell_w: f32,
    cell_h: f32,
    tui: &PopupTui,
    font_system: &mut FontSystem,
    swash_cache: &mut SwashCache,
    shaper: &mut TextBuffer,
) {
    paint_px_commands(
        frame, bw, bh, s, tx0, ty0,
        tui.cols as f32 * cell_w, tui.rows as f32 * cell_h,
        &tui.px_cmds, font_system, swash_cache, shaper,
    );
}

/// Shared by the Popup TUI and the Workarea TUI (terminal tab): draw a
/// pixel command list into the logical rect `(tx0, ty0, tui_w, tui_h)`.
fn paint_px_commands(
    frame: &mut [u32],
    bw: u32,
    bh: u32,
    s: f32,
    tx0: f32,
    ty0: f32,
    tui_w: f32,
    tui_h: f32,
    cmds: &[crate::tui::PxCommand],
    font_system: &mut FontSystem,
    swash_cache: &mut SwashCache,
    shaper: &mut TextBuffer,
) {
    if cmds.is_empty() {
        return;
    }
    let clip = (
        (tx0 * s) as i32,
        (ty0 * s) as i32,
        ((tx0 + tui_w) * s) as i32,
        ((ty0 + tui_h) * s) as i32,
    );
    let tui_clip = ClipBounds { left: clip.0, top: clip.1, right: clip.2, bottom: clip.3 };
    let prims = crate::tui::layout_px_cmds(cmds, tui_w, tui_h, s);
    if prims.is_empty() {
        return;
    }
    crate::pixel_layer::paint_prims(
        frame, bw, bh, clip, tx0 * s, ty0 * s, &prims,
        &mut |frame, x, y, size, text, color| {
            // Physical font size + scale 1.0: the layout itself runs
            // in device px, so HiDPI text never reuses cell metrics.
            // (The glyph cache's own misses set metrics themselves.)
            shaper.set_metrics(font_system, Metrics::new(size, size * 1.25));
            shaper.set_size(font_system, None, None);
            shaper.set_text(
                font_system,
                text,
                Attrs::new().family(Family::Name(TUI_FONT_FAMILY)),
                Shaping::Advanced,
            );
            shaper.shape_until_scroll(font_system, false);
            draw_text_buffer(
                frame, bw, bh, font_system, swash_cache,
                shaper, x, y, 1.0,
                TextColor::rgb(color[0], color[1], color[2]),
                tui_clip,
            );
        },
    );
}

fn render_terminal_to_frame(
    frame: &mut [u32],
    bw: u32,
    bh: u32,
    s: f32,
    tx0: f32,
    ty0: f32,
    term_w: f32,
    term_h: f32,
    term: &TerminalSession,
    ui_theme: &theme::UiTheme,
    font_system: &mut FontSystem,
    swash_cache: &mut SwashCache,
    term_buffer: &mut TextBuffer,
    glyph_cache: &mut GlyphCache,
    ime_preedit: &str,
) {
    let cell_w = crate::tui::PX_CELL_W;
    let cell_h = crate::tui::PX_CELL_H;
    fill_rect(
        frame,
        bw,
        bh,
        &Rect {
            x: (tx0 - 4.0) * s,
            y: ty0 * s,
            w: (term_w + 4.0) * s,
            h: term_h * s,
            color: ui_theme.editor_bg,
        },
    );
    let term_clip = ClipBounds {
        left: (tx0 * s) as i32,
        top: (ty0 * s) as i32,
        right: ((tx0 + term_w) * s) as i32,
        bottom: ((ty0 + term_h) * s) as i32,
    };
    let default_fg = ui_theme.editor_fg;
    let default_bg = ui_theme.editor_bg;
    let fg_to_rgba = |c: TextColor| -> [f32; 4] {
        [
            c.r() as f32 / 255.0,
            c.g() as f32 / 255.0,
            c.b() as f32 / 255.0,
            1.0,
        ]
    };
    let rgba_to_tc = |c: [f32; 4]| -> TextColor {
        TextColor::rgb(
            (c[0].clamp(0.0, 1.0) * 255.0) as u8,
            (c[1].clamp(0.0, 1.0) * 255.0) as u8,
            (c[2].clamp(0.0, 1.0) * 255.0) as u8,
        )
    };

    for row in 0..term.rows {
        let Some(cells) = term.visible_row(row) else {
            continue;
        };
        let row_y = ty0 + row as f32 * cell_h;
        if row_y >= ty0 + term_h {
            break;
        }
        // Selection highlight
        if let Some(((r0, c0), (r1, c1))) = term.selection_bounds() {
            if row >= r0 && row <= r1 {
                let sc = if row == r0 { c0 } else { 0 };
                let ec = if row == r1 {
                    c1.min(cells.len().saturating_sub(1))
                } else {
                    cells.len().saturating_sub(1)
                };
                if sc <= ec && sc < cells.len() {
                    fill_rect(
                        frame,
                        bw,
                        bh,
                        &Rect {
                            x: (tx0 + sc as f32 * cell_w) * s,
                            y: row_y * s,
                            w: ((ec - sc + 1) as f32 * cell_w).ceil() * s,
                            h: cell_h * s,
                            color: ui_theme.selection_bg,
                        },
                    );
                }
            }
        }
        // Cell backgrounds (with inverse support)
        let mut col = 0;
        while col < cells.len() {
            let c = cells[col];
            let bg = if c.inverse {
                Some(fg_to_rgba(c.fg))
            } else {
                c.bg
            };
            let Some(bg_col) = bg else {
                col += 1;
                continue;
            };
            let start = col;
            col += 1;
            while col < cells.len() {
                let c2 = cells[col];
                let bg2 = if c2.inverse {
                    Some(fg_to_rgba(c2.fg))
                } else {
                    c2.bg
                };
                if bg2 != Some(bg_col) {
                    break;
                }
                col += 1;
            }
            fill_rect(
                frame,
                bw,
                bh,
                &Rect {
                    x: (tx0 + start as f32 * cell_w) * s,
                    y: row_y * s,
                    w: ((col - start) as f32 * cell_w).ceil() * s,
                    h: cell_h * s,
                    color: bg_col,
                },
            );
        }

        // Search match highlights (ssh-01) — drawn over cell backgrounds,
        // under the glyphs, so colored output stays readable through them.
        if !term.search_matches.is_empty() {
            let vrow = term.visible_vrow(row);
            if term.search_spans_at(vrow).iter().any(|(s, _)| s.0 < cells.len() && s.1 > 0) {
                for ((sc, ec), is_cur) in term.search_spans_at(vrow) {
                    let sc = sc.min(cells.len().saturating_sub(1));
                    let ec = ec.min(cells.len());
                    if sc >= ec {
                        continue;
                    }
                    let color = if is_cur {
                        [1.0, 0.62, 0.04, 0.62]
                    } else {
                        [1.0, 0.8, 0.16, 0.36]
                    };
                    fill_rect(
                        frame,
                        bw,
                        bh,
                        &Rect {
                            x: (tx0 + sc as f32 * cell_w) * s,
                            y: row_y * s,
                            w: ((ec - sc) as f32 * cell_w).ceil() * s,
                            h: cell_h * s,
                            color,
                        },
                    );
                }
            }
        }

        // g-02: one cached glyph per cell (wide chars own two cells).
        let eff_fg = |c: &terminal::TermCell| -> TextColor {
            if c.inverse {
                rgba_to_tc(c.bg.unwrap_or(default_bg))
            } else if c.fg == TextColor::rgb(220, 228, 240) {
                default_fg
            } else {
                c.fg
            }
        };
        let oy = (row_y + 1.0) * s;
        for g in plan_row_glyphs(cells.iter().map(|c| c.ch)) {
            let fg = eff_fg(&cells[g.col]);
            draw_cell_glyph(
                glyph_cache, font_system, swash_cache, term_buffer, frame, bw, bh, &term_clip,
                g.ch, GlyphStyle::Regular, TUI_FONT_SIZE, TUI_LINE_H, s,
                (tx0 + g.col as f32 * cell_w) * s, oy,
                [fg.r(), fg.g(), fg.b()],
            );
        }
    }

    // g-04: the Workarea TUI's pixel layer — over the cells and glyphs,
    // under the cursor/IME/search chrome; clipped to the cell grid rect
    // `(tx0, ty0, cols * cell_w, rows * cell_h)` like the Popup TUI's.
    paint_px_commands(
        frame, bw, bh, s, tx0, ty0,
        (term.cols as f32 * cell_w).min(term_w), (term.rows as f32 * cell_h).min(term_h),
        &term.px_cmds, font_system, swash_cache, term_buffer,
    );

    if term.cursor_visible && term.scroll_offset == 0 && term.cursor_row < term.rows {
        let cx = tx0 + (term.cursor_col.min(term.cols.saturating_sub(1)) as f32 * cell_w);
        let cy = ty0 + (term.cursor_row as f32 * cell_h);
        if cy < ty0 + term_h {
            if !ime_preedit.is_empty() {
                let pre_w = ((ime_preedit.chars().count().max(1) as f32) * cell_w * 2.0).min(term_w - (cx - tx0)).max(cell_w);
                fill_rect(
                    frame,
                    bw,
                    bh,
                    &Rect {
                        x: cx * s,
                        y: cy * s,
                        w: pre_w * s,
                        h: cell_h * s,
                        color: ui_theme.editor_bg,
                    },
                );
                fill_rect(
                    frame,
                    bw,
                    bh,
                    &Rect {
                        x: cx * s,
                        y: (cy + cell_h - 2.0) * s,
                        w: pre_w * s,
                        h: 2.0 * s,
                        color: ui_theme.cursor_color,
                    },
                );
                let cur_rgb = [
                    (ui_theme.cursor_color[0].clamp(0.0, 1.0) * 255.0) as u8,
                    (ui_theme.cursor_color[1].clamp(0.0, 1.0) * 255.0) as u8,
                    (ui_theme.cursor_color[2].clamp(0.0, 1.0) * 255.0) as u8,
                ];
                for g in plan_row_glyphs(ime_preedit.chars()) {
                    draw_cell_glyph(
                        glyph_cache, font_system, swash_cache, term_buffer, frame, bw, bh, &term_clip,
                        g.ch, GlyphStyle::Regular, TUI_FONT_SIZE, TUI_LINE_H, s,
                        (cx + g.col as f32 * cell_w) * s, (cy + 1.0) * s,
                        cur_rgb,
                    );
                }
            } else {
                fill_rect(
                    frame,
                    bw,
                    bh,
                    &Rect {
                        x: cx * s,
                        y: (cy + 1.0) * s,
                        w: (cell_w.max(2.0)) * s,
                        h: (cell_h - 2.0).max(2.0) * s,
                        color: [
                            ui_theme.cursor_color[0],
                            ui_theme.cursor_color[1],
                            ui_theme.cursor_color[2],
                            0.45,
                        ],
                    },
                );
            }
        }
    }

    if term.search_open {
        let bar_h = cell_h + 8.0;
        let bar_y = (ty0 + term_h - bar_h - 2.0).max(ty0);
        fill_rect(
            frame,
            bw,
            bh,
            &Rect {
                x: (tx0 + 4.0) * s,
                y: bar_y * s,
                w: (term_w - 12.0).max(80.0) * s,
                h: bar_h * s,
                color: [0.05, 0.07, 0.11, 0.96],
            },
        );
        fill_rect(
            frame,
            bw,
            bh,
            &Rect {
                x: (tx0 + 4.0) * s,
                y: bar_y * s,
                w: (term_w - 12.0).max(80.0) * s,
                h: 1.5_f32.max(1.0) * s,
                color: [1.0, 0.82, 0.25, 0.85],
            },
        );
        let label = if term.search_query.is_empty() {
            "Find: _   Type to find   [Enter] next   [Shift+Enter] prev   [Ctrl+Shift+F] next   [Esc] close".to_string()
        } else {
            format!(
                "Find: {}_   {}   [Enter] next   [Shift+Enter] prev   [Esc] close",
                term.search_query,
                term.search_status()
            )
        };
        term_buffer.set_text(
            font_system,
            &label,
            Attrs::new().family(Family::Name("Fira Code")),
            Shaping::Advanced,
        );
        term_buffer.shape_until_scroll(font_system, false);
        draw_text_buffer(
            frame,
            bw,
            bh,
            font_system,
            swash_cache,
            term_buffer,
            (tx0 + 10.0) * s,
            (bar_y + 5.0) * s,
            s,
            TextColor::rgb(255, 210, 90),
            term_clip,
        );
    }

    if !term.scrollback.is_empty() && term_h > 24.0 {
        let total_lines = (term.scrollback.len() + term.rows) as f32;
        let vis_lines = term.rows as f32;
        let thumb_h = ((vis_lines / total_lines) * term_h).clamp(24.0_f32.min(term_h), term_h);
        let max_off = term.scrollback.len() as f32;
        let top_frac = ((max_off - term.scroll_offset as f32) / max_off).clamp(0.0, 1.0);
        let thumb_y = ty0 + top_frac * (term_h - thumb_h);
        fill_rect(
            frame,
            bw,
            bh,
            &Rect {
                x: (tx0 + term_w - 6.0) * s,
                y: thumb_y * s,
                w: 5.0 * s,
                h: thumb_h * s,
                color: [0.22, 0.28, 0.38, 0.75],
            },
        );
    }
}

struct TuiWindow {
    window: Arc<Window>,
    _context: SoftContext<Arc<Window>>,
    surface: SoftSurface<Arc<Window>, Arc<Window>>,
    width: u32,
    height: u32,
    scale_factor: f32,
}

impl TuiWindow {
    fn new(window: Arc<Window>) -> Self {
        let size = window.inner_size();
        let width = size.width.max(1);
        let height = size.height.max(1);
        let scale_factor = window.scale_factor() as f32;
        let context = SoftContext::new(window.clone()).expect("Failed to create softbuffer context");
        let mut surface = SoftSurface::new(&context, window.clone()).expect("Failed to create softbuffer surface");
        let _ = surface.resize(NonZeroU32::new(width).unwrap(), NonZeroU32::new(height).unwrap());
        Self {
            window,
            _context: context,
            surface,
            width,
            height,
            scale_factor,
        }
    }

    fn resize(&mut self, width: u32, height: u32) {
        if width > 0 && height > 0 {
            self.width = width;
            self.height = height;
            if let (Some(w), Some(h)) = (NonZeroU32::new(width), NonZeroU32::new(height)) {
                let _ = self.surface.resize(w, h);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingCloseAction {
    CloseTab(usize),
    CloseOtherTabs(TabKind),
    CloseTabsToRight(TabKind),
    QuitApp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CloseChoice {
    Save,
    DontSave,
    Cancel,
}

/// ed-15b2: a planned Replace in Files waiting on its confirm-modal answer.
struct ReplacePrompt {
    plan: editor::find_files::ReplacePlan,
    opts: editor::find_files::FindOptions,
    replacement: String,
}

struct ModalDialog {
    title: String,
    body: String,
    sel_anchor: Option<usize>,
    sel_cursor: Option<usize>,
    scroll_y: f32,
    copied_feedback: bool,
    close_action: Option<PendingCloseAction>,
    update_prompt_tag: Option<String>,
    permission_prompt: Option<crate::lua_vm::PendingPermissionRequest>,
    /// ed-12: buffer id whose file changed on disk while the buffer is dirty.
    reload_prompt: Option<usize>,
    /// ssh-02: (terminal id, clipboard text) awaiting a multi-line paste
    /// confirmation before it is sent to the shell.
    paste_prompt: Option<(usize, String)>,
    /// ed-15b2: a planned Replace in Files awaiting its [y/N] answer; the
    /// plan is boxed so no dialog pays for it unless one is open.
    replace_prompt: Option<Box<ReplacePrompt>>,
    /// ed-16b2: a counted sidebar Delete awaiting its [y/N] answer — the
    /// plan (count + total size + target path) is what the body shows.
    tree_delete_prompt: Option<Box<editor::treeops::DeletePlan>>,
    /// Default confirmation prompt when closing a Workarea TUI tab whose plugin
    /// did not handle `on_close_request` (and did not opt out via `confirm_close = false`).
    workarea_close_prompt: Option<(usize, String)>,
    progress: Option<f32>,
    /// m2-05: the F1 context help dialog. Unlike the prompts above it has no
    /// answer to deliver - and while it is open it owns the keyboard even
    /// over an embedded popup TUI, which would otherwise swallow its keys.
    help_dialog: bool,
}

impl ModalDialog {
    fn new(title: impl Into<String>, body: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            body: body.into(),
            sel_anchor: None,
            sel_cursor: None,
            scroll_y: 0.0,
            copied_feedback: false,
            close_action: None,
            update_prompt_tag: None,
            permission_prompt: None,
            reload_prompt: None,
            paste_prompt: None,
            replace_prompt: None,
            tree_delete_prompt: None,
            workarea_close_prompt: None,
            progress: None,
            help_dialog: false,
        }
    }

    /// ed-15b2: the destructive-op confirm for Replace in Files. The body is
    /// the engine's own confirm text (count + size + target) plus the
    /// affected-file list; answering No writes nothing.
    fn replace_confirm(
        plan: editor::find_files::ReplacePlan,
        opts: editor::find_files::FindOptions,
        replacement: String,
        target: String,
    ) -> Self {
        let body = format!(
            "{}\n\n{}\n\nEnter/Replace writes the files. Esc/Cancel changes nothing.",
            plan.confirm_text(&target),
            plan.file_list_text(6)
        );
        Self {
            replace_prompt: Some(Box::new(ReplacePrompt { plan, opts, replacement })),
            ..Self::new("Replace in Files", body)
        }
    }

    /// ed-16b2: the destructive-op confirm for a sidebar Delete. The body is
    /// the plan's own confirm text (count + total size + target path), the
    /// same [y/N] shape as Replace in Files; answering No writes nothing.
    fn tree_delete_confirm(plan: editor::treeops::DeletePlan) -> Self {
        let body = format!(
            "{}\n\nEnter/Delete removes the files from disk. Esc/Cancel changes nothing.",
            plan.confirm_text()
        );
        Self {
            tree_delete_prompt: Some(Box::new(plan)),
            ..Self::new("Delete", body)
        }
    }

    /// m2-05: The F1 context help dialog. Title/body come from the m2-02
    /// keybinding table (`crate::keymap::help_dialog_for`), never from here.
    fn context_help(title: impl Into<String>, body: impl Into<String>) -> Self {
        Self { help_dialog: true, ..Self::new(title, body) }
    }

    fn confirm_workarea_close(tab_idx: usize, title: &str) -> Self {
        Self {
            workarea_close_prompt: Some((tab_idx, title.to_string())),
            ..Self::new(
                "Close Tab",
                format!(
                    "Close '{title}'?\n\n[Y / Enter] Close   |   [N / Esc] Cancel"
                ),
            )
        }
    }

    fn confirm_close(
        title: impl Into<String>,
        body: impl Into<String>,
        action: PendingCloseAction,
    ) -> Self {
        Self {
            title: title.into(),
            body: body.into(),
            sel_anchor: None,
            sel_cursor: None,
            scroll_y: 0.0,
            copied_feedback: false,
            close_action: Some(action),
            update_prompt_tag: None,
            permission_prompt: None,
            reload_prompt: None,
            paste_prompt: None,
            replace_prompt: None,
            tree_delete_prompt: None,
            workarea_close_prompt: None,
            progress: None,
            help_dialog: false,
        }
    }

    /// ed-12: The active dirty buffer's file changed on disk. Reload discards
    /// the user's edits, so it is always an explicit [y/N] decision.
    fn confirm_reload(buffer_id: usize, title: &str, gone: bool) -> Self {
        let what = if gone { "was deleted from disk" } else { "changed on disk" };
        Self {
            title: "File Changed on Disk".to_string(),
            body: format!(
                "'{title}' {what} while you have unsaved edits.\n\n[Y / Enter] Reload from disk (discards your edits)   |   [N / Esc] Keep my version"
            ),
            sel_anchor: None,
            sel_cursor: None,
            scroll_y: 0.0,
            copied_feedback: false,
            close_action: None,
            update_prompt_tag: None,
            permission_prompt: None,
            reload_prompt: Some(buffer_id),
            paste_prompt: None,
            replace_prompt: None,
            tree_delete_prompt: None,
            workarea_close_prompt: None,
            progress: None,
            help_dialog: false,
        }
    }

    /// ssh-02: A multi-line clipboard clip is about to be pasted into a
    /// terminal. Embedded newlines run like Enter keypresses, so the whole
    /// clip is only sent after an explicit [y/N] decision.
    fn confirm_paste(term_id: usize, text: &str) -> Self {
        Self {
            title: "Paste into Terminal".to_string(),
            body: terminal::paste_confirm_text(text),
            sel_anchor: None,
            sel_cursor: None,
            scroll_y: 0.0,
            copied_feedback: false,
            close_action: None,
            update_prompt_tag: None,
            permission_prompt: None,
            reload_prompt: None,
            paste_prompt: Some((term_id, text.to_string())),
            replace_prompt: None,
            tree_delete_prompt: None,
            workarea_close_prompt: None,
            progress: None,
            help_dialog: false,
        }
    }

    fn confirm_plugin_permission(req: crate::lua_vm::PendingPermissionRequest) -> Self {
        let mut perms = Vec::new();
        if req.permissions.ffi {
            perms.push("ffi (native C memory/library access)");
        }
        if req.permissions.process {
            perms.push("process (os.execute / io.popen shell execution)");
        }
        if req.permissions.net {
            perms.push("net (network connections)");
        }
        if req.permissions.fs {
            perms.push("fs (filesystem access)");
        }
        let body = format!(
            "Installed plugin '{}' (v{}) requests high-risk permissions:\n\n  - {}\n\nAllow this plugin to activate? Your choice will be remembered in plugins/local/permission_approvals.moon.",
            req.plugin_id,
            req.version,
            perms.join("\n  - ")
        );
        Self {
            title: format!("Plugin Permission Request: {}", req.plugin_id),
            body,
            sel_anchor: None,
            sel_cursor: None,
            scroll_y: 0.0,
            copied_feedback: false,
            close_action: None,
            update_prompt_tag: None,
            permission_prompt: Some(req),
            reload_prompt: None,
            paste_prompt: None,
            replace_prompt: None,
            tree_delete_prompt: None,
            workarea_close_prompt: None,
            progress: None,
            help_dialog: false,
        }
    }

    fn update_prompt(tag: &str, current: &str) -> Self {
        Self {
            title: "Update Available".to_string(),
            body: format!(
                "A new version of pyro is available!\n\nCurrent : v{current}\nLatest  : {tag}\n\nClick [Update Now] to download and restart automatically."
            ),
            sel_anchor: None,
            sel_cursor: None,
            scroll_y: 0.0,
            copied_feedback: false,
            close_action: None,
            update_prompt_tag: Some(tag.to_string()),
            permission_prompt: None,
            reload_prompt: None,
            paste_prompt: None,
            replace_prompt: None,
            tree_delete_prompt: None,
            workarea_close_prompt: None,
            progress: None,
            help_dialog: false,
        }
    }

    fn update_progress(tag: &str) -> Self {
        Self::progress_modal(format!("Updating pyro to {tag}"), "Preparing download...")
    }

    fn progress_modal(title: impl Into<String>, body: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            body: body.into(),
            sel_anchor: None,
            sel_cursor: None,
            scroll_y: 0.0,
            copied_feedback: false,
            close_action: None,
            update_prompt_tag: None,
            permission_prompt: None,
            reload_prompt: None,
            paste_prompt: None,
            replace_prompt: None,
            tree_delete_prompt: None,
            workarea_close_prompt: None,
            progress: Some(0.0),
            help_dialog: false,
        }
    }

    fn selection_range(&self) -> Option<(usize, usize)> {
        let a = self.sel_anchor?;
        let c = self.sel_cursor?;
        if a == c {
            None
        } else {
            Some((a.min(c).min(self.body.len()), a.max(c).min(self.body.len())))
        }
    }

    fn copy_to_clipboard(&mut self, clipboard: &clipboard::AppClipboard) {
        let text = if let Some((s, e)) = self.selection_range() {
            &self.body[s..e]
        } else {
            self.body.as_str()
        };
        if clipboard.set_text(text).is_ok() {
            self.copied_feedback = true;
        }
    }
}

#[inline]
fn modal_box_dims(logical_w: f32, logical_h: f32) -> (f32, f32) {
    let box_w = 560.0_f32.min(logical_w - 40.0).max(240.0);
    let box_h = 280.0_f32.min(logical_h - 80.0).max(180.0);
    (box_w, box_h)
}

/// Horizontal padding the modal body text buffer subtracts from the dialog box
/// width when laying out (mirrors `box_w - 32.0` in the draw path).
const MODAL_BODY_H_PADDING: f32 = 32.0;
/// Conservative monospace advance for modal body text: Fira Code at the 14px
/// buffer metrics measures 8.4px per cell; rounded up to cover font-fallback
/// slacks when deciding whether a tabular body fits without wrapping.
const MODAL_MONO_CHAR_PX: f32 = 9.0;

/// Usable width (logical px) for a modal body at the given window width.
#[inline]
fn modal_body_avail_w(logical_w: f32) -> f32 {
    let (box_w, _box_h) = modal_box_dims(logical_w, logical_w);
    (box_w - MODAL_BODY_H_PADDING).max(0.0)
}

/// One row of the "Package: List Installed Plugins" table.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PluginListRow {
    name: String,
    version: String,
    origin: String,
    state: String,
    perms: String,
}

impl PluginListRow {
    fn cells(&self) -> [&str; 5] {
        [
            self.name.as_str(),
            self.version.as_str(),
            self.origin.as_str(),
            self.state.as_str(),
            self.perms.as_str(),
        ]
    }
}

/// Per-column widths sized to content: max(header len, longest value len) per
/// column, so the table never carries fixed padding beyond what the data needs.
fn plugin_table_widths(rows: &[PluginListRow]) -> [usize; 5] {
    let mut w = ["Name", "Version", "Origin", "State", "Permissions"].map(|h| h.chars().count());
    for r in rows {
        for (i, c) in r.cells().iter().enumerate() {
            w[i] = w[i].max(c.chars().count());
        }
    }
    w
}

/// Longest rendered line (in monospace cells) for a content-sized table:
/// column widths plus the four " | " separators between the five columns.
fn plugin_table_line_cols(rows: &[PluginListRow]) -> usize {
    plugin_table_widths(rows).iter().sum::<usize>() + 3 * 4
}

/// Renders a pipe-delimited table whose columns align under monospace font.
/// The trailing Permissions column is never padded and the separator line has
/// no dashes beyond the widest permissions value.
fn format_plugin_table(rows: &[PluginListRow]) -> String {
    let w = plugin_table_widths(rows);
    let mut lines = Vec::with_capacity(rows.len() + 2);
    lines.push(format!(
        "{:<w0$} | {:<w1$} | {:<w2$} | {:<w3$} | {}",
        "Name",
        "Version",
        "Origin",
        "State",
        "Permissions",
        w0 = w[0],
        w1 = w[1],
        w2 = w[2],
        w3 = w[3]
    ));
    lines.push(format!(
        "{}-+-{}-+-{}-+-{}-+-{}",
        "-".repeat(w[0]),
        "-".repeat(w[1]),
        "-".repeat(w[2]),
        "-".repeat(w[3]),
        "-".repeat(w[4])
    ));
    for r in rows {
        lines.push(format!(
            "{:<w0$} | {:<w1$} | {:<w2$} | {:<w3$} | {}",
            r.name,
            r.version,
            r.origin,
            r.state,
            r.perms,
            w0 = w[0],
            w1 = w[1],
            w2 = w[2],
            w3 = w[3]
        ));
    }
    lines.join("\n")
}

/// True when every table line fits the modal body without the text buffer
/// wrapping mid-table (uses a conservative monospace cell width).
fn plugin_table_fits(rows: &[PluginListRow], avail_px: f32) -> bool {
    (plugin_table_line_cols(rows) as f32) * MODAL_MONO_CHAR_PX <= avail_px
}

/// Width-safe fallback used when the table cannot fit: one key/value block per
/// plugin so narrow windows wrap prose, never table columns.
fn format_plugin_blocks(rows: &[PluginListRow]) -> String {
    rows.iter()
        .map(|r| {
            format!(
                "{}\n  version: {}\n  origin: {}\n  state: {}\n  permissions: {}",
                r.name, r.version, r.origin, r.state, r.perms
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn line_byte_offsets(s: &str) -> Vec<usize> {
    let mut offsets = vec![0];
    for (i, b) in s.bytes().enumerate() {
        if b == b'\n' {
            offsets.push(i + 1);
        }
    }
    offsets
}

fn find_url_at_byte(body: &str, byte_idx: usize) -> Option<&str> {
    let mut search = 0_usize;
    loop {
        let next_https = body[search..].find("https://").map(|o| (o, 8));
        let next_http = body[search..].find("http://").map(|o| (o, 7));
        let (rel, scheme_len) = match (next_https, next_http) {
            (Some(a), Some(b)) => {
                if a.0 <= b.0 {
                    a
                } else {
                    b
                }
            }
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => break,
        };
        let start = search + rel;
        let rest = &body[start..];
        let end_rel = rest
            .find(|c: char| c.is_whitespace() || matches!(c, ')' | ']' | '>' | '"' | '\''))
            .unwrap_or(rest.len());
        let end = start + end_rel;
        if byte_idx >= start && byte_idx <= end {
            return Some(&body[start..end]);
        }
        search = end.max(start + scheme_len);
    }
    None
}

fn open_url_in_browser(url: &str) {
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", "", url])
        .spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
}

fn parse_semver_tuple(v: &str) -> Option<(u64, u64, u64)> {
    let clean = v.trim().trim_start_matches(['v', 'V']);
    let core = clean.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    Some((major, minor, patch))
}

fn is_newer_version(latest: &str, current: &str) -> bool {
    match (parse_semver_tuple(latest), parse_semver_tuple(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

fn extract_release_tag_from_headers(headers: &str) -> Option<String> {
    for line in headers.lines() {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("location") {
                if let Some(pos) = v.rfind("/releases/tag/") {
                    let tag = v[pos + "/releases/tag/".len()..].trim();
                    if !tag.is_empty() {
                        return Some(tag.to_string());
                    }
                }
            }
        }
    }
    None
}

fn hidden_command(program: &str) -> std::process::Command {
    let mut cmd = std::process::Command::new(program);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    #[cfg(not(target_os = "windows"))]
    let _ = &mut cmd;
    cmd
}

fn fetch_latest_release_tag() -> Option<String> {
    let mut cmd = hidden_command("curl");
    cmd.args([
        "-sI",
        "--max-time",
        "5",
        "https://github.com/movablecode/pyro/releases/latest",
    ]);
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let headers = String::from_utf8_lossy(&out.stdout);
    extract_release_tag_from_headers(&headers)
}

fn extract_content_length_from_headers(headers: &str) -> Option<u64> {
    let mut found = None;
    for line in headers.lines() {
        let lower = line.trim().to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("content-length:") {
            if let Ok(len) = rest.trim().parse::<u64>() {
                if len > 0 {
                    found = Some(len);
                }
            }
        }
    }
    found
}

fn release_asset_info(tag: &str) -> (&'static str, &'static str, String) {
    let label = if cfg!(target_os = "windows") {
        "windows-x86_64"
    } else if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") {
            "macos-arm64"
        } else {
            "macos-x86_64"
        }
    } else {
        "linux-x86_64"
    };
    let (ext, bin_name) = if cfg!(target_os = "windows") {
        ("zip", "pyro.exe")
    } else {
        ("tar.gz", "pyro")
    };
    let url = format!(
        "https://github.com/movablecode/pyro/releases/download/{tag}/pyro-{tag}-{label}.{ext}"
    );
    (ext, bin_name, url)
}

fn hit_test_modal_body(buf: &TextBuffer, body: &str, body_x: f32, body_y: f32, lx: f32, ly: f32) -> usize {
    let line_starts = line_byte_offsets(body);
    let rel_y = (ly - body_y).max(0.0);
    let target_x = (lx - body_x).max(0.0);
    let mut last_byte = body.len();
    for run in buf.layout_runs() {
        let base = *line_starts.get(run.line_i).unwrap_or(&body.len());
        let mut best_in_line = run.glyphs.first().map(|g| g.start).unwrap_or(0);
        if rel_y <= run.line_top + run.line_height {
            for g in run.glyphs.iter() {
                if target_x < g.x + g.w * 0.5 {
                    return (base + g.start).min(body.len());
                }
                best_in_line = g.end;
            }
            return (base + best_in_line).min(body.len());
        }
        if let Some(last_g) = run.glyphs.last() {
            last_byte = (base + last_g.end).min(body.len());
        }
    }
    last_byte
}

/// ed-16b2: floating menu opened by right-clicking a sidebar row. `entries`
/// comes from the pure `sidebar_context_entries` decision; `target` is the
/// row's path every action works on.
struct SidebarContextMenu {
    x: f32,
    y: f32,
    target: PathBuf,
    entries: Vec<&'static str>,
}

enum FloatingMenuEntry {
    Item(&'static str),
    Separator,
}

struct TabFloatingMenu {
    x: f32,
    y: f32,
    tab_idx: usize,
}

struct EditorFloatingMenu {
    x: f32,
    y: f32,
}

const TAB_FM_W: f32 = 204.0;
const EDITOR_FM_W: f32 = 184.0;
const FM_SEP_H: f32 = 9.0;

const TAB_FM_ENTRIES: &[FloatingMenuEntry] = &[
    FloatingMenuEntry::Item("New File"),
    FloatingMenuEntry::Item("Reopen Closed Tab"),
    FloatingMenuEntry::Separator,
    FloatingMenuEntry::Item("Close"),
    FloatingMenuEntry::Item("Close Other Tabs"),
    FloatingMenuEntry::Item("Close Tabs to the Right"),
    FloatingMenuEntry::Separator,
    FloatingMenuEntry::Item("Save"),
    FloatingMenuEntry::Item("Save As ..."),
    FloatingMenuEntry::Item("Copy File Path"),
    FloatingMenuEntry::Separator,
    FloatingMenuEntry::Item("Rename Tab..."),
];

const EDITOR_FM_ENTRIES: &[FloatingMenuEntry] = &[
    FloatingMenuEntry::Item("Cut"),
    FloatingMenuEntry::Item("Copy"),
    FloatingMenuEntry::Item("Paste"),
    FloatingMenuEntry::Separator,
    FloatingMenuEntry::Item("Select All"),
    FloatingMenuEntry::Item("Split into Lines"),
    FloatingMenuEntry::Item("Toggle Comment"),
    FloatingMenuEntry::Item("Duplicate Line"),
    FloatingMenuEntry::Separator,
    FloatingMenuEntry::Item("Upper Case"),
    FloatingMenuEntry::Item("Lower Case"),
    FloatingMenuEntry::Separator,
    FloatingMenuEntry::Item("Find..."),
    FloatingMenuEntry::Item("Command Palette..."),
];

fn floating_menu_layout(
    x: f32,
    y: f32,
    w: f32,
    entries: &[FloatingMenuEntry],
    logical_w: f32,
    logical_h: f32,
) -> (f32, f32, f32, Vec<f32>, Vec<f32>, Vec<&'static str>) {
    let ch: f32 = entries
        .iter()
        .map(|e| match e {
            FloatingMenuEntry::Item(_) => DROPDOWN_ITEM_HEIGHT,
            FloatingMenuEntry::Separator => FM_SEP_H,
        })
        .sum();
    let cx = x.min((logical_w - w - 4.0).max(0.0));
    let cy = y.min((logical_h - ch - 4.0).max(0.0));
    let mut row_ys = Vec::new();
    let mut sep_ys = Vec::new();
    let mut labels = Vec::new();
    let mut cur_y = cy;
    for entry in entries {
        match entry {
            FloatingMenuEntry::Item(label) => {
                row_ys.push(cur_y);
                labels.push(*label);
                cur_y += DROPDOWN_ITEM_HEIGHT;
            }
            FloatingMenuEntry::Separator => {
                sep_ys.push(cur_y + (FM_SEP_H * 0.5).floor());
                cur_y += FM_SEP_H;
            }
        }
    }
    (cx, cy, ch, row_ys, sep_ys, labels)
}

fn hit_floating_menu_item(
    x: f32,
    y: f32,
    w: f32,
    entries: &[FloatingMenuEntry],
    logical_w: f32,
    logical_h: f32,
    lx: f32,
    ly: f32,
) -> Option<usize> {
    let (cx, _, _, row_ys, _, _) = floating_menu_layout(x, y, w, entries, logical_w, logical_h);
    if lx < cx || lx > cx + w {
        return None;
    }
    row_ys
        .iter()
        .position(|&ry| ly >= ry && ly < ry + DROPDOWN_ITEM_HEIGHT)
}

#[derive(Clone)]
struct PaletteItem {
    id: String,
    label: String,
}

fn fuzzy_score(query: &str, target: &str) -> Option<i32> {
    let mut q_iter = query.chars().map(|c| c.to_ascii_lowercase());
    let Some(mut q_cur) = q_iter.next() else {
        return Some(0);
    };
    let mut qi_done = false;
    let mut score = 0_i32;
    let mut prev_match: Option<usize> = None;
    let mut prev_tc = '\0';
    let mut t_len = 0_usize;
    for (ti, tc_raw) in target.chars().enumerate() {
        t_len = ti + 1;
        let tc = tc_raw.to_ascii_lowercase();
        if !qi_done && tc == q_cur {
            score += 10;
            if let Some(pm) = prev_match {
                if ti == pm + 1 {
                    score += 15; // consecutive match bonus
                }
            }
            if ti == 0 || matches!(prev_tc, '/' | '\\' | '_' | '-' | '.' | ' ' | ':') {
                score += 12; // boundary match bonus
            }
            prev_match = Some(ti);
            match q_iter.next() {
                Some(next_q) => q_cur = next_q,
                None => qi_done = true,
            }
        }
        prev_tc = tc;
    }
    if qi_done {
        Some(score - (t_len as i32 / 4))
    } else {
        None
    }
}

/// ed-14: Ctrl+P recency boost: rank 0 (most recently opened) gets the
/// largest bonus, dropping to 0 outside the window. The step (1000) dwarfs
/// any fuzzy score a path difference can produce, so the recent files
/// occupy the top slots in MRU order; files not in the recent list compete
/// on fuzzy score alone.
fn recency_bonus(recent_rank: Option<usize>) -> i32 {
    recent_rank
        .filter(|r| *r < 8)
        .map(|r| (8 - r as i32) * 1000)
        .unwrap_or(0)
}

/// ed-14: Score one Ctrl+P file candidate: fuzzy match plus the recency
/// boost. Recency never bypasses matching — a recent file that does not
/// match the query is still dropped.
fn file_open_score(query: &str, target: &str, recent_rank: Option<usize>) -> Option<i32> {
    fuzzy_score(query, target).map(|s| s + recency_bonus(recent_rank))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PaletteMode {
    Commands,
    Files,
    Symbols,
    ColorSchemes,
    UiThemes,
    RenameTab(usize),
    FindInFiles,
    /// ed-15b2: same live results list as FindInFiles, but Enter starts the
    /// Replace in Files flow instead of jumping to a hit.
    ReplaceInFiles,
    /// ed-15b2: second step of the Replace in Files flow — type the
    /// replacement text; Enter plans the replace and opens the confirm modal.
    ReplaceWith,
    /// ed-16b2: plain name prompt for sidebar tree ops (New File / New
    /// Folder / Rename); the header carries the question, Enter applies.
    TreeName,
    BusGrants,
    PackageInstall,
    PackageUpdate,
    PackageRemove,
    PackageOpenPlugin,
    PackagePluginCommands,
}

struct CommandPalette {
    query: String,
    selected: usize,
    mode: PaletteMode,
    all_items: Vec<PaletteItem>,
    filtered: Vec<PaletteItem>,
    /// ed-14: MRU snapshot (separator-normalized paths, most-recent first),
    /// set for Files mode; ranks matching/passed files up.
    recent: Vec<String>,
    /// ed-15b2: extra prompt text. For Find/Replace-in-Files it carries the
    /// results header ("12 hits in 3 files"); for ReplaceWith it is the
    /// prompt itself ("Replace "foo" with: ").
    header: Option<String>,
}

fn parse_goto_file_query(raw: &str) -> (&str, Option<usize>) {
    let q = raw.trim();
    if let Some((left, right)) = q.rsplit_once(':') {
        let right = right.trim();
        if !right.is_empty() && right.chars().all(|c| c.is_ascii_digit()) {
            if let Ok(line_1) = right.parse::<usize>() {
                return (left.trim(), Some(line_1));
            }
        }
    }
    (q, None)
}

impl CommandPalette {
    fn new(all_items: Vec<PaletteItem>, mode: PaletteMode) -> Self {
        let filtered = all_items.clone();
        Self {
            query: String::new(),
            selected: 0,
            mode,
            all_items,
            filtered,
            recent: Vec::new(),
            header: None,
        }
    }

    /// ed-14: Attach the MRU list for Files-mode ranking.
    fn with_recent(mut self, recent: Vec<String>) -> Self {
        self.recent = recent;
        self
    }

    /// ed-14: Position of a palette item id in the MRU list (0 = newest).
    fn recent_rank(&self, id: &str) -> Option<usize> {
        let key = id.replace('\\', "/");
        self.recent.iter().position(|p| p == &key)
    }

    fn refilter(&mut self) {
        let raw_q = self.query.trim();
        // ReplaceWith carries its prompt in `header`; keep it while filtering.
        if self.mode != PaletteMode::ReplaceWith && self.mode != PaletteMode::TreeName {
            self.header = None;
        }
        if self.mode == PaletteMode::FindInFiles || self.mode == PaletteMode::ReplaceInFiles {
            let (items, header) = search_files_for_query(&self.all_items, raw_q, 120);
            self.filtered = items;
            self.header = header;
            if self.selected >= self.filtered.len() {
                self.selected = 0;
            }
            return;
        }
        let q = if self.mode == PaletteMode::Files {
            parse_goto_file_query(raw_q).0
        } else {
            raw_q
        };
        if q.is_empty() {
            let mut items = self.all_items.clone();
            if self.mode == PaletteMode::Files {
                // ed-14: with no query yet, show recent files on top; the
                // stable sort keeps alphabetical order within each rank.
                items.sort_by_key(|item| {
                    self.recent_rank(&item.id).map_or(u32::MAX, |r| r as u32)
                });
            }
            self.filtered = items;
        } else {
            let mut scored: Vec<(i32, &PaletteItem)> = self
                .all_items
                .iter()
                .filter_map(|item| {
                    let s_label = if self.mode == PaletteMode::Files {
                        // ed-14: recently opened files rank up.
                        file_open_score(q, &item.label, self.recent_rank(&item.id))
                    } else {
                        fuzzy_score(q, &item.label)
                    };
                    let s_id = if self.mode != PaletteMode::Commands {
                        None
                    } else {
                        fuzzy_score(q, &item.id)
                    };
                    match (s_label, s_id) {
                        (Some(a), Some(b)) => Some((a.max(b), item)),
                        (Some(a), None) => Some((a, item)),
                        (None, Some(b)) => Some((b, item)),
                        (None, None) => None,
                    }
                })
                .collect();
            scored.sort_by(|a, b| b.0.cmp(&a.0));
            self.filtered = scored.into_iter().map(|(_, item)| item.clone()).collect();
        }
        if self.selected >= self.filtered.len() {
            self.selected = 0;
        }
    }
}

/// ed-15a: thin adapter over the pure find-in-files engine — the palette
/// already holds the project file list, so this maps it to (rel, path)
/// pairs, runs a case-insensitive literal scan, and turns `Hit`s back into
/// palette rows (`id = path|line`, label `rel:line: snippet`).
fn search_files_for_query(
    files: &[PaletteItem],
    raw_q: &str,
    max_hits: usize,
) -> (Vec<PaletteItem>, Option<String>) {
    let q = raw_q.trim();
    if q.len() < 2 {
        return (Vec::new(), None);
    }
    let list: Vec<(String, std::path::PathBuf)> = files
        .iter()
        .map(|item| (item.label.clone(), std::path::PathBuf::from(&item.id)))
        .collect();
    let opts = editor::find_files::FindOptions {
        max_results: max_hits,
        ..editor::find_files::FindOptions::literal(q)
    };
    let results = editor::find_files::search_files(&list, &opts);
    // ed-15b2: the engine's counts become the results header shown next to
    // the input ("12 hits in 3 files"); truncation and bad regex surface
    // there too, so the list can never be mistaken for the whole picture.
    let mut header = results.summary_text();
    if results.truncated {
        header.push_str(" (more matches — refine)");
    }
    let items = results
        .hits
        .into_iter()
        .map(|h| PaletteItem {
            id: format!("{}|{}", h.path.display(), h.line),
            label: format!(
                "{}:{}: {}",
                h.rel_path,
                h.line,
                h.snippet.chars().take(72).collect::<String>()
            ),
        })
        .collect();
    (items, Some(header))
}

/// ed-15b2: which open buffers silently reload after Replace in Files rewrote
/// files on disk — clean buffers holding one of the written paths, never a
/// dirty one (unsaved user work always wins; the ed-12 focus sweep still
/// offers Reload/Keep Mine for those). Path matching is exact, so a path
/// spelling mismatch is a safe no-op rather than a wrong reload.
fn should_reload_after_replace(
    dirty: bool,
    buffer_path: Option<&std::path::Path>,
    written: &[std::path::PathBuf],
) -> bool {
    !dirty && matches!(buffer_path, Some(p) if written.iter().any(|w| w == p))
}

/// ed-15b2: post-apply summary dialog body, split from the side-effecting
/// apply path so the wording decisions are testable without touching files.
fn replace_summary_body(summary: &editor::find_files::ApplySummary, reloaded: usize) -> String {
    let mut body = summary.status_text();
    if summary.files_skipped > 0 {
        body.push_str(&format!(
            "\n{} file(s) skipped (changed since planning).",
            summary.files_skipped
        ));
    }
    if summary.files_errored > 0 {
        body.push_str(&format!("\n{} file(s) could not be written.", summary.files_errored));
    }
    if summary.files_changed > 0 {
        body.push_str(&format!(
            "\n{reloaded} open buffer(s) reloaded from disk; buffers with unsaved edits keep their text."
        ));
    }
    body
}

/// ed-16b2: the sidebar row operations wired to the ed-16b1 model.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TreeOp {
    NewFile,
    NewFolder,
    Rename,
}

/// ed-16b2: the operation waiting for a name in the palette prompt (the
/// palette itself only knows how to collect text; this says what to do with
/// it). `target` is the folder a new entry lands in, or the entry to rename.
struct TreePrompt {
    op: TreeOp,
    target: std::path::PathBuf,
}

/// ed-16b2: which items the sidebar context menu carries for a row — pure so
/// a test pins the content matrix. Directories own the New entries (a file
/// row has no folder to create in), every row renames and deletes, and only
/// project ROOT folders offer Remove Folder (they leave the project that way,
/// never from disk — the model refuses to plan-delete them anyway).
fn sidebar_context_entries(is_dir: bool, is_root: bool) -> Vec<&'static str> {
    let mut entries = Vec::new();
    if is_dir {
        entries.push("New File");
        entries.push("New Folder");
    }
    entries.push("Rename...");
    entries.push("Delete...");
    // Remove Folder is a project-level workspace action; a file row can
    // never be one, even if a caller ever passes a weird (file, root) pair.
    if is_dir && is_root {
        entries.push("Remove Folder");
    }
    entries
}

/// ed-16b2: the name-prompt header. Rename quotes the old name so the prompt
/// still makes sense while its prefilled text is being edited.
fn tree_prompt_header(op: TreeOp, old_name: Option<&str>) -> String {
    match op {
        TreeOp::NewFile => "New file name: ".to_string(),
        TreeOp::NewFolder => "New folder name: ".to_string(),
        TreeOp::Rename => match old_name {
            Some(old) => format!("Rename {old:?} to: "),
            None => "Rename to: ".to_string(),
        },
    }
}

/// ed-16b2: dialog title for a failed tree op (model errors surface verbatim
/// in the body: "x already exists.", "Project folders are removed with ...")
fn tree_op_title(op: TreeOp) -> &'static str {
    match op {
        TreeOp::NewFile => "New File",
        TreeOp::NewFolder => "New Folder",
        TreeOp::Rename => "Rename",
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SearchMode {
    Find,
    Replace,
    GotoLine,
}

struct SearchBar {
    mode: SearchMode,
    query: String,
    replace_query: String,
    focus_replace: bool,
    case_sensitive: bool,
    whole_word: bool,
    regex: bool,
    status_note: String,
    match_pos: (usize, usize),
}

/// ed-19b: the caret-anchored autocomplete popup rendering the ed-19a model.
/// The anchor records the caret the candidate list was built for, so any
/// caret/buffer move the popup did not handle itself (mouse click, command,
/// tab switch) dismisses it before it is drawn.
/// Single source of truth for the floating UI layer drawn above the editor,
/// terminal, and Workarea TUI tab. Variants are listed top-to-bottom matching
/// the exact paint order in `GpuState::render`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TopOverlay {
    /// Popup TUI rendered as an in-window overlay (painted after
    /// `overlay_rects_scaled` / `overlay_draws`, unless a help modal is open).
    PopupTui,
    Palette,
    SearchBar,
    Modal,
    ContextMenu,
    TabFloatingMenu,
    EditorFloatingMenu,
    /// Collapsed root menu (`≡`) when the menu bar is hidden; may also host
    /// `open_menu` and `plugins_submenu_open`.
    CollapsedMenu,
    /// Top menu bar dropdown (`open_menu`); may also host
    /// `plugins_submenu_open`.
    OpenMenu,
    /// Caret-anchored autocomplete popup (`completion`).
    Completion,
}

#[allow(clippy::too_many_arguments)]
fn active_top_overlay(
    tui_overlay: bool,
    palette: bool,
    search_bar: bool,
    modal: bool,
    context_menu: bool,
    tab_fm: bool,
    editor_fm: bool,
    collapsed_menu_open: bool,
    show_menu_bar: bool,
    open_menu: bool,
    completion: bool,
) -> Option<TopOverlay> {
    if tui_overlay {
        Some(TopOverlay::PopupTui)
    } else if palette {
        Some(TopOverlay::Palette)
    } else if search_bar {
        Some(TopOverlay::SearchBar)
    } else if modal {
        Some(TopOverlay::Modal)
    } else if context_menu {
        Some(TopOverlay::ContextMenu)
    } else if tab_fm {
        Some(TopOverlay::TabFloatingMenu)
    } else if editor_fm {
        Some(TopOverlay::EditorFloatingMenu)
    } else if !show_menu_bar && collapsed_menu_open {
        Some(TopOverlay::CollapsedMenu)
    } else if open_menu {
        Some(TopOverlay::OpenMenu)
    } else if completion {
        Some(TopOverlay::Completion)
    } else {
        None
    }
}

struct CompletionPopup {
    prefix: String,
    candidates: Vec<editor::autocomplete::Candidate>,
    selected: usize,
    anchor_buf: usize,
    anchor_line: usize,
    anchor_col: usize,
}

/// ed-10 hot exit: minimum gap between throttled session snapshots.
const HOT_EXIT_DEBOUNCE_MS: u128 = 2000;

/// Pure decision for the hot-exit persistence tick (unit-tested): persist
/// when the workspace `session_stamp` differs from the last persisted one
/// AND no save has happened yet (`elapsed_ms == None`) or the debounce
/// window has elapsed since the previous save.
fn hot_exit_due(current: u64, saved: u64, elapsed_ms: Option<u128>) -> bool {
    if current == saved {
        return false;
    }
    match elapsed_ms {
        None => true,
        Some(ms) => ms >= HOT_EXIT_DEBOUNCE_MS,
    }
}

#[derive(Clone, Debug)]
struct DebugOutputTab {
    title: String,
    start_seq: u64,
    last_seq: u64,
    /// `false` while showing the "(Waiting for output...)" placeholder before first real line.
    has_entries: bool,
}

struct PyroApp {
    window: Option<Arc<Window>>,
    /// bug-01: the one app-lifetime system clipboard (see `clipboard.rs`).
    clipboard: Rc<clipboard::AppClipboard>,
    gpu: Option<GpuState>,
    workspace: Rc<RefCell<Workspace>>,
    /// ed-10 hot exit: `Workspace::session_stamp` of the last session file
    /// written and when that write happened (throttle for periodic persists).
    hot_exit_saved_stamp: Cell<u64>,
    hot_exit_last_save: RefCell<Option<std::time::Instant>>,
    /// win-01a: latest window snapshot (normal rect survives maximized),
    /// the geometry last written to `pyro_window.moon`, when the last
    /// move/resize landed (debounce), and the last outer position reported
    /// by the WM (Wayland never reports one; X11 sends Moved events).
    win_geom_pending: RefCell<Option<WindowGeometry>>,
    win_geom_saved: RefCell<Option<WindowGeometry>>,
    win_geom_last_event: RefCell<Option<std::time::Instant>>,
    win_geom_last_pos: RefCell<Option<(i32, i32)>>,
    lua_vm: LuaVm,
    config: Rc<RefCell<PyroConfig>>,
    reload_syntax_flag: Rc<Cell<bool>>,
    key_bindings: HashMap<String, String>,
    chord_prefixes: std::collections::HashSet<String>,
    pending_chord: Option<String>,
    modifiers: ModifiersState,
    ime_preedit: String,
    cursor_pos: (f32, f32),
    mouse_dragging: bool,
    column_drag_anchor: Option<(usize, usize)>,
    modal_dragging: bool,
    scrollbar_dragging: bool,
    sidebar_scroll_y: f32,
    /// ed-17b1: split view (layout + per-pane carets/scroll) over the
    /// active buffer; None = the usual single editor pane. The Buffer always
    /// holds the ACTIVE pane's live caret/scroll - switching panes captures
    /// the outgoing view and applies the incoming one (ed-17a model). Only
    /// one split view exists at a time; it is dropped when its buffer is no
    /// longer the active tab. Divider rendering here; full per-pane text
    /// rendering, mouse focus and chords are ed-17b2.
    split_views: Option<editor::split::SplitViews>,
    /// ed-17b2b: index (into SplitLayout::dividers for the current
    /// container) of the divider held down for drag-resize; None = idle.
    split_drag_divider: Option<usize>,
    selected_sidebar_idx: Option<usize>,
    last_sidebar_click: Option<(usize, std::time::Instant)>,
    /// ed-16a2: the sidebar owns the keyboard while focused (arrows /
    /// Enter / Esc); entered by clicking a row or the Focus Sidebar
    /// command, left with Esc or any click outside the sidebar.
    sidebar_focused: bool,
    /// ed-16a2: (active tab, file path) when the sidebar reveal was last
    /// synced — tab switches re-highlight the open file in the tree.
    last_sidebar_reveal: Option<(usize, Option<PathBuf>)>,
    last_tab_click: Option<(usize, std::time::Instant)>,
    last_editor_click: Option<(std::time::Instant, usize, usize, u8)>,
    ensure_cursor_visible: bool,
    last_dir: PathBuf,
    open_menu: Option<usize>,
    collapsed_menu_open: bool,
    hover_top_menu: Option<usize>,
    hover_dropdown: Option<usize>,
    plugins_submenu_open: bool,
    hover_submenu: Option<usize>,
    modal: Option<ModalDialog>,
    palette: Option<CommandPalette>,
    previous_theme_backup: Option<(String, String)>,
    search_bar: Option<SearchBar>,
    /// ed-19b: word-autocompletion popup open over the editor (None = closed).
    completion: Option<CompletionPopup>,
    last_search_query: String,
    /// ed-15b2: search term captured when the Replace in Files query palette
    /// submits; consumed by the replace-with palette's Enter handler.
    pending_replace_query: String,
    context_menu: Option<SidebarContextMenu>,
    /// ed-16b2: sidebar op waiting for a name in the TreeName palette.
    pending_tree_prompt: Option<TreePrompt>,
    tab_fm: Option<TabFloatingMenu>,
    hover_tab_fm: Option<usize>,
    editor_fm: Option<EditorFloatingMenu>,
    hover_editor_fm: Option<usize>,
    tui: Rc<RefCell<PopupTui>>,
    tui_window: Option<TuiWindow>,
    game_window: Option<game::window::GameWindow>,
    game_profiler: game::loop_state::FrameProfiler,
    debug_output_tabs: Vec<DebugOutputTab>,
    console_repls: RefCell<std::collections::HashMap<usize, console_repl::ConsoleRepl>>,
    pending_repl_cmds: RefCell<Vec<(usize, String)>>,
    game_cursor_pos: Option<(f64, f64)>,
    /// Coalesced game-window mouse move: (logical x, logical y, inside).
    game_pending_move: Option<(i32, i32, bool)>,
    game_last_logical: Option<(i32, i32)>,
    /// Applied game-window cursor tag (avoid re-setting the OS cursor every frame).
    game_cursor_applied: Option<String>,
    game_custom_cursors: std::collections::HashMap<String, winit::window::CustomCursor>,
    screenshot_out: Option<PathBuf>,
    preferred_visual_x: Option<f32>,
    nav_back: Vec<(usize, usize, usize)>,
    nav_forward: Vec<(usize, usize, usize)>,
    event_proxy: Option<winit::event_loop::EventLoopProxy<UserEvent>>,
    available_update: Option<String>,
    pnt_status_notice: Option<String>,
    /// ed-12: When the keyboard-driven external-change sweep last ran
    /// (focus-in sweeps always run, unthrottled).
    last_external_check: Option<std::time::Instant>,
    update_check_started: bool,
    index_refresh_started: bool,
    ipc_registered: bool,
    pending_initial_file: Option<PathBuf>,
    package_index_refreshing: bool,
    plugin_update_all_running: bool,
    plugin_update_all_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    plugin_update_all_deactivated: bool,
    /// tui-mouse: press..release tracker of the Popup TUI subscriber.
    tui_mouse: tui_mouse::MouseTracker,
    /// tui-mouse: press..release tracker of the active Workarea TUI tab.
    wa_mouse: tui_mouse::MouseTracker,
    /// tui-mouse: last cursor position (physical px) inside the Popup TUI window.
    tui_cursor_pos: (f32, f32),
    /// Cached winit OS CustomCursor handles keyed by DPI-scaled decoded cursor cache key.
    custom_cursor_handles: HashMap<cursor_api::CursorCacheKey, winit::window::CustomCursor>,
    /// Tracks last seen `CursorCache::generation()` to evict OS handles on plugin reload/unload.
    cursor_cache_gen: u64,
    /// Tracks last applied cursor state so unchanged moves do zero OS calls.
    applied_cursor_key: Option<String>,
    quit_in_progress: bool,
    pending_quit: bool,
}

fn build_package_install_items(
    packages: Vec<crate::package_mgr::IndexPackage>,
    lock_versions: &std::collections::HashMap<String, String>,
    current_pyro: &str,
) -> Vec<PaletteItem> {
    let mut uninstalled = Vec::new();
    let mut installed = Vec::new();
    for p in packages {
        let perms = if p.permissions.is_empty() {
            "none".to_string()
        } else {
            p.permissions.join(",")
        };
        let ch_badge = if p.channel == "official" {
            String::new()
        } else {
            format!("[{}] ", p.channel)
        };
        let installed_ver = lock_versions.get(&p.name);
        let installed_badge = match installed_ver {
            Some(v) => format!(" [installed v{v}]"),
            None => String::new(),
        };
        let item = match crate::package_mgr::check_pyro_compat(
            p.min_pyro.as_deref(),
            p.max_pyro.as_deref(),
            current_pyro,
        ) {
            Ok(()) => PaletteItem {
                id: p.name.clone(),
                label: format!(
                    "{ch_badge}{} v{} [perms: {perms}] — {}{installed_badge}",
                    p.name, p.version, p.description
                ),
            },
            Err(reason) => PaletteItem {
                id: format!("compat_err::{reason}"),
                label: format!(
                    "[incompatible] {ch_badge}{} v{} ({reason}){installed_badge}",
                    p.name, p.version
                ),
            },
        };
        if installed_ver.is_some() {
            installed.push(item);
        } else {
            uninstalled.push(item);
        }
    }
    uninstalled.extend(installed);
    uninstalled
}

fn format_plugin_command_label(id: &str, desc: &str, plugin: &str) -> String {
    match (desc.is_empty(), plugin.is_empty()) {
        (false, false) => format!("Plugin: {id}  —  {desc}  [{plugin}]"),
        (true, false) => format!("Plugin: {id}  [{plugin}]"),
        (false, true) => format!("Plugin: {id}  —  {desc}"),
        (true, true) => format!("Plugin: {id}"),
    }
}

fn build_open_plugin_items(
    mut summary: Vec<(
        String,
        String,
        crate::plugin_manifest::PluginOrigin,
        bool,
        crate::plugin_manifest::ManifestPermissions,
    )>,
) -> Vec<PaletteItem> {
    summary.sort_by(|a, b| a.0.cmp(&b.0));
    summary
        .into_iter()
        .map(|(name, ver, origin, _active, _perms)| {
            let org = match origin {
                crate::plugin_manifest::PluginOrigin::Builtin => "builtin",
                crate::plugin_manifest::PluginOrigin::Installed => "installed",
                crate::plugin_manifest::PluginOrigin::Local => "local",
            };
            PaletteItem {
                id: name.clone(),
                label: format!("{name}  (v{ver}, {org})"),
            }
        })
        .collect()
}

fn build_plugin_commands_for_plugin(
    commands: &[(String, String, String)],
    plugin_name: &str,
) -> Vec<PaletteItem> {
    commands
        .iter()
        .filter(|(_, _, plugin)| plugin == plugin_name)
        .map(|(cmd_id, desc, _)| {
            let label = if desc.is_empty() {
                cmd_id.clone()
            } else {
                format!("{cmd_id} — {desc}")
            };
            PaletteItem {
                id: cmd_id.clone(),
                label,
            }
        })
        .collect()
}

fn should_close_game_for_update(owner: Option<&str>, updatable_names: &[&str]) -> bool {
    if updatable_names.is_empty() {
        return false;
    }
    match owner {
        // Unknown owner -> fail safe and stop the running game before replacing files.
        None => true,
        Some(active) => updatable_names
            .iter()
            .any(|&u| u == active || u == "acm" || u == "adventure"),
    }
}

impl PyroApp {
    fn new(project_root: Option<PathBuf>, initial_file: Option<PathBuf>, screenshot_out: Option<PathBuf>) -> Self {
        let workspace = Rc::new(RefCell::new(Workspace::new(project_root)));
        let mut last_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));

        let config = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_syntax_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let lua_vm = LuaVm::new(
            workspace.clone(),
            config.clone(),
            reload_syntax_flag.clone(),
            tui.clone(),
        )
        .expect("Failed to initialize LuaJIT VM");
        let clipboard = Rc::new(clipboard::AppClipboard::new());
        lua_vm.set_clipboard(clipboard.clone());

        let sess_path = session_file_path();
        if sess_path.exists() {
            if let Ok(code) = std::fs::read_to_string(&sess_path) {
                if let Ok(session) = lua_vm.load_session(&code) {
                    if let Some(dir) = &session.last_dir {
                        let p = PathBuf::from(dir);
                        if p.is_dir() {
                            last_dir = p;
                        }
                    }
                    workspace.borrow_mut().restore_session(session);
                }
            }
        }

        let mut pending_initial_file: Option<PathBuf> = None;
        if let Some(path) = initial_file {
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    last_dir = parent.to_path_buf();
                }
            }
            pending_initial_file = Some(path);
        }
        let settings_moon = settings_file_path();
        let settings_lua = legacy_settings_lua_path();
        if settings_moon.exists() {
            if let Ok(code) = std::fs::read_to_string(&settings_moon) {
                if let Ok(loaded) = lua_vm.load_config(&code, true) {
                    *config.borrow_mut() = loaded;
                }
            }
        } else if settings_lua.exists() {
            if let Ok(code) = std::fs::read_to_string(&settings_lua) {
                if let Ok(loaded) = lua_vm.load_config(&code, false) {
                    *config.borrow_mut() = loaded;
                }
            }
        }
        let mut key_bindings = default_keybindings_map();
        let kb_moon = keybindings_file_path();
        let kb_lua = legacy_keybindings_lua_path();
        if kb_moon.exists() {
            if let Ok(code) = std::fs::read_to_string(&kb_moon) {
                if let Ok(loaded) = lua_vm.load_keybindings(&code, true) {
                    for (k, v) in loaded {
                        key_bindings.insert(k, v);
                    }
                }
            }
        } else if kb_lua.exists() {
            if let Ok(code) = std::fs::read_to_string(&kb_lua) {
                if let Ok(loaded) = lua_vm.load_keybindings(&code, false) {
                    for (k, v) in loaded {
                        key_bindings.insert(k, v);
                    }
                }
            }
        }

        // Load portable plugins (plugins/*.moon, plugins/*.lua, plugins/*/init.moon)
        lua_vm.set_pnt_budget(config.borrow().pnt.clone());
        let _ = ensure_default_plugins();
        let _ = ensure_default_themes(&themes_dir_path());
        let plugin_errors = lua_vm.load_plugins_dir(&plugins_dir_path());
        for (k, v) in lua_vm.collect_plugin_bindings() {
            key_bindings.insert(k, v);
        }
        let mut initial_modal = None;
        if !plugin_errors.is_empty() {
            for (f, e) in &plugin_errors {
                log_diag(&format!("[pyro-plugin] LOAD_ERROR {f}: {e}"));
            }
            let msg = plugin_errors
                .into_iter()
                .map(|(f, e)| format!("{f}:\n{e}"))
                .collect::<Vec<_>>()
                .join("\n\n");
            initial_modal = Some(ModalDialog::new("Plugin Load Error", msg));
        } else if let Some(req) = lua_vm.take_pending_permission_request() {
            initial_modal = Some(ModalDialog::confirm_plugin_permission(req));
        }

        let chord_prefixes = build_chord_prefixes(&key_bindings);

        Self {
            window: None,
            gpu: None,
            workspace,
            hot_exit_saved_stamp: Cell::new(0),
            hot_exit_last_save: RefCell::new(None),
            win_geom_pending: RefCell::new(None),
            win_geom_saved: RefCell::new(None),
            win_geom_last_event: RefCell::new(None),
            win_geom_last_pos: RefCell::new(None),
            lua_vm,
            config,
            reload_syntax_flag,
            key_bindings,
            chord_prefixes,
            pending_chord: None,
            modifiers: ModifiersState::empty(),
            ime_preedit: String::new(),
            cursor_pos: (0.0, 0.0),
            mouse_dragging: false,
            column_drag_anchor: None,
            modal_dragging: false,
            scrollbar_dragging: false,
            sidebar_scroll_y: 0.0,
            split_views: None,
            split_drag_divider: None,
            selected_sidebar_idx: None,
            last_sidebar_click: None,
            sidebar_focused: false,
            last_sidebar_reveal: None,
            last_tab_click: None,
            last_editor_click: None,
            ensure_cursor_visible: true,
            last_dir,
            open_menu: None,
            collapsed_menu_open: false,
            hover_top_menu: None,
            hover_dropdown: None,
            plugins_submenu_open: false,
            hover_submenu: None,
            modal: initial_modal,
            palette: None,
            previous_theme_backup: None,
            search_bar: None,
            completion: None,
            last_search_query: String::new(),
            pending_replace_query: String::new(),
            context_menu: None,
            pending_tree_prompt: None,
            tab_fm: None,
            hover_tab_fm: None,
            editor_fm: None,
            hover_editor_fm: None,
            tui,
            tui_window: None,
            game_window: None,
            game_profiler: game::loop_state::FrameProfiler::new(),
            debug_output_tabs: Vec::new(),
            console_repls: RefCell::new(std::collections::HashMap::new()),
            pending_repl_cmds: RefCell::new(Vec::new()),
            game_cursor_pos: None,
            game_pending_move: None,
            game_last_logical: None,
            game_cursor_applied: None,
            game_custom_cursors: std::collections::HashMap::new(),
            screenshot_out,
            preferred_visual_x: None,
            nav_back: Vec::new(),
            nav_forward: Vec::new(),
            event_proxy: None,
            available_update: None,
            pnt_status_notice: None,
            clipboard,
            last_external_check: None,
            update_check_started: false,
            index_refresh_started: false,
            ipc_registered: false,
            pending_initial_file,
            package_index_refreshing: false,
            plugin_update_all_running: false,
            plugin_update_all_cancel: None,
            plugin_update_all_deactivated: false,
            quit_in_progress: false,
            pending_quit: false,
            tui_mouse: tui_mouse::MouseTracker::default(),
            wa_mouse: tui_mouse::MouseTracker::default(),
            tui_cursor_pos: (0.0, 0.0),
            custom_cursor_handles: HashMap::new(),
            cursor_cache_gen: 0,
            applied_cursor_key: None,
        }
    }

    /// ed-16a2: minimum scroll that keeps sidebar row `idx` visible — the
    /// same keep-visible math as the ed-16a1 model, stored in px.
    fn sidebar_scroll_to_row(&mut self, idx: usize) {
        let Some(gpu) = &self.gpu else { return };
        let vp_h = gpu.last_viewport_h;
        let count = self.workspace.borrow().sidebar_items.len();
        if count == 0 {
            return;
        }
        let viewport_rows = (vp_h / SIDEBAR_ROW_H).max(1.0) as usize;
        let cur = (self.sidebar_scroll_y / SIDEBAR_ROW_H).floor().max(0.0) as usize;
        let rows = editor::filetree::scroll_rows_for(idx.min(count - 1), cur, viewport_rows);
        let max_sb = (count as f32 * SIDEBAR_ROW_H - vp_h).max(0.0);
        self.sidebar_scroll_y = (rows as f32 * SIDEBAR_ROW_H).clamp(0.0, max_sb);
    }

    /// ed-16a2: whenever the ACTIVE TAB changes, highlight its file in the
    /// sidebar, expanding collapsed ancestors through the ed-16a1 reveal
    /// model. The (tab, path) signature keeps every unchanged redraw O(1)
    /// and makes files outside the project a silent no-op.
    fn sync_sidebar_reveal(&mut self) {
        let sig = {
            let ws = self.workspace.borrow();
            let path = match ws.tabs.get(ws.active_tab) {
                Some(tab) if matches!(tab.kind, TabKind::Editor(_)) => {
                    ws.active_buffer().and_then(|b| b.path.clone())
                }
                _ => None,
            };
            (ws.active_tab, path)
        };
        if self.last_sidebar_reveal.as_ref() == Some(&sig) {
            return;
        }
        self.last_sidebar_reveal = Some(sig.clone());
        if !self.config.borrow().show_sidebar {
            return;
        }
        if let Some(path) = sig.1 {
            let idx = self.workspace.borrow_mut().reveal_file(&path);
            if let Some(i) = idx {
                self.selected_sidebar_idx = Some(i);
                self.sidebar_scroll_to_row(i);
            }
        }
    }

    /// Palette command: show the sidebar if hidden and hand the keyboard
    /// to the tree, selecting the active file (or the first row).
    fn focus_sidebar(&mut self) {
        if !self.config.borrow().show_sidebar {
            {
                let mut cfg = self.config.borrow_mut();
                cfg.show_sidebar = true;
            }
            let cfg = self.config.borrow();
            let _ = save_settings_file(&cfg);
            drop(cfg);
            self.last_sidebar_reveal = None; // force a reveal on next sync
        }
        self.sidebar_focused = true;
        self.sync_sidebar_reveal();
        if self.selected_sidebar_idx.is_none() {
            let n = self.workspace.borrow().sidebar_items.len();
            if n > 0 {
                self.selected_sidebar_idx = Some(0);
                self.sidebar_scroll_to_row(0);
            }
        }
        self.request_redraw();
    }

    /// ed-16a2: the focused sidebar consumes every key; returns false only
    /// on Escape so focus returns to the editor. Decisions live in the
    /// pure `editor::filetree::nav` model.
    fn handle_sidebar_key(&mut self, key: &Key) -> bool {
        use editor::filetree::{Nav, NavKey};
        let navkey = match key {
            Key::Named(NamedKey::Escape) => return false,
            Key::Named(NamedKey::ArrowUp) => NavKey::Up,
            Key::Named(NamedKey::ArrowDown) => NavKey::Down,
            Key::Named(NamedKey::ArrowLeft) => NavKey::Left,
            Key::Named(NamedKey::ArrowRight) => NavKey::Right,
            Key::Named(NamedKey::Enter) => NavKey::Enter,
            Key::Named(NamedKey::Home) => NavKey::Home,
            Key::Named(NamedKey::End) => NavKey::End,
            _ => return true, // swallowed: never leaks into the editor buffer
        };
        let action = {
            let ws = self.workspace.borrow();
            editor::filetree::nav(&ws.sidebar_items, self.selected_sidebar_idx, navkey)
        };
        match action {
            Nav::Keep => {}
            Nav::Select(i) => {
                self.selected_sidebar_idx = Some(i);
                self.sidebar_scroll_to_row(i);
            }
            Nav::Toggle(i) => {
                let path = self.workspace.borrow().sidebar_items.get(i).map(|it| it.path.clone());
                if let Some(p) = path {
                    self.workspace.borrow_mut().toggle_sidebar_dir(&p);
                    // The toggled row itself never disappears; clamp anyway.
                    let n = self.workspace.borrow().sidebar_items.len();
                    if n > 0 {
                        let i = i.min(n - 1);
                        self.selected_sidebar_idx = Some(i);
                        self.sidebar_scroll_to_row(i);
                    } else {
                        self.selected_sidebar_idx = None;
                    }
                }
            }
            Nav::Open(i) => {
                let path = self.workspace.borrow().sidebar_items.get(i).map(|it| it.path.clone());
                if let Some(p) = path {
                    let _ = self.open_file_or_dispatch(p, false);
                    self.save_session();
                }
            }
        }
        true
    }

    /// Open a file via any matching `on_filetype` plugin first (lazily
    /// activating it and passing `(ext, path)`). When handled by a plugin,
    /// UTF-8 text opening is skipped so binary/image files never emit a
    /// "binary or undecodable file" error.
    fn open_file_or_dispatch(&mut self, path: PathBuf, log_err: bool) -> bool {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                self.last_dir = parent.to_path_buf();
            }
        }
        if self.lua_vm.emit_filetype_open(&path) {
            self.flush_lua_effects();
            self.sync_tui_window(None);
            self.request_redraw();
            return true;
        }
        let path_str = path.to_string_lossy().into_owned();
        let open_res = self.workspace.borrow_mut().open_file(path);
        match open_res {
            Ok(_) => {
                self.lua_vm.emit_event("on_open", Some(&path_str));
                self.flush_lua_effects();
                true
            }
            Err(e) => {
                if log_err {
                    eprintln!("[pyro] Failed to open file: {e}");
                }
                false
            }
        }
    }

    fn save_session(&self) {
        let Ok(ws) = self.workspace.try_borrow() else {
            return;
        };
        let session = ws.to_session(&self.last_dir);
        let stamp = ws.session_stamp();
        drop(ws);
        let _ = save_session_file(&session);
        // ed-10: record what this call persisted so the hot-exit tick never
        // rewrites a snapshot an explicit save (focus-lost, save, quit, ...)
        // just wrote.
        self.hot_exit_saved_stamp.set(stamp);
        *self.hot_exit_last_save.borrow_mut() = Some(std::time::Instant::now());
    }

    /// ed-10: hot-exit persistence tick, run on every main-window redraw.
    /// Keeps the on-disk session at most ~HOT_EXIT_DEBOUNCE_MS behind typing,
    /// so a crash or kill still restores unsaved buffers and open tabs.
    /// Idle workspaces cost nothing: the stamp matches and no file is written.
    fn hot_exit_tick(&self) {
        let stamp = self.workspace.borrow().session_stamp();
        let elapsed = self
            .hot_exit_last_save
            .borrow()
            .map(|t| t.elapsed().as_millis());
        if hot_exit_due(stamp, self.hot_exit_saved_stamp.get(), elapsed) {
            self.save_session();
        }
    }

    /// win-01b: monitors connected right now (physical px). Platforms that
    /// report none (Wayland) yield an empty list — `fit_to_monitors` then
    /// passes the saved placement through untouched.
    fn monitor_list(&self, event_loop: &ActiveEventLoop) -> (Vec<MonitorGeometry>, Option<usize>) {
        let mons: Vec<_> = event_loop.available_monitors().collect();
        // No cross-platform is_primary() on MonitorHandle in winit 0.30;
        // match the event loop's primary handle back into the list.
        let primary = event_loop.primary_monitor().and_then(|p| {
            let (name, pos, size) = (p.name(), p.position(), p.size());
            mons.iter()
                .position(|m| m.name() == name && m.position() == pos && m.size() == size)
        });
        (
            mons.iter()
                .map(|m| MonitorGeometry {
                    name: m.name().unwrap_or_default(),
                    x: m.position().x,
                    y: m.position().y,
                    w: m.size().width,
                    h: m.size().height,
                    scale: m.scale_factor(),
                })
                .collect(),
            primary,
        )
    }

    /// win-01a: live window snapshot folded into the pending geometry.
    /// Tiny sizes (minimized/iconified) are skipped so an iconified exit
    /// never clobbers the saved placement.
    fn window_snapshot(&self) -> Option<WindowGeometry> {
        let win = self.window.as_ref()?;
        let inner = win.inner_size();
        if inner.width < 50 || inner.height < 50 {
            return None;
        }
        let outer = win
            .outer_position()
            .ok()
            .map(|p| (p.x, p.y))
            .or(*self.win_geom_last_pos.borrow());
        Some(merge_window_geometry(
            self.win_geom_pending.borrow().as_ref(),
            outer,
            (inner.width, inner.height),
            win.is_maximized(),
            win.current_monitor().map(|m| MonitorGeometry {
                name: m.name().unwrap_or_default(),
                x: m.position().x,
                y: m.position().y,
                w: m.size().width,
                h: m.size().height,
                scale: m.scale_factor(),
            }),
        ))
    }

    /// win-01a: a move/resize/scale event just arrived — refresh the pending
    /// snapshot and (re)arm the debounce timer. The extra redraw keeps the
    /// tick running so the write lands even if the WM falls silent mid-drag.
    fn note_window_geometry_changed(&self) {
        if let Some(g) = self.window_snapshot() {
            *self.win_geom_pending.borrow_mut() = Some(g);
            *self.win_geom_last_event.borrow_mut() = Some(std::time::Instant::now());
            self.request_redraw();
        }
    }

    /// win-01a: debounced geometry persist, run on every main-window redraw
    /// next to the hot-exit tick. Writes once the move/resize stream has been
    /// quiet for WINDOW_GEOMETRY_DEBOUNCE_MS; idle windows cost nothing.
    fn window_geometry_tick(&self) {
        let elapsed = self.win_geom_last_event.borrow().map(|t| t.elapsed().as_millis());
        let due = window_geometry_save_due(
            self.win_geom_pending.borrow().as_ref(),
            self.win_geom_saved.borrow().as_ref(),
            elapsed,
        );
        if due {
            self.save_window_geometry_now();
        } else if self.win_geom_pending.borrow().is_some()
            && self.win_geom_saved.borrow().as_ref()
                != self.win_geom_pending.borrow().as_ref()
        {
            // Still inside the quiet window: keep frames coming until it ends.
            self.request_redraw();
        }
    }

    /// win-01a: persist immediately (startup seed, focus-lost, quit paths).
    fn save_window_geometry_now(&self) {
        if let Some(g) = self.window_snapshot() {
            if save_window_geometry(&g).is_ok() {
                *self.win_geom_saved.borrow_mut() = Some(g);
            }
        }
    }

    fn apply_active_themes(&mut self) {
        let (scheme_name, ui_name, bg_cfg) = {
            let cfg = self.config.borrow();
            (cfg.color_scheme.clone(), cfg.theme.clone(), cfg.bg_color)
        };
        let t_dir = themes_dir_path();
        let p_dir = plugins_dir_path();
        let mut ui_theme = self.lua_vm.load_ui_theme(&ui_name, &t_dir, &p_dir);
        if ui_name.eq_ignore_ascii_case("Pyro Dark") {
            ui_theme.editor_bg = [bg_cfg[0] as f32, bg_cfg[1] as f32, bg_cfg[2] as f32, 1.0];
        }
        if let Some(gpu) = &mut self.gpu {
            gpu.syntax_engine.set_color_scheme(&scheme_name, &t_dir, &p_dir);
            if !scheme_name.eq_ignore_ascii_case("base16-ocean.dark") || !ui_name.eq_ignore_ascii_case("Pyro Dark") {
                ui_theme.apply_color_scheme_canvas(gpu.syntax_engine.active_theme());
            }
            gpu.ui_theme = ui_theme;
            gpu.editor_cache_key.0 = 0;
        }
    }

    fn flush_lua_effects(&mut self) {
        self.lua_vm.dispatch_pnt_events();
        self.lua_vm.drain_audio_events();
        self.lua_vm.drain_pending_deactivates();
        if self.lua_vm.debug_output_pending_open.replace(false) {
            let custom_title = self.lua_vm.debug_output_pending_title.borrow_mut().take();
            let title = custom_title.as_deref().unwrap_or("Debug Output");
            self.open_debug_output_tab(title, 0, true);
        }
        if self.lua_vm.console_repl_pending_open.replace(false) {
            self.open_console_repl_tab();
        }
        self.flush_pending_repl_cmds();
        self.sync_live_debug_output_tab();
        if self.reload_syntax_flag.replace(false) {
            if let Some(gpu) = &mut self.gpu {
                gpu.syntax_engine = SyntaxEngine::new(&syntax_dir_path());
                gpu.editor_cache_key.0 = 0;
            }
            self.apply_active_themes();
        }
        if let Some(gpu) = &mut self.gpu {
            gpu.apply_config(&self.config.borrow());
        }
        if let Some((title, body)) = self.lua_vm.drain_pending_alerts().into_iter().last() {
            self.modal = Some(ModalDialog::new(title, body));
        }
    }

    fn save_active_buffer_interactive(&mut self) -> bool {
        let existing_path = self
            .workspace
            .borrow()
            .active_buffer()
            .and_then(|b| b.path.clone());
        if let Some(path) = existing_path {
            self.workspace.borrow_mut().promote_active_preview();
            let res = self
                .workspace
                .borrow_mut()
                .active_buffer_mut()
                .map(|b| b.save());
            if let Some(Err(e)) = res {
                self.modal = Some(ModalDialog::new("Save Failed", e.to_string()));
                return false;
            }
            self.reload_settings_if_matching(Some(&path));
            let path_str = path.to_string_lossy().into_owned();
            self.lua_vm.emit_event("on_save", Some(&path_str));
            self.flush_lua_effects();
            self.save_session();
            true
        } else {
            let start_dir = self.last_dir.clone();
            if let Some(path) = rfd::FileDialog::new().set_directory(start_dir).save_file() {
                if let Some(parent) = path.parent() {
                    self.last_dir = parent.to_path_buf();
                }
                self.workspace.borrow_mut().promote_active_preview();
                let res = self
                    .workspace
                    .borrow_mut()
                    .active_buffer_mut()
                    .map(|b| b.save_as(path.clone()));
                if let Some(Err(e)) = res {
                    self.modal = Some(ModalDialog::new("Save As Failed", e.to_string()));
                    return false;
                }
                self.reload_settings_if_matching(Some(&path));
                let path_str = path.to_string_lossy().into_owned();
                self.lua_vm.emit_event("on_save", Some(&path_str));
                self.flush_lua_effects();
                self.save_session();
                true
            } else {
                false
            }
        }
    }

    fn close_tab_and_notify(&mut self, idx: usize) {
        let term_id = {
            let mut ws = self.workspace.borrow_mut();
            let tid = ws.tabs.get(idx).and_then(|t| t.terminal_id());
            ws.close_tab_at(idx);
            tid
        };
        if let Some(tid) = term_id {
            self.emit_term_close_tab(tid);
        }
    }

    /// term-02b2: tear the plugin side of a closing terminal tab down: first
    /// every split pane PTY that died with the group (ids `close_tab_at`
    /// parked), then the tab's own session (drops the callback table).
    fn emit_term_close_tab(&mut self, tid: usize) {
        self.console_repls.borrow_mut().remove(&tid);
        let panes = self.workspace.borrow_mut().drain_closed_group_panes(tid);
        for pane in panes {
            self.lua_vm.emit_term_pane_close(tid, pane);
        }
        self.lua_vm.emit_term_close(tid);
    }

    /// term-02b2: feed stdin to a terminal pane. Callbacks are registered
    /// under the tab id; the event carries the focused pane's session id so
    /// the plugin can route split panes to the right PTY.
    fn emit_term_input_focused(&self, pane_id: usize, data: &[u8]) {
        if self.handle_console_repl_input(pane_id, data) {
            return;
        }
        let tab_tid = self
            .workspace
            .borrow()
            .active_terminal_tab_id()
            .unwrap_or(pane_id);
        self.lua_vm.emit_term_input_as(tab_tid, pane_id, data);
    }

    fn request_close_tab(&mut self, idx: usize) {
        let dirty_title = {
            let ws = self.workspace.borrow();
            ws.tabs.get(idx).and_then(|t| {
                t.buffer_id().and_then(|bid| {
                    ws.buffers
                        .iter()
                        .find(|b| b.id == bid && b.dirty)
                        .map(|b| b.title())
                })
            })
        };
        if let Some(title) = dirty_title {
            self.workspace.borrow_mut().switch_tab(idx);
            self.preferred_visual_x = None;
            self.modal = Some(ModalDialog::confirm_close(
                "Unsaved Changes",
                format!(
                    "Save changes to '{title}' before closing?\n\n[Y / S / Enter] Save   |   [N / D] Don't Save   |   [Esc / C] Cancel"
                ),
                PendingCloseAction::CloseTab(idx),
            ));
        } else {
            // ssh-06: a Workarea TUI plugin may take over the close decision
            // (on_close_request): an SSH tab with a live session asks first
            // and closes the tab itself on Yes. The plugin either calls
            // pyro.term.close or leaves the tab open, so nothing else runs.
            let term_info = {
                let ws = self.workspace.borrow();
                ws.tabs.get(idx).and_then(|t| {
                    t.terminal_id().map(|tid| {
                        let title = ws
                            .terminals
                            .iter()
                            .find(|tm| tm.id == tid)
                            .map(|tm| tm.title.clone())
                            .unwrap_or_else(|| "Tab".to_string());
                        (tid, title)
                    })
                })
            };
            if let Some((tid, title)) = term_info {
                let taken_over = self.lua_vm.emit_term_close_request(tid);
                if !taken_over {
                    if self.lua_vm.term_requires_close_confirm(tid) {
                        self.workspace.borrow_mut().switch_tab(idx);
                        self.modal = Some(ModalDialog::confirm_workarea_close(idx, &title));
                    } else {
                        self.close_tab_and_notify(idx);
                        self.save_session();
                    }
                }
            } else {
                self.close_tab_and_notify(idx);
                self.save_session();
            }
            self.preferred_visual_x = None;
        }
        self.request_redraw();
    }

    fn resolve_workarea_close_modal(&mut self, accept: bool) {
        let Some((tab_idx, _)) = self
            .modal
            .as_mut()
            .and_then(|m| m.workarea_close_prompt.take())
        else {
            return;
        };
        self.modal = None;
        self.modal_dragging = false;
        if accept {
            self.close_tab_and_notify(tab_idx);
            self.save_session();
        }
        self.preferred_visual_x = None;
        self.request_redraw();
    }

    fn request_close_other_tabs(&mut self) {
        let (keep_kind, dirty_other) = {
            let ws = self.workspace.borrow();
            let Some(cur) = ws.tabs.get(ws.active_tab) else {
                return;
            };
            let keep_kind = cur.kind;
            let dirty = ws
                .tabs
                .iter()
                .enumerate()
                .find_map(|(i, t)| {
                    if t.kind == keep_kind {
                        return None;
                    }
                    t.buffer_id().and_then(|bid| {
                        ws.buffers
                            .iter()
                            .find(|b| b.id == bid && b.dirty)
                            .map(|b| (i, b.title()))
                    })
                });
            (keep_kind, dirty)
        };
        if let Some((idx, title)) = dirty_other {
            self.workspace.borrow_mut().switch_tab(idx);
            self.preferred_visual_x = None;
            self.modal = Some(ModalDialog::confirm_close(
                "Unsaved Changes",
                format!(
                    "Save changes to '{title}' before closing?\n\n[Y / S / Enter] Save   |   [N / D] Don't Save   |   [Esc / C] Cancel"
                ),
                PendingCloseAction::CloseOtherTabs(keep_kind),
            ));
        } else {
            let closed_terms: Vec<usize> = {
                let mut ws = self.workspace.borrow_mut();
                let active_tid = ws.tabs.get(ws.active_tab).and_then(|t| t.terminal_id());
                let tids: Vec<usize> = ws
                    .tabs
                    .iter()
                    .filter_map(|t| t.terminal_id())
                    .filter(|tid| Some(*tid) != active_tid)
                    .collect();
                ws.close_other_tabs();
                tids
            };
            for tid in closed_terms {
                self.emit_term_close_tab(tid);
            }
            self.preferred_visual_x = None;
            self.save_session();
        }
        self.request_redraw();
    }

    fn request_close_tabs_to_right(&mut self, tab_idx: usize) {
        let (keep_kind, dirty_right) = {
            let ws = self.workspace.borrow();
            let Some(cur) = ws.tabs.get(tab_idx) else {
                return;
            };
            let keep_kind = cur.kind;
            let dirty = ws
                .tabs
                .iter()
                .enumerate()
                .skip(tab_idx + 1)
                .find_map(|(i, t)| {
                    t.buffer_id().and_then(|bid| {
                        ws.buffers
                            .iter()
                            .find(|b| b.id == bid && b.dirty)
                            .map(|b| (i, b.title()))
                    })
                });
            (keep_kind, dirty)
        };
        if let Some((idx, title)) = dirty_right {
            self.workspace.borrow_mut().switch_tab(idx);
            self.preferred_visual_x = None;
            self.modal = Some(ModalDialog::confirm_close(
                "Unsaved Changes",
                format!(
                    "Save changes to '{title}' before closing?\n\n[Y / S / Enter] Save   |   [N / D] Don't Save   |   [Esc / C] Cancel"
                ),
                PendingCloseAction::CloseTabsToRight(keep_kind),
            ));
        } else {
            let closed_terms: Vec<usize> = {
                let mut ws = self.workspace.borrow_mut();
                let tids: Vec<usize> = ws
                    .tabs
                    .iter()
                    .skip(tab_idx + 1)
                    .filter_map(|t| t.terminal_id())
                    .collect();
                ws.close_tabs_to_right(tab_idx);
                tids
            };
            for tid in closed_terms {
                self.emit_term_close_tab(tid);
            }
            self.preferred_visual_x = None;
            self.save_session();
        }
        self.request_redraw();
    }

    fn request_quit(&mut self, event_loop: Option<&ActiveEventLoop>) {
        if self.quit_in_progress {
            return;
        }
        self.quit_in_progress = true;
        self.pending_quit = false;
        // win-01a: persist placement on every quit path (the dirty-tabs modal
        // returns here once resolved); cheap and cancel-safe.
        self.save_window_geometry_now();
        match plan_quit_step(&self.workspace, &mut self.pending_quit) {
            QuitStep::Deferred => {
                self.quit_in_progress = false;
                self.request_redraw();
            }
            QuitStep::PromptDirty { tab_idx, title } => {
                let _ = tab_idx;
                self.preferred_visual_x = None;
                self.modal = Some(ModalDialog::confirm_close(
                    "Unsaved Changes",
                    format!(
                        "Save changes to '{title}' before quitting?\n\n[Y / S / Enter] Save   |   [N / D] Don't Save   |   [Esc / C] Cancel"
                    ),
                    PendingCloseAction::QuitApp,
                ));
                self.quit_in_progress = false;
                self.request_redraw();
            }
            QuitStep::ExitNow => {
                self.save_session();
                if let Some(el) = event_loop {
                    el.exit();
                }
                self.quit_in_progress = false;
            }
        }
    }

    fn spawn_index_refresh(&mut self, manual: bool) {
        if self.package_index_refreshing {
            return;
        }
        let Some(proxy) = self.event_proxy.clone() else {
            return;
        };
        self.package_index_refreshing = true;
        let channels = self.config.borrow().plugin_indexes.clone();
        let cache_dir = crate::config::cache_dir_path();
        std::thread::Builder::new()
            .name("pyro-pkg-index".into())
            .spawn(move || {
                let client = crate::package_mgr::CurlHttpClient;
                let now = crate::package_mgr::now_epoch_secs();
                let result = crate::package_mgr::refresh_indexes(
                    &cache_dir,
                    &channels,
                    &client,
                    now,
                );
                let _ = proxy.send_event(UserEvent::IndexRefreshed { result, manual });
            })
            .ok();
    }

    fn open_package_install_palette(&mut self) {
        let cache_dir = crate::config::cache_dir_path();
        let ttl = self.config.borrow().plugin_index_ttl_hours;
        let now = crate::package_mgr::now_epoch_secs();
        let cached = crate::package_mgr::load_cached_index(&cache_dir);
        let stale = cached
            .as_ref()
            .map_or(true, |(_, m)| crate::package_mgr::is_cache_stale(m, ttl, now));
        if stale && self.event_proxy.is_some() {
            self.spawn_index_refresh(false);
        }
        let Some((idx, meta)) = cached else {
            self.modal = Some(ModalDialog::new(
                "Package: Install Plugin",
                if self.event_proxy.is_some() {
                    "No cached plugin index yet. Refreshing in background...\nPlease reopen Package: Install Plugin in a moment."
                } else {
                    "No cached plugin index found."
                },
            ));
            return;
        };
        if meta.offline {
            let ts = crate::package_mgr::format_epoch_utc(meta.last_checked_epoch);
            self.pnt_status_notice = Some(format!("Offline — cached {ts}"));
        }
        let current_pyro = env!("CARGO_PKG_VERSION");
        let lock_versions: std::collections::HashMap<String, String> =
            crate::package_mgr::load_plugins_lock(&self.lua_vm.lua, &plugins_dir_path())
                .into_iter()
                .map(|e| (e.name, e.version))
                .collect();
        let items = build_package_install_items(idx.packages, &lock_versions, current_pyro);
        self.palette = Some(CommandPalette::new(items, PaletteMode::PackageInstall));
    }

    fn open_package_update_palette(&mut self) {
        let cache_dir = crate::config::cache_dir_path();
        let ttl = self.config.borrow().plugin_index_ttl_hours;
        let now = crate::package_mgr::now_epoch_secs();
        let cached = crate::package_mgr::load_cached_index(&cache_dir);
        let stale = cached
            .as_ref()
            .map_or(true, |(_, m)| crate::package_mgr::is_cache_stale(m, ttl, now));
        if stale && self.event_proxy.is_some() {
            self.spawn_index_refresh(false);
        }
        let Some((idx, meta)) = cached else {
            self.modal = Some(ModalDialog::new(
                "Package: Update Plugins",
                "No cached plugin index found. Run 'Package: Refresh Index' first.".to_string(),
            ));
            return;
        };
        if meta.offline {
            let ts = crate::package_mgr::format_epoch_utc(meta.last_checked_epoch);
            self.pnt_status_notice = Some(format!("Offline — cached {ts}"));
        }
        let updatable = crate::package_mgr::find_updatable_packages(
            &self.lua_vm.lua,
            &plugins_dir_path(),
            &idx,
            env!("CARGO_PKG_VERSION"),
        );
        if updatable.is_empty() {
            self.modal = Some(ModalDialog::new(
                "Package: Update Plugins",
                "All installed and bundled plugins are up to date.".to_string(),
            ));
            return;
        }
        let items: Vec<PaletteItem> = updatable
            .into_iter()
            .map(|u| {
                let tag = if u.is_builtin_hotfix { " [builtin hotfix]" } else { "" };
                PaletteItem {
                    id: u.package.name.clone(),
                    label: format!(
                        "{}: {} -> {}{tag}",
                        u.package.name, u.current_version, u.package.version
                    ),
                }
            })
            .collect();
        self.palette = Some(CommandPalette::new(items, PaletteMode::PackageUpdate));
    }

    fn start_update_all_plugins(&mut self) {
        if self.plugin_update_all_running {
            return;
        }
        let Some(proxy) = self.event_proxy.clone() else {
            self.modal = Some(ModalDialog::new(
                "Update All Plugins",
                "Event loop unavailable; cannot start background update.".to_string(),
            ));
            return;
        };
        self.plugin_update_all_running = true;
        self.plugin_update_all_deactivated = false;
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.plugin_update_all_cancel = Some(cancel.clone());
        self.modal = Some(ModalDialog::progress_modal(
            "Updating All Plugins",
            "Refreshing plugin index...",
        ));
        self.modal_dragging = false;
        self.request_redraw();

        let cache_dir = crate::config::cache_dir_path();
        let channels = self.config.borrow().plugin_indexes.clone();
        if let Err(e) = std::thread::Builder::new()
            .name("pyro-plugin-update-all-index".into())
            .spawn(move || {
                let client = crate::package_mgr::CurlHttpClient;
                let now = crate::package_mgr::now_epoch_secs();
                let res = crate::package_mgr::refresh_indexes(&cache_dir, &channels, &client, now);
                let _ = proxy.send_event(UserEvent::PluginUpdateAllIndexReady { result: res });
            })
        {
            self.plugin_update_all_running = false;
            self.plugin_update_all_cancel = None;
            self.modal = Some(ModalDialog::new(
                "Update All Plugins Failed",
                format!("Failed to start index refresh thread: {e}"),
            ));
            self.request_redraw();
        }
    }

    /// Reloads all plugins from `plugins_dir_path()`, refreshes plugin key
    /// bindings and chord prefixes, and returns any `(file, error)` pairs.
    fn reload_plugins_and_bindings(&mut self) -> Vec<(String, String)> {
        let errs = self.lua_vm.reload_plugins_dir(&plugins_dir_path());
        for (f, e) in &errs {
            log_diag(&format!("[pyro-plugin] RELOAD_ERROR {f}: {e}"));
        }
        for (k, v) in self.lua_vm.collect_plugin_bindings() {
            self.key_bindings.insert(k, v);
        }
        self.chord_prefixes = build_chord_prefixes(&self.key_bindings);
        errs
    }

    fn format_reload_errors(errs: Vec<(String, String)>) -> String {
        errs.into_iter()
            .map(|(f, e)| format!("{f}:\n{e}"))
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    fn install_package_from_cache(&mut self, pkg_name: &str) {
        let cache_dir = crate::config::cache_dir_path();
        let Some((idx, _)) = crate::package_mgr::load_cached_index(&cache_dir) else {
            self.modal = Some(ModalDialog::new(
                "Install Failed",
                "No cached plugin index found.".to_string(),
            ));
            return;
        };
        let Some(pkg) = idx.packages.iter().find(|p| p.name == pkg_name).cloned() else {
            self.modal = Some(ModalDialog::new(
                "Install Failed",
                format!("Package '{pkg_name}' not found in cached index."),
            ));
            return;
        };
        let client = crate::package_mgr::CurlHttpClient;
        match crate::package_mgr::install_with_dependencies(
            &self.lua_vm.lua,
            &plugins_dir_path(),
            &pkg,
            &idx,
            &client,
            env!("CARGO_PKG_VERSION"),
        ) {
            Ok(installed) => {
                let m = installed.last().expect("install_with_dependencies returns installed pkg");
                let deps_line = if installed.len() > 1 {
                    let dep_summary = installed[..installed.len() - 1]
                        .iter()
                        .map(|d| format!("{} v{}", d.name, d.version))
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!("\nDependencies installed: {dep_summary}")
                } else {
                    String::new()
                };
                let perms = if pkg.permissions.is_empty() {
                    "none".to_string()
                } else {
                    pkg.permissions.join(", ")
                };
                let high_risk = if m.permissions.ffi || m.permissions.process {
                    "\n\n⚠ High-risk permissions (ffi/process) declared; confirmation modal will appear on activation."
                } else {
                    ""
                };
                let reload_errs = self.reload_plugins_and_bindings();
                let reload_hint = if reload_errs.is_empty() {
                    "Plugins reloaded automatically.".to_string()
                } else {
                    format!(
                        "Reload completed with errors:\n{}",
                        Self::format_reload_errors(reload_errs)
                    )
                };
                self.modal = Some(ModalDialog::new(
                    "Plugin Installed",
                    format!(
                        "Installed '{}' v{} (channel: {}).{deps_line}\nPermissions: {perms}{high_risk}\n\n{reload_hint}",
                        m.name, m.version, pkg.channel
                    ),
                ));
            }
            Err(e) => {
                self.modal = Some(ModalDialog::new("Package Install Failed", e));
            }
        }
    }

    fn spawn_update_check(&self, manual: bool) {
        let Some(proxy) = self.event_proxy.clone() else {
            return;
        };
        std::thread::Builder::new()
            .name("pyro-update-check".into())
            .spawn(move || {
                let latest = fetch_latest_release_tag();
                let _ = proxy.send_event(UserEvent::UpdateChecked { latest, manual });
            })
            .ok();
    }

    fn start_self_update(&mut self, tag: String) {
        let Some(proxy) = self.event_proxy.clone() else {
            return;
        };
        self.modal = Some(ModalDialog::update_progress(&tag));
        self.modal_dragging = false;
        self.request_redraw();

        std::thread::Builder::new()
            .name("pyro-self-update".into())
            .spawn(move || {
                let (ext, bin_name, url) = release_asset_info(&tag);
                let update_dir = std::env::temp_dir().join("pyro_update");
                let _ = std::fs::remove_dir_all(&update_dir);
                if let Err(e) = std::fs::create_dir_all(&update_dir) {
                    let _ = proxy.send_event(UserEvent::UpdateFailed {
                        error: format!("Failed to create temp folder: {e}"),
                    });
                    return;
                }
                let archive_path = update_dir.join(format!("pyro-{tag}.{ext}"));
                let extract_dir = update_dir.join("extract");
                let _ = std::fs::create_dir_all(&extract_dir);

                let _ = proxy.send_event(UserEvent::UpdateProgress {
                    downloaded: 0,
                    total: None,
                    status: format!("Connecting to GitHub Releases ({tag})..."),
                });

                let mut head_cmd = hidden_command("curl");
                head_cmd.args(["-sIL", "--max-time", "10", &url]);
                let total_bytes = head_cmd
                    .output()
                    .ok()
                    .filter(|o| o.status.success())
                    .and_then(|o| {
                        extract_content_length_from_headers(&String::from_utf8_lossy(&o.stdout))
                    });

                let mut dl_cmd = hidden_command("curl");
                dl_cmd.args([
                    "-sSL",
                    "--fail",
                    "--max-time",
                    "180",
                    "-o",
                    &archive_path.to_string_lossy(),
                    &url,
                ]);
                let mut child = match dl_cmd.spawn() {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = proxy.send_event(UserEvent::UpdateFailed {
                            error: format!("Failed to launch curl: {e}"),
                        });
                        return;
                    }
                };

                loop {
                    let dl = std::fs::metadata(&archive_path).map(|m| m.len()).unwrap_or(0);
                    let _ = proxy.send_event(UserEvent::UpdateProgress {
                        downloaded: dl,
                        total: total_bytes,
                        status: format!("Downloading {tag}..."),
                    });
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            if !status.success() {
                                let _ = proxy.send_event(UserEvent::UpdateFailed {
                                    error: format!(
                                        "Download failed (exit code {:?}).\nURL: {url}",
                                        status.code()
                                    ),
                                });
                                return;
                            }
                            break;
                        }
                        Ok(None) => std::thread::sleep(std::time::Duration::from_millis(60)),
                        Err(e) => {
                            let _ = proxy.send_event(UserEvent::UpdateFailed {
                                error: format!("Download wait error: {e}"),
                            });
                            return;
                        }
                    }
                }

                let final_dl = std::fs::metadata(&archive_path).map(|m| m.len()).unwrap_or(0);
                let _ = proxy.send_event(UserEvent::UpdateProgress {
                    downloaded: final_dl,
                    total: Some(final_dl.max(1)),
                    status: "Extracting update...".to_string(),
                });

                #[cfg(target_os = "windows")]
                let extract_ok = {
                    let ps = format!(
                        "Expand-Archive -Path '{}' -DestinationPath '{}' -Force",
                        archive_path.to_string_lossy().replace('\'', "''"),
                        extract_dir.to_string_lossy().replace('\'', "''")
                    );
                    hidden_command("powershell")
                        .args(["-NoProfile", "-NonInteractive", "-Command", &ps])
                        .status()
                        .map(|s| s.success())
                        .unwrap_or(false)
                };
                #[cfg(not(target_os = "windows"))]
                let extract_ok = {
                    hidden_command("tar")
                        .args([
                            "-xzf",
                            &archive_path.to_string_lossy(),
                            "-C",
                            &extract_dir.to_string_lossy(),
                        ])
                        .status()
                        .map(|s| s.success())
                        .unwrap_or(false)
                };

                if !extract_ok {
                    let _ = proxy.send_event(UserEvent::UpdateFailed {
                        error: "Failed to extract downloaded update archive.".to_string(),
                    });
                    return;
                }

                let staged_bin = extract_dir.join(bin_name);
                if !staged_bin.is_file() {
                    let _ = proxy.send_event(UserEvent::UpdateFailed {
                        error: format!("Updated binary '{}' not found in archive.", bin_name),
                    });
                    return;
                }
                let _ = proxy.send_event(UserEvent::UpdateReadyToRelaunch { staged_bin });
            })
            .ok();
    }

    fn apply_staged_update_and_relaunch(
        &mut self,
        staged_bin: &Path,
        event_loop: &ActiveEventLoop,
    ) -> Result<(), String> {
        let cur_exe = std::env::current_exe().map_err(|e| format!("current_exe error: {e}"))?;
        self.save_session();
        self.save_window_geometry_now();

        #[cfg(target_os = "windows")]
        {
            let script_path = std::env::temp_dir()
                .join("pyro_update")
                .join("apply_update.cmd");
            let staged_s = staged_bin.to_string_lossy();
            let cur_s = cur_exe.to_string_lossy();
            let script = format!(
                "@echo off\r\nsetlocal\r\nset /a tries=0\r\n:retry\r\ntimeout /t 1 /nobreak >nul\r\nmove /y \"{staged_s}\" \"{cur_s}\" >nul 2>&1\r\nif errorlevel 1 (\r\n  set /a tries+=1\r\n  if %tries% GEQ 15 exit /b 1\r\n  goto retry\r\n)\r\nstart \"\" \"{cur_s}\"\r\ndel \"%~f0\"\r\n"
            );
            std::fs::write(&script_path, script)
                .map_err(|e| format!("Failed to write updater script: {e}"))?;
            hidden_command("cmd")
                .args(["/C", &script_path.to_string_lossy()])
                .spawn()
                .map_err(|e| format!("Failed to launch updater script: {e}"))?;
            event_loop.exit();
            Ok(())
        }
        #[cfg(not(target_os = "windows"))]
        {
            use std::os::unix::fs::PermissionsExt;
            let backup = cur_exe.with_extension("old");
            let _ = std::fs::remove_file(&backup);
            std::fs::rename(&cur_exe, &backup)
                .map_err(|e| format!("Failed to backup current binary: {e}"))?;
            if let Err(e) = std::fs::copy(staged_bin, &cur_exe) {
                let _ = std::fs::rename(&backup, &cur_exe);
                return Err(format!("Failed to install updated binary: {e}"));
            }
            if let Ok(meta) = std::fs::metadata(&cur_exe) {
                let mut perms = meta.permissions();
                perms.set_mode(0o755);
                let _ = std::fs::set_permissions(&cur_exe, perms);
            }
            let _ = std::fs::remove_file(&backup);
            std::process::Command::new(&cur_exe)
                .spawn()
                .map_err(|e| format!("Failed to relaunch pyro: {e}"))?;
            event_loop.exit();
            Ok(())
        }
    }

    fn maybe_show_pending_permission_modal(&mut self) {
        if self.modal.is_none() {
            if let Some(req) = self.lua_vm.take_pending_permission_request() {
                self.modal = Some(ModalDialog::confirm_plugin_permission(req));
                self.modal_dragging = false;
                self.request_redraw();
            }
        }
    }

    fn resolve_permission_modal(&mut self, allow: bool, event_loop: Option<&ActiveEventLoop>) {
        let Some(req) = self.modal.as_mut().and_then(|m| m.permission_prompt.take()) else {
            return;
        };
        self.modal = None;
        self.modal_dragging = false;
        if !allow {
            eprintln!(
                "[pyro-plugin:{}] activation cancelled (permissions denied)",
                req.plugin_id
            );
            self.maybe_show_pending_permission_modal();
            self.request_redraw();
            return;
        }
        if let Err(e) = self
            .lua_vm
            .approve_plugin_permissions(&req.plugin_id, req.permissions)
        {
            self.modal = Some(ModalDialog::new("Permission Save Failed", e));
            self.request_redraw();
            return;
        }
        match self.lua_vm.activate_plugin_by_name(&req.plugin_id) {
            Ok(true) => {
                self.flush_lua_effects();
                self.sync_tui_window(event_loop);
                if let Some(cmd) = req.deferred_command {
                    self.execute_command(&cmd, event_loop);
                }
            }
            Ok(false) => {}
            Err(e) => {
                self.modal = Some(ModalDialog::new(
                    format!("Plugin Error: {}", req.plugin_id),
                    e,
                ));
            }
        }
        self.maybe_show_pending_permission_modal();
        self.request_redraw();
    }

    /// ed-12: Look for files that changed outside pyro. Clean buffers reload
    /// silently (no prompt per the acceptance rule); an active dirty buffer
    /// whose file changed or vanished opens the Reload/Keep Mine prompt.
    /// Returns true when a prompt opened, so the caller swallows the key.
    fn sweep_external_changes(&mut self) -> bool {
        if self.modal.is_some() || self.palette.is_some() {
            return false;
        }
        let sweep = self.workspace.borrow_mut().check_external_changes();
        if let Some(buf_id) = sweep.prompt_buffer {
            let (title, gone) = {
                let ws = self.workspace.borrow();
                let title = ws
                    .buffer_title_by_id(buf_id)
                    .unwrap_or_else(|| "untitled".to_string());
                let gone = ws
                    .buffers
                    .iter()
                    .find(|b| b.id == buf_id)
                    .is_some_and(|b| {
                        b.external_change() == crate::editor::buffer::ExternalChange::Gone
                    });
                (title, gone)
            };
            self.modal = Some(ModalDialog::confirm_reload(buf_id, &title, gone));
            return true;
        }
        sweep.reloaded > 0
    }

    /// ssh-02: Route one terminal paste. A single line goes out immediately
    /// (PuTTY-style right-click convenience); a multi-line clip arms the
    /// confirm modal instead, because every embedded newline executes like
    /// an Enter keypress once it reaches the shell.
    fn request_terminal_paste(&mut self, tid: usize, text: String) {
        if text.is_empty() {
            return;
        }
        if terminal::paste_needs_confirm(&text) {
            self.modal = Some(ModalDialog::confirm_paste(tid, &text));
            self.request_redraw();
            return;
        }
        self.send_terminal_paste(tid, &text);
    }

    /// ssh-02: Send `text` to terminal `tid` the way a real terminal sends
    /// pastes: newlines as CR, wrapped in bracketed-paste markers when the
    /// application enabled mode 2004. Also snaps the view back to live.
    fn send_terminal_paste(&mut self, tid: usize, text: &str) {
        if text.is_empty() {
            return;
        }
        let bracketed = self
            .workspace
            .borrow_mut()
            .terminal_by_id_mut(tid)
            .map(|t| {
                t.scroll_offset = 0;
                t.clear_selection();
                t.bracketed_paste
            })
            .unwrap_or(false);
        let paste_bytes = terminal::paste_send_bytes(text, bracketed);
        if self.handle_console_repl_input(tid, &paste_bytes) {
            self.request_redraw();
            return;
        }
        self.lua_vm
            .emit_term_input_as(
                self.workspace
                    .borrow()
                    .active_terminal_tab_id()
                    .unwrap_or(tid),
                tid,
                &paste_bytes,
            );
        self.request_redraw();
    }

    /// ssh-02: Close the multi-line paste prompt. Paste sends the stored
    /// clip exactly once; Cancel drops it unsent.
    fn resolve_paste_modal(&mut self, accept: bool) {
        let Some((tid, text)) = self
            .modal
            .as_ref()
            .and_then(|m| m.paste_prompt.clone())
        else {
            return;
        };
        self.modal = None;
        self.modal_dragging = false;
        if accept {
            self.send_terminal_paste(tid, &text);
        } else {
            self.request_redraw();
        }
    }

    /// ed-12: Close the changed-on-disk prompt. Reload discards the user's
    /// edits and reverts the buffer; keeping theirs pins the refusal to the
    /// exact disk state so the same state never prompts twice.
    fn resolve_reload_modal(&mut self, reload: bool) {
        let Some(buf_id) = self.modal.as_ref().and_then(|m| m.reload_prompt) else {
            return;
        };
        self.modal = None;
        self.modal_dragging = false;
        let reloaded = {
            let mut ws = self.workspace.borrow_mut();
            if reload {
                ws.accept_reload(buf_id)
            } else {
                ws.decline_reload(buf_id);
                false
            }
        };
        if reloaded {
            self.save_session();
        }
        self.request_redraw();
    }

    fn resolve_close_modal(&mut self, choice: CloseChoice, event_loop: &ActiveEventLoop) {
        let Some(action) = self.modal.as_ref().and_then(|m| m.close_action) else {
            return;
        };
        if choice == CloseChoice::Cancel {
            self.modal = None;
            self.modal_dragging = false;
            self.request_redraw();
            return;
        }
        if choice == CloseChoice::Save {
            if !self.save_active_buffer_interactive() {
                self.request_redraw();
                return;
            }
        }
        self.modal = None;
        self.modal_dragging = false;
        match action {
            PendingCloseAction::CloseTab(idx) => {
                self.close_tab_and_notify(idx);
                self.preferred_visual_x = None;
                self.save_session();
            }
            PendingCloseAction::CloseOtherTabs(keep_kind) => {
                let closed_tid = {
                    let mut ws = self.workspace.borrow_mut();
                    let cur_idx = ws.active_tab;
                    let tid = if ws.tabs.get(cur_idx).is_some_and(|t| t.kind != keep_kind) {
                        let tid = ws.tabs.get(cur_idx).and_then(|t| t.terminal_id());
                        ws.close_tab_at(cur_idx);
                        tid
                    } else {
                        None
                    };
                    if let Some(k_idx) = ws.tabs.iter().position(|t| t.kind == keep_kind) {
                        ws.switch_tab(k_idx);
                    }
                    tid
                };
                if let Some(tid) = closed_tid {
                    self.emit_term_close_tab(tid);
                }
                self.request_close_other_tabs();
                return;
            }
            PendingCloseAction::CloseTabsToRight(keep_kind) => {
                let (anchor_idx, closed_tid) = {
                    let mut ws = self.workspace.borrow_mut();
                    let cur_idx = ws.active_tab;
                    let tid = if ws.tabs.get(cur_idx).is_some_and(|t| t.kind != keep_kind) {
                        let tid = ws.tabs.get(cur_idx).and_then(|t| t.terminal_id());
                        ws.close_tab_at(cur_idx);
                        tid
                    } else {
                        None
                    };
                    (ws.tabs.iter().position(|t| t.kind == keep_kind), tid)
                };
                if let Some(tid) = closed_tid {
                    self.emit_term_close_tab(tid);
                }
                if let Some(idx) = anchor_idx {
                    self.request_close_tabs_to_right(idx);
                }
                return;
            }
            PendingCloseAction::QuitApp => {
                {
                    let mut ws = self.workspace.borrow_mut();
                    if ws.tabs.len() > 1 {
                        ws.close_active_tab();
                    } else if let Some(b) = ws.active_buffer_mut() {
                        b.dirty = false;
                    }
                }
                self.request_quit(Some(event_loop));
                return;
            }
        }
        self.request_redraw();
    }

    fn reload_settings_if_matching(&mut self, saved_path: Option<&PathBuf>) {
        if let Some(p) = saved_path {
            let is_moon = p.extension().and_then(|e| e.to_str()).map(|e| e.eq_ignore_ascii_case("moon")).unwrap_or(false);
            if p == &settings_file_path() || p == &legacy_settings_lua_path() {
                if let Ok(code) = std::fs::read_to_string(p) {
                    if let Ok(loaded) = self.lua_vm.load_config(&code, is_moon) {
                        *self.config.borrow_mut() = loaded.clone();
                        if let Some(gpu) = &mut self.gpu {
                            gpu.apply_config(&loaded);
                        }
                    }
                }
            } else if p == &keybindings_file_path() || p == &legacy_keybindings_lua_path() {
                if let Ok(code) = std::fs::read_to_string(p) {
                    if let Ok(loaded) = self.lua_vm.load_keybindings(&code, is_moon) {
                        let mut merged = default_keybindings_map();
                        for (k, v) in loaded {
                            merged.insert(k, v);
                        }
                        for (k, v) in self.lua_vm.collect_plugin_bindings() {
                            merged.insert(k, v);
                        }
                        self.key_bindings = merged;
                    }
                }
            } else if self.workspace.borrow().project_file.as_ref() == Some(p)
                || p.file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.ends_with(".pyro-project.moon"))
                    .unwrap_or(false)
            {
                if let Ok(code) = std::fs::read_to_string(p) {
                    if let Ok(proj) = self.lua_vm.load_project(&code, is_moon) {
                        self.workspace.borrow_mut().set_project(proj, Some(p.clone()));
                        self.save_session();
                    }
                }
            }
        }
    }

    fn open_command_palette(&mut self) {
        let mut items = vec![
            PaletteItem { id: "goto_anything".into(), label: "File: Goto Anything... (Ctrl+P)".into() },
            PaletteItem { id: "goto_symbol".into(), label: "Find: Goto Symbol in File... (Ctrl+R)".into() },
            PaletteItem { id: "new_tab".into(), label: "File: New Tab (Ctrl+N)".into() },
            PaletteItem { id: "close_tab".into(), label: "File: Close Tab (Ctrl+W)".into() },
            PaletteItem { id: "close_other_tabs".into(), label: "Tab: Close Other Tabs".into() },
            PaletteItem { id: "close_tabs_to_right".into(), label: "Tab: Close Tabs to the Right".into() },
            PaletteItem { id: "copy_file_path".into(), label: "File: Copy File Path".into() },
            PaletteItem { id: "open".into(), label: "File: Open... (Ctrl+O)".into() },
            PaletteItem { id: "open_recent".into(), label: "File: Open Recent... (persisted MRU)".into() },
            PaletteItem { id: "save".into(), label: "File: Save (Ctrl+S)".into() },
            PaletteItem { id: "save_as".into(), label: "File: Save As... (Ctrl+Shift+S)".into() },
            PaletteItem { id: "quit".into(), label: "File: Quit".into() },
            PaletteItem { id: "undo".into(), label: "Edit: Undo (Ctrl+Z)".into() },
            PaletteItem { id: "redo".into(), label: "Edit: Redo (Ctrl+Y)".into() },
            PaletteItem { id: "soft_undo".into(), label: "Edit: Soft Undo (Ctrl+U)".into() },
            PaletteItem { id: "soft_redo".into(), label: "Edit: Soft Redo (Ctrl+Shift+U)".into() },
            PaletteItem { id: "cut".into(), label: "Edit: Cut (Ctrl+X)".into() },
            PaletteItem { id: "copy".into(), label: "Edit: Copy (Ctrl+C)".into() },
            PaletteItem { id: "paste".into(), label: "Edit: Paste (Ctrl+V)".into() },
            PaletteItem { id: "paste_and_indent".into(), label: "Edit: Paste and Indent (Ctrl+Shift+V)".into() },
            PaletteItem { id: "select_all".into(), label: "Edit: Select All (Ctrl+A)".into() },
            PaletteItem { id: "select_line".into(), label: "Edit: Select Line (Ctrl+L)".into() },
            PaletteItem { id: "delete_line".into(), label: "Edit: Delete Line (Ctrl+Shift+K)".into() },
            PaletteItem { id: "duplicate_line".into(), label: "Edit: Duplicate Line (Ctrl+Shift+D)".into() },
            PaletteItem { id: "join_lines".into(), label: "Edit: Join Lines (Ctrl+J)".into() },
            PaletteItem { id: "trim_trailing_whitespace".into(), label: "Edit: Trim Trailing Whitespace".into() },
            PaletteItem { id: "toggle_comment".into(), label: "Edit: Toggle Comment (Ctrl+/)".into() },
            PaletteItem { id: "indent_lines".into(), label: "Edit: Indent Lines (Ctrl+])".into() },
            PaletteItem { id: "unindent_lines".into(), label: "Edit: Unindent Lines (Ctrl+[)".into() },
            PaletteItem { id: "reindent_lines".into(), label: "Edit: Reindent Lines".into() },
            PaletteItem { id: "wrap_lines".into(), label: "Edit: Wrap Lines at 80 Columns (Alt+Q)".into() },
            PaletteItem { id: "increment_number".into(), label: "Edit: Increment Number".into() },
            PaletteItem { id: "decrement_number".into(), label: "Edit: Decrement Number".into() },
            PaletteItem { id: "jump_to_matching_bracket".into(), label: "Edit: Jump to Matching Bracket (Ctrl+M)".into() },
            PaletteItem { id: "select_to_matching_bracket".into(), label: "Edit: Select to Matching Bracket (Ctrl+Shift+M)".into() },
            PaletteItem { id: "to_uppercase".into(), label: "Edit: Convert to Uppercase".into() },
            PaletteItem { id: "to_lowercase".into(), label: "Edit: Convert to Lowercase".into() },
            PaletteItem { id: "sort_lines".into(), label: "Edit: Sort Lines (F9)".into() },
            PaletteItem { id: "sort_lines_case_sensitive".into(), label: "Edit: Sort Lines (Case Sensitive) (Ctrl+F9)".into() },
            PaletteItem { id: "unique_lines".into(), label: "Edit: Unique Lines (Deduplicate)".into() },
            PaletteItem { id: "reverse_lines".into(), label: "Edit: Reverse Lines".into() },
            PaletteItem { id: "to_title_case".into(), label: "Edit: Title Case".into() },
            PaletteItem { id: "swap_case".into(), label: "Edit: Swap Case".into() },
            PaletteItem { id: "to_snake_case".into(), label: "Edit: Convert to snake_case".into() },
            PaletteItem { id: "to_camel_case".into(), label: "Edit: Convert to camelCase".into() },
            PaletteItem { id: "word_count".into(), label: "Edit: Word Count / Statistics".into() },
            PaletteItem { id: "insert_line_below".into(), label: "Edit: Insert Line Below (Ctrl+Enter)".into() },
            PaletteItem { id: "insert_line_above".into(), label: "Edit: Insert Line Above (Ctrl+Shift+Enter)".into() },
            PaletteItem { id: "find".into(), label: "Find: Find in File (Ctrl+F)".into() },
            PaletteItem { id: "find_in_files".into(), label: "Find: Find in Files (Ctrl+Shift+F)".into() },
            PaletteItem { id: "replace_in_files".into(), label: "Find: Replace in Files".into() },
            PaletteItem { id: "replace".into(), label: "Find: Find & Replace (Ctrl+H)".into() },
            PaletteItem { id: "goto_line".into(), label: "Find: Go to Line... (Ctrl+G)".into() },
            PaletteItem { id: "select_word".into(), label: "Edit: Add Next Occurrence / Select Word (Ctrl+D)".into() },
            PaletteItem { id: "split_selection_into_lines".into(), label: "Edit: Split Selection into Lines (Ctrl+Shift+L)".into() },
            PaletteItem { id: "split_right".into(), label: "View: Split Right (same file, second pane) (Ctrl+\\)".into() },
            PaletteItem { id: "split_down".into(), label: "View: Split Down (same file, second pane) (Ctrl+Alt+\\)".into() },
            PaletteItem { id: "focus_next_pane".into(), label: "View: Focus Next Pane (Ctrl+Alt+Right)".into() },
            PaletteItem { id: "focus_prev_pane".into(), label: "View: Focus Previous Pane (Ctrl+Alt+Left)".into() },
            PaletteItem { id: "close_pane".into(), label: "View: Close Pane (Ctrl+Alt+W)".into() },
            PaletteItem { id: "expand_selection_to_indentation".into(), label: "Selection: Expand to Indentation (Ctrl+Shift+J)".into() },
            PaletteItem { id: "expand_selection".into(), label: "Selection: Expand Selection (Ctrl+Shift+Space)".into() },
            PaletteItem { id: "transpose".into(), label: "Edit: Transpose Characters / Selections (Ctrl+T)".into() },
            PaletteItem { id: "reopen_closed_tab".into(), label: "Tab: Reopen Closed Tab (Ctrl+Shift+T)".into() },
            PaletteItem { id: "save_all".into(), label: "File: Save All".into() },
            PaletteItem { id: "select_all_occurrences".into(), label: "Edit: Select All Occurrences (Alt+F3)".into() },
            PaletteItem { id: "add_cursor_up".into(), label: "Selection: Add Cursor Above (Alt+Shift+Up)".into() },
            PaletteItem { id: "add_cursor_down".into(), label: "Selection: Add Cursor Below (Alt+Shift+Down)".into() },
            PaletteItem { id: "toggle_bookmark".into(), label: "Bookmarks: Toggle Bookmark (Ctrl+F2)".into() },
            PaletteItem { id: "next_bookmark".into(), label: "Bookmarks: Next Bookmark (F2)".into() },
            PaletteItem { id: "prev_bookmark".into(), label: "Bookmarks: Previous Bookmark (Shift+F2)".into() },
            PaletteItem { id: "clear_bookmarks".into(), label: "Bookmarks: Clear Bookmarks (Ctrl+Shift+F2)".into() },
            PaletteItem { id: "open_settings".into(), label: "Config: Settings...".into() },
            PaletteItem { id: "open_keybindings".into(), label: "Config: Key Bindings...".into() },
            PaletteItem { id: "help:context".into(), label: "Help: Keys for This Context (F1)".into() },
            PaletteItem { id: "console:open".into(), label: "Tools: Open Console (Ctrl+Shift+C)".into() },
            PaletteItem { id: "console:repl".into(), label: "Console: REPL".into() },
            PaletteItem { id: "debug_output:open".into(), label: "Debug: Output".into() },
            PaletteItem { id: "console:clear".into(), label: "Tools: Clear Console Log".into() },
            PaletteItem { id: "console:save".into(), label: "Tools: Save Console Log...".into() },
            PaletteItem { id: "select_color_scheme".into(), label: "UI: Select Color Scheme...".into() },
            PaletteItem { id: "select_ui_theme".into(), label: "UI: Select UI Theme...".into() },
            PaletteItem { id: "next_tab".into(), label: "Tab: Next Tab (Ctrl+PgDn)".into() },
            PaletteItem { id: "prev_tab".into(), label: "Tab: Previous Tab (Ctrl+PgUp)".into() },
            PaletteItem { id: "move_tab_left".into(), label: "Tab: Move Tab Left (Ctrl+Shift+PgUp)".into() },
            PaletteItem { id: "move_tab_right".into(), label: "Tab: Move Tab Right (Ctrl+Shift+PgDn)".into() },
            PaletteItem { id: "toggle_line_numbers".into(), label: "View: Toggle Line Numbers".into() },
            PaletteItem { id: "toggle_word_wrap".into(), label: "View: Toggle Word Wrap (Alt+Z)".into() },
            PaletteItem { id: "toggle_menu_bar".into(), label: "View: Toggle Menu Bar (Ctrl+Alt+M)".into() },
            PaletteItem { id: "toggle_sidebar".into(), label: "View: Toggle Sidebar (Ctrl+B)".into() },
            PaletteItem { id: "focus_sidebar".into(), label: "View: Focus Sidebar File Tree (Esc returns)".into() },
            PaletteItem { id: "zoom_in".into(), label: "View: Zoom In (Ctrl+=)".into() },
            PaletteItem { id: "zoom_out".into(), label: "View: Zoom Out (Ctrl+-)".into() },
            PaletteItem { id: "zoom_reset".into(), label: "View: Reset Zoom (Ctrl+0)".into() },
            PaletteItem { id: "add_folder".into(), label: "Project: Add Folder to Project...".into() },
            PaletteItem { id: "open_project".into(), label: "Project: Open Project...".into() },
            PaletteItem { id: "save_project".into(), label: "Project: Save Project As...".into() },
            PaletteItem { id: "reload_syntax".into(), label: "View: Reload Syntax Definitions".into() },
            PaletteItem { id: "check_updates".into(), label: "Help: Check for Updates...".into() },
            PaletteItem { id: "jump_back".into(), label: "Navigate: Jump Back (Alt+Left)".into() },
            PaletteItem { id: "jump_forward".into(), label: "Navigate: Jump Forward (Alt+Right)".into() },
            PaletteItem { id: "pnt_show_stats".into(), label: "PNT: Show Plugin Stats".into() },
            PaletteItem { id: "pnt_resume_plugin".into(), label: "PNT: Resume Plugin".into() },
            PaletteItem { id: "package_install_plugin".into(), label: "Package: Install Plugin...".into() },
            PaletteItem { id: "package_install_local_archive".into(), label: "Package: Install from Local Archive...".into() },
            PaletteItem { id: "package_refresh_index".into(), label: "Package: Refresh Index".into() },
            PaletteItem { id: "package_update_plugins".into(), label: "Package: Update Plugins".into() },
            PaletteItem { id: "package_update_all_plugins".into(), label: "Package: Update All Plugins".into() },
            PaletteItem { id: "package_remove_plugin".into(), label: "Package: Remove Plugin...".into() },
            PaletteItem { id: "package_list_plugins".into(), label: "Package: List Installed Plugins".into() },
            PaletteItem { id: "package_open_plugin".into(), label: "Package: Open Plugin...".into() },
            PaletteItem { id: "package_reload_plugins".into(), label: "Package: Reload Plugins".into() },
            PaletteItem { id: "package_review_bus_grants".into(), label: "Package: Review Bus Grants".into() },
            PaletteItem { id: "about".into(), label: "Help: About pyro".into() },
        ];
        for (id, desc, plugin) in self.lua_vm.list_plugin_commands_detailed() {
            let label = format_plugin_command_label(&id, &desc, &plugin);
            items.push(PaletteItem { id, label });
        }
        self.palette = Some(CommandPalette::new(items, PaletteMode::Commands));
        self.request_redraw();
    }

    fn open_goto_anything(&mut self) {
        let (items, recent): (Vec<PaletteItem>, Vec<String>) = {
            let ws = self.workspace.borrow();
            // ed-14: collect_project_files already skips .git/target/
            // node_modules (and the other project exclude patterns) here.
            let items = ws
                .collect_project_files(5000)
                .into_iter()
                .map(|(rel, full)| PaletteItem {
                    id: full.to_string_lossy().into_owned(),
                    label: rel,
                })
                .collect();
            (items, ws.recent_files.snapshot())
        };
        self.palette = Some(CommandPalette::new(items, PaletteMode::Files).with_recent(recent));
        self.request_redraw();
    }

    /// ed-18: "File: Open Recent..." — the persisted MRU list. Entries deleted
    /// since the last start are pruned on restore and filtered here too, so
    /// the list only ever offers files that still exist.
    fn open_recent_files(&mut self) {
        let recent = self.workspace.borrow().recent_files.snapshot();
        let items: Vec<PaletteItem> = recent
            .iter()
            .filter(|p| std::path::Path::new(p).exists())
            .map(|p| PaletteItem { id: p.clone(), label: p.clone() })
            .collect();
        if items.is_empty() {
            return;
        }
        self.palette = Some(CommandPalette::new(items, PaletteMode::Files).with_recent(recent));
        self.request_redraw();
    }

    fn open_goto_symbol(&mut self) {
        let syms = self
            .workspace
            .borrow()
            .active_buffer()
            .map(|b| b.extract_symbols_auto())
            .unwrap_or_default();
        let items: Vec<PaletteItem> = syms
            .into_iter()
            .map(|(line_i, sym)| PaletteItem {
                id: (line_i + 1).to_string(),
                label: format!("L{:<4} {}", line_i + 1, sym),
            })
            .collect();
        self.palette = Some(CommandPalette::new(items, PaletteMode::Symbols));
        self.request_redraw();
    }

    fn open_color_scheme_picker(&mut self) {
        let (cur_cs, cur_ui) = {
            let cfg = self.config.borrow();
            (cfg.color_scheme.clone(), cfg.theme.clone())
        };
        self.previous_theme_backup = Some((cur_cs.clone(), cur_ui));
        let schemes = discover_color_schemes(&themes_dir_path(), &plugins_dir_path());
        let mut selected = 0usize;
        let items: Vec<PaletteItem> = schemes
            .into_iter()
            .enumerate()
            .map(|(i, s)| {
                if s.name.eq_ignore_ascii_case(&cur_cs) {
                    selected = i;
                }
                PaletteItem {
                    id: s.name.clone(),
                    label: s.name,
                }
            })
            .collect();
        let mut pal = CommandPalette::new(items, PaletteMode::ColorSchemes);
        pal.selected = selected;
        self.palette = Some(pal);
        self.request_redraw();
    }

    fn open_ui_theme_picker(&mut self) {
        let (cur_cs, cur_ui) = {
            let cfg = self.config.borrow();
            (cfg.color_scheme.clone(), cfg.theme.clone())
        };
        self.previous_theme_backup = Some((cur_cs, cur_ui.clone()));
        let themes = discover_ui_themes(&themes_dir_path(), &plugins_dir_path());
        let mut selected = 0usize;
        let items: Vec<PaletteItem> = themes
            .into_iter()
            .enumerate()
            .map(|(i, t)| {
                if t.name.eq_ignore_ascii_case(&cur_ui) {
                    selected = i;
                }
                PaletteItem {
                    id: t.name.clone(),
                    label: t.name,
                }
            })
            .collect();
        let mut pal = CommandPalette::new(items, PaletteMode::UiThemes);
        pal.selected = selected;
        self.palette = Some(pal);
        self.request_redraw();
    }

    fn open_rename_tab_palette(&mut self, tab_idx: usize) {
        let cur_title = {
            let ws = self.workspace.borrow();
            let titles = ws.tab_titles();
            titles.get(tab_idx).map(|(t, _, _)| t.clone()).unwrap_or_default()
        };
        let mut pal = CommandPalette::new(Vec::new(), PaletteMode::RenameTab(tab_idx));
        pal.query = cur_title;
        self.palette = Some(pal);
        self.request_redraw();
    }

    fn open_find_in_files_palette(&mut self) {
        let mut pal = CommandPalette::new(self.project_search_files(), PaletteMode::FindInFiles);
        pal.filtered.clear();
        self.palette = Some(pal);
        self.request_redraw();
    }

    /// ed-15b2: Replace in Files shares the find palette's search step — the
    /// only difference is what Enter does (replace flow instead of jump).
    fn open_replace_in_files_palette(&mut self) {
        self.pending_replace_query = String::new();
        let mut pal = CommandPalette::new(self.project_search_files(), PaletteMode::ReplaceInFiles);
        pal.filtered.clear();
        self.palette = Some(pal);
        self.request_redraw();
    }

    /// The project file list `(rel_path, absolute_path)` both in-files
    /// palettes search — the same 1500-file snapshot for every step, so the
    /// plan the confirm modal shows matches the list the user searched.
    fn project_search_files(&self) -> Vec<PaletteItem> {
        let ws = self.workspace.borrow();
        let mut list: Vec<PaletteItem> = ws
            .collect_project_files(1500)
            .into_iter()
            .map(|(rel, p)| PaletteItem {
                id: p.to_string_lossy().into_owned(),
                label: rel,
            })
            .collect();
        if list.is_empty() {
            for b in &ws.buffers {
                if let Some(p) = &b.path {
                    list.push(PaletteItem {
                        id: p.to_string_lossy().into_owned(),
                        label: b.title(),
                    });
                }
            }
        }
        list
    }

    /// ed-15b2 step 2: swap the query palette for the replace-with palette.
    /// A too-short search term never starts a replace.
    fn begin_replace_in_files(&mut self, query: &str) {
        let q = query.trim();
        if q.chars().count() < 2 {
            self.modal = Some(ModalDialog::new(
                "Replace in Files",
                "Type at least 2 characters to search before replacing.",
            ));
            self.request_redraw();
            return;
        }
        self.pending_replace_query = q.to_string();
        let mut pal = CommandPalette::new(Vec::new(), PaletteMode::ReplaceWith);
        pal.filtered.clear();
        // The header doubles as the prompt for this mode (see input_line).
        pal.header = Some(format!("Replace {q:?} with: "));
        self.palette = Some(pal);
        self.request_redraw();
    }

    /// ed-15b2 step 3: plan the replace over the same file list the search
    /// used and ask before writing anything. An empty plan never reaches a
    /// confirm modal — there is nothing to confirm.
    fn open_replace_confirm(&mut self, replacement: &str) {
        let query = std::mem::take(&mut self.pending_replace_query);
        let opts = editor::find_files::FindOptions::literal(&query);
        let files: Vec<(String, std::path::PathBuf)> = self
            .project_search_files()
            .into_iter()
            .map(|i| (i.label, std::path::PathBuf::from(i.id)))
            .collect();
        let plan = editor::find_files::plan_replacements_in_files(&files, &opts, replacement);
        if let Some(err) = &plan.invalid_regex {
            self.modal = Some(ModalDialog::new(
                "Replace in Files",
                format!("Invalid regex: {err}"),
            ));
            self.request_redraw();
            return;
        }
        if plan.is_empty() {
            self.modal = Some(ModalDialog::new(
                "Replace in Files",
                format!(
                    "No matches for {:?} in {} file{}.",
                    query,
                    files.len(),
                    if files.len() == 1 { "" } else { "s" }
                ),
            ));
            self.request_redraw();
            return;
        }
        let target = self
            .workspace
            .borrow()
            .project_root
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "the open buffers".to_string());
        self.modal = Some(ModalDialog::replace_confirm(
            plan,
            opts,
            replacement.to_string(),
            target,
        ));
        self.request_redraw();
    }

    /// ed-15b2 step 4: apply (or drop). Nothing is ever written without an
    /// accepted confirm modal; the result summary says what actually changed.
    fn resolve_replace_modal(&mut self, accept: bool) {
        let Some(prompt) = self.modal.as_mut().and_then(|m| m.replace_prompt.take()) else {
            self.modal = None;
            self.modal_dragging = false;
            self.request_redraw();
            return;
        };
        self.modal = None;
        self.modal_dragging = false;
        if !accept {
            self.request_redraw();
            return;
        }
        let ReplacePrompt { plan, opts, replacement } = *prompt;
        let s = editor::find_files::apply_replacements(&plan, &opts, &replacement);
        // ed-15b2: clean buffers showing a rewritten file reload immediately;
        // dirty ones are left alone and still surface the ed-12 prompt later.
        let mut reloaded = 0usize;
        if s.files_changed > 0 {
            let written: Vec<std::path::PathBuf> = plan.files.iter().map(|f| f.path.clone()).collect();
            let mut ws = self.workspace.borrow_mut();
            for b in ws.buffers.iter_mut() {
                if should_reload_after_replace(b.dirty, b.path.as_deref(), &written)
                    && b.reload_from_disk().is_ok()
                {
                    reloaded += 1;
                }
            }
            drop(ws);
        }
        self.modal = Some(ModalDialog::new("Replace in Files", replace_summary_body(&s, reloaded)));
        self.request_redraw();
    }

    // ---- ed-16b2: sidebar file-tree operations UI ----

    /// Open the single-line name prompt (New File / New Folder / Rename).
    /// The palette only collects text; `pending_tree_prompt` remembers what
    /// Enter should do with it. Rename prefills the old name with the cursor
    /// already after it, matching every other "edit this name" prompt.
    fn open_tree_name_prompt(&mut self, op: TreeOp, target: PathBuf) {
        let old_name = target
            .file_name()
            .map(|s| s.to_string_lossy().into_owned());
        let mut pal = CommandPalette::new(Vec::new(), PaletteMode::TreeName);
        pal.filtered.clear();
        // The header doubles as the prompt (see input_line), like ReplaceWith.
        pal.header = Some(tree_prompt_header(op, old_name.as_deref()));
        if op == TreeOp::Rename {
            pal.query = old_name.unwrap_or_default();
        }
        self.pending_tree_prompt = Some(TreePrompt { op, target });
        self.palette = Some(pal);
        self.request_redraw();
    }

    /// Enter on the name prompt: run the ed-16b1 model, which validates the
    /// name, refuses collisions and unwritable targets, and keeps workspace
    /// state (buffers, expansion, recents) in sync. Errors become a dialog;
    /// successes are silent — the sidebar row appears/changes in place.
    fn apply_tree_name_prompt(&mut self, raw_name: &str) {
        let Some(TreePrompt { op, target }) = self.pending_tree_prompt.take() else {
            return;
        };
        let name = raw_name.trim();
        let result = match op {
            TreeOp::NewFile => self
                .workspace
                .borrow_mut()
                .create_tree_entry(&target, name, false),
            TreeOp::NewFolder => self
                .workspace
                .borrow_mut()
                .create_tree_entry(&target, name, true),
            TreeOp::Rename => self
                .workspace
                .borrow_mut()
                .rename_tree_entry(&target, name),
        };
        match result {
            Ok(_) => self.save_session(),
            Err(err) => {
                self.modal = Some(ModalDialog::new(tree_op_title(op), err));
            }
        }
        self.request_redraw();
    }

    /// One context-menu row was clicked. Delete never reaches disk directly:
    /// it plans first (count + size + path) and only a confirmed modal may
    /// apply. Remove Folder keeps the ed-16 project-workspace meaning: the
    /// folder leaves the project, never the disk.
    fn sidebar_context_action(&mut self, action: &'static str, target: &PathBuf) {
        match action {
            "New File" => self.open_tree_name_prompt(TreeOp::NewFile, target.clone()),
            "New Folder" => self.open_tree_name_prompt(TreeOp::NewFolder, target.clone()),
            "Rename..." => self.open_tree_name_prompt(TreeOp::Rename, target.clone()),
            "Delete..." => {
                let roots = self.workspace.borrow().project.folders.clone();
                match editor::treeops::plan_delete(&roots, target) {
                    Ok(plan) => {
                        self.modal = Some(ModalDialog::tree_delete_confirm(plan));
                        self.request_redraw();
                    }
                    Err(err) => {
                        self.modal = Some(ModalDialog::new("Delete", err));
                        self.request_redraw();
                    }
                }
            }
            "Remove Folder" => {
                self.workspace.borrow_mut().remove_folder(target);
                self.save_session();
                self.request_redraw();
            }
            _ => {}
        }
    }

    /// ed-16b2: accept (or drop) the counted delete. Mirrors
    /// resolve_replace_modal: the modal closes either way, applying on Yes
    /// only, and the plan is discarded untouched on No.
    fn resolve_tree_delete_modal(&mut self, accept: bool) {
        let Some(plan) = self.modal.as_mut().and_then(|m| m.tree_delete_prompt.take()) else {
            self.modal = None;
            self.modal_dragging = false;
            self.request_redraw();
            return;
        };
        self.modal = None;
        self.modal_dragging = false;
        if accept {
            if let Err(err) = self.workspace.borrow_mut().delete_tree_entry(&plan) {
                self.modal = Some(ModalDialog::new("Delete", err));
            } else {
                self.save_session();
            }
        }
        self.request_redraw();
    }

    fn preview_selected_theme_from_palette(&mut self) {
        let Some(pal) = &self.palette else {
            return;
        };
        let Some(chosen) = pal.filtered.get(pal.selected).map(|i| i.id.clone()) else {
            return;
        };
        match pal.mode {
            PaletteMode::ColorSchemes => {
                self.config.borrow_mut().color_scheme = chosen;
                self.apply_active_themes();
            }
            PaletteMode::UiThemes => {
                self.config.borrow_mut().theme = chosen;
                self.apply_active_themes();
            }
            _ => {}
        }
    }

    fn current_nav_pos(&self) -> Option<(usize, usize, usize)> {
        self.workspace
            .borrow()
            .active_buffer()
            .map(|b| (b.id, b.cursor_line, b.cursor_col))
    }

    fn record_nav_origin(&mut self) {
        if let Some(pos) = self.current_nav_pos() {
            if self.nav_back.last().copied() != Some(pos) {
                self.nav_back.push(pos);
                if self.nav_back.len() > 64 {
                    self.nav_back.remove(0);
                }
            }
            self.nav_forward.clear();
        }
    }

    fn jump_to_nav_pos(&mut self, target: (usize, usize, usize)) -> bool {
        let (buf_id, line, col) = target;
        let mut ws = self.workspace.borrow_mut();
        let Some(tab_idx) = ws.tabs.iter().position(|t| t.buffer_id() == Some(buf_id)) else {
            return false;
        };
        ws.switch_tab(tab_idx);
        if let Some(buf) = ws.active_buffer_mut() {
            buf.clear_extra_cursors();
            buf.selection_anchor = None;
            buf.set_cursor_clamped(line, col);
        }
        true
    }

    fn jump_back(&mut self) {
        let cur = self.current_nav_pos();
        while let Some(target) = self.nav_back.pop() {
            if Some(target) == cur {
                continue;
            }
            if self.jump_to_nav_pos(target) {
                if let Some(c) = cur {
                    self.nav_forward.push(c);
                }
                self.preferred_visual_x = None;
                self.ensure_cursor_visible = true;
                self.request_redraw();
                break;
            }
        }
    }

    fn jump_forward(&mut self) {
        let cur = self.current_nav_pos();
        while let Some(target) = self.nav_forward.pop() {
            if Some(target) == cur {
                continue;
            }
            if self.jump_to_nav_pos(target) {
                if let Some(c) = cur {
                    self.nav_back.push(c);
                }
                self.preferred_visual_x = None;
                self.ensure_cursor_visible = true;
                self.request_redraw();
                break;
            }
        }
    }

    /// ed-17b1: a split view belongs to exactly one buffer. Drop it as soon
    /// as the active tab is (or became) another buffer - stale panes must
    /// never apply their caret/scroll into someone else's file.
    fn split_validate(&mut self) {
        if self.split_views.is_none() {
            return;
        }
        let active_id = self.workspace.borrow().active_buffer().map(|b| b.id as u32);
        let keep = match (&self.split_views, active_id) {
            (Some(sv), Some(id)) => {
                sv.layout.panes().into_iter().all(|p| sv.buffer_of(p) == Some(id))
            }
            (Some(_), None) => false,
            (None, _) => true,
        };
        if !keep {
            self.split_views = None;
            self.split_drag_divider = None; // ed-17b2b: stale grab dies with the split
        }
    }

    /// ed-17b2b/c: pixel rect the split panes + dividers live in, mirroring
    /// exactly what render() paints: origin (sidebar edge, tab bar bottom) -
    /// each pane carries its own gutter - size up to the scrollbar / content
    /// bottom. None without a GPU.
    fn split_container(&self) -> Option<(f32, f32, u32, u32)> {
        let gpu = self.gpu.as_ref()?;
        let c = self.config.borrow();
        let s = gpu.scale_factor;
        let logical_w = gpu.width as f32 / s;
        let logical_h = gpu.height as f32 / s;
        let sb_w = if c.show_sidebar { SIDEBAR_WIDTH } else { 0.0 };
        let top = tab_bar_top(c.show_menu_bar) + TAB_BAR_HEIGHT;
        let content_bottom =
            (logical_h - STATUS_BAR_HEIGHT).max(editor_top(c.show_menu_bar) + c.line_height);
        let (w, h) = split_container_px(logical_w, content_bottom, top, sb_w);
        Some((sb_w, top, w, h))
    }

    /// ed-17b2c: logical-px rect (x, y, w, h) of the ACTIVE split pane's
    /// paint clip, and its gutter-inclusive text origin offset; None when
    /// unsplit. Mouse hit-testing maps clicks through this.
    fn split_active_rect(&self) -> Option<(f32, f32, f32, f32)> {
        let sv = self.split_views.as_ref()?;
        let (cx, cy, cw, ch) = self.split_container()?;
        let (show_ln, lc) = {
            let c = self.config.borrow();
            let lc = self
                .workspace
                .borrow()
                .active_buffer()
                .map(|b| b.rope.len_lines())
                .unwrap_or(1);
            (c.show_line_numbers, lc)
        };
        let local_left = editor_left_offset(show_ln, lc);
        let plans = editor::split::plan_panes(&sv.layout, cw, ch, local_left, 8.0, 1);
        let pl = plans.iter().find(|p| p.active)?;
        Some((cx + pl.clip.0 as f32, cy + pl.clip.1 as f32, pl.clip.2 as f32, pl.clip.3 as f32))
    }

    /// ed-17b2c: mouse wheel over an UNFOCUSED split pane scrolls that
    /// pane's own view (clamped to its viewport); true when it consumed the
    /// wheel. Active pane / unsplit / no pane under the pointer -> false.
    fn wheel_scroll_inactive_pane(&mut self, dy: f32, dx: f32) -> bool {
        if self.split_views.is_none() || (dy == 0.0 && dx == 0.0) {
            return false;
        }
        let Some((cx0, cy0, cw, ch)) = self.split_container() else {
            return false;
        };
        let Some((s, content_h, max_w)) = self
            .gpu
            .as_ref()
            .map(|g| (g.scale_factor, g.last_content_h, g.cached_max_line_w))
        else {
            return false;
        };
        let px = self.cursor_pos.0 / s - cx0;
        let py = self.cursor_pos.1 / s - cy0;
        if px < 0.0 || py < 0.0 {
            return false;
        }
        let (word_wrap, line_h, show_ln) = {
            let c = self.config.borrow();
            (c.word_wrap, c.line_height, c.show_line_numbers)
        };
        let lc = self
            .workspace
            .borrow()
            .active_buffer()
            .map(|b| b.rope.len_lines())
            .unwrap_or(1);
        let local_left = editor_left_offset(show_ln, lc);
        let Some(sv) = self.split_views.as_mut() else {
            return false;
        };
        let Some(target) = sv.layout.pane_at(px as u32, py as u32, cw, ch) else {
            return false;
        };
        if target == sv.layout.active {
            return false;
        }
        let plans = editor::split::plan_panes(&sv.layout, cw, ch, local_left, 8.0, 1);
        let Some(pl) = plans.iter().find(|p| p.pane == target) else {
            return false;
        };
        let view_h = (pl.clip.3 as f32 - 16.0).max(line_h);
        let view_w = (pl.clip.2 as f32 - local_left - 12.0).max(100.0);
        if let Some(v) = sv.view_mut(target) {
            let (y, x) = editor::split::clamp_pane_scroll(
                (v.scroll_y + dy).max(0.0),
                if word_wrap { 0.0 } else { (v.scroll_x + dx).max(0.0) },
                content_h,
                max_w,
                view_h,
                view_w,
                line_h,
                word_wrap,
            );
            v.scroll_y = y;
            v.scroll_x = x;
        }
        self.ensure_cursor_visible = false;
        self.request_redraw();
        true
    }

    /// ed-17b2c: unfocused panes' state for the renderer (None = unsplit).
    fn split_draw_state(&self) -> Option<SplitDraw> {
        let sv = self.split_views.as_ref()?;
        let ws = self.workspace.borrow();
        let b = ws.active_buffer()?;
        let lc = b.rope.len_lines();
        let panes = sv
            .layout
            .panes()
            .into_iter()
            .filter(|&p| p != sv.layout.active)
            .filter_map(|p| {
                let v = sv.view(p)?;
                let caret = v.caret_char_idx(b);
                let line = b.rope.char_to_line(caret.min(b.rope.len_chars()));
                let line = line.min(lc.saturating_sub(1));
                let line_start_b = b.char_idx_to_render_byte(b.rope.line_to_char(line));
                let caret_b = b.char_idx_to_render_byte(caret);
                let sel = v.selection_char_range(b).map(|(a, z)| {
                    (b.char_idx_to_render_byte(a), b.char_idx_to_render_byte(z))
                });
                Some(InactivePane {
                    pane: p,
                    caret_line: line,
                    caret_byte_in_line: caret_b.saturating_sub(line_start_b),
                    sel,
                    scroll_y: v.scroll_y,
                    scroll_x: v.scroll_x,
                })
            })
            .collect();
        Some(SplitDraw { layout: sv.layout.clone(), panes })
    }

    /// ed-17b1: copy the Buffer's live caret/selection/scroll into the
    /// active pane's view (leaving or refreshing the pane). No-op without
    /// a split view.
    fn split_capture_active_view(&mut self) {
        if let Some(sv) = self.split_views.as_mut() {
            let ws = self.workspace.borrow();
            if let Some(buf) = ws.active_buffer() {
                if let Some(v) = sv.active_view_mut() {
                    v.capture(buf);
                }
            }
        }
    }

    /// ed-17b1: put the active pane's caret/selection/scroll back into the
    /// Buffer (entering the pane). No-op without a split view.
    fn split_apply_active_view(&mut self) {
        if let Some(sv) = self.split_views.as_mut() {
            let mut ws = self.workspace.borrow_mut();
            if let Some(buf) = ws.active_buffer_mut() {
                if let Some(v) = sv.active_view() {
                    v.apply(buf);
                }
            }
        }
    }

    fn execute_command(&mut self, cmd: &str, event_loop: Option<&ActiveEventLoop>) -> bool {
        // ed-09: large-file previews are view-only: refuse mutating editor
        // commands (save/save_as are not listed; Buffer::save itself refuses
        // with a "read-only preview ... use Save As" message).
        if matches!(
            cmd,
            "undo"
                | "redo"
                | "soft_undo"
                | "soft_redo"
                | "cut"
                | "paste"
                | "paste_and_indent"
                | "delete_line"
                | "duplicate_line"
                | "join_lines"
                | "trim_trailing_whitespace"
                | "toggle_comment"
                | "indent_lines"
                | "unindent_lines"
                | "reindent_lines"
                | "wrap_lines"
                | "increment_number"
                | "decrement_number"
                | "to_uppercase"
                | "to_lowercase"
                | "sort_lines"
                | "sort_lines_case_sensitive"
                | "unique_lines"
                | "reverse_lines"
                | "to_title_case"
                | "swap_case"
                | "to_snake_case"
                | "to_camel_case"
                | "insert_line_below"
                | "insert_line_above"
                | "transpose"
        ) && self
            .workspace
            .borrow()
            .active_buffer()
            .map_or(false, |b| b.is_read_only())
        {
            self.request_redraw();
            return true;
        }
        match cmd {
            "command_palette" => self.open_command_palette(),
            // m2-05: F1 anywhere the editor keymap (or a terminal tab's
            // global-nav subset) sees it, opens the focused context's keys.
            "help:context" => self.open_context_help(),
            "console:open" => self.open_console_tab(),
            "console:repl" => self.open_console_repl_tab(),
            "debug_output:open" => self.open_debug_output_tab("Debug Output", 0, true),
            "console:clear" => {
                crate::console::clear();
                crate::console::log_info("Console log cleared");
                self.request_redraw();
            }
            "console:save" => {
                if let Some(path) = rfd::FileDialog::new()
                    .set_file_name("pyro-console.log")
                    .save_file()
                {
                    match crate::console::save_to_file(&path) {
                        Ok(n) => {
                            crate::console::log_info(format!(
                                "Saved {} console lines to {}",
                                n,
                                path.display()
                            ));
                        }
                        Err(e) => {
                            crate::console::log_stderr(format!("[console] save failed: {e}"));
                        }
                    }
                    self.request_redraw();
                }
            }
            "goto_anything" => self.open_goto_anything(),
            "goto_symbol" => self.open_goto_symbol(),
            "jump_back" => self.jump_back(),
            "jump_forward" => self.jump_forward(),
            "find" => {
                let init_query = self
                    .workspace
                    .borrow()
                    .active_buffer()
                    .and_then(|b| b.selected_text())
                    .filter(|s| !s.contains('\n'))
                    .unwrap_or_else(|| self.last_search_query.clone());
                let match_pos = if !init_query.is_empty() {
                    self.workspace
                        .borrow_mut()
                        .active_buffer_mut()
                        .map(|b| b.find_match(&init_query, true, true))
                        .unwrap_or((0, 0))
                } else {
                    (0, 0)
                };
                self.search_bar = Some(SearchBar {
                    mode: SearchMode::Find,
                    query: init_query,
                    replace_query: String::new(),
                    focus_replace: false,
                    case_sensitive: false,
                    whole_word: false,
                    regex: false,
                    status_note: String::new(),
                    match_pos,
                });
                self.preferred_visual_x = None;
                self.request_redraw();
            }
            "find_in_files" => {
                self.open_find_in_files_palette();
            }
            "replace_in_files" => {
                self.open_replace_in_files_palette();
            }
            "replace" => {
                let init_query = self
                    .workspace
                    .borrow()
                    .active_buffer()
                    .and_then(|b| b.selected_text())
                    .filter(|s| !s.contains('\n'))
                    .unwrap_or_else(|| self.last_search_query.clone());
                let match_pos = if !init_query.is_empty() {
                    self.workspace
                        .borrow_mut()
                        .active_buffer_mut()
                        .map(|b| b.find_match(&init_query, true, true))
                        .unwrap_or((0, 0))
                } else {
                    (0, 0)
                };
                let focus_replace = !init_query.is_empty();
                self.search_bar = Some(SearchBar {
                    mode: SearchMode::Replace,
                    query: init_query,
                    replace_query: String::new(),
                    focus_replace,
                    case_sensitive: false,
                    whole_word: false,
                    regex: false,
                    status_note: String::new(),
                    match_pos,
                });
                self.preferred_visual_x = None;
                self.request_redraw();
            }
            "goto_line" => {
                self.search_bar = Some(SearchBar {
                    mode: SearchMode::GotoLine,
                    query: String::new(),
                    replace_query: String::new(),
                    focus_replace: false,
                    case_sensitive: false,
                    whole_word: false,
                    regex: false,
                    status_note: String::new(),
                    match_pos: (0, 0),
                });
                self.preferred_visual_x = None;
                self.request_redraw();
            }
            "select_word" => {
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.select_next_occurrence();
                }
                self.preferred_visual_x = None;
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "select_all_occurrences" => {
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.select_all_occurrences();
                }
                self.preferred_visual_x = None;
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "add_cursor_up" => {
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    // ed-07: while a column box is active keep extending the box;
                    // otherwise keep the plain "add caret above" behavior.
                    if !buf.has_column_selection() {
                        buf.add_cursor_vertical(-1);
                    } else {
                        let _ = buf.column_select_arrow(-1, 0);
                    }
                }
                self.preferred_visual_x = None;
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "add_cursor_down" => {
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    if !buf.has_column_selection() {
                        buf.add_cursor_vertical(1);
                    } else {
                        let _ = buf.column_select_arrow(1, 0);
                    }
                }
                self.preferred_visual_x = None;
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "split_selection_into_lines" => {
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.split_selection_into_lines();
                }
                self.preferred_visual_x = None;
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            // ed-17b1: split view commands over the ed-17a model. The Buffer
            // carries the ACTIVE pane's caret/selection/scroll; every pane
            // switch captures the outgoing view and applies the incoming one,
            // so split panes of one file move independently.
            "split_right" | "split_down" => {
                self.split_validate();
                let dir = if cmd == "split_right" {
                    editor::split::Direction::LeftRight
                } else {
                    editor::split::Direction::TopBottom
                };
                let buf_id = self.workspace.borrow().active_buffer().map(|b| b.id as u32);
                if let Some(buf_id) = buf_id {
                    if self.split_views.is_none() {
                        self.split_views = Some(editor::split::SplitViews::new(buf_id));
                    }
                    // Pane 0 (or the current pane) starts from the live caret.
                    self.split_capture_active_view();
                    if let Some(sv) = self.split_views.as_mut() {
                        let pane = sv.layout.active;
                        sv.split(pane, dir); // new pane copies the view, focus stays
                    }
                    self.split_apply_active_view();
                    self.request_redraw();
                }
            }
            "focus_next_pane" | "focus_prev_pane" => {
                self.split_validate();
                if self.split_views.is_some() {
                    self.split_capture_active_view();
                    if let Some(sv) = self.split_views.as_mut() {
                        if sv.layout.panes().len() > 1 {
                            if cmd == "focus_next_pane" {
                                sv.layout.focus_next();
                            } else {
                                sv.layout.focus_prev();
                            }
                            self.ensure_cursor_visible = true;
                            self.preferred_visual_x = None;
                        }
                    }
                    self.split_apply_active_view();
                    self.request_redraw();
                }
            }
            "close_pane" => {
                self.split_validate();
                if self.split_views.is_some() {
                    self.split_capture_active_view();
                    let pane = self.split_views.as_ref().map(|sv| sv.layout.active);
                    let mut closed_last = false;
                    if let (Some(sv), Some(pane)) = (self.split_views.as_mut(), pane) {
                        closed_last = sv.close(pane).is_none();
                    }
                    if closed_last {
                        // Last pane: single editor again; the Buffer already
                        // holds the live caret we captured a moment ago.
                        self.split_views = None;
                    } else {
                        self.split_apply_active_view();
                    }
                    self.ensure_cursor_visible = true;
                    self.preferred_visual_x = None;
                    self.request_redraw();
                }
            }
            "expand_selection_to_indentation" => {
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.expand_selection_to_indentation();
                }
                self.preferred_visual_x = None;
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "expand_selection" => {
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.expand_selection();
                }
                self.preferred_visual_x = None;
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "transpose" => {
                self.workspace.borrow_mut().promote_active_preview();
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.transpose();
                }
                self.preferred_visual_x = None;
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "reopen_closed_tab" => {
                if self.workspace.borrow_mut().reopen_closed_tab().is_some() {
                    self.preferred_visual_x = None;
                    self.ensure_cursor_visible = true;
                    self.save_session();
                }
                self.request_redraw();
            }
            "close_other_tabs" => {
                self.request_close_other_tabs();
            }
            "close_tabs_to_right" => {
                let idx = self.workspace.borrow().active_tab;
                self.request_close_tabs_to_right(idx);
            }
            "copy_file_path" => {
                let text = self.workspace.borrow().active_buffer().map(|b| {
                    b.path
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| b.title())
                });
                if let Some(t) = text {
                    let _ = self.clipboard.set_text(&t);
                }
            }
            "save_all" => self.execute_action(MenuAction::SaveAll, event_loop),
            "toggle_bookmark" => {
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.toggle_bookmark();
                }
                self.request_redraw();
            }
            "next_bookmark" => {
                self.record_nav_origin();
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.next_bookmark();
                }
                self.preferred_visual_x = None;
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "prev_bookmark" => {
                self.record_nav_origin();
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.prev_bookmark();
                }
                self.preferred_visual_x = None;
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "clear_bookmarks" => {
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.clear_bookmarks();
                }
                self.request_redraw();
            }
            "insert_line_below" => {
                self.workspace.borrow_mut().promote_active_preview();
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.insert_line_below();
                }
                self.preferred_visual_x = None;
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "insert_line_above" => {
                self.workspace.borrow_mut().promote_active_preview();
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.insert_line_above();
                }
                self.preferred_visual_x = None;
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "toggle_line_numbers" => {
                let mut cfg = self.config.borrow_mut();
                cfg.show_line_numbers = !cfg.show_line_numbers;
                let _ = save_settings_file(&cfg);
                drop(cfg);
                self.request_redraw();
            }
            "toggle_menu_bar" => {
                let mut cfg = self.config.borrow_mut();
                cfg.show_menu_bar = !cfg.show_menu_bar;
                self.open_menu = None;
                self.collapsed_menu_open = false;
                let _ = save_settings_file(&cfg);
                drop(cfg);
                self.request_redraw();
            }
            "toggle_sidebar" => self.execute_action(MenuAction::ToggleSidebar, event_loop),
            "focus_sidebar" => self.focus_sidebar(),
            "zoom_in" => {
                let mut cfg = self.config.borrow_mut();
                cfg.zoom_font(Some(1.0));
                let _ = save_settings_file(&cfg);
                if let Some(gpu) = &mut self.gpu {
                    gpu.apply_config(&cfg);
                }
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "zoom_out" => {
                let mut cfg = self.config.borrow_mut();
                cfg.zoom_font(Some(-1.0));
                let _ = save_settings_file(&cfg);
                if let Some(gpu) = &mut self.gpu {
                    gpu.apply_config(&cfg);
                }
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "zoom_reset" => {
                let mut cfg = self.config.borrow_mut();
                cfg.zoom_font(None);
                let _ = save_settings_file(&cfg);
                if let Some(gpu) = &mut self.gpu {
                    gpu.apply_config(&cfg);
                }
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "add_folder" => self.execute_action(MenuAction::AddFolderToProject, event_loop),
            "open_recent" => self.open_recent_files(),
            "open_project" => self.execute_action(MenuAction::OpenProject, event_loop),
            "save_project" => self.execute_action(MenuAction::SaveProjectAs, event_loop),
            "reload_syntax" => {
                if let Some(gpu) = &mut self.gpu {
                    gpu.syntax_engine = SyntaxEngine::new(&syntax_dir_path());
                    gpu.editor_cache_key.0 = 0;
                }
                self.request_redraw();
            }
            "soft_undo" | "soft_redo" => {
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    if cmd == "soft_undo" {
                        buf.soft_undo();
                    } else {
                        buf.soft_redo();
                    }
                }
                self.preferred_visual_x = None;
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "about" => self.execute_action(MenuAction::About, event_loop),
            "new_tab" => self.execute_action(MenuAction::NewTab, event_loop),
            "close_tab" => self.execute_action(MenuAction::CloseTab, event_loop),
            "open" => self.execute_action(MenuAction::Open, event_loop),
            "save" => self.execute_action(MenuAction::Save, event_loop),
            "save_as" => self.execute_action(MenuAction::SaveAs, event_loop),
            "quit" => self.execute_action(MenuAction::Quit, event_loop),
            "undo" => self.execute_action(MenuAction::Undo, event_loop),
            "redo" => self.execute_action(MenuAction::Redo, event_loop),
            "cut" => self.execute_action(MenuAction::Cut, event_loop),
            "copy" => self.execute_action(MenuAction::Copy, event_loop),
            "paste" => self.execute_action(MenuAction::Paste, event_loop),
            "paste_and_indent" => {
                match self.clipboard.get_text() {
                    Ok(text) => {
                        if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                            buf.paste_and_indent(&text);
                        }
                        self.workspace.borrow_mut().promote_active_preview();
                        self.ensure_cursor_visible = true;
                    }
                    // bug-01: a failed read must surface its status notice.
                    Err(_) => {}
                }
                self.request_redraw();
            }
            "select_all" => self.execute_action(MenuAction::SelectAll, event_loop),
            "select_line" => {
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.select_line_extend();
                }
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "delete_line" => {
                self.workspace.borrow_mut().promote_active_preview();
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.delete_line();
                }
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "duplicate_line" => {
                self.workspace.borrow_mut().promote_active_preview();
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.duplicate_line();
                }
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "join_lines" => {
                self.workspace.borrow_mut().promote_active_preview();
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.join_lines();
                }
                self.preferred_visual_x = None;
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "trim_trailing_whitespace" => {
                self.workspace.borrow_mut().promote_active_preview();
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.trim_trailing_whitespace();
                }
                self.preferred_visual_x = None;
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "jump_to_matching_bracket" => {
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.jump_to_matching_bracket(false);
                }
                self.preferred_visual_x = None;
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "select_to_matching_bracket" => {
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.jump_to_matching_bracket(true);
                }
                self.preferred_visual_x = None;
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "to_uppercase" => {
                self.workspace.borrow_mut().promote_active_preview();
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.transform_selection_case(true);
                }
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "to_lowercase" => {
                self.workspace.borrow_mut().promote_active_preview();
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.transform_selection_case(false);
                }
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "sort_lines" => {
                self.workspace.borrow_mut().promote_active_preview();
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.sort_lines();
                }
                self.preferred_visual_x = None;
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "unique_lines" => {
                self.workspace.borrow_mut().promote_active_preview();
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.unique_lines();
                }
                self.preferred_visual_x = None;
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "reverse_lines" => {
                self.workspace.borrow_mut().promote_active_preview();
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.reverse_lines();
                }
                self.preferred_visual_x = None;
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "to_title_case" | "swap_case" | "to_snake_case" | "to_camel_case" | "sort_lines_case_sensitive" => {
                self.workspace.borrow_mut().promote_active_preview();
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    match cmd {
                        "to_title_case" => { buf.to_title_case(); }
                        "swap_case" => { buf.swap_case(); }
                        "to_snake_case" => { buf.to_snake_case(); }
                        "to_camel_case" => { buf.to_camel_case(); }
                        "sort_lines_case_sensitive" => { buf.sort_lines_case_sensitive(); }
                        _ => {}
                    }
                }
                self.preferred_visual_x = None;
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "move_line_up" => {
                self.workspace.borrow_mut().promote_active_preview();
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.move_lines_vertical(true);
                }
                self.preferred_visual_x = None;
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "move_line_down" => {
                self.workspace.borrow_mut().promote_active_preview();
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.move_lines_vertical(false);
                }
                self.preferred_visual_x = None;
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "delete_to_line_start" => {
                self.workspace.borrow_mut().promote_active_preview();
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.delete_to_line_start();
                }
                self.preferred_visual_x = None;
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "delete_to_line_end" => {
                self.workspace.borrow_mut().promote_active_preview();
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.delete_to_line_end();
                }
                self.preferred_visual_x = None;
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "center_cursor" => {
                if let Some(gpu) = &self.gpu {
                    let line_h = self.config.borrow().line_height;
                    if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                        let cy = gpu
                            .cached_visual_runs
                            .iter()
                            .find(|r| r.line_i == buf.cursor_line)
                            .map(|r| r.line_top)
                            .unwrap_or(buf.cursor_line as f32 * line_h);
                        buf.scroll_y = (cy - gpu.last_viewport_h * 0.5 + line_h * 0.5).max(0.0);
                    }
                    self.ensure_cursor_visible = false;
                }
                self.request_redraw();
            }
            "skip_and_select_next" => {
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.skip_next_occurrence();
                }
                self.preferred_visual_x = None;
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "word_count" => {
                if let Some(buf) = self.workspace.borrow().active_buffer() {
                    let (lines, words, chars, bytes) = buf.stats();
                    self.modal = Some(ModalDialog::new(
                        "Document Statistics",
                        format!("Lines : {lines}\nWords : {words}\nChars : {chars}\nBytes : {bytes}"),
                    ));
                    self.request_redraw();
                }
            }
            "toggle_comment" => {
                self.workspace.borrow_mut().promote_active_preview();
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.toggle_comment();
                }
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "indent_lines" => {
                let tab_size = self.config.borrow().tab_size;
                self.workspace.borrow_mut().promote_active_preview();
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.indent_lines(tab_size);
                }
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "unindent_lines" => {
                let tab_size = self.config.borrow().tab_size;
                self.workspace.borrow_mut().promote_active_preview();
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.unindent(tab_size);
                }
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "reindent_lines" => {
                let tab_size = self.config.borrow().tab_size;
                self.workspace.borrow_mut().promote_active_preview();
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.reindent_lines(tab_size);
                }
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "wrap_lines" | "increment_number" | "decrement_number" => {
                self.workspace.borrow_mut().promote_active_preview();
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    match cmd {
                        "wrap_lines" => { buf.wrap_lines(80); }
                        "increment_number" => { buf.adjust_number_at_cursors(1); }
                        _ => { buf.adjust_number_at_cursors(-1); }
                    }
                }
                self.preferred_visual_x = None;
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "toggle_word_wrap" => {
                let wrap = {
                    let mut cfg = self.config.borrow_mut();
                    cfg.word_wrap = !cfg.word_wrap;
                    let _ = save_settings_file(&cfg);
                    cfg.word_wrap
                };
                if wrap {
                    if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                        buf.scroll_x = 0.0;
                    }
                }
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "open_settings" => self.execute_action(MenuAction::OpenSettings, event_loop),
            "open_keybindings" => self.execute_action(MenuAction::OpenKeyBindings, event_loop),
            "select_color_scheme" => self.open_color_scheme_picker(),
            "select_ui_theme" => self.open_ui_theme_picker(),
            "check_updates" => self.execute_action(MenuAction::CheckUpdates, event_loop),
            "pnt_show_stats" => {
                if !self.lua_vm.is_pnt_active() {
                    self.modal = Some(ModalDialog::new(
                        "PNT Plugin Stats",
                        "PNT inactive (0 bytes)".to_string(),
                    ));
                } else {
                    let stats = self.lua_vm.pnt_plugin_stats();
                    let body = if stats.is_empty() {
                        "PNT active (no plugin ledgers recorded)".to_string()
                    } else {
                        let mut lines = vec![
                            "Plugin           | State     | Conns | Calls | Avg ms | Max ms | Strikes | Errors".to_string(),
                            "-----------------+-----------+-------+-------+--------+--------+---------+-------".to_string(),
                        ];
                        for s in stats {
                            let avg_ms = if s.calls > 0 {
                                (s.total_us as f64 / s.calls as f64) / 1000.0
                            } else {
                                0.0
                            };
                            let max_ms = s.max_us as f64 / 1000.0;
                            lines.push(format!(
                                "{:<16} | {:<9} | {:>5} | {:>5} | {:>6.2} | {:>6.2} | {:>7} | {:>6}",
                                s.plugin_id,
                                s.state.as_str(),
                                s.conns,
                                s.calls,
                                avg_ms,
                                max_ms,
                                s.strikes_in_window,
                                s.errors
                            ));
                        }
                        lines.join("\n")
                    };
                    self.modal = Some(ModalDialog::new("PNT Plugin Stats", body));
                }
                self.request_redraw();
            }
            "pnt_resume_plugin" => {
                if !self.lua_vm.is_pnt_active() {
                    self.modal = Some(ModalDialog::new(
                        "PNT: Resume Plugin",
                        "PNT inactive (no suspended plugins)".to_string(),
                    ));
                } else {
                    let suspended: Vec<String> = self
                        .lua_vm
                        .pnt_plugin_stats()
                        .into_iter()
                        .filter(|s| s.state == crate::pnt::PluginState::Suspended)
                        .map(|s| s.plugin_id)
                        .collect();
                    if suspended.is_empty() {
                        self.modal = Some(ModalDialog::new(
                            "PNT: Resume Plugin",
                            "No suspended PNT plugins.".to_string(),
                        ));
                    } else {
                        let mut resumed = Vec::new();
                        for pid in suspended {
                            if self.lua_vm.resume_pnt_plugin(&pid) {
                                resumed.push(pid);
                            }
                        }
                        self.pnt_status_notice = None;
                        self.modal = Some(ModalDialog::new(
                            "PNT: Resume Plugin",
                            format!("Resumed: {}", resumed.join(", ")),
                        ));
                    }
                }
                self.request_redraw();
            }
            "package_review_bus_grants" => {
                let grants = self.lua_vm.list_bus_grants();
                if grants.is_empty() {
                    self.modal = Some(ModalDialog::new(
                        "Package: Review Bus Grants",
                        "No bus grants recorded in plugins/local/grants.moon.".to_string(),
                    ));
                } else {
                    let items: Vec<PaletteItem> = grants
                        .into_iter()
                        .map(|g| PaletteItem {
                            id: format!("{}\t{}\t{}", g.subscriber, g.topic_pattern, g.publisher),
                            label: format!(
                                "{} <- {} (publisher: {}) [Enter to Revoke]",
                                g.subscriber, g.topic_pattern, g.publisher
                            ),
                        })
                        .collect();
                    self.palette = Some(CommandPalette::new(items, PaletteMode::BusGrants));
                }
                self.request_redraw();
            }
            "package_refresh_index" => {
                if self.event_proxy.is_some() {
                    self.spawn_index_refresh(true);
                } else {
                    self.modal = Some(ModalDialog::new(
                        "Package: Refresh Index",
                        "Headless mode: background index refresh skipped.".to_string(),
                    ));
                }
                self.request_redraw();
            }
            "package_install_plugin" => {
                self.open_package_install_palette();
                self.request_redraw();
            }
            "package_update_plugins" => {
                self.open_package_update_palette();
                self.request_redraw();
            }
            "package_update_all_plugins" => {
                self.start_update_all_plugins();
                self.request_redraw();
            }
            "package_remove_plugin" => {
                let lock = crate::package_mgr::load_plugins_lock(&self.lua_vm.lua, &plugins_dir_path());
                if lock.is_empty() {
                    self.modal = Some(ModalDialog::new(
                        "Package: Remove Plugin",
                        "No installed packages found in plugins/installed/.\n(Note: plugins/local/ is protected and plugins/builtin/ cannot be removed.)".to_string(),
                    ));
                } else {
                    let items: Vec<PaletteItem> = lock
                        .into_iter()
                        .map(|e| PaletteItem {
                            id: e.name.clone(),
                            label: format!("{} v{} ({})", e.name, e.version, e.source),
                        })
                        .collect();
                    self.palette = Some(CommandPalette::new(items, PaletteMode::PackageRemove));
                }
                self.request_redraw();
            }
            "package_open_plugin" => {
                let summary = self.lua_vm.list_plugins_summary();
                let items = build_open_plugin_items(summary);
                if items.is_empty() {
                    self.modal = Some(ModalDialog::new(
                        "Package: Open Plugin",
                        "No plugins discovered.".to_string(),
                    ));
                } else {
                    self.palette = Some(CommandPalette::new(items, PaletteMode::PackageOpenPlugin));
                }
                self.request_redraw();
            }
            "package_list_plugins" => {
                let summary = self.lua_vm.list_plugins_summary();
                if summary.is_empty() {
                    self.modal = Some(ModalDialog::new(
                        "Package: List Installed Plugins",
                        "No manifested plugins discovered.".to_string(),
                    ));
                } else {
                    let rows: Vec<PluginListRow> = summary
                        .into_iter()
                        .map(|(name, ver, origin, active, perms)| {
                            let org = match origin {
                                crate::plugin_manifest::PluginOrigin::Builtin => "builtin",
                                crate::plugin_manifest::PluginOrigin::Installed => "installed",
                                crate::plugin_manifest::PluginOrigin::Local => "local",
                            };
                            let st = if active { "loaded" } else { "idle" };
                            let mut plist = Vec::new();
                            if perms.ffi { plist.push("ffi"); }
                            if perms.process { plist.push("process"); }
                            if perms.net { plist.push("net"); }
                            if perms.fs { plist.push("fs"); }
                            let pstr = if plist.is_empty() { "none".to_string() } else { plist.join(",") };
                            PluginListRow {
                                name,
                                version: ver,
                                origin: org.to_string(),
                                state: st.to_string(),
                                perms: pstr,
                            }
                        })
                        .collect();
                    // Pick a body layout that survives the current window width:
                    // the aligned table when every line fits the modal body,
                    // otherwise per-plugin key/value blocks that never break
                    // mid-table.
                    let logical_w = self
                        .gpu
                        .as_ref()
                        .map(|g| g.width as f32 / g.scale_factor)
                        .unwrap_or(1100.0);
                    let body = if plugin_table_fits(&rows, modal_body_avail_w(logical_w)) {
                        format_plugin_table(&rows)
                    } else {
                        format_plugin_blocks(&rows)
                    };
                    self.modal = Some(ModalDialog::new(
                        "Package: List Installed Plugins",
                        body,
                    ));
                }
                self.request_redraw();
            }
            "package_reload_plugins" => {
                let errs = self.reload_plugins_and_bindings();
                if errs.is_empty() {
                    self.modal = Some(ModalDialog::new(
                        "Package: Reload Plugins",
                        "Plugins reloaded cleanly.".to_string(),
                    ));
                } else {
                    self.modal = Some(ModalDialog::new(
                        "Plugin Reload Error",
                        Self::format_reload_errors(errs),
                    ));
                }
                self.request_redraw();
            }
            "package_install_local_archive" => {
                if self.window.is_none() {
                    return false;
                }
                if let Some(path) = rfd::FileDialog::new()
                    .add_filter("Plugin Archive", &["tar.gz", "tgz", "zip", "gz"])
                    .pick_file()
                {
                    match crate::package_mgr::install_from_archive(
                        &self.lua_vm.lua,
                        &plugins_dir_path(),
                        &path,
                        "local_archive",
                        "",
                        "",
                        None,
                        None,
                        env!("CARGO_PKG_VERSION"),
                    ) {
                        Ok(m) => {
                            let warn = if m.permissions.ffi || m.permissions.process {
                                "\n\n⚠ High-risk permissions (ffi/process) declared; confirmation will be prompted on activation."
                            } else {
                                ""
                            };
                            let reload_errs = self.reload_plugins_and_bindings();
                            let reload_hint = if reload_errs.is_empty() {
                                "Plugins reloaded automatically.".to_string()
                            } else {
                                format!(
                                    "Reload completed with errors:\n{}",
                                    Self::format_reload_errors(reload_errs)
                                )
                            };
                            self.modal = Some(ModalDialog::new(
                                "Plugin Installed",
                                format!(
                                    "Installed '{}' v{} to plugins/installed/.{warn}\n\n{reload_hint}",
                                    m.name, m.version
                                ),
                            ));
                        }
                        Err(e) => {
                            self.modal = Some(ModalDialog::new("Local Archive Install Failed", e));
                        }
                    }
                }
                self.request_redraw();
            }
            "next_tab" => {
                self.workspace.borrow_mut().next_tab();
                self.preferred_visual_x = None;
                self.request_redraw();
            }
            "prev_tab" => {
                self.workspace.borrow_mut().prev_tab();
                self.preferred_visual_x = None;
                self.request_redraw();
            }
            cmd if cmd.starts_with("switch_tab_") => {
                if let Ok(n) = cmd["switch_tab_".len()..].parse::<usize>() {
                    if n >= 1 {
                        self.record_nav_origin();
                        self.workspace.borrow_mut().switch_tab(n - 1);
                        self.preferred_visual_x = None;
                        self.ensure_cursor_visible = true;
                        self.request_redraw();
                    }
                }
            }
            "move_tab_left" => {
                self.workspace.borrow_mut().move_tab_left();
                self.save_session();
                self.request_redraw();
            }
            "move_tab_right" => {
                self.workspace.borrow_mut().move_tab_right();
                self.save_session();
                self.request_redraw();
            }
            "doc_start" => {
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.move_doc_start(false);
                }
                self.preferred_visual_x = None;
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "doc_start_select" => {
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.move_doc_start(true);
                }
                self.preferred_visual_x = None;
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "doc_end" => {
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.move_doc_end(false);
                }
                self.preferred_visual_x = None;
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            "doc_end_select" => {
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.move_doc_end(true);
                }
                self.preferred_visual_x = None;
                self.ensure_cursor_visible = true;
                self.request_redraw();
            }
            other => {
                match self.lua_vm.run_command(other) {
                    Ok(true) => {
                        self.flush_lua_effects();
                        self.sync_tui_window(event_loop);
                        self.request_redraw();
                    }
                    Ok(false) => {
                        self.maybe_show_pending_permission_modal();
                        return false;
                    }
                    Err(e) => {
                        self.modal = Some(ModalDialog::new(format!("Plugin Error: {other}"), e));
                        self.request_redraw();
                    }
                }
            }
        }
        true
    }

    /// m2-05: the audit-table id (`crate::keymap`) of the context that owns
    /// the keyboard right now: a plugin Popup TUI wins over a plugin
    /// Workarea TUI tab, and the editor keymap is the fallback. Popup and
    /// tab contexts are the ids the plugin declared at open/create time.
    fn focused_help_context(&self) -> String {
        let popup = self.tui.borrow().context.clone();
        let workarea = self
            .workspace
            .borrow()
            .active_terminal()
            .and_then(|t| self.lua_vm.term_context(t.id));
        crate::keymap::focused_context_id(popup.as_deref(), workarea.as_deref())
    }

    /// m2-05: open the F1 context help dialog. The keys shown come from
    /// `crate::keymap::keybinding_table()` - the single source of truth the
    /// manual is generated from - never from a second copy.
    fn open_context_help(&mut self) {
        let id = self.focused_help_context();
        let table = crate::keymap::keybinding_table();
        let (title, body) = crate::keymap::help_dialog_for(&table, &id);
        self.modal = Some(ModalDialog::context_help(title, body));
        // The dialog draws on the MAIN window: pull focus there when a Popup
        // TUI window owns it, else the keys that close it keep reaching the
        // popup (whose own F1 handling above still toggles it back).
        if let Some(w) = &self.window {
            w.focus_window();
        }
        self.request_redraw();
    }

    fn sync_tui_window(&mut self, event_loop: Option<&ActiveEventLoop>) {
        let (want_close, want_open, cols, rows, title) = {
            let mut t = self.tui.borrow_mut();
            let c = t.pending_close_window;
            let o = t.pending_open_window;
            t.pending_close_window = false;
            t.pending_open_window = false;
            (c, o, t.cols, t.rows, t.window_title.clone())
        };
        if want_close {
            self.tui_window = None;
        }
        if want_open {
            let cell_w = crate::tui::PX_CELL_W;
            let cell_h = crate::tui::PX_CELL_H;
            let lw = (cols as f32 * cell_w).ceil() as f64;
            let lh = (rows as f32 * cell_h).ceil() as f64;
            if let Some(tw) = &self.tui_window {
                tw.window.set_title(&title);
                let _ = tw.window.request_inner_size(winit::dpi::LogicalSize::new(lw, lh));
                tw.window.focus_window();
                tw.window.request_redraw();
            } else {
                #[allow(unused_mut)]
                let mut attrs = Window::default_attributes()
                    .with_title(&title)
                    .with_inner_size(winit::dpi::LogicalSize::new(lw, lh));
                // win-01b: Popup TUI windows are never position-remembered;
                // open them centered over the MAIN window (physical px) so
                // they land on the monitor the main window is on, never on a
                // lost display. No main position (Wayland) -> WM placement.
                if let Some(main) = self.window.as_ref() {
                    if let Some(pos) = main.outer_position().ok().filter(|p| !(p.x == 0 && p.y == 0)) {
                        let size = main.outer_size();
                        let sf = main.scale_factor();
                        let pw = (lw * sf).round() as u32;
                        let ph = (lh * sf).round() as u32;
                        let (px, py) = popup_tui_position((pos.x, pos.y, size.width, size.height), (pw, ph));
                        attrs = attrs.with_position(winit::dpi::Position::Physical(
                            winit::dpi::PhysicalPosition::new(px, py),
                        ));
                    }
                }
                #[cfg(target_os = "windows")]
                if let Some(tb_icon) = load_window_icon(48) {
                    attrs = attrs.with_taskbar_icon(Some(tb_icon));
                }
                if let Some(win) = event_loop.and_then(|el| el.create_window(attrs).ok()) {
                    let win = Arc::new(win);
                    win.set_window_icon(load_window_icon(32));
                    #[cfg(target_os = "windows")]
                    {
                        win.set_taskbar_icon(load_window_icon(48));
                        apply_win32_taskbar_icon(&win);
                    }
                    win.set_visible(true);
                    win.request_redraw();
                    self.tui_window = Some(TuiWindow::new(win));
                }
            }
        }
        self.sync_game_window(event_loop);
    }

    fn has_pending_game_window_ops(&self) -> bool {
        self.lua_vm.game_pending_open.borrow().is_some()
            || self.lua_vm.game_pending_close.get()
            || self.lua_vm.game_pending_present.get()
            || self.lua_vm.game_pending_fullscreen.get().is_some()
    }

    fn game_debug_tab_title(title: &str) -> String {
        let t = title.trim();
        if t.is_empty() {
            "Debug Output".to_string()
        } else {
            format!("Debug Output: {t}")
        }
    }

    fn close_game_window(&mut self, reason: &str) {
        self.lua_vm.game_loop.borrow_mut().stop();
        let closed_title = self.game_window.take().map(|gw| gw.base_title().to_string());
        self.game_cursor_pos = None;
        self.game_pending_move = None;
        self.game_last_logical = None;
        self.game_cursor_applied = None;
        self.game_custom_cursors.clear();
        *self.lua_vm.game_cursor_spec.borrow_mut() = None;
        *self.lua_vm.game_surface.borrow_mut() = None;
        if let Some(title) = closed_title {
            // Keep the game's Debug Output tab open so the closing log remains visible.
            log_diag(&format!("[pyro.game] closed: {title} ({reason})"));
            self.lua_vm.dispatch_game_close();
            self.sync_live_debug_output_tab();
        } else if reason == "pyro.game.close()" {
            log_diag(&format!("[pyro.game] closed: (no window) ({reason})"));
            self.lua_vm.dispatch_game_close();
            self.sync_live_debug_output_tab();
        }
        self.request_redraw();
    }

    /// Apply `pyro.game.set_cursor` to the game window (system shape, custom PNG, or hidden).
    fn apply_game_cursor(&mut self, event_loop: &ActiveEventLoop) {
        let Some(gw) = self.game_window.as_ref() else {
            return;
        };
        let win = gw.window_arc();
        let icon = self.lua_vm.game_cursor_icon.borrow().clone();
        let spec = self.lua_vm.game_cursor_spec.borrow().clone();
        let tag = match (&icon, &spec) {
            (Some(i), _) => format!("icon:{i}"),
            (None, Some(cursor_api::CursorSpec::Hidden { .. })) => "hidden".to_string(),
            (None, Some(cursor_api::CursorSpec::Image { path, hot_x, hot_y, size, .. })) => {
                format!("img:{}:{}:{}:{:?}", path.display(), hot_x, hot_y, size)
            }
            _ => "default".to_string(),
        };
        if self.game_cursor_applied.as_deref() == Some(tag.as_str()) {
            return;
        }
        match (&icon, &spec) {
            (Some(i), _) => {
                let shape = match i.as_str() {
                    "pointer" | "hand" => winit::window::CursorIcon::Pointer,
                    "text" | "ibeam" => winit::window::CursorIcon::Text,
                    "crosshair" => winit::window::CursorIcon::Crosshair,
                    "wait" | "busy" => winit::window::CursorIcon::Wait,
                    "grab" => winit::window::CursorIcon::Grab,
                    "grabbing" => winit::window::CursorIcon::Grabbing,
                    "not-allowed" => winit::window::CursorIcon::NotAllowed,
                    "help" => winit::window::CursorIcon::Help,
                    "move" => winit::window::CursorIcon::AllScroll,
                    "ew-resize" => winit::window::CursorIcon::EwResize,
                    "ns-resize" => winit::window::CursorIcon::NsResize,
                    "nwse-resize" => winit::window::CursorIcon::NwseResize,
                    "nesw-resize" => winit::window::CursorIcon::NeswResize,
                    _ => winit::window::CursorIcon::Default,
                };
                win.set_cursor_visible(true);
                win.set_cursor(shape);
            }
            (None, Some(cursor_api::CursorSpec::Hidden { .. })) => {
                win.set_cursor_visible(false);
            }
            (
                None,
                Some(cursor_api::CursorSpec::Image {
                    path,
                    hot_x,
                    hot_y,
                    size,
                    owner_plugin,
                }),
            ) => {
                if !self.game_custom_cursors.contains_key(&tag) {
                    let scale = win.scale_factor();
                    if let Ok(dec) = self.lua_vm.load_cursor_rgba(
                        path,
                        *hot_x,
                        *hot_y,
                        *size,
                        scale,
                        owner_plugin.as_deref(),
                    ) {
                        if let Ok(src) = winit::window::CustomCursor::from_rgba(
                            dec.rgba,
                            dec.width,
                            dec.height,
                            dec.hot_x,
                            dec.hot_y,
                        ) {
                            let handle = event_loop.create_custom_cursor(src);
                            self.game_custom_cursors.insert(tag.clone(), handle);
                        }
                    }
                }
                if let Some(handle) = self.game_custom_cursors.get(&tag) {
                    win.set_cursor_visible(true);
                    win.set_cursor(winit::window::Cursor::Custom(handle.clone()));
                }
            }
            _ => {
                win.set_cursor_visible(true);
                win.set_cursor(winit::window::CursorIcon::Default);
            }
        }
        self.game_cursor_applied = Some(tag);
    }

    fn sync_game_window(&mut self, event_loop: Option<&ActiveEventLoop>) {
        if self.lua_vm.game_pending_close.replace(false) {
            self.close_game_window("pyro.game.close()");
        }
        let pending_open = self.lua_vm.game_pending_open.borrow_mut().take();
        if let Some(req) = pending_open {
            if self.game_window.is_some() {
                self.close_game_window("relaunch");
            }
            let game_start_seq = crate::console::latest_seq();
            let game_tab_title = Self::game_debug_tab_title(&req.title);
            if let Some(el) = event_loop {
                match game::window::GameWindow::new_with_options(
                    el,
                    req.w,
                    req.h,
                    req.scale,
                    req.scale_auto,
                    &req.title,
                    req.backend,
                ) {
                    Ok(mut gw) => {
                        if req.fullscreen {
                            gw.set_fullscreen(true);
                        }
                        self.lua_vm.game_is_fullscreen.set(gw.is_fullscreen);
                        if let Some(surf) = self.lua_vm.game_surface.borrow_mut().as_mut() {
                            surf.scale = gw.resolved_scale;
                            let gpu_active =
                                gw.backend_info.active == game::GameBackendMode::Gpu
                                    && cfg!(feature = "gpu");
                            surf.compositor_active =
                                surf.compositor_requested.resolve_active(gpu_active);
                        }
                        if let Some(surf) = self.lua_vm.game_surface.borrow().as_ref() {
                            if let Err(e) = gw.present(surf) {
                                eprintln!("[pyro.game] initial present failed: {e}");
                                log_diag(&format!("[pyro.game] initial present failed: {e}"));
                            }
                        }
                        *self.lua_vm.game_backend_info.borrow_mut() = gw.backend_info.clone();
                        gw.request_redraw();
                        self.game_window = Some(gw);
                        // Per-game dedicated Debug Output tab (reused on relaunch, stays open after exit).
                        self.open_debug_output_tab(&game_tab_title, game_start_seq, true);
                    }
                    Err(e) => {
                        eprintln!("[pyro.game] failed to open game window: {e}");
                        log_diag(&format!("[pyro.game] failed to open game window: {e}"));
                        self.open_debug_output_tab(&game_tab_title, game_start_seq, true);
                    }
                }
            }
        }
        if let Some(fs_on) = self.lua_vm.game_pending_fullscreen.take() {
            if let Some(gw) = self.game_window.as_mut() {
                gw.set_fullscreen(fs_on);
                self.lua_vm.game_is_fullscreen.set(gw.is_fullscreen);
            }
        }
        if self.lua_vm.game_pending_present.replace(false) {
            if let (Some(gw), Some(surf)) = (
                self.game_window.as_mut(),
                self.lua_vm.game_surface.borrow().as_ref(),
            ) {
                let prof = game::loop_state::is_profile_enabled();
                let t0 = if prof { Some(std::time::Instant::now()) } else { None };
                if let Err(e) = gw.present(surf) {
                    eprintln!("[pyro.game] present failed: {e}");
                    log_diag(&format!("[pyro.game] present failed: {e}"));
                }
                if let Some(start) = t0 {
                    self.game_profiler
                        .record_stage("present_acquire", gw.last_acquire_ms);
                    self.game_profiler
                        .record_stage("present_total", start.elapsed().as_secs_f64() * 1000.0);
                }
                *self.lua_vm.game_backend_info.borrow_mut() = gw.backend_info.clone();
            }
        }
    }

    fn handle_tui_key(&mut self, event_loop: &ActiveEventLoop, key: &Key, text: Option<&str>) {
        let ctrl = self.modifiers.control_key();
        let shift = self.modifiers.shift_key();
        let alt = self.modifiers.alt_key();
        // m2-05: F1 belongs to the context help dialog, not to the popup's
        // Lua. Pressed again while the dialog is open (the Popup TUI window
        // keeps focus until the dialog pulls it to the main window) it
        // closes it, so F1 toggles from either window.
        if matches!(key, Key::Named(NamedKey::F1)) && !(ctrl || shift || alt) {
            if self.modal.as_ref().is_some_and(|m| m.help_dialog) {
                self.modal = None;
                self.modal_dragging = false;
            } else {
                self.open_context_help();
            }
            self.request_redraw();
            return;
        }
        // m2-01c: route the winit press through the shared popup key-event
        // shaper, then the shared `dispatch_tui_key` entry (harness parity).
        let (key_name, text_opt) = tui_key_event_fields(key, text, ctrl, alt);
        self.lua_vm.dispatch_tui_key(&self.tui, key_name, text_opt, ctrl, shift, alt);
        self.flush_lua_effects();
        self.sync_tui_window(Some(event_loop));
        self.request_redraw();
    }

    fn mouse_mods(&self) -> tui_mouse::Mods {
        tui_mouse::Mods {
            shift: self.modifiers.shift_key(),
            ctrl: self.modifiers.control_key(),
            alt: self.modifiers.alt_key(),
        }
    }

    /// tui-mouse: hand one raw mouse input to the Popup TUI subscriber.
    /// `pos` is logical px in the surface the grid is laid out in. Returns
    /// true when an event was delivered. An unsubscribed popup costs one nil
    /// check (and plain cursor motion without a held button not even that).
    fn deliver_popup_mouse(
        &mut self,
        raw: tui_mouse::RawMouse,
        pos: (f32, f32),
        grid: tui_mouse::Grid,
        event_loop: Option<&ActiveEventLoop>,
    ) -> bool {
        if raw == tui_mouse::RawMouse::Moved && !self.tui_mouse.is_held() {
            return false;
        }
        let subscribed = self.lua_vm.tui_has_mouse(&self.tui);
        let mods = self.mouse_mods();
        let Some(ev) = self.tui_mouse.route(raw, pos, &grid, mods, subscribed) else {
            return false;
        };
        self.lua_vm.dispatch_tui_mouse(&self.tui, &ev);
        self.flush_lua_effects();
        self.sync_tui_window(event_loop);
        self.request_redraw();
        true
    }

    /// tui-mouse: a mouse event on the Popup TUI's own OS window.
    fn route_tui_window_mouse(&mut self, event: &WindowEvent, event_loop: &ActiveEventLoop) {
        if let WindowEvent::CursorMoved { position, .. } = event {
            self.tui_cursor_pos = (position.x as f32, position.y as f32);
        }
        let Some(raw) = tui_mouse::raw_from_window_event(event) else {
            return;
        };
        let Some(tw) = &self.tui_window else {
            return;
        };
        let s = tw.scale_factor.max(0.1);
        let (cols, rows) = {
            let t = self.tui.borrow();
            (t.cols, t.rows)
        };
        let (cw, ch) = (crate::tui::PX_CELL_W, crate::tui::PX_CELL_H);
        let (ox, oy) = tui_mouse::window_grid_origin(tw.width as f32 / s, tw.height as f32 / s, cols, rows, cw, ch);
        let grid = tui_mouse::Grid { ox, oy, cell_w: cw, cell_h: ch, cols, rows };
        let pos = (self.tui_cursor_pos.0 / s, self.tui_cursor_pos.1 / s);
        self.deliver_popup_mouse(raw, pos, grid, Some(event_loop));
    }

    /// Returns the active top-most floating UI overlay in exact paint order.
    /// Shared with `GpuState::render` via `active_top_overlay` so render order
    /// and mouse Z-order cannot drift apart.
    fn top_overlay(&self) -> Option<TopOverlay> {
        let help_open = self.modal.as_ref().is_some_and(|m| m.help_dialog);
        let tui_overlay = {
            let t = self.tui.borrow();
            t.active && !t.is_window && !help_open
        };
        active_top_overlay(
            tui_overlay,
            self.palette.is_some(),
            self.search_bar.is_some(),
            self.modal.is_some(),
            self.context_menu.is_some(),
            self.tab_fm.is_some(),
            self.editor_fm.is_some(),
            self.collapsed_menu_open,
            self.config.borrow().show_menu_bar,
            self.open_menu.is_some(),
            self.completion.is_some(),
        )
    }

    /// True when `(lx, ly)` lies on fixed window chrome drawn around/above the
    /// workarea tab grid (menu bar, tab bar, sidebar, status bar, scrollbar).
    fn chrome_blocks_pos(&self, lx: f32, ly: f32, logical_w: f32, logical_h: f32) -> bool {
        let (show_mb, show_sb) = {
            let c = self.config.borrow();
            (c.show_menu_bar, c.show_sidebar)
        };
        let tbar_top = tab_bar_top(show_mb);
        let content_top = tbar_top + TAB_BAR_HEIGHT;
        let content_bottom = (logical_h - STATUS_BAR_HEIGHT).max(content_top);
        let sb_w = if show_sb { SIDEBAR_WIDTH } else { 0.0 };
        let sb_right = (logical_w - SCROLLBAR_W).max(sb_w);
        ly < content_top || ly >= content_bottom || lx < sb_w || lx >= sb_right
    }

    /// Cancel any active Workarea TUI mouse hold/hover when an overlay takes
    /// priority. Drops a held button cleanly and, if hover was active without a
    /// hold, emits a single `leave` event so the plugin clears hover state.
    fn cancel_wa_mouse(&mut self, tab_id: Option<usize>) {
        let mods = self.mouse_mods();
        if let Some(ev) = self.wa_mouse.cancel(mods) {
            if let Some(id) = tab_id {
                if self.lua_vm.term_has_hover(id) {
                    self.lua_vm.emit_term_mouse(id, &ev);
                    self.flush_lua_effects();
                    self.request_redraw();
                }
            }
        }
    }

    /// tui-mouse: mouse routing for the MAIN window — overlay Popup TUI
    /// first, then floating UI overlays (blocking the Workarea tab even for
    /// outside-click dismissal), then fixed chrome, then the active Workarea
    /// TUI tab. Returns true when the event was delivered to a subscriber (the
    /// editor must not also act on it). Targets without a subscriber fall
    /// straight through to the existing editor/terminal behavior.
    /// Sync the OS hardware cursor with the active Workarea TUI tab's requested
    /// cursor spec when the pointer is strictly inside its content rectangle
    /// (and not covered by chrome, menus, tab bar, or floating overlays).
    fn sync_plugin_cursor(&mut self, event_loop: &ActiveEventLoop, phys_x: f32, phys_y: f32) {
        let gen = self.lua_vm.cursor_cache_generation();
        if self.cursor_cache_gen != gen {
            self.custom_cursor_handles.clear();
            self.applied_cursor_key = None;
            self.cursor_cache_gen = gen;
        }
        let Some((s, w, h)) = self
            .gpu
            .as_ref()
            .map(|g| (g.scale_factor, g.width as f32, g.height as f32))
        else {
            return;
        };
        let top = self.top_overlay();
        let tab_id = self.workspace.borrow().active_terminal_tab_id();
        let log_x = phys_x / s;
        let log_y = phys_y / s;
        let (inside, spec) = if top == Some(TopOverlay::PopupTui) {
            let (cols, rows) = {
                let t = self.tui.borrow();
                (t.cols, t.rows)
            };
            let (cw, ch) = (crate::tui::PX_CELL_W, crate::tui::PX_CELL_H);
            let (ox, oy) = tui_mouse::overlay_grid_origin(w / s, h / s, cols, rows, cw, ch);
            let in_popup = log_x >= ox
                && log_x < ox + (cols as f32) * cw
                && log_y >= oy
                && log_y < oy + (rows as f32) * ch;
            (in_popup, self.lua_vm.active_popup_cursor_spec())
        } else {
            let in_term = !self.chrome_blocks_pos(log_x, log_y, w / s, h / s);
            (in_term, tab_id.and_then(|id| self.lua_vm.term_cursor_spec(id)))
        };
        let blocking = top.is_some() && top != Some(TopOverlay::PopupTui);
        if !cursor_api::should_apply_custom_cursor(inside, blocking, spec.as_ref()) {
            if self.applied_cursor_key.as_deref() != Some("__default__") {
                if let Some(win) = self.window.as_ref() {
                    win.set_cursor_visible(true);
                    win.set_cursor(winit::window::CursorIcon::Default);
                }
                self.applied_cursor_key = Some("__default__".to_string());
            }
            return;
        }
        match spec {
            Some(cursor_api::CursorSpec::Hidden { .. }) => {
                if self.applied_cursor_key.as_deref() != Some("__hidden__") {
                    if let Some(win) = self.window.as_ref() {
                        win.set_cursor_visible(false);
                    }
                    self.applied_cursor_key = Some("__hidden__".to_string());
                }
            }
            Some(cursor_api::CursorSpec::Image { path, hot_x, hot_y, size, owner_plugin }) => {
                let cache_key = cursor_api::CursorCacheKey::from_spec(
                    &path,
                    hot_x,
                    hot_y,
                    size,
                    s as f64,
                );
                let state_tag = format!(
                    "img:{}:{}:{}:{}",
                    cache_key.path.display(),
                    cache_key.target_px,
                    cache_key.hot_x,
                    cache_key.hot_y
                );
                if self.applied_cursor_key.as_deref() == Some(state_tag.as_str()) {
                    return;
                }
                if !self.custom_cursor_handles.contains_key(&cache_key) {
                    if let Ok(dec) = self.lua_vm.load_cursor_rgba(
                        &path,
                        hot_x,
                        hot_y,
                        size,
                        s as f64,
                        owner_plugin.as_deref(),
                    ) {
                        if let Ok(src) = winit::window::CustomCursor::from_rgba(
                            dec.rgba,
                            dec.width,
                            dec.height,
                            dec.hot_x,
                            dec.hot_y,
                        ) {
                            let handle = event_loop.create_custom_cursor(src);
                            self.custom_cursor_handles.insert(cache_key.clone(), handle);
                        }
                    }
                }
                if let (Some(handle), Some(win)) =
                    (self.custom_cursor_handles.get(&cache_key), self.window.as_ref())
                {
                    win.set_cursor_visible(true);
                    win.set_cursor(winit::window::Cursor::Custom(handle.clone()));
                    self.applied_cursor_key = Some(state_tag);
                }
            }
            _ => {
                if self.applied_cursor_key.as_deref() != Some("__default__") {
                    if let Some(win) = self.window.as_ref() {
                        win.set_cursor_visible(true);
                        win.set_cursor(winit::window::CursorIcon::Default);
                    }
                    self.applied_cursor_key = Some("__default__".to_string());
                }
            }
        }
    }

    fn route_main_window_mouse(&mut self, event: &WindowEvent, event_loop: &ActiveEventLoop) -> bool {
        self.route_main_window_mouse_with_loop(event, Some(event_loop))
    }

    fn route_main_window_mouse_with_loop(
        &mut self,
        event: &WindowEvent,
        event_loop: Option<&ActiveEventLoop>,
    ) -> bool {
        let Some(raw) = tui_mouse::raw_from_window_event(event) else {
            return false;
        };
        let top = self.top_overlay();
        let tab_id = self.workspace.borrow().active_terminal_tab_id();
        // Cheap exit when no overlay is open, nothing is held, and the active
        // Workarea TUI tab has not opted in to hover events.
        if top.is_none()
            && matches!(raw, tui_mouse::RawMouse::Moved | tui_mouse::RawMouse::Left)
            && !self.tui_mouse.is_held()
            && !self.wa_mouse.is_held()
        {
            let hover_ok = tab_id.is_some_and(|id| self.lua_vm.term_has_hover(id));
            if !hover_ok {
                self.wa_mouse.reset();
                return false;
            }
        }
        // Any floating overlay drawn above the Workarea tab captures input:
        // clicks inside go to the UI, outside clicks dismiss the UI, and
        // hover/wheel/drag/release must never leak to the plugin underneath.
        if let Some(layer) = top {
            self.cancel_wa_mouse(tab_id);
            if layer != TopOverlay::PopupTui {
                self.tui_mouse.reset();
                return false;
            }
        }
        let Some((s, w, h)) = self
            .gpu
            .as_ref()
            .map(|g| (g.scale_factor.max(0.1), g.width as f32, g.height as f32))
        else {
            return false;
        };
        let phys = match event {
            WindowEvent::CursorMoved { position, .. } => {
                // tm-07: MouseInput (press/release) events carry no position;
                // they read `self.cursor_pos`. While a TUI mouse hold is
                // active, drags are consumed here and never reach the main
                // match that updates `cursor_pos`, so release used to report
                // the stale press cell. Keep it fresh for every event that
                // carries one.
                let p = (position.x as f32, position.y as f32);
                self.cursor_pos = p;
                p
            }
            _ => self.cursor_pos,
        };
        let pos = (phys.0 / s, phys.1 / s);
        if top == Some(TopOverlay::PopupTui) {
            let (cols, rows) = {
                let t = self.tui.borrow();
                (t.cols, t.rows)
            };
            let (cw, ch) = (crate::tui::PX_CELL_W, crate::tui::PX_CELL_H);
            let (ox, oy) = tui_mouse::overlay_grid_origin(w / s, h / s, cols, rows, cw, ch);
            let grid = tui_mouse::Grid { ox, oy, cell_w: cw, cell_h: ch, cols, rows };
            return self.deliver_popup_mouse(raw, pos, grid, event_loop);
        }
        // The overlay closed while a press was held: forget the hold.
        self.tui_mouse.reset();
        // Fixed chrome (menu bar, tab bar, sidebar, status bar, scrollbar)
        // sits above/around the tab grid; don't forward events over it unless
        // finishing a held drag/release.
        if !self.wa_mouse.is_held() && self.chrome_blocks_pos(pos.0, pos.1, w / s, h / s) {
            self.cancel_wa_mouse(tab_id);
            return false;
        }
        let Some(tab_id) = tab_id else {
            self.wa_mouse.reset();
            return false;
        };
        if !self.lua_vm.term_has_mouse(tab_id) {
            self.wa_mouse.reset();
            return false;
        }
        let hover = self.lua_vm.term_has_hover(tab_id);
        let (show_mb, show_sb) = {
            let c = self.config.borrow();
            (c.show_menu_bar, c.show_sidebar)
        };
        let sb_w = if show_sb { SIDEBAR_WIDTH } else { 0.0 };
        // Same cell mapping the terminal click-selection uses.
        let (cols, rows) = match self.workspace.borrow().active_terminal() {
            Some(t) => (t.cols, t.rows),
            None => return false,
        };
        let grid = tui_mouse::Grid {
            ox: sb_w + 8.0,
            oy: tab_bar_top(show_mb) + TAB_BAR_HEIGHT + 4.0,
            cell_w: 8.4,
            cell_h: 20.0,
            cols,
            rows,
        };
        let mods = self.mouse_mods();
        let Some(ev) = self.wa_mouse.route_with_hover(raw, pos, &grid, mods, true, hover) else {
            return false;
        };
        let is_hover = matches!(ev.kind, tui_mouse::MouseKind::Move | tui_mouse::MouseKind::Leave);
        let dirty_before = self.workspace.borrow().active_terminal().map(|t| t.dirty_gen);
        let had_modal = self.modal.is_some();
        self.lua_vm.emit_term_mouse(tab_id, &ev);
        self.flush_lua_effects();
        let dirty_after = self.workspace.borrow().active_terminal().map(|t| t.dirty_gen);
        if !is_hover || dirty_after != dirty_before || self.modal.is_some() != had_modal {
            self.request_redraw();
        }
        // Let cursor motion leaving the grid still update chrome hover state.
        !(raw == tui_mouse::RawMouse::Moved && ev.kind == tui_mouse::MouseKind::Leave)
    }

    fn request_redraw(&self) {

        if let Some(win) = &self.window {
            win.request_redraw();
        }
        if let Some(tw) = &self.tui_window {
            tw.window.request_redraw();
        }
    }

    /// Window-scoped, non-busy wake-up scheduling for main-VM TUI interval
    /// timers (`pyro.tui.set_interval`): block until the next timer deadline,
    /// or indefinitely when none are pending. Never `ControlFlow::Poll`, and
    /// never leaves a past `WaitUntil` armed (winit would spin on it).
    fn arm_tui_timer_wakeup(&self, event_loop: &ActiveEventLoop) {
        match self.lua_vm.next_tui_timer_due() {
            Some(due) => event_loop.set_control_flow(ControlFlow::WaitUntil(due)),
            None => event_loop.set_control_flow(ControlFlow::Wait),
        }
    }

    fn open_console_tab(&mut self) {
        let text = crate::console::format_all();
        let mut ws = self.workspace.borrow_mut();
        ws.new_tab();
        if let Some(buf) = ws.active_buffer_mut() {
            buf.set_text(&text);
            buf.title_override = Some("Console".to_string());
            buf.read_only = true;
            buf.dirty = false;
            buf.move_doc_end(false);
        }
        drop(ws);
        self.request_redraw();
    }

    fn open_debug_output_tab(&mut self, title: &str, start_seq: u64, focus: bool) {
        let has_entries = start_seq == 0 || !crate::console::entries_since(start_seq).is_empty();
        let text = crate::console::format_since(start_seq);
        let seq = crate::console::latest_seq();
        let mut ws = self.workspace.borrow_mut();
        let existing_tab = ws.tabs.iter().position(|t| {
            t.buffer_id().map_or(false, |bid| {
                ws.buffers
                    .iter()
                    .find(|b| b.id == bid)
                    .and_then(|b| b.title_override.as_deref())
                    == Some(title)
            })
        });
        if let Some(tab_idx) = existing_tab {
            if focus {
                ws.switch_tab(tab_idx);
            }
            if let Some(bid) = ws.tabs[tab_idx].buffer_id() {
                if let Some(buf) = ws.buffers.iter_mut().find(|b| b.id == bid) {
                    buf.set_text(&text);
                    buf.read_only = true;
                    buf.dirty = false;
                    buf.move_doc_end(false);
                }
            }
        } else {
            ws.new_tab();
            if let Some(buf) = ws.active_buffer_mut() {
                buf.set_text(&text);
                buf.title_override = Some(title.to_string());
                buf.read_only = true;
                buf.dirty = false;
                buf.move_doc_end(false);
            }
        }
        drop(ws);
        if let Some(entry) = self.debug_output_tabs.iter_mut().find(|t| t.title == title) {
            entry.start_seq = start_seq;
            entry.last_seq = seq;
            entry.has_entries = has_entries;
        } else {
            self.debug_output_tabs.push(DebugOutputTab {
                title: title.to_string(),
                start_seq,
                last_seq: seq,
                has_entries,
            });
        }
        self.request_redraw();
    }

    fn open_console_repl_tab(&mut self) {
        let existing = {
            let ws = self.workspace.borrow();
            let repl_ids = self.console_repls.borrow();
            ws.tabs.iter().enumerate().find_map(|(idx, t)| {
                let tid = t.terminal_id()?;
                if repl_ids.contains_key(&tid) {
                    Some((idx, tid))
                } else {
                    None
                }
            })
        };
        if let Some((tab_idx, _)) = existing {
            self.workspace.borrow_mut().switch_tab(tab_idx);
            self.request_redraw();
            return;
        }
        let repl = console_repl::ConsoleRepl::new();
        let prompt = repl.render_prompt_bytes();
        let tid = self.workspace.borrow_mut().open_terminal_tab(
            console_repl::TAB_TITLE,
            console_repl::DEFAULT_COLS,
            console_repl::DEFAULT_ROWS,
        );
        if let Some(term) = self.workspace.borrow_mut().terminal_by_id_mut(tid) {
            term.write_bytes(&console_repl::banner_bytes());
            term.write_bytes(&prompt);
        }
        self.console_repls.borrow_mut().insert(tid, repl);
        self.request_redraw();
    }

    fn handle_console_repl_input(&self, term_id: usize, data: &[u8]) -> bool {
        let actions = {
            let mut repls = self.console_repls.borrow_mut();
            let Some(repl) = repls.get_mut(&term_id) else {
                return false;
            };
            repl.feed_bytes(data)
        };
        for act in actions {
            match act {
                console_repl::ReplAction::Output(bytes) => {
                    if let Some(term) = self.workspace.borrow_mut().terminal_by_id_mut(term_id) {
                        term.scroll_offset = 0;
                        term.write_bytes(&bytes);
                    }
                }
                console_repl::ReplAction::ClearScreen => {
                    let prompt = self
                        .console_repls
                        .borrow()
                        .get(&term_id)
                        .map(|r| r.render_prompt_bytes())
                        .unwrap_or_default();
                    if let Some(term) = self.workspace.borrow_mut().terminal_by_id_mut(term_id) {
                        term.scroll_offset = 0;
                        term.write_bytes(b"\x1b[2J\x1b[H");
                        term.write_bytes(&console_repl::banner_bytes());
                        term.write_bytes(&prompt);
                    }
                }
                console_repl::ReplAction::RedrawLine => {
                    let prompt = self
                        .console_repls
                        .borrow()
                        .get(&term_id)
                        .map(|r| r.render_prompt_bytes())
                        .unwrap_or_default();
                    if let Some(term) = self.workspace.borrow_mut().terminal_by_id_mut(term_id) {
                        term.scroll_offset = 0;
                        term.write_bytes(&prompt);
                    }
                }
                console_repl::ReplAction::Submit(cmd) => {
                    let mut defer_prompt = false;
                    match cmd {
                        console_repl::ReplCommand::Help => {
                            if let Some(term) = self.workspace.borrow_mut().terminal_by_id_mut(term_id) {
                                term.write_bytes(&console_repl::format_help_bytes());
                            }
                        }
                        console_repl::ReplCommand::Clear => {
                            if let Some(term) = self.workspace.borrow_mut().terminal_by_id_mut(term_id) {
                                term.scroll_offset = 0;
                                term.write_bytes(b"\x1b[2J\x1b[H");
                                term.write_bytes(&console_repl::banner_bytes());
                            }
                        }
                        console_repl::ReplCommand::History => {
                            let bytes = self
                                .console_repls
                                .borrow()
                                .get(&term_id)
                                .map(|r| console_repl::format_history_bytes(r.history()))
                                .unwrap_or_default();
                            if let Some(term) = self.workspace.borrow_mut().terminal_by_id_mut(term_id) {
                                term.write_bytes(&bytes);
                            }
                        }
                        console_repl::ReplCommand::PaletteCmd(id) => {
                            self.pending_repl_cmds.borrow_mut().push((term_id, id));
                            defer_prompt = true;
                        }
                        console_repl::ReplCommand::Lua(code) => {
                            let (prints, res) = self.lua_vm.eval_console_lua(&code);
                            if let Some(term) = self.workspace.borrow_mut().terminal_by_id_mut(term_id) {
                                for line in prints {
                                    term.write_bytes(&console_repl::format_stdout_bytes(&line));
                                }
                                match res {
                                    Ok(Some(val)) => {
                                        term.write_bytes(&console_repl::format_result_bytes(&val));
                                    }
                                    Ok(None) => {}
                                    Err(err) => {
                                        term.write_bytes(&console_repl::format_error_bytes(&err));
                                    }
                                }
                            }
                        }
                    }
                    if !defer_prompt {
                        let prompt = self
                            .console_repls
                            .borrow()
                            .get(&term_id)
                            .map(|r| r.render_prompt_bytes())
                            .unwrap_or_default();
                        if let Some(term) = self.workspace.borrow_mut().terminal_by_id_mut(term_id) {
                            term.scroll_offset = 0;
                            term.write_bytes(&prompt);
                        }
                    }
                }
            }
        }
        true
    }

    fn flush_pending_repl_cmds(&mut self) {
        let cmds: Vec<(usize, String)> = self.pending_repl_cmds.borrow_mut().drain(..).collect();
        for (term_id, id) in cmds {
            if id == "console:repl" {
                if let Some(term) = self.workspace.borrow_mut().terminal_by_id_mut(term_id) {
                    term.write_bytes(&console_repl::format_result_bytes("already in Console REPL"));
                }
            } else {
                let ok = self.execute_command(&id, None);
                if let Some(term) = self.workspace.borrow_mut().terminal_by_id_mut(term_id) {
                    if ok {
                        term.write_bytes(&console_repl::format_result_bytes(&format!("executed: {id}")));
                    } else {
                        term.write_bytes(&console_repl::format_error_bytes(&format!("unknown command: {id}")));
                    }
                }
            }
            let prompt = self
                .console_repls
                .borrow()
                .get(&term_id)
                .map(|r| r.render_prompt_bytes())
                .unwrap_or_default();
            if let Some(term) = self.workspace.borrow_mut().terminal_by_id_mut(term_id) {
                term.scroll_offset = 0;
                term.write_bytes(&prompt);
            }
        }
    }

    fn sync_live_debug_output_tab(&mut self) {
        if self.debug_output_tabs.is_empty() {
            return;
        }
        let seq = crate::console::latest_seq();
        if self.debug_output_tabs.iter().all(|t| seq <= t.last_seq) {
            return;
        }
        let mut updates: Vec<(usize, usize, String)> = Vec::new();
        {
            let ws = self.workspace.borrow();
            for (idx, tab) in self.debug_output_tabs.iter().enumerate() {
                if seq <= tab.last_seq {
                    continue;
                }
                if let Some(bid) = ws
                    .buffers
                    .iter()
                    .find(|b| b.title_override.as_deref() == Some(tab.title.as_str()))
                    .map(|b| b.id)
                {
                    let delta = crate::console::format_append_since(tab.last_seq.max(tab.start_seq));
                    if !delta.is_empty() {
                        updates.push((idx, bid, delta));
                    }
                }
            }
        }
        if updates.is_empty() {
            // Drop stale metadata for tabs the user closed (ring buffer keeps collecting).
            let ws = self.workspace.borrow();
            self.debug_output_tabs.retain(|tab| {
                ws.buffers
                    .iter()
                    .any(|b| b.title_override.as_deref() == Some(tab.title.as_str()))
            });
            return;
        }
        let mut should_tail = false;
        let mut ws = self.workspace.borrow_mut();
        for (idx, bid, delta) in updates {
            if let Some(buf) = ws.buffers.iter_mut().find(|b| b.id == bid) {
                let tail_threshold = buf.rope.len_lines().saturating_sub(2);
                let at_bottom = buf.cursor_line >= tail_threshold;
                if !self.debug_output_tabs[idx].has_entries {
                    buf.set_text_no_undo(&delta);
                    self.debug_output_tabs[idx].has_entries = true;
                } else {
                    buf.append_log_tail(&delta, crate::console::MAX_CONSOLE_LINES);
                }
                buf.read_only = true;
                buf.dirty = false;
                if at_bottom {
                    buf.move_doc_end(false);
                    should_tail = true;
                }
            }
            self.debug_output_tabs[idx].last_seq = seq;
        }
        drop(ws);
        if should_tail {
            self.ensure_cursor_visible = true;
        }
        self.request_redraw();
    }

    fn execute_action(&mut self, action: MenuAction, event_loop: Option<&ActiveEventLoop>) {
        match action {
            MenuAction::NewTab => {
                self.workspace.borrow_mut().new_tab();
                self.lua_vm.emit_event("on_new_tab", None);
                self.flush_lua_effects();
                self.save_session();
            }
            MenuAction::CloseTab => {
                let idx = self.workspace.borrow().active_tab;
                self.request_close_tab(idx);
                return;
            }
            MenuAction::Open => {
                let start_dir = self
                    .workspace
                    .borrow()
                    .active_buffer()
                    .and_then(|b| b.path.as_ref())
                    .and_then(|p| p.parent().map(|d| d.to_path_buf()))
                    .unwrap_or_else(|| self.last_dir.clone());
                if let Some(path) = rfd::FileDialog::new().set_directory(start_dir).pick_file() {
                    let _ = self.open_file_or_dispatch(path, false);
                    self.save_session();
                }
            }
            MenuAction::Save => {
                let start_dir = self
                    .workspace
                    .borrow()
                    .active_buffer()
                    .and_then(|b| b.path.as_ref())
                    .and_then(|p| p.parent().map(|d| d.to_path_buf()))
                    .unwrap_or_else(|| self.last_dir.clone());
                let needs_path = self
                    .workspace
                    .borrow()
                    .active_buffer()
                    .map(|b| b.path.is_none())
                    .unwrap_or(false);
                if needs_path {
                    if let Some(path) = rfd::FileDialog::new().set_directory(start_dir).save_file() {
                        if let Some(parent) = path.parent() {
                            self.last_dir = parent.to_path_buf();
                        }
                        self.workspace.borrow_mut().promote_active_preview();
                        let save_res = self
                            .workspace
                            .borrow_mut()
                            .active_buffer_mut()
                            .map(|b| b.save_as(path));
                        if let Some(Err(e)) = save_res {
                            self.modal = Some(ModalDialog::new("Save Failed", e.to_string()));
                        }
                    }
                } else {
                    self.workspace.borrow_mut().promote_active_preview();
                    let save_res = self
                        .workspace
                        .borrow_mut()
                        .active_buffer_mut()
                        .map(|b| b.save());
                    if let Some(Err(e)) = save_res {
                        self.modal = Some(ModalDialog::new("Save Failed", e.to_string()));
                    }
                }
                let saved_path = self.workspace.borrow().active_buffer().and_then(|b| b.path.clone());
                self.reload_settings_if_matching(saved_path.as_ref());
                let path_str = saved_path.as_ref().map(|p| p.to_string_lossy().into_owned());
                self.lua_vm.emit_event("on_save", path_str.as_deref());
                self.flush_lua_effects();
                self.save_session();
            }
            MenuAction::SaveAll => {
                let save_res = self.workspace.borrow_mut().save_all();
                if let Err(e) = save_res {
                    self.modal = Some(ModalDialog::new("Save All Failed", e));
                } else {
                    self.save_session();
                }
                self.request_redraw();
            }
            MenuAction::SaveAs => {
                let start_dir = self
                    .workspace
                    .borrow()
                    .active_buffer()
                    .and_then(|b| b.path.as_ref())
                    .and_then(|p| p.parent().map(|d| d.to_path_buf()))
                    .unwrap_or_else(|| self.last_dir.clone());
                if let Some(path) = rfd::FileDialog::new().set_directory(start_dir).save_file() {
                    if let Some(parent) = path.parent() {
                        self.last_dir = parent.to_path_buf();
                    }
                    self.workspace.borrow_mut().promote_active_preview();
                    let save_res = self
                        .workspace
                        .borrow_mut()
                        .active_buffer_mut()
                        .map(|b| b.save_as(path.clone()));
                    if let Some(Err(e)) = save_res {
                        self.modal = Some(ModalDialog::new("Save As Failed", e.to_string()));
                    } else {
                        self.reload_settings_if_matching(Some(&path));
                        let path_str = path.to_string_lossy().into_owned();
                        self.lua_vm.emit_event("on_save", Some(&path_str));
                        self.flush_lua_effects();
                        self.save_session();
                    }
                }
            }
            MenuAction::Quit => {
                self.request_quit(event_loop);
                return;
            }
            MenuAction::SelectAll => {
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.select_all();
                }
            }
            MenuAction::Find => {
                self.execute_command("find", event_loop);
            }
            MenuAction::Replace => {
                self.execute_command("replace", event_loop);
            }
            MenuAction::GotoLine => {
                self.execute_command("goto_line", event_loop);
            }
            MenuAction::Copy => {
                if let Some(text) = self.workspace.borrow().active_buffer().and_then(|b| b.selected_text()) {
                    let _ = self.clipboard.set_text(&text);
                }
            }
            MenuAction::Undo => {
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.undo();
                }
                self.ensure_cursor_visible = true;
            }
            MenuAction::Redo => {
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.redo();
                }
                self.ensure_cursor_visible = true;
            }
            MenuAction::Cut => {
                let cut_text = self
                    .workspace
                    .borrow_mut()
                    .active_buffer_mut()
                    .and_then(|b| b.cut_selected_text());
                if let Some(text) = cut_text {
                    let _ = self.clipboard.set_text(&text);
                    self.workspace.borrow_mut().promote_active_preview();
                    self.ensure_cursor_visible = true;
                }
            }
            MenuAction::Paste => {
                // bug-01: a failed read leaves a status notice (clipboard
                // notice in the status bar) instead of doing nothing, and the
                // result is always redrawn.
                if let Ok(text) = self.clipboard.get_text() {
                    if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                        buf.paste_str(&text);
                    }
                    self.workspace.borrow_mut().promote_active_preview();
                    self.ensure_cursor_visible = true;
                }
                self.request_redraw();
            }
            MenuAction::OpenSettings => {
                if let Ok(path) = ensure_settings_file() {
                    let _ = self.workspace.borrow_mut().open_file(path);
                }
            }
            MenuAction::OpenKeyBindings => {
                if let Ok(path) = ensure_keybindings_file() {
                    let _ = self.workspace.borrow_mut().open_file(path);
                }
            }
            MenuAction::SelectColorScheme => {
                self.open_color_scheme_picker();
            }
            MenuAction::SelectUiTheme => {
                self.open_ui_theme_picker();
            }
            MenuAction::AddFolderToProject => {
                if let Some(dir) = rfd::FileDialog::new().set_directory(&self.last_dir).pick_folder() {
                    self.last_dir = dir.clone();
                    self.workspace.borrow_mut().add_folder(dir);
                    self.save_session();
                }
            }
            MenuAction::OpenProject => {
                if let Some(path) = rfd::FileDialog::new().set_directory(&self.last_dir).pick_file() {
                    let is_moon = path
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(|e| e.eq_ignore_ascii_case("moon"))
                        .unwrap_or(true);
                    if let Ok(code) = std::fs::read_to_string(&path) {
                        if let Ok(proj) = self.lua_vm.load_project(&code, is_moon) {
                            self.workspace.borrow_mut().set_project(proj, Some(path));
                            self.save_session();
                        }
                    }
                }
            }
            MenuAction::SaveProjectAs => {
                if let Some(path) = rfd::FileDialog::new()
                    .set_directory(&self.last_dir)
                    .set_file_name("workspace.pyro-project.moon")
                    .save_file()
                {
                    let proj = self.workspace.borrow().project.clone();
                    if save_project_file(&path, &proj).is_ok() {
                        self.workspace.borrow_mut().project_file = Some(path);
                        self.save_session();
                    }
                }
            }
            MenuAction::ToggleSidebar => {
                let mut cfg = self.config.borrow_mut();
                cfg.show_sidebar = !cfg.show_sidebar;
                let _ = save_settings_file(&cfg);
                // ed-16a2: re-showing must re-sync the reveal; hiding drops focus.
                self.last_sidebar_reveal = None;
                if !cfg.show_sidebar {
                    self.sidebar_focused = false;
                }
            }
            MenuAction::SplitIntoLines => {
                self.execute_command("split_selection_into_lines", event_loop);
            }
            MenuAction::AddCursorUp => {
                self.execute_command("add_cursor_up", event_loop);
            }
            MenuAction::AddCursorDown => {
                self.execute_command("add_cursor_down", event_loop);
            }
            MenuAction::ExpandToLine => {
                self.execute_command("select_line", event_loop);
            }
            MenuAction::ExpandToWord => {
                self.execute_command("select_word", event_loop);
            }
            MenuAction::ExpandToBrackets => {
                self.execute_command("select_to_matching_bracket", event_loop);
            }
            MenuAction::SingleSelection => {
                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                    buf.clear_extra_cursors();
                }
            }
            MenuAction::CommandPalette => {
                self.execute_command("command_palette", event_loop);
            }
            MenuAction::DocumentStats => {
                self.execute_command("word_count", event_loop);
            }
            MenuAction::ToggleMenuBar => {
                self.execute_command("toggle_menu_bar", event_loop);
            }
            MenuAction::OpenFileTui => {
                self.execute_command("term_file_selector:open", event_loop);
            }
            MenuAction::OpenConsole => {
                self.open_console_tab();
            }
            MenuAction::SshTerminals => {
                self.execute_command("ssh_terminal:open", event_loop);
            }
            MenuAction::SshQuickConnect => {
                self.execute_command("ssh_terminal:quick", event_loop);
            }
            MenuAction::FtpSftp => {
                if !self.execute_command("ftp_sftp:open", event_loop) {
                    self.modal = Some(ModalDialog::new(
                        "FTP / SFTP Client",
                        "FTP/SFTP 1st-party plugin is being prepared in the next dev-iteration.\n\n[Enter / Esc / OK to close]",
                    ));
                }
            }
            MenuAction::PluginsSubmenu => {}
            MenuAction::PackageRefreshIndex => {
                self.execute_command("package_refresh_index", event_loop);
            }
            MenuAction::PackageUpdatePlugins => {
                self.execute_command("package_update_plugins", event_loop);
            }
            MenuAction::PackageUpdateAllPlugins => {
                self.execute_command("package_update_all_plugins", event_loop);
            }
            MenuAction::CheckUpdates => {
                self.spawn_update_check(true);
            }
            MenuAction::About => {
                self.modal = Some(ModalDialog::new(
                    format!("About pyro v{}", env!("CARGO_PKG_VERSION")),
                    "Lightweight Text Editor\n\nEngine : Rust + winit + softbuffer + cosmic-text\nAuthor : movablecode / BillyCrew Inc.\nGitHub : https://github.com/movablecode/pyro\nWeb    : https://www.billycrew.com/\n\n[Click URL to open | Enter / Esc / OK to close]",
                ));
            }
        }
        self.request_redraw();
    }
}

impl ApplicationHandler<UserEvent> for PyroApp {
    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::ExternalOpenFile(path) => {
                if let Some(w) = &self.window {
                    w.focus_window();
                }
                let _ = self.open_file_or_dispatch(path, true);
                self.save_session();
                self.request_redraw();
            }
            UserEvent::PntWake => {
                let dispatched = self.lua_vm.dispatch_pnt_events();
                let alerts = self.lua_vm.drain_pnt_alerts();
                if let Some(last) = alerts.last() {
                    self.pnt_status_notice = Some(last.message.clone());
                }
                if dispatched > 0 || !alerts.is_empty() {
                    self.flush_lua_effects();
                    self.request_redraw();
                }
            }
            UserEvent::UpdateChecked { latest, manual } => {
                let current = env!("CARGO_PKG_VERSION");
                match latest {
                    Some(tag) if is_newer_version(&tag, current) => {
                        self.available_update = Some(tag.clone());
                        if self.modal.is_none() || manual {
                            self.modal = Some(ModalDialog::update_prompt(&tag, current));
                        }
                        self.request_redraw();
                    }
                    Some(tag) => {
                        if manual {
                            self.modal = Some(ModalDialog::new(
                                "Check for Updates",
                                format!("You are up to date.\n\nCurrent : v{current}\nLatest  : {tag}"),
                            ));
                            self.request_redraw();
                        }
                    }
                    None => {
                        if manual {
                            self.modal = Some(ModalDialog::new(
                                "Check for Updates",
                                "Could not check for updates right now.\nPlease check your internet connection.",
                            ));
                            self.request_redraw();
                        }
                    }
                }
            }
            UserEvent::UpdateProgress { downloaded, total, status } => {
                if let Some(m) = &mut self.modal {
                    if m.progress.is_some() {
                        let dl_mb = downloaded as f64 / (1024.0 * 1024.0);
                        let (pct, detail) = if let Some(tot) = total.filter(|&t| t > 0) {
                            let tot_mb = tot as f64 / (1024.0 * 1024.0);
                            ((downloaded as f32 / tot as f32).clamp(0.0, 1.0), format!("{status}\n\n{dl_mb:.2} MB / {tot_mb:.2} MB"))
                        } else {
                            (0.15, format!("{status}\n\n{dl_mb:.2} MB downloaded"))
                        };
                        m.progress = Some(pct);
                        m.body = detail;
                        self.request_redraw();
                    }
                }
            }
            UserEvent::UpdateReadyToRelaunch { staged_bin } => {
                if let Err(err) = self.apply_staged_update_and_relaunch(&staged_bin, _event_loop) {
                    self.modal = Some(ModalDialog::new(
                        "Update Install Failed",
                        format!("{err}\n\nYou can download manually from:\nhttps://github.com/movablecode/pyro/releases/latest"),
                    ));
                    self.request_redraw();
                }
            }
            UserEvent::UpdateFailed { error } => {
                self.modal = Some(ModalDialog::new(
                    "Update Failed",
                    format!("{error}\n\nManual download:\nhttps://github.com/movablecode/pyro/releases/latest"),
                ));
                self.request_redraw();
            }
            UserEvent::IndexRefreshed { result, manual } => {
                self.package_index_refreshing = false;
                match result {
                    Ok(report) => {
                        let updatable = crate::package_mgr::find_updatable_packages(
                            &self.lua_vm.lua,
                            &plugins_dir_path(),
                            &report.index,
                            env!("CARGO_PKG_VERSION"),
                        );
                        if report.meta.offline {
                            let ts = crate::package_mgr::format_epoch_utc(report.meta.last_checked_epoch);
                            self.pnt_status_notice = Some(format!("Offline — cached {ts}"));
                        } else if !report.stale_channels.is_empty() {
                            // Mixed freshness: verified online, but some channels only served cache.
                            self.pnt_status_notice = Some(format!(
                                "Index partial — stale: {}",
                                report.stale_channels.join(", ")
                            ));
                        } else if !updatable.is_empty() {
                            self.pnt_status_notice = Some(format!("{} plugin update(s)", updatable.len()));
                        }
                        if manual {
                            let mut msg = if report.meta.offline {
                                format!(
                                    "Offline — using cached index ({}).\nPackages: {}",
                                    crate::package_mgr::format_epoch_utc(report.meta.last_checked_epoch),
                                    report.index.packages.len()
                                )
                            } else if report.not_modified {
                                format!(
                                    "Index up to date (304 Not Modified).\nPackages: {}",
                                    report.index.packages.len()
                                )
                            } else {
                                format!(
                                    "Index refreshed.\nPackages: {}\nUpdatable: {}",
                                    report.index.packages.len(),
                                    updatable.len()
                                )
                            };
                            if !report.meta.offline && !report.stale_channels.is_empty() {
                                // Never render a mixed run as fully fresh or as "Offline": name
                                // the channels that fell back to their per-channel cache.
                                msg = format!(
                                    "Partial refresh — stale (cache): {}\n\n{}",
                                    report.stale_channels.join(", "),
                                    msg
                                );
                            }
                            if !report.warnings.is_empty() {
                                msg.push_str(&format!("\n\nWarnings:\n{}", report.warnings.join("\n")));
                            }
                            self.modal = Some(ModalDialog::new("Package: Refresh Index", msg));
                        }
                        self.request_redraw();
                    }
                    Err(e) => {
                        if manual {
                            self.modal = Some(ModalDialog::new("Index Refresh Failed", e));
                            self.request_redraw();
                        }
                    }
                }
            }
            UserEvent::PluginUpdateAllIndexReady { result } => {
                let cancelled_early = self
                    .plugin_update_all_cancel
                    .as_ref()
                    .is_some_and(|c| c.load(std::sync::atomic::Ordering::Acquire));
                if cancelled_early {
                    self.plugin_update_all_running = false;
                    self.plugin_update_all_cancel = None;
                    if self.modal.as_ref().is_some_and(|m| m.progress.is_some()) {
                        self.modal = Some(ModalDialog::new(
                            "Update All Plugins",
                            "Update cancelled.".to_string(),
                        ));
                    }
                    self.request_redraw();
                    return;
                }
                let report = match result {
                    Ok(r) => r,
                    Err(e) => {
                        self.plugin_update_all_running = false;
                        self.plugin_update_all_cancel = None;
                        self.modal = Some(ModalDialog::new("Update All Plugins Failed", e));
                        self.request_redraw();
                        return;
                    }
                };
                let updatable = crate::package_mgr::find_updatable_packages(
                    &self.lua_vm.lua,
                    &plugins_dir_path(),
                    &report.index,
                    env!("CARGO_PKG_VERSION"),
                );
                if updatable.is_empty() {
                    self.plugin_update_all_running = false;
                    self.plugin_update_all_cancel = None;
                    let (title, body) =
                        crate::package_mgr::format_plugin_update_all_summary(&[], &[]);
                    self.modal = Some(ModalDialog::new(title, body));
                    self.request_redraw();
                    return;
                }
                // Stop & close the active game window if its owning plugin (or core
                // game middleware) is being updated, before deactivating or replacing files.
                let game_active =
                    self.game_window.is_some() || self.lua_vm.game_loop.borrow().running;
                if game_active {
                    let owner = self.lua_vm.game_owner_plugin.borrow().clone();
                    let names: Vec<&str> = updatable.iter().map(|u| u.package.name.as_str()).collect();
                    if should_close_game_for_update(owner.as_deref(), &names) {
                        self.close_game_window("plugin update");
                    }
                }
                // Automatically deactivate/close any currently running target plugins before replacing files.
                for u in &updatable {
                    self.lua_vm.deactivate_plugin(&u.package.name);
                }
                self.plugin_update_all_deactivated = true;
                let Some(proxy) = self.event_proxy.clone() else {
                    self.plugin_update_all_running = false;
                    self.plugin_update_all_cancel = None;
                    if self.plugin_update_all_deactivated {
                        self.plugin_update_all_deactivated = false;
                        self.reload_plugins_and_bindings();
                    }
                    return;
                };
                let cancel = self
                    .plugin_update_all_cancel
                    .clone()
                    .unwrap_or_else(|| {
                        let c = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                        self.plugin_update_all_cancel = Some(c.clone());
                        c
                    });
                let total_plugins = updatable.len();
                let plugins_dir = plugins_dir_path();
                let current_pyro = env!("CARGO_PKG_VERSION").to_string();
                if let Some(m) = &mut self.modal {
                    m.progress = Some(0.0);
                    m.body = format!("Found {total_plugins} plugin(s) to update...");
                }
                self.request_redraw();

                if let Err(e) = std::thread::Builder::new()
                    .name("pyro-plugin-update-all".into())
                    .spawn(move || {
                        let compiler = match mlua::Lua::new_with(
                            mlua::StdLib::ALL_SAFE,
                            mlua::LuaOptions::default(),
                        ) {
                            Ok(l) => l,
                            Err(e) => {
                                let _ = proxy.send_event(UserEvent::PluginUpdateAllFinished {
                                    updated: Vec::new(),
                                    failed: vec![("compiler".into(), e.to_string())],
                                });
                                return;
                            }
                        };
                        let _ = crate::lua_vm::register_moonscript_on(&compiler);
                        let mut updated = Vec::new();
                        let mut failed = Vec::new();
                        for (idx, item) in updatable.into_iter().enumerate() {
                            if cancel.load(std::sync::atomic::Ordering::Acquire) {
                                break;
                            }
                            let name = item.package.name.clone();
                            let from_v = item.current_version.clone();
                            let to_v = item.package.version.clone();
                            let current = idx + 1;
                            let _ = proxy.send_event(UserEvent::PluginUpdateAllProgress {
                                current,
                                total_plugins,
                                plugin_name: name.clone(),
                                downloaded: 0,
                                total_bytes: None,
                                status: format!("Downloading {name} {from_v} -> {to_v}..."),
                            });
                            let mut last_emit = std::time::Instant::now();
                            let res = crate::package_mgr::install_from_index_package_with_progress(
                                &compiler,
                                &plugins_dir,
                                &item.package,
                                &current_pyro,
                                |downloaded, total_bytes| {
                                    let is_done = total_bytes.is_some_and(|t| t > 0 && downloaded >= t);
                                    if !is_done
                                        && last_emit.elapsed()
                                            < std::time::Duration::from_millis(50)
                                    {
                                        return;
                                    }
                                    last_emit = std::time::Instant::now();
                                    let _ = proxy.send_event(UserEvent::PluginUpdateAllProgress {
                                        current,
                                        total_plugins,
                                        plugin_name: name.clone(),
                                        downloaded,
                                        total_bytes,
                                        status: format!("Downloading {name} {from_v} -> {to_v}..."),
                                    });
                                },
                            );
                            match res {
                                Ok(manifest) => {
                                    updated.push((name, from_v, manifest.version));
                                }
                                Err(err) => {
                                    failed.push((name, err));
                                }
                            }
                        }
                        let _ = proxy.send_event(UserEvent::PluginUpdateAllFinished {
                            updated,
                            failed,
                        });
                    })
                {
                    self.plugin_update_all_running = false;
                    self.plugin_update_all_cancel = None;
                    if self.plugin_update_all_deactivated {
                        self.plugin_update_all_deactivated = false;
                        self.reload_plugins_and_bindings();
                    }
                    self.modal = Some(ModalDialog::new(
                        "Update All Plugins Failed",
                        format!("Failed to start update worker thread: {e}"),
                    ));
                    self.request_redraw();
                }
            }
            UserEvent::PluginUpdateAllProgress {
                current,
                total_plugins,
                plugin_name,
                downloaded,
                total_bytes,
                status,
            } => {
                if self
                    .plugin_update_all_cancel
                    .as_ref()
                    .is_some_and(|c| c.load(std::sync::atomic::Ordering::Acquire))
                {
                    return;
                }
                if let Some(m) = &mut self.modal {
                    if m.progress.is_some() {
                        let plugin_frac = match total_bytes.filter(|&t| t > 0) {
                            Some(t) => (downloaded as f32 / t as f32).clamp(0.0, 1.0),
                            None => 0.15,
                        };
                        let overall = ((current.saturating_sub(1) as f32 + plugin_frac)
                            / total_plugins.max(1) as f32)
                            .clamp(0.0, 1.0);
                        let bytes_line = if let Some(tot) = total_bytes.filter(|&t| t > 0) {
                            let dl_kb = downloaded as f64 / 1024.0;
                            let tot_kb = tot as f64 / 1024.0;
                            format!("{dl_kb:.1} KB / {tot_kb:.1} KB")
                        } else {
                            let dl_kb = downloaded as f64 / 1024.0;
                            format!("{dl_kb:.1} KB downloaded")
                        };
                        m.progress = Some(overall);
                        m.body = format!(
                            "[{current}/{total_plugins}] {plugin_name}\n{status}\n\n{bytes_line}"
                        );
                        self.request_redraw();
                    }
                }
            }
            UserEvent::PluginUpdateAllFinished { updated, failed } => {
                let was_cancelled = self
                    .plugin_update_all_cancel
                    .take()
                    .is_some_and(|c| c.load(std::sync::atomic::Ordering::Acquire));
                let had_deactivated = std::mem::replace(&mut self.plugin_update_all_deactivated, false);
                self.plugin_update_all_running = false;
                let reload_errs = if !updated.is_empty() || had_deactivated {
                    self.reload_plugins_and_bindings()
                } else {
                    Vec::new()
                };
                if was_cancelled && !self.modal.as_ref().is_some_and(|m| m.progress.is_some()) {
                    return;
                }
                let (title, mut body) =
                    crate::package_mgr::format_plugin_update_all_summary(&updated, &failed);
                if was_cancelled {
                    body = format!("Cancelled.\n\n{body}");
                }
                if !reload_errs.is_empty() {
                    body.push_str(&format!(
                        "\n\nReload completed with errors:\n{}",
                        Self::format_reload_errors(reload_errs)
                    ));
                }
                self.modal = Some(ModalDialog::new(title, body));
                self.request_redraw();
            }
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.pending_quit {
            self.pending_quit = false;
            self.request_quit(Some(event_loop));
        }
        // Fire main-VM TUI interval timers that are due, then redraw only if a
        // callback actually ran (idle windows stay blocked in `Wait`).
        let fired = self.lua_vm.dispatch_tui_timers(&self.tui);
        if fired > 0 {
            self.flush_lua_effects();
            self.sync_tui_window(Some(event_loop));
            self.request_redraw();
        }
        // Re-sync OS cursor immediately after any event batch (tab switch/close,
        // overlay open/close, plugin release, or Lua set_cursor call) without
        // waiting for the next CursorMoved event.
        self.sync_plugin_cursor(event_loop, self.cursor_pos.0, self.cursor_pos.1);

        // Always re-arm: callbacks may have added/cancelled timers or closed
        // the TUI, and a stale past deadline would turn the loop busy.
        self.arm_tui_timer_wakeup(event_loop);
        self.sync_live_debug_output_tab();

        // Drain pending pyro.game open/close/present even before `game_window`
        // exists or while `game_loop.running` is false (e.g. synchronous
        // `pyro.game.start()` / `open()` inside a plugin `startup` handler).
        if self.has_pending_game_window_ops() {
            self.sync_game_window(Some(event_loop));
        }

        // Game window: coalesced hover callback (once per event-loop wake) + OS cursor shape.
        if self.game_window.is_some() {
            if let Some((lx, ly, inside)) = self.game_pending_move.take() {
                self.lua_vm.dispatch_game_mouse_move(lx, ly, inside);
            }
            self.apply_game_cursor(event_loop);
        }

        // Drive pyro.game frame loop when running (G4).
        if self.lua_vm.game_loop.borrow().running && self.game_window.is_some() {
            let now = std::time::Instant::now();
            let dt_opt = self.lua_vm.game_loop.borrow_mut().tick_now(now);
            if let Some(dt) = dt_opt {
                let prof = game::loop_state::is_profile_enabled();
                if prof {
                    self.game_profiler.note_frame_start(now);
                }
                let cb_t0 = if prof {
                    game::loop_state::clear_frame_draw_breakdown();
                    Some(std::time::Instant::now())
                } else {
                    None
                };
                self.lua_vm.dispatch_game_frame(dt);
                if let Some(t) = cb_t0 {
                    let draws = game::loop_state::take_frame_draw_breakdown();
                    self.game_profiler
                        .record_callback(t.elapsed().as_secs_f64() * 1000.0, draws);
                }
                let sync_t0 = if prof { Some(std::time::Instant::now()) } else { None };
                self.sync_game_window(Some(event_loop));
                if let Some(t) = sync_t0 {
                    self.game_profiler
                        .record_stage("sync", t.elapsed().as_secs_f64() * 1000.0);
                }
                if let Some(gw) = &self.game_window {
                    gw.request_redraw();
                }
                if prof {
                    self.game_profiler.maybe_emit_summary(std::time::Instant::now());
                }
            }
            let after = std::time::Instant::now();
            let min_deadline = after + std::time::Duration::from_millis(1);
            let deadline = self
                .lua_vm
                .game_loop
                .borrow()
                .next_deadline(after)
                .max(min_deadline);
            event_loop.set_control_flow(ControlFlow::WaitUntil(deadline));
        }
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if !self.update_check_started
            && self.screenshot_out.is_none()
            && self.config.borrow().check_update_on_startup
        {
            self.update_check_started = true;
            self.spawn_update_check(false);
        }
        if !self.index_refresh_started
            && self.screenshot_out.is_none()
            && self.event_proxy.is_some()
        {
            self.index_refresh_started = true;
            let cache_dir = crate::config::cache_dir_path();
            let ttl = self.config.borrow().plugin_index_ttl_hours;
            let now = crate::package_mgr::now_epoch_secs();
            let stale = crate::package_mgr::load_cached_index(&cache_dir)
                .map_or(true, |(_, m)| crate::package_mgr::is_cache_stale(&m, ttl, now));
            if stale {
                self.spawn_index_refresh(false);
            }
        }
        if !self.ipc_registered && self.screenshot_out.is_none() {
            if let Some(proxy) = self.event_proxy.clone() {
                self.ipc_registered = true;
                if let Some(port) = instance_ipc::start_listener(move |path| {
                    let _ = proxy.send_event(UserEvent::ExternalOpenFile(path));
                }) {
                    instance_ipc::register_instance(
                        &instance_ipc::registry_path(),
                        std::process::id(),
                        port,
                        instance_ipc::now_epoch_ms(),
                    );
                }
            }
        }
        if let Some(path) = self.pending_initial_file.take() {
            let _ = self.open_file_or_dispatch(path, true);
        }
        if self.window.is_none() {
            let title = self
                .workspace
                .borrow()
                .active_buffer()
                .map(|b| format!("pyro - {}", b.title()))
                .unwrap_or_else(|| "pyro".to_string());
            let mut attrs = Window::default_attributes()
                .with_title(title)
                .with_visible(false);
            // win-01a/b: restore the saved placement (physical px), validated
            // against the monitors connected right now — a saved monitor that
            // was unplugged never gets the window dropped onto it; no file or
            // a malformed one keeps the historical 1100x720 default.
            let saved_geom = load_window_geometry();
            let (monitors, primary) = self.monitor_list(event_loop);
            let placement = saved_geom
                .as_ref()
                .map(|g| fit_to_monitors(g, &monitors, primary));
            attrs = match (&saved_geom, &placement) {
                (Some(_), Some(p)) => {
                    let mut a = attrs.with_inner_size(winit::dpi::Size::Physical(
                        winit::dpi::PhysicalSize::new(p.w, p.h),
                    ));
                    // (0,0) doubles as "position unknown" (Wayland reports no
                    // positions): let the WM place the window as usual.
                    if !(p.x == 0 && p.y == 0) {
                        a = a.with_position(winit::dpi::Position::Physical(
                            winit::dpi::PhysicalPosition::new(p.x, p.y),
                        ));
                    }
                    a
                }
                _ => attrs.with_inner_size(winit::dpi::LogicalSize::new(1100.0, 720.0)),
            };
            if let Some(icon) = load_window_icon(32) {
                attrs = attrs.with_window_icon(Some(icon));
            }
            #[cfg(target_os = "windows")]
            if let Some(tb_icon) = load_window_icon(48) {
                attrs = attrs.with_taskbar_icon(Some(tb_icon));
            }
            let window = Arc::new(
                event_loop
                    .create_window(attrs)
                    .expect("Failed to create window"),
            );
            window.set_window_icon(load_window_icon(32));
            #[cfg(target_os = "windows")]
            {
                window.set_taskbar_icon(load_window_icon(48));
                apply_win32_taskbar_icon(&window);
            }
            window.set_visible(true);
            window.set_ime_allowed(true);
            if let (Some(g), Some(p)) = (saved_geom, placement) {
                if p.maximized {
                    window.set_maximized(true);
                }
                // Seed both slots with the PLACED (not the raw saved) rect so
                // the debounce tick never rewrites the file to coordinates we
                // just refused to honor, and maximized snapshots keep the
                // restored normal rect.
                let placed = WindowGeometry {
                    x: p.x,
                    y: p.y,
                    w: p.w,
                    h: p.h,
                    maximized: p.maximized,
                    monitor: g.monitor,
                };
                *self.win_geom_pending.borrow_mut() = Some(placed.clone());
                *self.win_geom_saved.borrow_mut() = Some(placed);
            }
            let mut gpu = GpuState::new(window.clone());
            gpu.apply_config(&self.config.borrow());
            window.request_redraw();
            // bug-01: bind the app clipboard to this window's display (native
            // Wayland -> smithay-clipboard; X11/Win/macOS keep one arboard).
            {
                use winit::raw_window_handle::HasDisplayHandle;
                let raw = event_loop.display_handle().ok().map(|h| h.as_raw());
                self.clipboard.bind_display(raw);
            }
            self.window = Some(window);
            self.gpu = Some(gpu);
            self.apply_active_themes();
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        if self.game_window.as_ref().map_or(false, |gw| gw.window_id() == window_id) {
            match event {
            WindowEvent::CloseRequested => {
                    self.close_game_window("window close");
                }
                WindowEvent::ModifiersChanged(mods) => {
                    self.modifiers = mods.state();
                }
                WindowEvent::Resized(_) => {
                    if let Some(gw) = &self.game_window {
                        gw.request_redraw();
                    }
                }
                WindowEvent::RedrawRequested => {
                    if let (Some(gw), Some(surf)) = (
                        self.game_window.as_mut(),
                        self.lua_vm.game_surface.borrow().as_ref(),
                    ) {
                        let prof = game::loop_state::is_profile_enabled();
                        let t0 = if prof { Some(std::time::Instant::now()) } else { None };
                        if let Err(e) = gw.present(surf) {
                            eprintln!("[pyro.game] present error: {e}");
                        }
                        if let Some(start) = t0 {
                            self.game_profiler
                                .record_stage("present_acquire", gw.last_acquire_ms);
                            self.game_profiler.record_stage(
                                "present_total",
                                start.elapsed().as_secs_f64() * 1000.0,
                            );
                        }
                    }
                }
                WindowEvent::CursorMoved { position, .. } => {
                    self.game_cursor_pos = Some((position.x, position.y));
                    if let Some(gw) = self.game_window.as_ref() {
                        if let Some((lx, ly)) = gw.cursor_logical(position.x, position.y) {
                            self.game_last_logical = Some((lx, ly));
                            self.game_pending_move = Some((lx, ly, true));
                        }
                    }
                }
                WindowEvent::CursorLeft { .. } => {
                    if let Some((lx, ly)) = self.game_last_logical {
                        self.game_pending_move = Some((lx, ly, false));
                    }
                }
                WindowEvent::MouseInput { state, button, .. } => {
                    let btn = match button {
                        winit::event::MouseButton::Left => "left",
                        winit::event::MouseButton::Right => "right",
                        winit::event::MouseButton::Middle => "middle",
                        _ => "other",
                    };
                    if let (Some((wx, wy)), Some(gw)) = (self.game_cursor_pos, self.game_window.as_ref()) {
                        if let Some((lx, ly)) = gw.cursor_logical(wx, wy) {
                            self.lua_vm
                                .dispatch_game_mouse(lx, ly, btn, state.is_pressed());
                        }
                    }
                }
                WindowEvent::KeyboardInput { event, .. } => {
                    let pressed = event.state.is_pressed();
                    let ctrl = self.modifiers.control_key();
                    let shift = self.modifiers.shift_key();
                    let alt = self.modifiers.alt_key();
                    if pressed && alt && !ctrl && matches!(&event.logical_key, Key::Named(winit::keyboard::NamedKey::Enter)) {
                        if let Some(gw) = self.game_window.as_mut() {
                            let new_state = gw.toggle_fullscreen();
                            self.lua_vm.game_is_fullscreen.set(new_state);
                        }
                        return;
                    }
                    if pressed && ctrl {
                        if let Key::Character(c) = &event.logical_key {
                            let scale_opt = match c.as_str() {
                                "0" => Some(1u32),
                                "2" => Some(2u32),
                                "3" => Some(3u32),
                                _ => None,
                            };
                            if let Some(scale) = scale_opt {
                                if let (Some(gw), Some(surf)) = (
                                    self.game_window.as_ref(),
                                    self.lua_vm.game_surface.borrow().as_ref(),
                                ) {
                                    if scale == 1 {
                                        gw.reset_to_logical_size(surf.w, surf.h);
                                    } else {
                                        gw.resize_to_scale(surf.w, surf.h, scale);
                                    }
                                }
                                return;
                            } else if c.eq_ignore_ascii_case("k") {
                                if let Some(surf) = self.lua_vm.game_surface.borrow_mut().as_mut() {
                                    surf.game_key_mode = !surf.game_key_mode;
                                }
                                return;
                            }
                        }
                    }
                    let key_name = match &event.logical_key {
                        Key::Character(c) => c.to_string(),
                        Key::Named(n) => format!("{n:?}"),
                        _ => "Unknown".to_string(),
                    };
                    self.lua_vm
                        .dispatch_game_key(&key_name, ctrl, shift, alt, pressed);
                }
                _ => {}
            }
            return;
        }
        if self.tui_window.as_ref().map_or(false, |tw| tw.window.id() == window_id) {
            match event {
            WindowEvent::CloseRequested => {
                    self.tui.borrow_mut().close();
                    self.tui_window = None;
                }
                WindowEvent::ModifiersChanged(mods) => {
                    self.modifiers = mods.state();
                }
                WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                    if let Some(tw) = &mut self.tui_window {
                        if let Some(gpu) = &mut self.gpu {
                            gpu.glyph_cache.invalidate_scale(tw.scale_factor);
                        }
                        tw.scale_factor = scale_factor as f32;
                        tw.window.request_redraw();
                    }
                }
                WindowEvent::Resized(size) => {
                    if let Some(tw) = &mut self.tui_window {
                        tw.resize(size.width, size.height);
                        tw.window.request_redraw();
                    }
                }
                WindowEvent::KeyboardInput { event, .. } if event.state.is_pressed() => {
                    self.handle_tui_key(event_loop, &event.logical_key, event.text.as_deref());
                }
                // tui-mouse: only a popup with an `on_mouse` subscriber reacts.
                ev @ (WindowEvent::MouseInput { .. }
                | WindowEvent::MouseWheel { .. }
                | WindowEvent::CursorMoved { .. }) => {
                    self.route_tui_window_mouse(&ev, event_loop);
                }
                WindowEvent::RedrawRequested => {
                    let tui_ref = self.tui.borrow();
                    if let (Some(tw), Some(gpu)) = (&mut self.tui_window, &mut self.gpu) {
                        if let Ok(mut frame) = tw.surface.buffer_mut() {
                            let bg_rgb = tui_ref
                                .cells
                                .first()
                                .map(|c| c.bg.rgb())
                                .unwrap_or_else(|| dos_color(1));
                            frame.fill(rgba_to_u32(bg_rgb[0], bg_rgb[1], bg_rgb[2]));
                            let s = tw.scale_factor;
                            let cell_w = crate::tui::PX_CELL_W;
                            let cell_h = crate::tui::PX_CELL_H;
                            let lw = tw.width as f32 / s;
                            let lh = tw.height as f32 / s;
                            let tx0 = ((lw - tui_ref.cols as f32 * cell_w) * 0.5).max(0.0);
                            let ty0 = ((lh - tui_ref.rows as f32 * cell_h) * 0.5).max(0.0);
                            render_tui_to_frame(
                                &mut frame, tw.width, tw.height, s, tx0, ty0, cell_w, cell_h,
                                &tui_ref, &mut gpu.font_system, &mut gpu.swash_cache, &mut gpu.tui_buffer,
                                &mut gpu.glyph_cache,
                            );
                            let _ = frame.present();
                        }
                    }
                }
                _ => {}
            }
            return;
        }
        if let WindowEvent::CursorMoved { position, .. } = &event {
            self.sync_plugin_cursor(event_loop, position.x as f32, position.y as f32);
        }
        // tui-mouse: subscribed TUIs (overlay popup / Workarea tab) get the
        // mouse first; everything else keeps the existing behavior.
        if self.route_main_window_mouse(&event, event_loop) {
            return;
        }
        match event {
            WindowEvent::CloseRequested => {
                self.request_quit(Some(event_loop));
            }
            WindowEvent::Focused(false) => {
                // win-01a: same cheap crash-resilience hedge as save_session.
                self.save_window_geometry_now();
                self.save_session();
            }
            WindowEvent::Focused(true) => {
                if self.ipc_registered {
                    instance_ipc::touch_instance(
                        &instance_ipc::registry_path(),
                        std::process::id(),
                        instance_ipc::now_epoch_ms(),
                    );
                }
                // ed-12: gaining focus is the classic moment an external edit
                // landed (git checkout, formatter, another editor): sweep now.
                self.last_external_check = Some(std::time::Instant::now());
                self.sweep_external_changes();
                self.request_redraw();
            }
            WindowEvent::ModifiersChanged(mods) => {
                self.modifiers = mods.state();
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if let Some(gpu) = &mut self.gpu {
                    // g-02: rasters made at the old DPI scale are stale.
                    gpu.glyph_cache.invalidate_scale(gpu.scale_factor);
                    gpu.scale_factor = scale_factor as f32;
                    gpu.resize(gpu.width, gpu.height);
                }
                self.note_window_geometry_changed();
                self.request_redraw();
            }
            WindowEvent::MouseWheel { delta, .. } => {
                match self.top_overlay() {
                    Some(
                        TopOverlay::PopupTui
                        | TopOverlay::Palette
                        | TopOverlay::ContextMenu
                        | TopOverlay::TabFloatingMenu
                        | TopOverlay::EditorFloatingMenu
                        | TopOverlay::CollapsedMenu
                        | TopOverlay::OpenMenu,
                    ) => return,
                    _ => {}
                }
                let line_h = self.config.borrow().line_height;
                let (mut dx, dy) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (-x * 32.0, -y * (line_h * 3.0)),
                    MouseScrollDelta::PixelDelta(pos) => (-(pos.x as f32), -(pos.y as f32)),
                };
                if let Some(m) = &mut self.modal {
                    m.scroll_y = (m.scroll_y + dy).max(0.0);
                    self.request_redraw();
                    return;
                }
                let mut vert_dy = dy;
                if self.modifiers.shift_key() && dx == 0.0 {
                    dx = dy;
                    vert_dy = 0.0;
                }
                let (s, vp_h) = self
                    .gpu
                    .as_ref()
                    .map(|g| (g.scale_factor, g.last_viewport_h))
                    .unwrap_or((1.0, 200.0));
                let lx = self.cursor_pos.0 / s;
                let (show_sb, word_wrap) = {
                    let cfg = self.config.borrow();
                    (cfg.show_sidebar, cfg.word_wrap)
                };
                if show_sb && lx < SIDEBAR_WIDTH {
                    let max_sb = (self.workspace.borrow().sidebar_items.len() as f32 * SIDEBAR_ROW_H - vp_h).max(0.0);
                    self.sidebar_scroll_y = (self.sidebar_scroll_y + vert_dy).clamp(0.0, max_sb);
                } else if self.wheel_scroll_inactive_pane(vert_dy, dx) {
                    // ed-17b2c: the wheel scrolled the unfocused pane under
                    // the pointer (its own scroll), focus unchanged.
                } else {
                    let mut ws = self.workspace.borrow_mut();
                    if let Some(term) = ws.active_terminal_mut() {
                        let prev_off = term.scroll_offset;
                        let lines = (vert_dy.abs() / line_h.max(1.0)).round().max(1.0) as usize;
                        if vert_dy < 0.0 {
                            term.scroll_offset = (term.scroll_offset + lines).min(term.scrollback.len());
                        } else if vert_dy > 0.0 {
                            term.scroll_offset = term.scroll_offset.saturating_sub(lines);
                        }
                        let changed = term.scroll_offset != prev_off;
                        drop(ws);
                        if changed {
                            self.request_redraw();
                        }
                        return;
                    } else if let Some(buf) = ws.active_buffer_mut() {
                        if vert_dy == 0.0 && dx == 0.0 {
                            return;
                        }
                        buf.scroll_y = (buf.scroll_y + vert_dy).max(0.0);
                        if !word_wrap && dx != 0.0 {
                            buf.scroll_x = (buf.scroll_x + dx).max(0.0);
                        }
                        self.ensure_cursor_visible = false;
                    }
                }
                self.request_redraw();
            }
            WindowEvent::CursorMoved { position, .. } => {
                let x = position.x as f32;
                let y = position.y as f32;
                self.cursor_pos = (x, y);
                if self.split_drag_divider.is_some() {
                    // ed-17b2b: drag-resize a split divider: the fraction
                    // under the pointer follows it (clamped in the model).
                    let s = self.gpu.as_ref().map(|g| g.scale_factor).unwrap_or(1.0);
                    if let Some((cx0, cy0, cw, ch)) = self.split_container() {
                        let px = ((x / s) - cx0).max(0.0) as u32;
                        let py = ((y / s) - cy0).max(0.0) as u32;
                        let idx = self.split_drag_divider.unwrap_or(usize::MAX);
                        if let Some(sv) = self.split_views.as_mut() {
                            if sv.layout.divider_drag(px, py, cw, ch, idx) {
                                self.ensure_cursor_visible = false;
                            }
                        }
                        self.request_redraw();
                    }
                    return;
                }
                if self.modal_dragging {
                    if let (Some(gpu), Some(m)) = (&self.gpu, &mut self.modal) {
                        let s = gpu.scale_factor;
                        let logical_w = gpu.width as f32 / s;
                        let logical_h = gpu.height as f32 / s;
                        let (box_w, box_h) = modal_box_dims(logical_w, logical_h);
                        let bx = ((logical_w - box_w) * 0.5).max(16.0);
                        let by = ((logical_h - box_h) * 0.5).max(40.0);
                        let b = hit_test_modal_body(&gpu.dropdown_buffers[1], &m.body, bx + 14.0, by + 46.0 - m.scroll_y, x / s, y / s);
                        m.sel_cursor = Some(b);
                        self.request_redraw();
                    }
                    return;
                }
                if self.scrollbar_dragging {
                    if let Some(gpu) = &self.gpu {
                        let s = gpu.scale_factor;
                        let ly = y / s;
                        let logical_h = gpu.height as f32 / s;
                        let (show_mb, line_h) = {
                            let c = self.config.borrow();
                            (c.show_menu_bar, c.line_height)
                        };
                        let track_y = tab_bar_top(show_mb) + TAB_BAR_HEIGHT;
                        let content_bottom = (logical_h - STATUS_BAR_HEIGHT).max(track_y + 1.0);
                        let track_h = (content_bottom - track_y).max(1.0);
                        let max_scroll = (gpu.last_content_h - gpu.last_viewport_h + line_h).max(0.0);
                        let total_h = gpu.last_content_h.max(gpu.last_viewport_h);
                        let thumb_h = ((gpu.last_viewport_h / total_h) * track_h).clamp(24.0_f32.min(track_h), track_h);
                        let usable_h = (track_h - thumb_h).max(1.0);
                        let ratio = ((ly - track_y - thumb_h * 0.5) / usable_h).clamp(0.0, 1.0);
                        if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                            buf.scroll_y = ratio * max_scroll;
                            self.ensure_cursor_visible = false;
                        }
                        self.request_redraw();
                    }
                    return;
                }
                if self.mouse_dragging || self.column_drag_anchor.is_some() {
                    let (show_ln, show_mb, show_sb, line_h) = {
                        let c = self.config.borrow();
                        (c.show_line_numbers, c.show_menu_bar, c.show_sidebar, c.line_height)
                    };
                    let s = self.gpu.as_ref().map(|g| g.scale_factor).unwrap_or(1.0);
                    let lx = x / s;
                    let ly = y / s;
                    let sb_w = if show_sb { SIDEBAR_WIDTH } else { 0.0 };
                    let tbar_top = tab_bar_top(show_mb);
                    {
                        let mut ws = self.workspace.borrow_mut();
                        if let Some(term) = ws.active_terminal_mut() {
                            let term_x = sb_w + 8.0;
                            let term_y = tbar_top + TAB_BAR_HEIGHT + 4.0;
                            let col = ((lx - term_x).max(0.0) / 8.4) as usize;
                            let row = ((ly - term_y).max(0.0) / 20.0) as usize;
                            term.sel_cursor = Some((row.min(term.rows.saturating_sub(1)), col.min(term.cols.saturating_sub(1))));
                            drop(ws);
                            self.request_redraw();
                            return;
                        }
                    }
                    if let Some(gpu) = &self.gpu {
                        let ly = y / gpu.scale_factor;
                        let ed_top = editor_top(show_mb);
                        let logical_h = gpu.height as f32 / gpu.scale_factor;
                        let content_bottom = (logical_h - STATUS_BAR_HEIGHT).max(ed_top + 1.0);
                        if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                            if ly < ed_top {
                                buf.scroll_y = (buf.scroll_y - line_h).max(0.0);
                            } else if ly >= content_bottom {
                                buf.scroll_y += line_h;
                            }
                        }
                    }
                    let split_pane = self.split_active_rect();
                    let (lc, sy, sx, ends_nl) = self
                        .workspace
                        .borrow()
                        .active_buffer()
                        .map(|b| {
                            let len_chars = b.rope.len_chars();
                            let e_nl = len_chars > 0 && b.rope.char(len_chars - 1) == '\n';
                            (b.rope.len_lines(), b.scroll_y, b.scroll_x, e_nl)
                        })
                        .unwrap_or((1, 0.0, 0.0, false));
                    if let Some((line, byte_in_line)) = self
                        .gpu
                        .as_ref()
                        .and_then(|g| g.hit_test_editor(x, y, show_ln, show_mb, show_sb, sy, sx, lc, ends_nl, true, split_pane))
                    {
                        if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                            if let Some((al, ac)) = self.column_drag_anchor {
                                let (el, ec) = buf.line_byte_to_line_col(line, byte_in_line);
                                buf.select_column_box(al, ac, el, ec);
                            } else {
                                buf.move_to_line_byte(line, byte_in_line, true);
                            }
                            self.ensure_cursor_visible = true;
                        }
                        self.request_redraw();
                    }
                    return;
                }
                let s = self.gpu.as_ref().map(|g| g.scale_factor).unwrap_or(1.0);
                let lx = x / s;
                let ly = y / s;
                if matches!(
                    self.top_overlay(),
                    Some(TopOverlay::PopupTui | TopOverlay::Modal | TopOverlay::Palette)
                ) {
                    return;
                }
                let (show_mb, show_sb) = {
                    let c = self.config.borrow();
                    (c.show_menu_bar, c.show_sidebar)
                };
                let sb_w = if show_sb { SIDEBAR_WIDTH } else { 0.0 };
                if !show_mb && self.collapsed_menu_open {
                    if let Some(root_idx) = hit_collapsed_root_item(lx - sb_w, ly) {
                        if self.open_menu != Some(root_idx) {
                            self.open_menu = Some(root_idx);
                            self.hover_dropdown = None;
                            self.plugins_submenu_open = false;
                            self.hover_submenu = None;
                            self.request_redraw();
                        }
                        return;
                    }
                }
                let new_top = hit_top_menu(show_mb, lx, ly);
                let adj_lx = if !show_mb { lx - sb_w } else { lx };
                let new_drop = self
                    .open_menu
                    .and_then(|m| hit_dropdown_item(m, show_mb, adj_lx, ly));
                let mut new_sub_open = self.plugins_submenu_open;
                let mut new_sub_hover = self.hover_submenu;
                if let Some(open_m) = self.open_menu {
                    if let Some(parent_idx) = crate::menu::plugins_submenu_index(open_m) {
                        if new_drop == Some(parent_idx) {
                            new_sub_open = true;
                            new_sub_hover = None;
                        } else if self.plugins_submenu_open {
                            let count = self.lua_vm.list_standalone_plugins().len();
                            if let Some(sh) = crate::menu::hit_submenu_item(
                                open_m,
                                parent_idx,
                                show_mb,
                                count,
                                adj_lx,
                                ly,
                            ) {
                                new_sub_open = true;
                                new_sub_hover = Some(sh);
                            } else if new_drop.is_some() {
                                new_sub_open = false;
                                new_sub_hover = None;
                            }
                        }
                    } else {
                        new_sub_open = false;
                        new_sub_hover = None;
                    }
                } else {
                    new_sub_open = false;
                    new_sub_hover = None;
                }
                if self.open_menu.is_some() && show_mb {
                    if let Some(m) = new_top {
                        if self.open_menu != Some(m) {
                            new_sub_open = false;
                            new_sub_hover = None;
                        }
                        self.open_menu = Some(m);
                    }
                }
                if let Some(tfm) = &self.tab_fm {
                    let (lw, lh) = self
                        .gpu
                        .as_ref()
                        .map(|g| (g.width as f32 / s, g.height as f32 / s))
                        .unwrap_or((1200.0, 800.0));
                    let new_hover = hit_floating_menu_item(tfm.x, tfm.y, TAB_FM_W, TAB_FM_ENTRIES, lw, lh, lx, ly);
                    if new_hover != self.hover_tab_fm {
                        self.hover_tab_fm = new_hover;
                        self.request_redraw();
                    }
                    return;
                }
                if let Some(efm) = &self.editor_fm {
                    let (lw, lh) = self
                        .gpu
                        .as_ref()
                        .map(|g| (g.width as f32 / s, g.height as f32 / s))
                        .unwrap_or((1200.0, 800.0));
                    let new_hover = hit_floating_menu_item(efm.x, efm.y, EDITOR_FM_W, EDITOR_FM_ENTRIES, lw, lh, lx, ly);
                    if new_hover != self.hover_editor_fm {
                        self.hover_editor_fm = new_hover;
                        self.request_redraw();
                    }
                    return;
                }
                if new_top != self.hover_top_menu
                    || new_drop != self.hover_dropdown
                    || new_sub_open != self.plugins_submenu_open
                    || new_sub_hover != self.hover_submenu
                {
                    self.hover_top_menu = new_top;
                    self.hover_dropdown = new_drop;
                    self.plugins_submenu_open = new_sub_open;
                    self.hover_submenu = new_sub_hover;
                    self.request_redraw();
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Released,
                button: MouseButton::Left,
                ..
            } => {
                if self.modal_dragging {
                    if let Some(m) = &self.modal {
                        if m.selection_range().is_none() {
                            if let Some(b) = m.sel_cursor {
                                if let Some(url) = find_url_at_byte(&m.body, b) {
                                    open_url_in_browser(url);
                                }
                            }
                        }
                    }
                }
                self.mouse_dragging = false;
                let sel_text = self
                    .workspace
                    .borrow()
                    .active_terminal()
                    .map(|t| t.selected_text())
                    .unwrap_or_default();
                if !sel_text.is_empty() {
                    let _ = self.clipboard.set_text(&sel_text);
                }
                self.column_drag_anchor = None;
                self.modal_dragging = false;
                self.scrollbar_dragging = false;
                self.split_drag_divider = None;
            }
            WindowEvent::MouseInput {
                state: ElementState::Released,
                button: MouseButton::Middle,
                ..
            } => {
                self.column_drag_anchor = None;
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Right,
                ..
            } => {
                if matches!(
                    self.top_overlay(),
                    Some(
                        TopOverlay::PopupTui
                        | TopOverlay::Modal
                        | TopOverlay::Palette
                        | TopOverlay::ContextMenu
                        | TopOverlay::TabFloatingMenu
                        | TopOverlay::EditorFloatingMenu
                        | TopOverlay::CollapsedMenu
                        | TopOverlay::OpenMenu,
                    )
                ) {
                    return;
                }
                let (x, y) = self.cursor_pos;
                let s = self.gpu.as_ref().map(|g| g.scale_factor).unwrap_or(1.0);
                let lx = x / s;
                let ly = y / s;
                let (show_mb, show_sb) = {
                    let c = self.config.borrow();
                    (c.show_menu_bar, c.show_sidebar)
                };
                let sb_top = if show_mb { MENU_BAR_HEIGHT } else { 0.0 };
                let sb_w = if show_sb { SIDEBAR_WIDTH } else { 0.0 };
                let tbar_top = tab_bar_top(show_mb);
                if lx >= sb_w && ly >= tbar_top && ly <= tbar_top + TAB_BAR_HEIGHT {
                    let tab_w = 148.0_f32;
                    let mut tx = sb_w + tab_start_x(show_mb);
                    let tab_count = self.workspace.borrow().tabs.len();
                    for idx in 0..tab_count {
                        if lx >= tx && lx <= tx + tab_w {
                            self.context_menu = None;
                            self.editor_fm = None;
                            self.hover_editor_fm = None;
                            self.tab_fm = Some(TabFloatingMenu { x: lx, y: ly, tab_idx: idx });
                            self.hover_tab_fm = None;
                            self.request_redraw();
                            return;
                        }
                        tx += tab_w + 4.0;
                    }
                }
                if show_sb && lx < SIDEBAR_WIDTH && ly >= sb_top + 8.0 {
                    let idx = ((ly - sb_top - 8.0 + self.sidebar_scroll_y) / SIDEBAR_ROW_H) as usize;
                    let item_opt = self.workspace.borrow().sidebar_items.get(idx).cloned();
                    if let Some(it) = item_opt {
                        self.selected_sidebar_idx = Some(idx);
                        self.tab_fm = None;
                        self.hover_tab_fm = None;
                        self.editor_fm = None;
                        self.hover_editor_fm = None;
                        // ed-16b2: every sidebar row has a context menu now;
                        // its content depends on the row type (dirs get New
                        // File / New Folder, roots additionally Remove Folder).
                        self.context_menu = Some(SidebarContextMenu {
                            x: lx,
                            y: ly,
                            entries: sidebar_context_entries(it.is_dir, it.is_dir && it.depth == 0),
                            target: it.path,
                        });
                        self.request_redraw();
                        return;
                    }
                }
                // Right-click inside terminal -> PuTTY-style instant paste
                // (ssh-02: single line only; a multi-line clip goes through
                // the confirm modal first, and newlines are always sent as
                // CR, bracket-wrapped when the app asked for mode 2004).
                let active_tid = self.workspace.borrow().active_terminal().map(|t| t.id);
                if let Some(tid) = active_tid {
                    if let Ok(text) = self.clipboard.get_text() {
                        self.request_terminal_paste(tid, text);
                    } else {
                        self.request_redraw();
                    }
                    return;
                }
                // Right-click inside editor -> open Editor Floating Menu (FTM)
                let show_ln = self.config.borrow().show_line_numbers;
                let split_pane = self.split_active_rect();
                let (lc, sy, sx, ends_nl) = self
                    .workspace
                    .borrow()
                    .active_buffer()
                    .map(|b| {
                        let len_chars = b.rope.len_chars();
                        let e_nl = len_chars > 0 && b.rope.char(len_chars - 1) == '\n';
                        (b.rope.len_lines(), b.scroll_y, b.scroll_x, e_nl)
                    })
                    .unwrap_or((1, 0.0, 0.0, false));
                if let Some((line, byte_in_line)) = self
                    .gpu
                    .as_ref()
                    .and_then(|g| g.hit_test_editor(x, y, show_ln, show_mb, show_sb, sy, sx, lc, ends_nl, false, split_pane))
                {
                    let mut ws = self.workspace.borrow_mut();
                    if let Some(buf) = ws.active_buffer_mut() {
                        if !buf.is_line_byte_selected(line, byte_in_line) {
                            buf.move_to_line_byte(line, byte_in_line, false);
                        }
                    }
                    drop(ws);
                    self.context_menu = None;
                    self.tab_fm = None;
                    self.hover_tab_fm = None;
                    self.editor_fm = Some(EditorFloatingMenu { x: lx, y: ly });
                    self.hover_editor_fm = None;
                    self.request_redraw();
                    return;
                }
                if self.context_menu.is_some() || self.tab_fm.is_some() || self.editor_fm.is_some() {
                    self.context_menu = None;
                    self.tab_fm = None;
                    self.hover_tab_fm = None;
                    self.editor_fm = None;
                    self.hover_editor_fm = None;
                    self.request_redraw();
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Middle,
                ..
            } => {
                if matches!(
                    self.top_overlay(),
                    Some(
                        TopOverlay::PopupTui
                        | TopOverlay::Modal
                        | TopOverlay::Palette
                        | TopOverlay::ContextMenu
                        | TopOverlay::TabFloatingMenu
                        | TopOverlay::EditorFloatingMenu
                        | TopOverlay::CollapsedMenu
                        | TopOverlay::OpenMenu,
                    )
                ) {
                    return;
                }
                let (x, y) = self.cursor_pos;
                let s = self.gpu.as_ref().map(|g| g.scale_factor).unwrap_or(1.0);
                let lx = x / s;
                let ly = y / s;
                let (show_mb, show_sb) = {
                    let c = self.config.borrow();
                    (c.show_menu_bar, c.show_sidebar)
                };
                let sb_w = if show_sb { SIDEBAR_WIDTH } else { 0.0 };
                let tbar_top = tab_bar_top(show_mb);
                if lx >= sb_w && ly >= tbar_top && ly <= tbar_top + TAB_BAR_HEIGHT {
                    let tab_w = 148.0_f32;
                    let mut tx = sb_w + tab_start_x(show_mb);
                    let tab_count = self.workspace.borrow().tabs.len();
                    for idx in 0..tab_count {
                        if lx >= tx && lx <= tx + tab_w {
                            self.request_close_tab(idx);
                            return;
                        }
                        tx += tab_w + 4.0;
                    }
                }
                // Middle-click inside editor -> start Sublime Text column/box selection
                let show_ln = self.config.borrow().show_line_numbers;
                let split_pane = self.split_active_rect();
                let (lc, sy, sx, ends_nl) = self
                    .workspace
                    .borrow()
                    .active_buffer()
                    .map(|b| {
                        let len_chars = b.rope.len_chars();
                        let e_nl = len_chars > 0 && b.rope.char(len_chars - 1) == '\n';
                        (b.rope.len_lines(), b.scroll_y, b.scroll_x, e_nl)
                    })
                    .unwrap_or((1, 0.0, 0.0, false));
                if let Some((line, byte_in_line)) = self
                    .gpu
                    .as_ref()
                    .and_then(|g| g.hit_test_editor(x, y, show_ln, show_mb, show_sb, sy, sx, lc, ends_nl, false, split_pane))
                {
                    if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                        let (tl, tc) = buf.line_byte_to_line_col(line, byte_in_line);
                        self.column_drag_anchor = Some((tl, tc));
                        buf.select_column_box(tl, tc, tl, tc);
                    }
                    self.ensure_cursor_visible = true;
                    self.request_redraw();
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                let (x, y) = self.cursor_pos;
                let s = self.gpu.as_ref().map(|g| g.scale_factor).unwrap_or(1.0);
                let lx = x / s;
                let ly = y / s;
                // ed-16a2: any left click defocuses the sidebar; a click on
                // a sidebar row below re-focuses it.
                self.sidebar_focused = false;
                if self.top_overlay() == Some(TopOverlay::PopupTui) {
                    return;
                }
                if self.palette.is_some() {
                    return;
                }
                if let Some(tfm) = self.tab_fm.take() {
                    self.hover_tab_fm = None;
                    let (lw, lh) = self
                        .gpu
                        .as_ref()
                        .map(|g| (g.width as f32 / s, g.height as f32 / s))
                        .unwrap_or((1200.0, 800.0));
                    match hit_floating_menu_item(tfm.x, tfm.y, TAB_FM_W, TAB_FM_ENTRIES, lw, lh, lx, ly) {
                        Some(0) => {
                            self.execute_action(MenuAction::NewTab, Some(event_loop));
                            return;
                        }
                        Some(1) => {
                            self.execute_command("reopen_closed_tab", Some(event_loop));
                            return;
                        }
                        Some(2) => {
                            self.request_close_tab(tfm.tab_idx);
                            return;
                        }
                        Some(3) => {
                            self.workspace.borrow_mut().switch_tab(tfm.tab_idx);
                            self.request_close_other_tabs();
                            return;
                        }
                        Some(4) => {
                            self.request_close_tabs_to_right(tfm.tab_idx);
                            return;
                        }
                        Some(5) => {
                            {
                                let mut ws = self.workspace.borrow_mut();
                                ws.switch_tab(tfm.tab_idx);
                                ws.promote_active_preview();
                            }
                            self.execute_action(MenuAction::Save, Some(event_loop));
                        }
                        Some(6) => {
                            {
                                let mut ws = self.workspace.borrow_mut();
                                ws.switch_tab(tfm.tab_idx);
                                ws.promote_active_preview();
                            }
                            self.execute_action(MenuAction::SaveAs, Some(event_loop));
                        }
                        Some(7) => {
                            let path_str = {
                                let ws = self.workspace.borrow();
                                ws.tabs.get(tfm.tab_idx).and_then(|t| {
                                    t.buffer_id().and_then(|bid| {
                                        ws.buffers.iter().find(|b| b.id == bid).map(|b| {
                                            b.path
                                                .as_ref()
                                                .map(|p| p.display().to_string())
                                                .unwrap_or_else(|| b.title())
                                        })
                                    })
                                })
                            };
                            if let Some(text) = path_str {
                                let _ = self.clipboard.set_text(&text);
                            }
                        }
                        Some(8) => {
                            self.open_rename_tab_palette(tfm.tab_idx);
                        }
                        _ => {}
                    }
                    self.request_redraw();
                    return;
                }
                if let Some(efm) = self.editor_fm.take() {
                    self.hover_editor_fm = None;
                    let (lw, lh) = self
                        .gpu
                        .as_ref()
                        .map(|g| (g.width as f32 / s, g.height as f32 / s))
                        .unwrap_or((1200.0, 800.0));
                    match hit_floating_menu_item(efm.x, efm.y, EDITOR_FM_W, EDITOR_FM_ENTRIES, lw, lh, lx, ly) {
                        Some(0) => self.execute_action(MenuAction::Cut, Some(event_loop)),
                        Some(1) => self.execute_action(MenuAction::Copy, Some(event_loop)),
                        Some(2) => self.execute_action(MenuAction::Paste, Some(event_loop)),
                        Some(3) => self.execute_action(MenuAction::SelectAll, Some(event_loop)),
                        Some(4) => {
                            self.execute_command("split_selection_into_lines", Some(event_loop));
                        }
                        Some(5) => {
                            self.execute_command("toggle_comment", Some(event_loop));
                        }
                        Some(6) => {
                            self.execute_command("duplicate_line", Some(event_loop));
                        }
                        Some(7) => {
                            self.execute_command("to_uppercase", Some(event_loop));
                        }
                        Some(8) => {
                            self.execute_command("to_lowercase", Some(event_loop));
                        }
                        Some(9) => self.execute_action(MenuAction::Find, Some(event_loop)),
                        Some(10) => {
                            self.execute_command("command_palette", Some(event_loop));
                        }
                        _ => {}
                    }
                    self.request_redraw();
                    return;
                }
                if let Some(cm) = self.context_menu.take() {
                    // ed-16b2: row hit-test mirrors the paint branch's clamp
                    // exactly, then dispatches the label to the ed-16b1 model.
                    let cw = 168.0_f32;
                    let ch = DROPDOWN_ITEM_HEIGHT;
                    let mh = cm.entries.len().max(1) as f32 * ch;
                    let (lw, lh) = self
                        .gpu
                        .as_ref()
                        .map(|g| (g.width as f32 / s, g.height as f32 / s))
                        .unwrap_or((1200.0, 800.0));
                    let cx = cm.x.min((lw - cw - 4.0).max(0.0));
                    let cy = cm.y.min((lh - mh - 4.0).max(0.0));
                    if lx >= cx && lx <= cx + cw && ly >= cy && ly <= cy + mh {
                        if let Some(&action) = cm.entries.get(((ly - cy) / ch).floor() as usize) {
                            self.sidebar_context_action(action, &cm.target);
                        }
                    }
                    self.request_redraw();
                    return;
                }
                if self.modal.is_some() {
                    if let Some(gpu) = &self.gpu {
                        let logical_w = gpu.width as f32 / s;
                        let logical_h = gpu.height as f32 / s;
                        let (box_w, box_h) = modal_box_dims(logical_w, logical_h);
                        let bx = ((logical_w - box_w) * 0.5).max(16.0);
                        let by = ((logical_h - box_h) * 0.5).max(40.0);
                        let is_close_confirm = self
                            .modal
                            .as_ref()
                            .is_some_and(|m| m.close_action.is_some());
                        let update_tag = self
                            .modal
                            .as_ref()
                            .and_then(|m| m.update_prompt_tag.clone());
                        let is_downloading = self
                            .modal
                            .as_ref()
                            .is_some_and(|m| m.progress.is_some());
                        let btn_y = by + box_h - 40.0;
                        if is_close_confirm {
                            let save_x = bx + box_w - 270.0;
                            let dont_x = bx + box_w - 190.0;
                            let cancel_x = bx + box_w - 86.0;
                            if lx >= save_x && lx <= save_x + 72.0 && ly >= btn_y && ly <= btn_y + 28.0 {
                                self.resolve_close_modal(CloseChoice::Save, event_loop);
                            } else if lx >= dont_x && lx <= dont_x + 96.0 && ly >= btn_y && ly <= btn_y + 28.0 {
                                self.resolve_close_modal(CloseChoice::DontSave, event_loop);
                            } else if lx >= cancel_x && lx <= cancel_x + 70.0 && ly >= btn_y && ly <= btn_y + 28.0 {
                                self.resolve_close_modal(CloseChoice::Cancel, event_loop);
                            }
                            return;
                        }
                        if let Some(tag) = update_tag {
                            let upd_x = bx + box_w - 202.0;
                            let later_x = bx + box_w - 88.0;
                            if lx >= upd_x && lx <= upd_x + 106.0 && ly >= btn_y && ly <= btn_y + 28.0 {
                                self.start_self_update(tag);
                            } else if lx >= later_x && lx <= later_x + 72.0 && ly >= btn_y && ly <= btn_y + 28.0 {
                                self.modal = None;
                                self.modal_dragging = false;
                                self.request_redraw();
                            }
                            return;
                        }
                        if self
                            .modal
                            .as_ref()
                            .is_some_and(|m| m.permission_prompt.is_some())
                        {
                            let allow_x = bx + box_w - 202.0;
                            let deny_x = bx + box_w - 88.0;
                            if lx >= allow_x && lx <= allow_x + 106.0 && ly >= btn_y && ly <= btn_y + 28.0 {
                                self.resolve_permission_modal(true, Some(event_loop));
                            } else if lx >= deny_x && lx <= deny_x + 72.0 && ly >= btn_y && ly <= btn_y + 28.0 {
                                self.resolve_permission_modal(false, Some(event_loop));
                            }
                            return;
                        }
                        if self.modal.as_ref().is_some_and(|m| m.reload_prompt.is_some()) {
                            // ed-12: [Reload] [Keep Mine], same slots as Allow/Deny.
                            let reload_x = bx + box_w - 202.0;
                            let keep_x = bx + box_w - 88.0;
                            if lx >= reload_x && lx <= reload_x + 106.0 && ly >= btn_y && ly <= btn_y + 28.0 {
                                self.resolve_reload_modal(true);
                            } else if lx >= keep_x && lx <= keep_x + 72.0 && ly >= btn_y && ly <= btn_y + 28.0 {
                                self.resolve_reload_modal(false);
                            }
                            return;
                        }
                        if self.modal.as_ref().is_some_and(|m| m.replace_prompt.is_some()) {
                            // ed-15b2: [Replace] [Cancel], same slots as Reload/Keep Mine.
                            let yes_x = bx + box_w - 202.0;
                            let cancel_x = bx + box_w - 88.0;
                            if lx >= yes_x && lx <= yes_x + 106.0 && ly >= btn_y && ly <= btn_y + 28.0 {
                                self.resolve_replace_modal(true);
                            } else if lx >= cancel_x && lx <= cancel_x + 72.0 && ly >= btn_y && ly <= btn_y + 28.0 {
                                self.resolve_replace_modal(false);
                            }
                            return;
                        }
                        if self.modal.as_ref().is_some_and(|m| m.tree_delete_prompt.is_some()) {
                            // ed-16b2: [Delete] [Cancel], same slots as Replace/Cancel.
                            let yes_x = bx + box_w - 202.0;
                            let cancel_x = bx + box_w - 88.0;
                            if lx >= yes_x && lx <= yes_x + 106.0 && ly >= btn_y && ly <= btn_y + 28.0 {
                                self.resolve_tree_delete_modal(true);
                            } else if lx >= cancel_x && lx <= cancel_x + 72.0 && ly >= btn_y && ly <= btn_y + 28.0 {
                                self.resolve_tree_delete_modal(false);
                            }
                            return;
                        }
                        if self.modal.as_ref().is_some_and(|m| m.workarea_close_prompt.is_some()) {
                            let yes_x = bx + box_w - 202.0;
                            let cancel_x = bx + box_w - 88.0;
                            if lx >= yes_x && lx <= yes_x + 106.0 && ly >= btn_y && ly <= btn_y + 28.0 {
                                self.resolve_workarea_close_modal(true);
                            } else if lx >= cancel_x && lx <= cancel_x + 72.0 && ly >= btn_y && ly <= btn_y + 28.0 {
                                self.resolve_workarea_close_modal(false);
                            }
                            return;
                        }
                        if self.modal.as_ref().is_some_and(|m| m.paste_prompt.is_some()) {
                            // ssh-02: [Paste] [Cancel], same slots as Reload/Keep Mine.
                            let paste_x = bx + box_w - 202.0;
                            let cancel_x = bx + box_w - 88.0;
                            if lx >= paste_x && lx <= paste_x + 106.0 && ly >= btn_y && ly <= btn_y + 28.0 {
                                self.resolve_paste_modal(true);
                            } else if lx >= cancel_x && lx <= cancel_x + 72.0 && ly >= btn_y && ly <= btn_y + 28.0 {
                                self.resolve_paste_modal(false);
                            }
                            return;
                        }
                        if is_downloading {
                            return;
                        }
                        let copy_x = bx + box_w - 132.0;
                        let ok_x = bx + box_w - 92.0;
                        if lx >= ok_x && lx <= ok_x + 76.0 && ly >= btn_y && ly <= btn_y + 28.0 {
                            self.modal = None;
                            self.modal_dragging = false;
                            self.request_redraw();
                        } else if lx >= copy_x && lx <= copy_x + 32.0 && ly >= btn_y && ly <= btn_y + 28.0 {
                            if let Some(m) = &mut self.modal {
                                m.copy_to_clipboard(&self.clipboard);
                            }
                            self.request_redraw();
                        } else if lx >= bx + 10.0 && lx <= bx + box_w - 10.0 && ly >= by + 36.0 && ly <= by + box_h - 44.0 {
                            if let Some(m) = &mut self.modal {
                                let b = hit_test_modal_body(&gpu.dropdown_buffers[1], &m.body, bx + 14.0, by + 46.0 - m.scroll_y, lx, ly);
                                m.sel_anchor = Some(b);
                                m.sel_cursor = Some(b);
                                m.copied_feedback = false;
                                self.modal_dragging = true;
                            }
                            self.request_redraw();
                        }
                    }
                    return;
                }
                let (show_mb, show_sb) = {
                    let c = self.config.borrow();
                    (c.show_menu_bar, c.show_sidebar)
                };
                let sb_w = if show_sb { SIDEBAR_WIDTH } else { 0.0 };
                let sb_top = if show_mb { MENU_BAR_HEIGHT } else { 0.0 };
                if hit_collapsed_menu_btn(show_mb, lx - sb_w, ly) {
                    self.collapsed_menu_open = !self.collapsed_menu_open;
                    self.open_menu = if self.collapsed_menu_open { Some(0) } else { None };
                    self.hover_dropdown = None;
                    self.request_redraw();
                    return;
                }
                if !show_mb && self.collapsed_menu_open {
                    if let Some(root_idx) = hit_collapsed_root_item(lx - sb_w, ly) {
                        self.open_menu = Some(root_idx);
                        self.hover_dropdown = None;
                        self.plugins_submenu_open = false;
                        self.hover_submenu = None;
                        self.request_redraw();
                        return;
                    }
                }
                if let Some(m) = hit_top_menu(show_mb, lx, ly) {
                    self.open_menu = if self.open_menu == Some(m) {
                        None
                    } else {
                        Some(m)
                    };
                    self.hover_dropdown = None;
                    self.plugins_submenu_open = false;
                    self.hover_submenu = None;
                    self.request_redraw();
                    return;
                }
                if let Some(open_m) = self.open_menu {
                    let adj_lx = if !show_mb { lx - sb_w } else { lx };
                    if self.plugins_submenu_open {
                        if let Some(parent_idx) = crate::menu::plugins_submenu_index(open_m) {
                            let standalone = self.lua_vm.list_standalone_plugins();
                            if let Some(sub_idx) = crate::menu::hit_submenu_item(
                                open_m,
                                parent_idx,
                                show_mb,
                                standalone.len().max(1),
                                adj_lx,
                                ly,
                            ) {
                                self.open_menu = None;
                                self.collapsed_menu_open = false;
                                self.hover_dropdown = None;
                                self.plugins_submenu_open = false;
                                self.hover_submenu = None;
                                if let Some((_, cmd_id)) = standalone.get(sub_idx) {
                                    self.execute_command(cmd_id, Some(event_loop));
                                } else {
                                    self.request_redraw();
                                }
                                return;
                            }
                        }
                    }
                    if let Some(item_idx) = hit_dropdown_item(open_m, show_mb, adj_lx, ly) {
                        let action = TOP_MENUS[open_m].items[item_idx].action;
                        if action == MenuAction::PluginsSubmenu {
                            self.plugins_submenu_open = !self.plugins_submenu_open;
                            self.hover_submenu = None;
                            self.request_redraw();
                            return;
                        }
                        self.open_menu = None;
                        self.collapsed_menu_open = false;
                        self.hover_dropdown = None;
                        self.plugins_submenu_open = false;
                        self.hover_submenu = None;
                        self.execute_action(action, Some(event_loop));
                        return;
                    }
                    self.open_menu = None;
                    self.collapsed_menu_open = false;
                    self.hover_dropdown = None;
                    self.plugins_submenu_open = false;
                    self.hover_submenu = None;
                    self.request_redraw();
                    return;
                }
                if !show_mb && self.collapsed_menu_open {
                    self.collapsed_menu_open = false;
                    self.request_redraw();
                    return;
                }
                // Tab bar click (starts to the right of sidebar)
                let tbar_top = tab_bar_top(show_mb);
                if lx >= sb_w && ly >= tbar_top && ly <= tbar_top + TAB_BAR_HEIGHT {
                    let tab_w = 148.0_f32;
                    let mut tx = sb_w + tab_start_x(show_mb);
                    let tab_count = self.workspace.borrow().tabs.len();
                    for idx in 0..tab_count {
                        if lx >= tx && lx <= tx + tab_w {
                            let now = std::time::Instant::now();
                            let is_double = self
                                .last_tab_click
                                .map(|(prev_idx, prev_t)| {
                                    prev_idx == idx && now.duration_since(prev_t).as_millis() <= 450
                                })
                                .unwrap_or(false);
                            self.last_tab_click = Some((idx, now));
                            let is_term = self
                                .workspace
                                .borrow()
                                .tabs
                                .get(idx)
                                .is_some_and(|t| t.terminal_id().is_some());
                            self.workspace.borrow_mut().switch_tab(idx);
                            if is_double && is_term {
                                self.open_rename_tab_palette(idx);
                            } else {
                                self.request_redraw();
                            }
                            break;
                        }
                        tx += tab_w + 4.0;
                    }
                    return;
                }
                // Sidebar click (when visible)
                if show_sb && lx < SIDEBAR_WIDTH && ly >= sb_top {
                    let rel_y = ly - (sb_top + 8.0) + self.sidebar_scroll_y;
                    if rel_y >= 0.0 {
                        let idx = (rel_y / SIDEBAR_ROW_H) as usize;
                        let item_opt = self.workspace.borrow().sidebar_items.get(idx).cloned();
                        if let Some(item) = item_opt {
                            self.selected_sidebar_idx = Some(idx);
                            self.sidebar_focused = true; // ed-16a2: click to navigate
                            let now = std::time::Instant::now();
                            let is_double = self
                                .last_sidebar_click
                                .map(|(prev_idx, prev_t)| {
                                    prev_idx == idx && now.duration_since(prev_t).as_millis() <= 450
                                })
                                .unwrap_or(false);
                            self.last_sidebar_click = Some((idx, now));

                            if item.is_dir {
                                self.workspace.borrow_mut().toggle_sidebar_dir(&item.path);
                            } else {
                                if is_double {
                                    let _ = self.open_file_or_dispatch(item.path, false);
                                } else {
                                    let _ = self.workspace.borrow_mut().preview_file(item.path);
                                }
                                self.save_session();
                            }
                            self.request_redraw();
                        }
                    }
                    return;
                }
                // SearchBar click -> consume event & switch Replace focus
                if let (Some(gpu), Some(sb)) = (&self.gpu, &mut self.search_bar) {
                    let logical_w = gpu.width as f32 / s;
                    let ed_top = editor_top(show_mb);
                    let is_replace = sb.mode == SearchMode::Replace;
                    let box_w = 360.0_f32.min((logical_w - sb_w - 24.0).max(180.0));
                    let box_h = if is_replace { 64.0_f32 } else { 34.0_f32 };
                    let bx = (logical_w - SCROLLBAR_W - box_w - 10.0).max(sb_w + 8.0);
                    let by = ed_top + 4.0;
                    if lx >= bx && lx <= bx + box_w && ly >= by && ly <= by + box_h {
                        if is_replace {
                            sb.focus_replace = ly >= by + 32.0;
                        }
                        self.request_redraw();
                        return;
                    }
                }
                // Right-side scrollbar click/drag
                if let Some(gpu) = &self.gpu {
                    let logical_w = gpu.width as f32 / s;
                    let logical_h = gpu.height as f32 / s;
                    let track_y = tbar_top + TAB_BAR_HEIGHT;
                    let content_bottom = (logical_h - STATUS_BAR_HEIGHT).max(track_y + 1.0);
                    if lx >= logical_w - SCROLLBAR_W && ly >= track_y && ly < content_bottom {
                        self.scrollbar_dragging = true;
                        let track_h = (content_bottom - track_y).max(1.0);
                        let line_h = self.config.borrow().line_height;
                        let max_scroll = (gpu.last_content_h - gpu.last_viewport_h + line_h).max(0.0);
                        let total_h = gpu.last_content_h.max(gpu.last_viewport_h);
                        let thumb_h = ((gpu.last_viewport_h / total_h) * track_h).clamp(24.0_f32.min(track_h), track_h);
                        let usable_h = (track_h - thumb_h).max(1.0);
                        let ratio = ((ly - track_y - thumb_h * 0.5) / usable_h).clamp(0.0, 1.0);
                        if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                            buf.scroll_y = ratio * max_scroll;
                            self.ensure_cursor_visible = false;
                        }
                        self.request_redraw();
                        return;
                    }
                }
                // Terminal click -> start PuTTY-style drag selection (exclude status bar)
                let term_bottom = self
                    .gpu
                    .as_ref()
                    .map(|g| (g.height as f32 / s) - STATUS_BAR_HEIGHT)
                    .unwrap_or(800.0);
                if lx >= sb_w && ly >= tbar_top + TAB_BAR_HEIGHT && ly < term_bottom {
                    let now = std::time::Instant::now();
                    let mut ws = self.workspace.borrow_mut();
                    if let Some(term) = ws.active_terminal_mut() {
                        let term_x = sb_w + 8.0;
                        let term_y = tbar_top + TAB_BAR_HEIGHT + 4.0;
                        let col = ((lx - term_x).max(0.0) / 8.4) as usize;
                        let row = ((ly - term_y).max(0.0) / 20.0) as usize;
                        let r = row.min(term.rows.saturating_sub(1));
                        let c = col.min(term.cols.saturating_sub(1));
                        let click_count = match self.last_editor_click {
                            Some((prev_t, pr, pc, cnt))
                                if now.duration_since(prev_t).as_millis() <= 450
                                    && pr == r
                                    && pc.abs_diff(c) <= 1 =>
                            {
                                next_click_count(Some(cnt), true)
                            }
                            _ => 1,
                        };
                        self.last_editor_click = Some((now, r, c, click_count));
                        if click_count == 2 && term.select_word_at(r, c) {
                            let txt = term.selected_text();
                            drop(ws);
                            if !txt.is_empty() {
                                let _ = self.clipboard.set_text(&txt);
                            }
                            self.mouse_dragging = false;
                        } else if click_count == 3 && term.select_line_at(r) {
                            let txt = term.selected_text();
                            drop(ws);
                            if !txt.is_empty() {
                                let _ = self.clipboard.set_text(&txt);
                            }
                            self.mouse_dragging = false;
                        } else {
                            let pos = (r, c);
                            term.sel_anchor = Some(pos);
                            term.sel_cursor = Some(pos);
                            drop(ws);
                            self.mouse_dragging = true;
                        }
                        self.request_redraw();
                        return;
                    }
                }
                // ed-17b2b: split view mouse. Inside the split container a
                // press near a divider grabs it for drag-resize (consumed);
                // a press on a pane focuses that pane - outgoing view
                // captured, incoming applied - and the caret placement
                // below lands inside the newly active pane.
                if self.split_views.is_some() {
                    if let Some((cx0, cy0, cw, ch)) = self.split_container() {
                        let rx = lx - cx0;
                        let ry = ly - cy0;
                        if rx >= 0.0 && ry >= 0.0 {
                            let (px, py) = (rx as u32, ry as u32);
                            if px < cw && py < ch {
                                let grab = self
                                    .split_views
                                    .as_ref()
                                    .and_then(|sv| {
                                        sv.layout.divider_at(px, py, cw, ch, SPLIT_DIVIDER_GRAB_PX)
                                    });
                                if let Some(idx) = grab {
                                    self.split_drag_divider = Some(idx);
                                    self.request_redraw();
                                    return;
                                }
                                let target = self
                                    .split_views
                                    .as_ref()
                                    .and_then(|sv| sv.layout.pane_at(px, py, cw, ch));
                                let changed = target
                                    .is_some_and(|pane| {
                                        self.split_views.as_ref().is_some_and(|sv| {
                                            sv.layout.active != pane
                                        })
                                    });
                                if changed {
                                    self.split_capture_active_view();
                                    if let (Some(sv), Some(pane)) =
                                        (self.split_views.as_mut(), target)
                                    {
                                        sv.layout.set_active(pane);
                                    }
                                    self.split_apply_active_view();
                                    // Double-click counts never cross panes.
                                    self.last_editor_click = None;
                                    self.ensure_cursor_visible = true;
                                }
                            }
                        }
                    }
                }
                // Editor click -> move cursor / start drag selection
                let show_ln = self.config.borrow().show_line_numbers;
                let split_pane = self.split_active_rect();
                let (lc, sy, sx, ends_nl) = self
                    .workspace
                    .borrow()
                    .active_buffer()
                    .map(|b| {
                        let len_chars = b.rope.len_chars();
                        let e_nl = len_chars > 0 && b.rope.char(len_chars - 1) == '\n';
                        (b.rope.len_lines(), b.scroll_y, b.scroll_x, e_nl)
                    })
                    .unwrap_or((1, 0.0, 0.0, false));
                if let Some((line, byte_in_line)) = self
                    .gpu
                    .as_ref()
                    .and_then(|g| g.hit_test_editor(x, y, show_ln, show_mb, show_sb, sy, sx, lc, ends_nl, false, split_pane))
                {
                    let shift = self.modifiers.shift_key();
                    let ctrl_mod = self.modifiers.control_key();
                    let alt_mod = self.modifiers.alt_key();
                    // Modifier presses never build on the previous click.
                    let plain_press =
                        editor_click_action(shift, ctrl_mod, alt_mod, 1)
                            == EditorClickAction::MoveCaret { extend: false };
                    let now = std::time::Instant::now();
                    let click_count = match self.last_editor_click {
                        Some((prev_t, prev_l, prev_b, prev_cnt))
                            if plain_press
                                && now.duration_since(prev_t).as_millis() <= CLICK_REPEAT_WINDOW_MS
                                && prev_l == line
                                && prev_b == byte_in_line =>
                        {
                            next_click_count(Some(prev_cnt), true)
                        }
                        _ => 1,
                    };
                    let action = editor_click_action(shift, ctrl_mod, alt_mod, click_count);
                    self.last_editor_click = Some((now, line, byte_in_line, click_count));
                    {
                        let mut ws = self.workspace.borrow_mut();
                        if let Some(buf) = ws.active_buffer_mut() {
                            match action {
                                EditorClickAction::ColumnBox => {
                                    let (tl, tc) = buf.line_byte_to_line_col(line, byte_in_line);
                                    self.column_drag_anchor = Some((tl, tc));
                                    buf.select_column_box(tl, tc, tl, tc);
                                }
                                EditorClickAction::AddCaret => {
                                    buf.add_cursor_at_line_byte(line, byte_in_line)
                                }
                                EditorClickAction::MoveCaret { extend } => {
                                    buf.move_to_line_byte(line, byte_in_line, extend)
                                }
                                EditorClickAction::SelectWord => {
                                    buf.move_to_line_byte(line, byte_in_line, false);
                                    buf.select_word_at_cursor();
                                }
                                EditorClickAction::SelectLine => {
                                    buf.move_to_line_byte(line, byte_in_line, false);
                                    buf.select_line_at_cursor();
                                }
                            }
                        }
                    }
                    self.mouse_dragging =
                        matches!(action, EditorClickAction::MoveCaret { .. }) && click_count == 1;
                    self.ensure_cursor_visible = true;
                    self.request_redraw();
                } else {
                    let lh = self
                        .gpu
                        .as_ref()
                        .map(|g| g.height as f32 / s)
                        .unwrap_or(800.0);
                    if ly >= lh - STATUS_BAR_HEIGHT {
                        let status_str = self
                            .gpu
                            .as_ref()
                            .map(|g| g.cached_status_key.0.clone())
                            .unwrap_or_default();
                        let click_char = ((lx - 12.0).max(0.0) / 8.4) as usize;
                        let hit_token = |tok: &str| -> bool {
                            status_str.find(tok).is_some_and(|b_idx| {
                                let c_start = status_str[..b_idx].chars().count();
                                let c_end = c_start + tok.chars().count();
                                click_char + 1 >= c_start && click_char <= c_end + 2
                            })
                        };
                        if let Some(tag) = self.available_update.clone().filter(|_| hit_token("Update:")) {
                            self.modal = Some(ModalDialog::update_prompt(&tag, env!("CARGO_PKG_VERSION")));
                            self.request_redraw();
                        } else if hit_token("Spaces:") {
                            {
                                let mut cfg = self.config.borrow_mut();
                                cfg.tab_size = match cfg.tab_size {
                                    2 => 4,
                                    4 => 8,
                                    _ => 2,
                                };
                                let _ = save_settings_file(&cfg);
                            }
                            self.request_redraw();
                        } else if hit_token("CRLF") || hit_token("   LF") {
                            if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                                buf.toggle_line_ending();
                            }
                            self.request_redraw();
                        } else if hit_token("UTF-8 BOM")
                            || hit_token("UTF-16LE")
                            || hit_token("UTF-16BE")
                            || hit_token("EUC-KR")
                            || hit_token("UTF-8")
                            || hit_token("BINARY")
                        {
                            // ed-08: clicking the encoding label converts the
                            // save-time encoding (text itself never changes).
                            if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                                buf.cycle_encoding();
                            }
                            self.request_redraw();
                        } else if hit_token("NoWrap") || hit_token("   Wrap") {
                            {
                                let mut cfg = self.config.borrow_mut();
                                cfg.word_wrap = !cfg.word_wrap;
                                let _ = save_settings_file(&cfg);
                            }
                            self.request_redraw();
                        } else if let Some(tag) = self.available_update.clone() {
                            self.modal = Some(ModalDialog::update_prompt(&tag, env!("CARGO_PKG_VERSION")));
                            self.request_redraw();
                        }
                    }
                }
            }
            WindowEvent::Ime(ime) => match ime {
                Ime::Preedit(text, _) => {
                    if self.ime_preedit != text {
                        self.ime_preedit = text;
                        self.request_redraw();
                    }
                }
                Ime::Commit(text) => {
                    self.ime_preedit.clear();
                    let active_tid = self.workspace.borrow().active_terminal().map(|t| t.id);
                    if let Some(tid) = active_tid {
                        if let Some(term) = self.workspace.borrow_mut().active_terminal_mut() {
                            term.scroll_offset = 0;
                            term.clear_selection();
                        }
                        if !text.is_empty() {
                            self.emit_term_input_focused(tid, text.as_bytes());
                        }
                    } else {
                        self.workspace.borrow_mut().promote_active_preview();
                        if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                            buf.insert_str(&text);
                        }
                        self.ensure_cursor_visible = true;
                    }
                    self.request_redraw();
                }
                Ime::Disabled => {
                    if !self.ime_preedit.is_empty() {
                        self.ime_preedit.clear();
                        self.request_redraw();
                    }
                }
                Ime::Enabled => {}
            },
            WindowEvent::KeyboardInput { event, .. } if event.state.is_pressed() => {
                if matches!(
                    &event.logical_key,
                    Key::Named(NamedKey::Control | NamedKey::Shift | NamedKey::Alt | NamedKey::Super)
                ) {
                    return;
                }
                self.ensure_cursor_visible = true;
                if self.search_bar.is_some() {
                    let ctrl = self.modifiers.control_key();
                    let shift = self.modifiers.shift_key();
                    let alt = self.modifiers.alt_key();
                    let mut close_bar = false;
                    let mut goto_target: Option<usize> = None;
                    let mut run_find: Option<(String, bool, bool)> = None;
                    let mut find_all_query: Option<String> = None;
                    let mut run_replace: Option<(String, String, bool)> = None;
                    if let Some(sb) = &mut self.search_bar {
                        match &event.logical_key {
                            Key::Named(NamedKey::Escape) => {
                                close_bar = true;
                            }
                            Key::Named(NamedKey::Tab) => {
                                if sb.mode == SearchMode::Replace {
                                    sb.focus_replace = !sb.focus_replace;
                                }
                            }
                            Key::Named(NamedKey::Enter) => match sb.mode {
                                SearchMode::Find => {
                                    if alt {
                                        find_all_query = Some(sb.query.clone());
                                        close_bar = true;
                                    } else {
                                        run_find = Some((sb.query.clone(), !shift, false));
                                    }
                                }
                                SearchMode::Replace => {
                                    if alt {
                                        run_replace = Some((sb.query.clone(), sb.replace_query.clone(), true));
                                    } else if sb.focus_replace {
                                        run_replace = Some((sb.query.clone(), sb.replace_query.clone(), false));
                                    } else {
                                        run_find = Some((sb.query.clone(), !shift, false));
                                    }
                                }
                                SearchMode::GotoLine => {
                                    let lc = self
                                        .workspace
                                        .borrow()
                                        .active_buffer()
                                        .map(|b| b.line_count())
                                        .unwrap_or(1);
                                    if let Some(target) =
                                        editor::search::goto_line_target(&sb.query, lc)
                                    {
                                        goto_target = Some(target);
                                    }
                                    close_bar = true;
                                }
                            },
                            Key::Named(NamedKey::F3) => {
                                if matches!(sb.mode, SearchMode::Find | SearchMode::Replace) {
                                    run_find = Some((sb.query.clone(), !shift, false));
                                }
                            }
                            Key::Named(NamedKey::Backspace) => {
                                if sb.mode == SearchMode::Replace && sb.focus_replace {
                                    if ctrl {
                                        sb.replace_query.clear();
                                    } else {
                                        sb.replace_query.pop();
                                    }
                                } else {
                                    if ctrl {
                                        sb.query.clear();
                                    } else {
                                        sb.query.pop();
                                    }
                                    if matches!(sb.mode, SearchMode::Find | SearchMode::Replace) {
                                        run_find = Some((sb.query.clone(), true, true));
                                    }
                                }
                            }
                            Key::Named(NamedKey::Space) => {
                                if sb.mode == SearchMode::Replace && sb.focus_replace {
                                    sb.replace_query.push(' ');
                                } else if matches!(sb.mode, SearchMode::Find | SearchMode::Replace) {
                                    sb.query.push(' ');
                                    run_find = Some((sb.query.clone(), true, true));
                                }
                            }
                            _ => {
                                if ctrl && !alt {
                                    if let Key::Character(c) = &event.logical_key {
                                        match c.to_ascii_lowercase().as_str() {
                                            "v" => {
                                                if let Ok(text) = self.clipboard.get_text() {
                                                        let clean: String = text.chars().filter(|ch| !ch.is_control()).collect();
                                                        match sb.mode {
                                                            SearchMode::Find | SearchMode::Replace => {
                                                                if sb.mode == SearchMode::Replace && sb.focus_replace {
                                                                    sb.replace_query.push_str(&clean);
                                                                } else {
                                                                    sb.query.push_str(&clean);
                                                                    run_find = Some((sb.query.clone(), true, true));
                                                                }
                                                            }
                                                            SearchMode::GotoLine => {
                                                                for ch in clean.chars().filter(|ch| ch.is_ascii_digit()) {
                                                                    sb.query.push(ch);
                                                                }
                                                            }
                                                        }
                                                    } else {
                                                        // bug-01: show the clipboard failure notice.
                                                        self.request_redraw();
                                                    }
                                            }
                                            "f" => {
                                                sb.mode = SearchMode::Find;
                                                sb.focus_replace = false;
                                                run_find = Some((sb.query.clone(), true, true));
                                            }
                                            "h" => {
                                                sb.mode = SearchMode::Replace;
                                                sb.focus_replace = !sb.query.is_empty();
                                                run_find = Some((sb.query.clone(), true, true));
                                            }
                                            "g" => {
                                                sb.mode = SearchMode::GotoLine;
                                                sb.focus_replace = false;
                                                sb.query.clear();
                                                sb.match_pos = (0, 0);
                                            }
                                            "u" => {
                                                if sb.mode == SearchMode::Replace && sb.focus_replace {
                                                    sb.replace_query.clear();
                                                } else {
                                                    sb.query.clear();
                                                    sb.match_pos = (0, 0);
                                                }
                                            }
                                            _ => {}
                                        }
                                    }
                                } else if alt {
                                    if let Key::Character(c) = &event.logical_key {
                                        let toggle = match c.to_ascii_lowercase().as_str() {
                                            "c" => Some(&mut sb.case_sensitive),
                                            "w" => Some(&mut sb.whole_word),
                                            "r" => Some(&mut sb.regex),
                                            _ => None,
                                        };
                                        if let Some(flag) = toggle {
                                            *flag = !*flag;
                                            if !sb.query.is_empty() {
                                                run_find = Some((sb.query.clone(), true, true));
                                            }
                                        }
                                    }
                                } else if !ctrl && !alt {
                                    if let Some(text) = &event.text {
                                        if !text.chars().any(|c| c.is_control()) {
                                            match sb.mode {
                                                SearchMode::Find | SearchMode::Replace => {
                                                    if sb.mode == SearchMode::Replace && sb.focus_replace {
                                                        sb.replace_query.push_str(text);
                                                    } else {
                                                        sb.query.push_str(text);
                                                        run_find = Some((sb.query.clone(), true, true));
                                                    }
                                                }
                                                SearchMode::GotoLine => {
                                                    for ch in text.chars().filter(|c| c.is_ascii_digit()) {
                                                        sb.query.push(ch);
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    let search_opts = self.search_bar.as_ref().map_or_else(
                        editor::search::SearchOptions::default,
                        |sb| editor::search::SearchOptions {
                            case_sensitive: sb.case_sensitive,
                            whole_word: sb.whole_word,
                            regex: sb.regex,
                        },
                    );
                    if let Some((q, rep, all)) = run_replace {
                        self.last_search_query = q.clone();
                        self.workspace.borrow_mut().promote_active_preview();
                        let (pos, note) = if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                            if all {
                                let note = match buf.replace_all_opts(&q, &rep, &search_opts) {
                                    Ok(n) => editor::search::replace_status(n),
                                    Err(e) => format!("invalid regex: {e}"),
                                };
                                ((0, 0), note)
                            } else if let Some(out) = buf.replace_current_opts(&q, &rep, &search_opts) {
                                (out.match_pos(), out.notice())
                            } else {
                                ((0, 0), String::new())
                            }
                        } else {
                            ((0, 0), String::new())
                        };
                        if let Some(sb) = &mut self.search_bar {
                            sb.match_pos = pos;
                            sb.status_note = note;
                        }
                    }
                    if let Some((q, forward, from_start)) = run_find {
                        self.last_search_query = q.clone();
                        let (pos, note) = self
                            .workspace
                            .borrow_mut()
                            .active_buffer_mut()
                            .map(|b| {
                                let out = b.find_match_result(&q, forward, from_start, &search_opts);
                                (out.match_pos(), out.notice())
                            })
                            .unwrap_or(((0, 0), String::new()));
                        if let Some(sb) = &mut self.search_bar {
                            sb.match_pos = pos;
                            sb.status_note = note;
                        }
                    }
                    if let Some(q) = find_all_query {
                        self.last_search_query = q.clone();
                        if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                            buf.select_all_matching_opts(&q, &search_opts);
                        }
                    }
                    if let Some(line_0) = goto_target {
                        self.record_nav_origin();
                        if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                            buf.set_cursor_clamped(line_0, 0);
                        }
                    }
                    if close_bar {
                        self.search_bar = None;
                    }
                    self.request_redraw();
                    return;
                }
                if let Some(pal) = &mut self.palette {
                    match &event.logical_key {
                        Key::Named(NamedKey::Escape) => {
                            self.palette = None;
                            self.pending_tree_prompt = None; // ed-16b2: drop an unanswered name prompt
                            if let Some((prev_cs, prev_ui)) = self.previous_theme_backup.take() {
                                {
                                    let mut cfg = self.config.borrow_mut();
                                    cfg.color_scheme = prev_cs;
                                    cfg.theme = prev_ui;
                                }
                                self.apply_active_themes();
                            }
                            self.request_redraw();
                        }
                        Key::Named(NamedKey::ArrowDown) => {
                            let max_vis = pal.filtered.len().min(10);
                            if max_vis > 0 {
                                pal.selected = (pal.selected + 1) % max_vis;
                            }
                            self.preview_selected_theme_from_palette();
                            self.request_redraw();
                        }
                        Key::Named(NamedKey::ArrowUp) => {
                            let max_vis = pal.filtered.len().min(10);
                            if max_vis > 0 {
                                pal.selected = if pal.selected == 0 { max_vis - 1 } else { pal.selected - 1 };
                            }
                            self.preview_selected_theme_from_palette();
                            self.request_redraw();
                        }
                        Key::Named(NamedKey::Tab) => {
                            let max_vis = pal.filtered.len().min(10);
                            if max_vis > 0 {
                                if self.modifiers.shift_key() {
                                    pal.selected = if pal.selected == 0 { max_vis - 1 } else { pal.selected - 1 };
                                } else {
                                    pal.selected = (pal.selected + 1) % max_vis;
                                }
                            }
                            self.preview_selected_theme_from_palette();
                            self.request_redraw();
                        }
                        Key::Named(NamedKey::Home) => {
                            pal.selected = 0;
                            self.preview_selected_theme_from_palette();
                            self.request_redraw();
                        }
                        Key::Named(NamedKey::End) => {
                            let max_vis = pal.filtered.len().min(10);
                            pal.selected = max_vis.saturating_sub(1);
                            self.preview_selected_theme_from_palette();
                            self.request_redraw();
                        }
                        Key::Named(NamedKey::Backspace) => {
                            if self.modifiers.control_key() {
                                pal.query.clear();
                            } else {
                                pal.query.pop();
                            }
                            pal.refilter();
                            self.request_redraw();
                        }
                        Key::Named(NamedKey::Enter) => {
                            let mode = pal.mode;
                            let raw_query = pal.query.clone();
                            let chosen = pal.filtered.get(pal.selected).map(|i| i.id.clone());
                            self.palette = None;
                            if let PaletteMode::RenameTab(tab_idx) = mode {
                                let new_title = raw_query.trim().to_string();
                                if !new_title.is_empty() {
                                    let mut ws = self.workspace.borrow_mut();
                                    if let Some(tid) = ws.tabs.get(tab_idx).and_then(|t| t.terminal_id()) {
                                        if let Some(term) = ws.terminal_by_id_mut(tid) {
                                            term.title = new_title;
                                            term.title_locked = true;
                                        }
                                    }
                                }
                                self.request_redraw();
                                return;
                            }
                            if mode == PaletteMode::ReplaceInFiles {
                                // ed-15b2: Enter on the search step moves to
                                // typing the replacement, whatever row is lit.
                                self.begin_replace_in_files(&raw_query);
                                return;
                            }
                            if mode == PaletteMode::ReplaceWith {
                                self.open_replace_confirm(&raw_query);
                                return;
                            }
                            if mode == PaletteMode::TreeName {
                                // ed-16b2: Enter answers the name prompt.
                                self.apply_tree_name_prompt(&raw_query);
                                return;
                            }
                            if mode == PaletteMode::Files {
                                let (file_q, line_opt) = parse_goto_file_query(&raw_query);
                                if file_q.is_empty() {
                                    if let Some(line_1) = line_opt {
                                        self.record_nav_origin();
                                        if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                                            buf.clear_extra_cursors();
                                            buf.selection_anchor = None;
                                            buf.set_cursor_clamped(line_1.saturating_sub(1), 0);
                                        }
                                        self.preferred_visual_x = None;
                                        self.ensure_cursor_visible = true;
                                        self.request_redraw();
                                    }
                                    return;
                                }
                                if let Some(cmd_id) = chosen {
                                    self.record_nav_origin();
                                    let p = PathBuf::from(&cmd_id);
                                    if self.open_file_or_dispatch(p, false) {
                                        if let Some(line_1) = line_opt {
                                            if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                                                buf.clear_extra_cursors();
                                                buf.selection_anchor = None;
                                                buf.set_cursor_clamped(line_1.saturating_sub(1), 0);
                                            }
                                            self.preferred_visual_x = None;
                                        }
                                        self.ensure_cursor_visible = true;
                                        self.save_session();
                                    }
                                }
                                self.request_redraw();
                                return;
                            }
                            if let Some(cmd_id) = chosen {
                                match mode {
                                    PaletteMode::Files | PaletteMode::RenameTab(_) => {}
                                    // ed-15b2: handled above on Enter; a row
                                    // choice here carries no further action.
                                    PaletteMode::ReplaceInFiles | PaletteMode::ReplaceWith => {}
                                    // ed-16b2: the name prompt has no rows;
                                    // Enter is handled above.
                                    PaletteMode::TreeName => {}
                                    PaletteMode::FindInFiles => {
                                        if let Some((path_s, line_s)) = cmd_id.rsplit_once('|') {
                                            if let Ok(line_1) = line_s.parse::<usize>() {
                                                self.record_nav_origin();
                                                let p = PathBuf::from(path_s);
                                                if self.workspace.borrow_mut().open_file(p).is_ok() {
                                                    if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                                                        buf.clear_extra_cursors();
                                                        let target_line = line_1.saturating_sub(1);
                                                        let q = raw_query.trim();
                                                        let mut matched = false;
                                                        if !q.is_empty() {
                                                            if let Some(line_txt) = buf.get_line_text(target_line) {
                                                                let low_l = line_txt.to_ascii_lowercase();
                                                                let low_q = q.to_ascii_lowercase();
                                                                if let Some(byte_off) = low_l.find(&low_q) {
                                                                    let line_start = buf.rope.line_to_char(target_line);
                                                                    let col_start = low_l[..byte_off].chars().count();
                                                                    let col_end = col_start + low_q.chars().count();
                                                                    buf.selection_anchor = Some(line_start + col_start);
                                                                    buf.set_cursor_clamped(target_line, col_end);
                                                                    matched = true;
                                                                }
                                                            }
                                                        }
                                                        if !matched {
                                                            buf.selection_anchor = None;
                                                            buf.set_cursor_clamped(target_line, 0);
                                                        }
                                                    }
                                                    self.preferred_visual_x = None;
                                                    self.ensure_cursor_visible = true;
                                                    self.save_session();
                                                }
                                            }
                                        }
                                    }
                                    PaletteMode::Symbols => {
                                        if let Ok(line_1) = cmd_id.parse::<usize>() {
                                            self.record_nav_origin();
                                            if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                                                buf.clear_extra_cursors();
                                                buf.selection_anchor = None;
                                                buf.set_cursor_clamped(line_1.saturating_sub(1), 0);
                                            }
                                            self.preferred_visual_x = None;
                                            self.ensure_cursor_visible = true;
                                        }
                                    }
                                    PaletteMode::Commands => {
                                        self.execute_command(&cmd_id, Some(event_loop));
                                    }
                                    PaletteMode::ColorSchemes => {
                                        self.previous_theme_backup = None;
                                        {
                                            let mut cfg = self.config.borrow_mut();
                                            cfg.color_scheme = cmd_id;
                                            let _ = save_settings_file(&cfg);
                                        }
                                        self.apply_active_themes();
                                    }
                                    PaletteMode::UiThemes => {
                                        self.previous_theme_backup = None;
                                        {
                                            let mut cfg = self.config.borrow_mut();
                                            cfg.theme = cmd_id;
                                            let _ = save_settings_file(&cfg);
                                        }
                                        self.apply_active_themes();
                                    }
                                    PaletteMode::BusGrants => {
                                        let parts: Vec<&str> = cmd_id.split('\t').collect();
                                        if parts.len() == 3 {
                                            match self.lua_vm.revoke_bus_grant(parts[0], parts[1], parts[2]) {
                                                Ok(unsub) => {
                                                    self.modal = Some(ModalDialog::new(
                                                        "Bus Grant Revoked",
                                                        format!(
                                                            "Revoked '{}' <- '{}' (publisher: {}).\nUnsubscribed {} active handler(s).",
                                                            parts[0], parts[1], parts[2], unsub
                                                        ),
                                                    ));
                                                }
                                                Err(e) => {
                                                    self.modal = Some(ModalDialog::new("Revoke Failed", e));
                                                }
                                            }
                                        }
                                    }
                                    PaletteMode::PackageInstall => {
                                        if let Some(reason) = cmd_id.strip_prefix("compat_err::") {
                                            self.modal = Some(ModalDialog::new(
                                                "Incompatible Plugin",
                                                reason.to_string(),
                                            ));
                                        } else {
                                            self.install_package_from_cache(&cmd_id);
                                        }
                                    }
                                    PaletteMode::PackageUpdate => {
                                        self.install_package_from_cache(&cmd_id);
                                    }
                                    PaletteMode::PackageRemove => {
                                        let was_loaded = self.lua_vm.is_plugin_activated(&cmd_id);
                                        if was_loaded {
                                            self.lua_vm.deactivate_plugin(&cmd_id);
                                        }
                                        match crate::package_mgr::remove_installed_plugin(
                                            &self.lua_vm.lua,
                                            &plugins_dir_path(),
                                            &cmd_id,
                                        ) {
                                            Ok(_) => {
                                                self.modal = Some(ModalDialog::new(
                                                    "Plugin Removed",
                                                    format!(
                                                        "Removed '{cmd_id}' from plugins/installed/ and plugins.lock.\n\nRun 'Package: Reload Plugins' or restart pyro to apply."
                                                    ),
                                                ));
                                            }
                                            Err(e) => {
                                                self.modal = Some(ModalDialog::new("Remove Failed", e));
                                            }
                                        }
                                    }
                                    PaletteMode::PackageOpenPlugin => {
                                        let cmds = self.lua_vm.list_plugin_commands_detailed();
                                        let items = build_plugin_commands_for_plugin(&cmds, &cmd_id);
                                        match items.len() {
                                            0 => {
                                                self.modal = Some(ModalDialog::new(
                                                    "Package: Open Plugin",
                                                    format!("Plugin '{cmd_id}' registers no commands."),
                                                ));
                                            }
                                            1 => {
                                                let target_cmd = items[0].id.clone();
                                                self.execute_command(&target_cmd, Some(event_loop));
                                            }
                                            _ => {
                                                self.palette = Some(CommandPalette::new(
                                                    items,
                                                    PaletteMode::PackagePluginCommands,
                                                ));
                                            }
                                        }
                                    }
                                    PaletteMode::PackagePluginCommands => {
                                        self.execute_command(&cmd_id, Some(event_loop));
                                    }
                                }
                            }
                            self.request_redraw();
                        }
                        Key::Named(NamedKey::Space) => {
                            pal.query.push(' ');
                            pal.refilter();
                            self.request_redraw();
                        }
                        _ => {
                            if let Some(text) = &event.text {
                                if !self.modifiers.control_key()
                                    && !self.modifiers.alt_key()
                                    && !text.chars().any(|c| c.is_control())
                                {
                                    pal.query.push_str(text);
                                    if pal.mode == PaletteMode::Files && pal.query.starts_with('@') {
                                        let rest = pal.query[1..].to_string();
                                        self.open_goto_symbol();
                                        if let Some(p) = &mut self.palette {
                                            p.query = rest;
                                            p.refilter();
                                        }
                                    } else {
                                        pal.refilter();
                                    }
                                    self.request_redraw();
                                }
                            }
                        }
                    }
                    return;
                }
                // m2-05: while the F1 context help dialog is open it owns the
                // keyboard - even over an embedded popup TUI, whose dispatch
                // below would otherwise swallow the closing keypress.
                if self.modal.as_ref().is_some_and(|m| m.help_dialog) {
                    if matches!(
                        &event.logical_key,
                        Key::Named(NamedKey::Escape | NamedKey::Enter | NamedKey::Space | NamedKey::F1)
                    ) {
                        self.modal = None;
                        self.modal_dragging = false;
                        self.request_redraw();
                    }
                    return;
                }
                if self.tui.borrow().active && !self.tui.borrow().is_window {
                    self.handle_tui_key(event_loop, &event.logical_key, event.text.as_deref());
                    return;
                }
                if self.modal.is_some() {
                    let ctrl = self.modifiers.control_key();
                    if ctrl {
                        if let Key::Character(c) = &event.logical_key {
                            match c.to_ascii_lowercase().as_str() {
                                "c" => {
                                    if let Some(m) = &mut self.modal {
                                        m.copy_to_clipboard(&self.clipboard);
                                    }
                                    self.request_redraw();
                                }
                                "a" => {
                                    if let Some(m) = &mut self.modal {
                                        m.sel_anchor = Some(0);
                                        m.sel_cursor = Some(m.body.len());
                                    }
                                    self.request_redraw();
                                }
                                _ => {}
                            }
                        }
                        return;
                    }
                    if self.modal.as_ref().is_some_and(|m| m.close_action.is_some()) {
                        match &event.logical_key {
                            Key::Named(NamedKey::Enter) => self.resolve_close_modal(CloseChoice::Save, event_loop),
                            Key::Named(NamedKey::Escape) => self.resolve_close_modal(CloseChoice::Cancel, event_loop),
                            Key::Character(c) => match c.to_ascii_lowercase().as_str() {
                                "y" | "s" => self.resolve_close_modal(CloseChoice::Save, event_loop),
                                "n" | "d" => self.resolve_close_modal(CloseChoice::DontSave, event_loop),
                                "c" => self.resolve_close_modal(CloseChoice::Cancel, event_loop),
                                _ => {}
                            },
                            _ => {}
                        }
                        return;
                    }
                    if let Some(tag) = self.modal.as_ref().and_then(|m| m.update_prompt_tag.clone()) {
                        match &event.logical_key {
                            Key::Named(NamedKey::Enter) => self.start_self_update(tag),
                            Key::Named(NamedKey::Escape) => {
                                self.modal = None;
                                self.modal_dragging = false;
                                self.request_redraw();
                            }
                            Key::Character(c) => match c.to_ascii_lowercase().as_str() {
                                "u" | "y" => self.start_self_update(tag),
                                "l" | "n" => {
                                    self.modal = None;
                                    self.modal_dragging = false;
                                    self.request_redraw();
                                }
                                _ => {}
                            },
                            _ => {}
                        }
                        return;
                    }
                    if self.modal.as_ref().is_some_and(|m| m.permission_prompt.is_some()) {
                        match &event.logical_key {
                            Key::Named(NamedKey::Enter) => self.resolve_permission_modal(true, Some(event_loop)),
                            Key::Named(NamedKey::Escape) => self.resolve_permission_modal(false, Some(event_loop)),
                            Key::Character(c) => match c.to_ascii_lowercase().as_str() {
                                "y" | "a" => self.resolve_permission_modal(true, Some(event_loop)),
                                "n" | "d" => self.resolve_permission_modal(false, Some(event_loop)),
                                _ => {}
                            },
                            _ => {}
                        }
                        return;
                    }
                    if self.modal.as_ref().is_some_and(|m| m.reload_prompt.is_some()) {
                        match &event.logical_key {
                            Key::Named(NamedKey::Enter) => self.resolve_reload_modal(true),
                            Key::Named(NamedKey::Escape) => self.resolve_reload_modal(false),
                            Key::Character(c) => match c.to_ascii_lowercase().as_str() {
                                "y" => self.resolve_reload_modal(true),
                                "n" => self.resolve_reload_modal(false),
                                _ => {}
                            },
                            _ => {}
                        }
                        return;
                    }
                    if self.modal.as_ref().is_some_and(|m| m.replace_prompt.is_some()) {
                        // ed-15b2: Replace in Files [y/N]; default answer No.
                        match &event.logical_key {
                            Key::Named(NamedKey::Enter) => self.resolve_replace_modal(true),
                            Key::Named(NamedKey::Escape) => self.resolve_replace_modal(false),
                            Key::Character(c) => match c.to_ascii_lowercase().as_str() {
                                "y" => self.resolve_replace_modal(true),
                                "n" => self.resolve_replace_modal(false),
                                _ => {}
                            },
                            _ => {}
                        }
                        return;
                    }
                    if self.modal.as_ref().is_some_and(|m| m.tree_delete_prompt.is_some()) {
                        // ed-16b2: sidebar Delete [y/N]; default answer No.
                        match &event.logical_key {
                            Key::Named(NamedKey::Enter) => self.resolve_tree_delete_modal(true),
                            Key::Named(NamedKey::Escape) => self.resolve_tree_delete_modal(false),
                            Key::Character(c) => match c.to_ascii_lowercase().as_str() {
                                "y" => self.resolve_tree_delete_modal(true),
                                "n" => self.resolve_tree_delete_modal(false),
                                _ => {}
                            },
                            _ => {}
                        }
                        return;
                    }
                    if self.modal.as_ref().is_some_and(|m| m.workarea_close_prompt.is_some()) {
                        // Default Workarea TUI tab close confirmation [Y/Enter = Close, N/Esc = Cancel].
                        match &event.logical_key {
                            Key::Named(NamedKey::Enter) => self.resolve_workarea_close_modal(true),
                            Key::Named(NamedKey::Escape) => self.resolve_workarea_close_modal(false),
                            Key::Character(c) => match c.to_ascii_lowercase().as_str() {
                                "y" => self.resolve_workarea_close_modal(true),
                                "n" => self.resolve_workarea_close_modal(false),
                                _ => {}
                            },
                            _ => {}
                        }
                        return;
                    }
                    if self.modal.as_ref().is_some_and(|m| m.paste_prompt.is_some()) {
                        // ssh-02: multi-line terminal paste confirm.
                        match &event.logical_key {
                            Key::Named(NamedKey::Enter) => self.resolve_paste_modal(true),
                            Key::Named(NamedKey::Escape) => self.resolve_paste_modal(false),
                            Key::Character(c) => match c.to_ascii_lowercase().as_str() {
                                "y" => self.resolve_paste_modal(true),
                                "n" => self.resolve_paste_modal(false),
                                _ => {}
                            },
                            _ => {}
                        }
                        return;
                    }
                    if self.modal.as_ref().is_some_and(|m| m.progress.is_some()) {
                        if matches!(event.logical_key, Key::Named(NamedKey::Escape))
                            && self.plugin_update_all_running
                        {
                            if let Some(cancel) = &self.plugin_update_all_cancel {
                                cancel.store(true, std::sync::atomic::Ordering::Release);
                            }
                            if let Some(m) = &mut self.modal {
                                m.body = "Cancelling after current download...".to_string();
                            }
                            self.request_redraw();
                        }
                        return;
                    }
                    if matches!(
                        &event.logical_key,
                        Key::Named(NamedKey::Escape) | Key::Named(NamedKey::Enter) | Key::Named(NamedKey::Space)
                    ) {
                        self.modal = None;
                        self.modal_dragging = false;
                        self.request_redraw();
                    }
                    return;
                }
                // ed-16a2: sidebar tree keyboard navigation (Focus Sidebar
                // command or a sidebar click; Esc returns to the editor).
                // Owns every key so none leaks into a buffer or the terminal.
                if self.sidebar_focused {
                    if !self.handle_sidebar_key(&event.logical_key) {
                        self.sidebar_focused = false;
                    }
                    self.request_redraw();
                    return;
                }
                // ed-12: While the user is active (typing after a build or a
                // git command in the built-in terminal), sweep file changes
                // from keys at most ~every 2s; focus-in sweeps run unthrottled.
                if self
                    .last_external_check
                    .map_or(true, |t| t.elapsed() >= std::time::Duration::from_secs(2))
                {
                    self.last_external_check = Some(std::time::Instant::now());
                    if self.sweep_external_changes() {
                        self.request_redraw();
                        return;
                    }
                }
                let ctrl = self.modifiers.control_key();
                let shift = self.modifiers.shift_key();
                let alt = self.modifiers.alt_key();

                // Alt + first letter opens pulldown menus
                if alt && !ctrl {
                    if let Key::Character(c) = &event.logical_key {
                        let ch = c.to_ascii_lowercase();
                        for (idx, m) in TOP_MENUS.iter().enumerate() {
                            if m.title.to_ascii_lowercase().starts_with(&ch) {
                                if !self.config.borrow().show_menu_bar {
                                    self.collapsed_menu_open = true;
                                }
                                self.open_menu = Some(idx);
                                self.hover_dropdown = Some(0);
                                self.request_redraw();
                                return;
                            }
                        }
                    }
                }

                // Menu keyboard navigation when open
                if let Some(open_m) = self.open_menu {
                    if self.plugins_submenu_open {
                        let standalone = self.lua_vm.list_standalone_plugins();
                        match &event.logical_key {
                            Key::Named(NamedKey::Escape) | Key::Named(NamedKey::ArrowLeft) => {
                                self.plugins_submenu_open = false;
                                self.hover_submenu = None;
                                self.request_redraw();
                                return;
                            }
                            Key::Named(NamedKey::ArrowDown) => {
                                if !standalone.is_empty() {
                                    let cur = self.hover_submenu.unwrap_or(0);
                                    self.hover_submenu = Some((cur + 1) % standalone.len());
                                }
                                self.request_redraw();
                                return;
                            }
                            Key::Named(NamedKey::ArrowUp) => {
                                if !standalone.is_empty() {
                                    let cur = self.hover_submenu.unwrap_or(0);
                                    self.hover_submenu = Some(if cur == 0 {
                                        standalone.len() - 1
                                    } else {
                                        cur - 1
                                    });
                                }
                                self.request_redraw();
                                return;
                            }
                            Key::Named(NamedKey::Enter) => {
                                let idx = self.hover_submenu.unwrap_or(0);
                                self.open_menu = None;
                                self.collapsed_menu_open = false;
                                self.hover_dropdown = None;
                                self.plugins_submenu_open = false;
                                self.hover_submenu = None;
                                if let Some((_, cmd_id)) = standalone.get(idx) {
                                    self.execute_command(cmd_id, Some(event_loop));
                                } else {
                                    self.request_redraw();
                                }
                                return;
                            }
                            Key::Named(NamedKey::ArrowRight) => {
                                return;
                            }
                            _ => {}
                        }
                    }
                    let item_count = TOP_MENUS[open_m].items.len();
                    let menu_count = TOP_MENUS.len();
                    match &event.logical_key {
                        Key::Named(NamedKey::Escape) => {
                            self.open_menu = None;
                            self.collapsed_menu_open = false;
                            self.hover_dropdown = None;
                            self.plugins_submenu_open = false;
                            self.hover_submenu = None;
                            self.request_redraw();
                            return;
                        }
                        Key::Named(NamedKey::ArrowLeft) => {
                            let prev_m = if open_m == 0 { menu_count - 1 } else { open_m - 1 };
                            self.open_menu = Some(prev_m);
                            self.hover_dropdown = Some(0);
                            self.plugins_submenu_open = false;
                            self.hover_submenu = None;
                            self.request_redraw();
                            return;
                        }
                        Key::Named(NamedKey::ArrowRight) => {
                            if self.hover_dropdown == crate::menu::plugins_submenu_index(open_m) {
                                self.plugins_submenu_open = true;
                                self.hover_submenu = Some(0);
                            } else {
                                self.open_menu = Some((open_m + 1) % menu_count);
                                self.hover_dropdown = Some(0);
                                self.plugins_submenu_open = false;
                                self.hover_submenu = None;
                            }
                            self.request_redraw();
                            return;
                        }
                        Key::Named(NamedKey::ArrowDown) => {
                            let cur = self.hover_dropdown.unwrap_or(0);
                            self.hover_dropdown = Some((cur + 1) % item_count);
                            self.request_redraw();
                            return;
                        }
                        Key::Named(NamedKey::ArrowUp) => {
                            let cur = self.hover_dropdown.unwrap_or(0);
                            self.hover_dropdown = Some(if cur == 0 { item_count - 1 } else { cur - 1 });
                            self.request_redraw();
                            return;
                        }
                        Key::Named(NamedKey::Enter) => {
                            let idx = self.hover_dropdown.unwrap_or(0);
                            let action = TOP_MENUS[open_m].items[idx].action;
                            if action == MenuAction::PluginsSubmenu {
                                self.plugins_submenu_open = true;
                                self.hover_submenu = Some(0);
                                self.request_redraw();
                                return;
                            }
                            self.open_menu = None;
                            self.collapsed_menu_open = false;
                            self.hover_dropdown = None;
                            self.plugins_submenu_open = false;
                            self.hover_submenu = None;
                            self.execute_action(action, Some(event_loop));
                            return;
                        }
                        _ => {}
                    }
                }

                let active_tid = self.workspace.borrow().active_terminal().map(|t| t.id);
                if let Some(tid) = active_tid {
                    // term-02b2: the split-pane group chords (Ctrl+Shift+D/O/W
                    // to split or close a pane, Alt+Left/Right to cycle panes)
                    // belong to the tab's pane group, not the shell. A tab
                    // without a group only consumes the split chords when its
                    // plugin registered `on_pane_open` (it must launch a PTY
                    // into the new pane); everything else reaches the shell.
                    let group_key_name = match &event.logical_key {
                        Key::Named(NamedKey::ArrowLeft) => Some("Left"),
                        Key::Named(NamedKey::ArrowRight) => Some("Right"),
                        Key::Character(_) => Some("Char"),
                        _ => None,
                    };
                    if let Some(gkey) = group_key_name {
                        let tab_tid_opt = self.workspace.borrow().active_terminal_tab_id();
                        if let Some(tab_tid) = tab_tid_opt {
                            let split_supported = self.lua_vm.term_supports_panes(tab_tid);
                            let outcome = self.workspace.borrow_mut().terminal_group_key(
                                tab_tid,
                                ctrl,
                                shift,
                                alt,
                                gkey,
                                event.text.as_deref(),
                                split_supported,
                            );
                            if let Some(outcome) = outcome {
                                use editor::workspace::TermGroupOutcome;
                                match outcome {
                                    TermGroupOutcome::Nothing => {}
                                    TermGroupOutcome::Opened { pane_sess, cols, rows, resized } => {
                                        for (sid, w, h) in resized {
                                            self.lua_vm.emit_term_resize_as(tab_tid, sid, w, h);
                                        }
                                        // The tab's plugin launches the shell
                                        // into the new pane. A refused or
                                        // errored handler leaves an empty
                                        // pane (close chord reaps it).
                                        self.lua_vm
                                            .emit_term_pane_open(tab_tid, pane_sess, cols, rows);
                                    }
                                    TermGroupOutcome::Closed { pane_sess, tab_closed, resized } => {
                                        if tab_closed {
                                            // Workspace already closed the tab
                                            // (its last pane died): kill the
                                            // last PTY, then every pane that
                                            // died with it, then the tab.
                                            self.lua_vm.emit_term_pane_close(tab_tid, pane_sess);
                                            self.emit_term_close_tab(tab_tid);
                                            self.save_session();
                                        } else {
                                            self.lua_vm.emit_term_pane_close(tab_tid, pane_sess);
                                            for (sid, w, h) in resized {
                                                self.lua_vm.emit_term_resize_as(tab_tid, sid, w, h);
                                            }
                                        }
                                    }
                                }
                                self.request_redraw();
                                return;
                            }
                        }
                    }
                    if let Some(chord) = format_key_chord(ctrl, shift, alt, &event.logical_key) {
                        if let Some(cmd) = self.key_bindings.get(&chord).cloned() {
                            let is_global_nav = matches!(
                                cmd.as_str(),
                                "close_tab"
                                    | "next_tab"
                                    | "prev_tab"
                                    | "new_file"
                                    | "open_file"
                                    | "command_palette"
                                    | "quick_open"
                                    | "toggle_sidebar"
                                    | "toggle_menu_bar"
                                    | "quit"
                                    | "ssh_terminal:open"
                                    | "ssh_terminal:quick"
                                    | "ftp_sftp:open"
                                    | "term_file_selector:open"
                                    | "help:context"
                            ) || cmd.starts_with("switch_tab_");
                            if is_global_nav && self.execute_command(&cmd, Some(event_loop)) {
                                return;
                            }
                        }
                    }
                    // ssh-01: scrollback search (Ctrl+Shift+F opens / finds next,
                    // Shift+Enter finds previous, Esc closes). Keys go to the bar
                    // while it is open, never to the remote shell.
                    let search_open = self
                        .workspace
                        .borrow()
                        .active_terminal()
                        .map(|t| t.search_open)
                        .unwrap_or(false);
                    let is_find_chord = ctrl
                        && shift
                        && matches!(&event.logical_key, Key::Character(c) if c.eq_ignore_ascii_case("f"));
                    if is_find_chord {
                        if let Some(term) = self.workspace.borrow_mut().active_terminal_mut() {
                            if term.search_open {
                                term.search_goto(1);
                            } else {
                                term.search_open = true;
                                term.recompute_search();
                                if let Some(&(vrow, _, _)) = term.search_matches.first() {
                                    term.search_current = 0;
                                    term.scroll_to_virtual_row(vrow);
                                }
                            }
                        }
                        self.request_redraw();
                        return;
                    }
                    if search_open {
                        if let Some(term) = self.workspace.borrow_mut().active_terminal_mut() {
                            match &event.logical_key {
                                Key::Named(NamedKey::Escape) => term.close_search(),
                                Key::Named(NamedKey::Enter) => {
                                    term.search_goto(if shift { -1 } else { 1 });
                                }
                                Key::Named(NamedKey::Backspace) => {
                                    let mut q: String = term.search_query.chars().collect();
                                    q.pop();
                                    term.search_set_query(q);
                                }
                                Key::Named(
                                    NamedKey::Control
                                    | NamedKey::Shift
                                    | NamedKey::Alt
                                    | NamedKey::Super,
                                ) => {}
                                _ => {
                                    if !ctrl && !alt {
                                        if let Some(ch) = event
                                            .text
                                            .as_deref()
                                            .and_then(|t| t.chars().next())
                                            .filter(|c| !c.is_control())
                                        {
                                            let q = format!("{}{}", term.search_query, ch);
                                            term.search_set_query(q);
                                        }
                                    }
                                }
                            }
                        }
                        self.request_redraw();
                        return;
                    }
                    if ctrl && shift {
                        if let Key::Character(c) = &event.logical_key {
                            if c.eq_ignore_ascii_case("c") {
                                let sel_text = self
                                    .workspace
                                    .borrow()
                                    .active_terminal()
                                    .map(|t| t.selected_text())
                                    .unwrap_or_default();
                                if !sel_text.is_empty() {
                                    let _ = self.clipboard.set_text(&sel_text);
                                }
                                return;
                            }
                            if c.eq_ignore_ascii_case("v") {
                                if let Ok(text) = self.clipboard.get_text() {
                                    self.request_terminal_paste(tid, text);
                                } else {
                                    self.request_redraw();
                                }
                                return;
                            }
                        }
                    }
                    if shift && !ctrl && !alt {
                        let handled_sb = match &event.logical_key {
                            Key::Named(NamedKey::PageUp) => {
                                if let Some(term) = self.workspace.borrow_mut().active_terminal_mut() {
                                    let step = term.rows.saturating_sub(2).max(1);
                                    term.scroll_offset = (term.scroll_offset + step).min(term.scrollback.len());
                                }
                                true
                            }
                            Key::Named(NamedKey::PageDown) => {
                                if let Some(term) = self.workspace.borrow_mut().active_terminal_mut() {
                                    let step = term.rows.saturating_sub(2).max(1);
                                    term.scroll_offset = term.scroll_offset.saturating_sub(step);
                                }
                                true
                            }
                            Key::Named(NamedKey::Home) => {
                                if let Some(term) = self.workspace.borrow_mut().active_terminal_mut() {
                                    term.scroll_offset = term.scrollback.len();
                                }
                                true
                            }
                            Key::Named(NamedKey::End) => {
                                if let Some(term) = self.workspace.borrow_mut().active_terminal_mut() {
                                    term.scroll_offset = 0;
                                }
                                true
                            }
                            _ => false,
                        };
                        if handled_sb {
                            self.request_redraw();
                            return;
                        }
                    }
                    // Structured Workarea TUI key hook runs before terminal byte
                    // encoding so Ctrl+0/-/+/9 etc. reach Lua; returning true
                    // consumes the event and skips byte forwarding.
                    let tab_tid = self
                        .workspace
                        .borrow()
                        .active_terminal_tab_id()
                        .unwrap_or(tid);
                    let (key_name, text_opt) =
                        tui_key_event_fields(&event.logical_key, event.text.as_deref(), ctrl, alt);
                    if self.lua_vm.dispatch_term_key(
                        tab_tid,
                        key_name,
                        text_opt,
                        ctrl,
                        shift,
                        alt,
                        true,
                    ) {
                        self.flush_lua_effects();
                        self.request_redraw();
                        return;
                    }
                    let bytes = encode_terminal_key_bytes(
                        &event.logical_key,
                        event.text.as_deref(),
                        ctrl,
                        shift,
                        alt,
                    );
                    if !bytes.is_empty() {
                        if let Some(term) = self.workspace.borrow_mut().active_terminal_mut() {
                            term.scroll_offset = 0;
                            term.clear_selection();
                        }
                        self.emit_term_input_focused(tid, &bytes);
                        self.request_redraw();
                    }
                    return;
                }

                if let Some(prefix) = self.pending_chord.clone() {
                    if let Some(chord) = format_key_chord(ctrl, shift, alt, &event.logical_key) {
                        self.pending_chord = None;
                        let full = format!("{prefix} {chord}");
                        if let Some(cmd) = self.key_bindings.get(&full).cloned() {
                            self.execute_command(&cmd, Some(event_loop));
                        }
                        self.request_redraw();
                        return;
                    } else if matches!(
                        &event.logical_key,
                        Key::Named(NamedKey::Control | NamedKey::Shift | NamedKey::Alt | NamedKey::Super)
                    ) {
                        return;
                    } else {
                        self.pending_chord = None;
                        self.request_redraw();
                        return;
                    }
                }
                if let Some(chord) = format_key_chord(ctrl, shift, alt, &event.logical_key) {
                    if self.chord_prefixes.contains(&chord) {
                        self.pending_chord = Some(chord);
                        self.request_redraw();
                        return;
                    }
                    if let Some(cmd) = self.key_bindings.get(&chord).cloned() {
                        if self.execute_command(&cmd, Some(event_loop)) {
                            return;
                        }
                    }
                }

                // ed-19b: while the autocomplete popup is open it owns these
                // keys: Tab/Enter accept, Up/Down reselect (wrapping), Esc
                // dismisses. Typing/backspace/delete fall through to the edit
                // arms and re-filter the list afterwards; any other key
                // (navigation, commands) dismisses the popup first.
                let mut completion_refilter = false;
                if self.completion.is_some() {
                    let plain = !ctrl && !alt;
                    match &event.logical_key {
                        Key::Named(NamedKey::Tab | NamedKey::Enter) if plain && !shift => {
                            self.completion_accept();
                            self.request_redraw();
                            return;
                        }
                        Key::Named(NamedKey::ArrowDown) if plain => {
                            if let Some(c) = &mut self.completion {
                                let n = c.candidates.len();
                                c.selected = editor::autocomplete::move_selection(n, c.selected, true);
                            }
                            self.request_redraw();
                            return;
                        }
                        Key::Named(NamedKey::ArrowUp) if plain => {
                            if let Some(c) = &mut self.completion {
                                let n = c.candidates.len();
                                c.selected = editor::autocomplete::move_selection(n, c.selected, false);
                            }
                            self.request_redraw();
                            return;
                        }
                        Key::Named(NamedKey::Escape) => {
                            self.completion = None;
                            self.request_redraw();
                            return;
                        }
                        Key::Named(NamedKey::Backspace | NamedKey::Delete | NamedKey::Space) => {
                            completion_refilter = plain;
                        }
                        Key::Character(text) => {
                            completion_refilter = plain && !text.chars().any(|ch| ch.is_control());
                        }
                        _ => {}
                    }
                    if !completion_refilter {
                        self.completion = None;
                    }
                } else if !ctrl
                    && !alt
                    && matches!(&event.logical_key, Key::Character(text) if !text.chars().any(|ch| ch.is_control()))
                {
                    // ed-19b: plain typing also seeds the first offer; the
                    // model itself decides whether the prefix qualifies.
                    completion_refilter = true;
                }

                let line_h = self.config.borrow().line_height;
                let tab_size = self.config.borrow().tab_size;
                let mut edited = false;
                let mut keep_pref_x = false;
                let mut handled_visual = false;
                let is_visual_nav = !ctrl
                    && !alt
                    && matches!(
                        &event.logical_key,
                        Key::Named(
                            NamedKey::ArrowUp
                                | NamedKey::ArrowDown
                                | NamedKey::PageUp
                                | NamedKey::PageDown
                                | NamedKey::Home
                                | NamedKey::End
                        )
                    );
                if is_visual_nav {
                    let nav_info = self.workspace.borrow().active_buffer().and_then(|b| {
                        if b.cursor_count() > 1 {
                            return None;
                        }
                        let lc = b.rope.len_lines();
                        let line = b.cursor_line.min(lc.saturating_sub(1));
                        let line_slice = b.rope.line(line);
                        let cbyte = line_slice.char_to_byte(b.cursor_col.min(line_slice.len_chars()));
                        let len_chars = b.rope.len_chars();
                        let e_nl = len_chars > 0 && b.rope.char(len_chars - 1) == '\n';
                        let ltxt = if matches!(&event.logical_key, Key::Named(NamedKey::Home)) {
                            let mut s = line_slice.to_string();
                            while s.ends_with(['\r', '\n']) {
                                s.pop();
                            }
                            s
                        } else {
                            String::new()
                        };
                        Some((b.cursor_line, cbyte, lc, e_nl, ltxt))
                    });
                    if let Some((cur_line, cur_byte, line_count, ends_with_newline, cur_line_text)) = nav_info {
                        match &event.logical_key {
                        Key::Named(NamedKey::ArrowUp) => {
                            keep_pref_x = true;
                            if let Some((line, byte, vx)) = self.gpu.as_ref().and_then(|g| {
                                g.visual_move_vertical(
                                    line_count,
                                    ends_with_newline,
                                    line_h,
                                    cur_line,
                                    cur_byte,
                                    -1,
                                    self.preferred_visual_x,
                                )
                            }) {
                                self.preferred_visual_x = Some(vx);
                                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                                    buf.move_to_line_byte(line, byte, shift);
                                }
                                handled_visual = true;
                            }
                        }
                        Key::Named(NamedKey::ArrowDown) => {
                            keep_pref_x = true;
                            if let Some((line, byte, vx)) = self.gpu.as_ref().and_then(|g| {
                                g.visual_move_vertical(
                                    line_count,
                                    ends_with_newline,
                                    line_h,
                                    cur_line,
                                    cur_byte,
                                    1,
                                    self.preferred_visual_x,
                                )
                            }) {
                                self.preferred_visual_x = Some(vx);
                                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                                    buf.move_to_line_byte(line, byte, shift);
                                }
                                handled_visual = true;
                            }
                        }
                        Key::Named(NamedKey::PageUp) => {
                            keep_pref_x = true;
                            if let Some((line, byte, vx, scroll_delta)) = self.gpu.as_ref().and_then(|g| {
                                g.visual_page_move(
                                    line_count,
                                    ends_with_newline,
                                    line_h,
                                    cur_line,
                                    cur_byte,
                                    false,
                                    self.preferred_visual_x,
                                )
                            }) {
                                self.preferred_visual_x = Some(vx);
                                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                                    buf.move_to_line_byte(line, byte, shift);
                                    buf.scroll_y = (buf.scroll_y + scroll_delta).max(0.0);
                                }
                                handled_visual = true;
                            }
                        }
                        Key::Named(NamedKey::PageDown) => {
                            keep_pref_x = true;
                            if let Some((line, byte, vx, scroll_delta)) = self.gpu.as_ref().and_then(|g| {
                                g.visual_page_move(
                                    line_count,
                                    ends_with_newline,
                                    line_h,
                                    cur_line,
                                    cur_byte,
                                    true,
                                    self.preferred_visual_x,
                                )
                            }) {
                                self.preferred_visual_x = Some(vx);
                                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                                    buf.move_to_line_byte(line, byte, shift);
                                    buf.scroll_y = (buf.scroll_y + scroll_delta).max(0.0);
                                }
                                handled_visual = true;
                            }
                        }
                        Key::Named(NamedKey::Home) => {
                            if let Some((line, byte)) = self.gpu.as_ref().and_then(|g| {
                                g.visual_home(
                                    line_count,
                                    ends_with_newline,
                                    line_h,
                                    cur_line,
                                    cur_byte,
                                    &cur_line_text,
                                )
                            }) {
                                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                                    buf.move_to_line_byte(line, byte, shift);
                                }
                                handled_visual = true;
                            }
                        }
                        Key::Named(NamedKey::End) => {
                            if let Some((line, byte, is_logical)) = self.gpu.as_ref().and_then(|g| {
                                g.visual_end(
                                    line_count,
                                    ends_with_newline,
                                    line_h,
                                    cur_line,
                                    cur_byte,
                                )
                            }) {
                                if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                                    if is_logical {
                                        buf.move_end(shift);
                                    } else {
                                        buf.move_to_line_byte(line, byte, shift);
                                    }
                                }
                                handled_visual = true;
                            }
                        }
                        _ => {}
                        }
                    }
                }
                if !keep_pref_x {
                    self.preferred_visual_x = None;
                }
                if !handled_visual {
                    if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
                        // ed-09: a read-only large-file preview is view-only:
                        // every mutation arm below is gated; navigation/find
                        // and Save(As) still run (save refuses with a notice).
                        let ro = buf.is_read_only();
                        match &event.logical_key {
                            Key::Named(NamedKey::Escape) => {
                                if self.editor_fm.is_some() || self.tab_fm.is_some() || self.context_menu.is_some() {
                                    self.editor_fm = None;
                                    self.hover_editor_fm = None;
                                    self.tab_fm = None;
                                    self.hover_tab_fm = None;
                                    self.context_menu = None;
                                } else {
                                    buf.clear_extra_cursors();
                                }
                            }
                            Key::Named(NamedKey::Enter) if !ro => { buf.insert_newline(); edited = true; }
                            Key::Named(NamedKey::Backspace) if ctrl && shift && !ro => { buf.delete_to_line_start(); edited = true; }
                            Key::Named(NamedKey::Delete) if ctrl && shift && !ro => { buf.delete_to_line_end(); edited = true; }
                            Key::Named(NamedKey::Backspace) if ctrl && !ro => { buf.delete_word_left(); edited = true; }
                            Key::Named(NamedKey::Delete) if ctrl && !ro => { buf.delete_word_right(); edited = true; }
                            Key::Named(NamedKey::Backspace) if !ro => { buf.backspace(); edited = true; }
                            Key::Named(NamedKey::Delete) if !ro => { buf.delete_forward(); edited = true; }
                            Key::Named(NamedKey::ArrowLeft) if ctrl => buf.move_word_left(shift),
                            Key::Named(NamedKey::ArrowRight) if ctrl => buf.move_word_right(shift),
                            Key::Named(NamedKey::ArrowLeft) if alt && shift && !ctrl => {
                                // ed-07: keyboard column (box) selection.
                                buf.column_select_arrow(0, -1);
                            }
                            Key::Named(NamedKey::ArrowRight) if alt && shift && !ctrl => {
                                buf.column_select_arrow(0, 1);
                            }
                            Key::Named(NamedKey::ArrowLeft) => buf.move_left(shift),
                            Key::Named(NamedKey::ArrowRight) => buf.move_right(shift),
                            Key::Named(NamedKey::ArrowUp) if alt && !ctrl && !ro => { buf.move_lines_vertical(true); edited = true; }
                            Key::Named(NamedKey::ArrowDown) if alt && !ctrl && !ro => { buf.move_lines_vertical(false); edited = true; }
                            Key::Named(NamedKey::ArrowUp) if ctrl && !alt => {
                                buf.scroll_y = (buf.scroll_y - line_h).max(0.0);
                                self.ensure_cursor_visible = false;
                            }
                            Key::Named(NamedKey::ArrowDown) if ctrl && !alt => {
                                buf.scroll_y += line_h;
                                self.ensure_cursor_visible = false;
                            }
                            Key::Named(NamedKey::ArrowUp) => buf.move_up(shift),
                            Key::Named(NamedKey::ArrowDown) => buf.move_down(shift),
                            Key::Named(NamedKey::Home) => buf.move_home(shift),
                            Key::Named(NamedKey::End) => buf.move_end(shift),
                            Key::Named(NamedKey::PageUp) => buf.move_page_up(shift, 25),
                            Key::Named(NamedKey::PageDown) => buf.move_page_down(shift, 25),
                            Key::Named(NamedKey::F3) => {
                                if !self.last_search_query.is_empty() {
                                    buf.find_match(&self.last_search_query, !shift, false);
                                }
                            }
                            Key::Named(NamedKey::Space) if !ro => { buf.insert_str(" "); edited = true; }
                            Key::Named(NamedKey::Tab) if shift && !ro => { buf.unindent(tab_size); edited = true; }
                            Key::Named(NamedKey::Tab) if !ro => { buf.indent_or_insert_tab(tab_size); edited = true; }
                            _ => {
                                if let Some(text) = &event.text {
                                    if !ro && !ctrl && !alt && !text.chars().any(|ch| ch.is_control()) {
                                        buf.insert_typing_str(text);
                                        edited = true;
                                    }
                                }
                            }
                        }
                    }
                }
                if edited {
                    self.workspace.borrow_mut().promote_active_preview();
                }
                // ed-19b: re-run the model on the caret's new prefix after
                // every keystroke that edits (opens, refilters, or closes).
                if completion_refilter {
                    self.completion_refresh();
                }
                self.request_redraw();
            }
            WindowEvent::Moved(pos) => {
                // win-01a: X11 reports the outer-frame position here; the WM
                // never sends one on Wayland, so this stays None there.
                *self.win_geom_last_pos.borrow_mut() = Some((pos.x, pos.y));
                self.note_window_geometry_changed();
            }
            WindowEvent::Resized(size) => {
                if let Some(gpu) = &mut self.gpu {
                    gpu.resize(size.width, size.height);
                }
                self.note_window_geometry_changed();
                self.request_redraw();
            }
            WindowEvent::RedrawRequested => {
                self.window_geometry_tick();
                self.hot_exit_tick();
                let prof = game::loop_state::is_profile_enabled();
                let t0 = if prof { Some(std::time::Instant::now()) } else { None };
                let exit = self.render_current_frame();
                if let Some(start) = t0 {
                    self.game_profiler
                        .record_stage("editor_redraw", start.elapsed().as_secs_f64() * 1000.0);
                    self.game_profiler.maybe_emit_summary(std::time::Instant::now());
                }
                if exit {
                    event_loop.exit();
                }
            }
            _ => {}
        }
    }
}

impl PyroApp {
    fn render_current_frame(&mut self) -> bool {
        // ed-16a2: tab switches re-highlight the open file in the sidebar.
        self.sync_sidebar_reveal();
        let term_resize_event = if let Some(gpu) = &self.gpu {
            let cfg = self.config.borrow();
            let s = gpu.scale_factor.max(0.1);
            let logical_w = gpu.width as f32 / s;
            let logical_h = gpu.height as f32 / s;
            let sb_w = if cfg.show_sidebar { SIDEBAR_WIDTH } else { 0.0 };
            let tbar_top = tab_bar_top(cfg.show_menu_bar);
            let term_w = (logical_w - sb_w - 16.0).max(40.0);
            let term_h = (logical_h - tbar_top - TAB_BAR_HEIGHT - 4.0 - STATUS_BAR_HEIGHT).max(20.0);
            let new_cols = (term_w / 8.4).floor().max(10.0) as usize;
            let new_rows = (term_h / 20.0).floor().max(2.0) as usize;
            let mut ws_mut = self.workspace.borrow_mut();
            // term-02b2: a split tab re-tiles its group; every pane whose
            // cells changed gets its own resize event. Plain tabs keep the
            // single-session path (None = active tab has no group).
            let term_resize_events: Option<(Option<usize>, Vec<(usize, usize, usize)>)> =
                match ws_mut.resize_active_group(new_cols, new_rows) {
                    Some(changes) => {
                        let tab_tid = ws_mut.active_terminal_tab_id();
                        Some((tab_tid, changes))
                    }
                    None => {
                        if let Some(term) = ws_mut.active_terminal_mut() {
                            if term.cols != new_cols || term.rows != new_rows {
                                let tid = term.id;
                                term.resize(new_cols, new_rows);
                                Some((None, vec![(tid, new_cols, new_rows)]))
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    }
                };
            term_resize_events
        } else {
            None
        };
        if let Some((tab_tid, changes)) = term_resize_event {
            for (tid, cols, rows) in changes {
                match tab_tid {
                    Some(tab) => self.lua_vm.emit_term_resize_as(tab, tid, cols, rows),
                    None => self.lua_vm.emit_term_resize(tid, cols, rows),
                }
            }
        }
        let preedit_hash = if self.ime_preedit.is_empty() {
            0
        } else {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            self.ime_preedit.hash(&mut h);
            h.finish()
        };
        static EMPTY_BOOKMARKS: std::sync::OnceLock<std::collections::BTreeSet<usize>> =
            std::sync::OnceLock::new();
        let empty_bm = EMPTY_BOOKMARKS.get_or_init(std::collections::BTreeSet::new);
        // ed-17b1: the split view belongs to one buffer; drop it the moment
        // the active tab is someone else's (switched/closed), before any of
        // its state could be applied or drawn.
        self.split_validate();
        // ed-17b2c: per-pane draw state + the active pane's wrap width, set
        // BEFORE the cache key is compared (compute_cache_key reads it).
        let split_draw = self.split_draw_state();
        let split_wrap = self.split_active_rect().and_then(|(_, _, pw, _)| {
            let c = self.config.borrow();
            let lc = self.workspace.borrow().active_buffer().map(|b| b.rope.len_lines()).unwrap_or(1);
            let local_left = editor_left_offset(c.show_line_numbers, lc);
            Some(((pw - local_left) - 12.0).max(100.0))
        });
        if let Some(g) = self.gpu.as_mut() {
            g.split_wrap_w = split_wrap;
        }
        let ws = self.workspace.borrow();
        let tabs = ws.tab_titles();
        // term-02b2: split panes of the ACTIVE tab, if any (empty otherwise).
        let term_panes = ws.active_group_panes();
        let active_buf = ws.active_buffer();
        let file_path = active_buf.and_then(|b| b.path.as_deref());
        let bookmarks = active_buf.map(|b| &b.bookmarks).unwrap_or(empty_bm);
        let (buf_id, edit_version, line_count, body_is_empty, ends_with_newline, cursor_line, cursor_col, raw_cbyte_in_line, selection, selected_chars, is_crlf, encoding_label, bracket_bytes, extra_cursors, mut cur_scroll_y, mut cur_scroll_x) = active_buf
            .map(|b| {
                let lc = b.rope.len_lines();
                let len_chars = b.rope.len_chars();
                let e_nl = len_chars > 0 && b.rope.char(len_chars - 1) == '\n';
                let idx = b.cursor_char_idx();
                let render_cbyte = b.char_idx_to_render_byte(idx);
                let sel = b.selected_byte_range(self.ime_preedit.len(), render_cbyte);
                let sel_chars = b.selected_range().map_or(0, |(s, e)| e - s);
                let crlf = b.has_crlf();
                let enc_label = b.encoding.label();
                let b_bytes = if self.ime_preedit.is_empty() {
                    b.matching_bracket_pair().map(|(c1, c2)| {
                        (b.char_idx_to_render_byte(c1), b.char_idx_to_render_byte(c2))
                    })
                } else {
                    None
                };
                let extra = b.extra_render_info(self.ime_preedit.len(), render_cbyte);
                let line_start_b = b.char_idx_to_render_byte(
                    b.rope.line_to_char(b.cursor_line.min(lc.saturating_sub(1))),
                );
                let cbyte_in_line = render_cbyte.saturating_sub(line_start_b) + self.ime_preedit.len();
                (b.id, b.edit_version, lc, len_chars == 0, e_nl, b.cursor_line, b.cursor_col, cbyte_in_line, sel, sel_chars, crlf, enc_label, b_bytes, extra, b.scroll_y, b.scroll_x)
            })
            .unwrap_or_else(|| (0, 0, 1, true, false, 0, 0, 0, None, 0, false, "UTF-8", None, Vec::new(), 0.0, 0.0));
        let body_text = {
            let cfg = self.config.borrow();
            let need_text = self.gpu.as_ref().map_or(false, |g| {
                g.compute_cache_key(buf_id, edit_version, preedit_hash, file_path, line_count, &cfg)
                    != g.editor_cache_key
            });
            if need_text {
                active_buf
                    .map(|b| b.display_text(&self.ime_preedit).0)
                    .unwrap_or_default()
            } else {
                String::new()
            }
        };
        let ensure_vis = self.ensure_cursor_visible;
        self.ensure_cursor_visible = false;
        // ed-19b: a popup that lost its caret (mouse click, command, tab
        // switch) is gone before it is drawn.
        let completion_stale = self.completion.as_ref().map_or(false, |c| {
            c.anchor_buf != buf_id || c.anchor_line != cursor_line || c.anchor_col != cursor_col
        });
        if completion_stale {
            self.completion = None;
        }
        let shot_path = if self.gpu.as_ref().map_or(false, |g| g.width >= 400 && g.height >= 300) {
            self.screenshot_out.take()
        } else {
            None
        };
        let find_highlights = if let Some(sb) = &self.search_bar {
            if matches!(sb.mode, SearchMode::Find | SearchMode::Replace) && !sb.query.is_empty() {
                let line_h = self.config.borrow().line_height.max(1.0);
                let est_top = (cur_scroll_y / line_h).floor().max(0.0) as usize;
                let est_vis = ((self.gpu.as_ref().map_or(800.0, |g| g.last_viewport_h) / line_h).ceil() as usize) + 4;
                let start_l = est_top.saturating_sub(2);
                let end_l = est_top + est_vis;
                ws.active_buffer()
                    .map(|b| {
                        b.find_ranges_in_lines_opts(
                            &sb.query,
                            start_l,
                            end_l,
                            256,
                            &editor::search::SearchOptions {
                                case_sensitive: sb.case_sensitive,
                                whole_word: sb.whole_word,
                                regex: sb.regex,
                            },
                        )
                    })
                    .unwrap_or_default()
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };
        let clip_notice = self.clipboard.notice();
        if let Some(gpu) = &mut self.gpu {
            let cfg = self.config.borrow();
            gpu.render(
                &tabs,
                &ws.sidebar_items,
                self.selected_sidebar_idx,
                self.sidebar_scroll_y,
                buf_id,
                edit_version,
                preedit_hash,
                &body_text,
                line_count,
                body_is_empty,
                ends_with_newline,
                file_path,
                cursor_line,
                cursor_col,
                raw_cbyte_in_line,
                selection,
                selected_chars,
                is_crlf,
                encoding_label,
                bracket_bytes,
                &extra_cursors,
                bookmarks,
                &find_highlights,
                split_draw.as_ref(),
                &mut cur_scroll_y,
                &mut cur_scroll_x,
                ensure_vis,
                self.open_menu,
                self.collapsed_menu_open,
                self.hover_top_menu,
                self.hover_dropdown,
                self.plugins_submenu_open,
                self.hover_submenu,
                &if self.plugins_submenu_open {
                    self.lua_vm.list_standalone_plugins()
                } else {
                    Vec::new()
                },
                self.modal.as_ref(),
                self.palette.as_ref(),
                self.search_bar.as_ref(),
                self.completion.as_ref(),
                self.pending_chord.as_deref(),
                self.available_update.as_deref(),
                clip_notice.as_deref().or(self.pnt_status_notice.as_deref()),
                self.context_menu.as_ref(),
                self.tab_fm.as_ref(),
                self.hover_tab_fm,
                self.editor_fm.as_ref(),
                self.hover_editor_fm,
                &self.tui.borrow(),
                ws.active_terminal(),
                &term_panes,
                &self.ime_preedit,
                shot_path.as_deref(),
                &cfg,
            );
        }
        drop(ws);
        if let Some(buf) = self.workspace.borrow_mut().active_buffer_mut() {
            buf.scroll_y = cur_scroll_y;
            buf.scroll_x = cur_scroll_x;
        }
        shot_path.is_some()
    }

    /// ed-19b: rebuild the autocomplete popup from the caret's current prefix
    /// using the ed-19a model (single caret, editable buffer, no selection).
    /// Closes the popup when the prefix is too short or nothing matches.
    fn completion_refresh(&mut self) {
        let ws = self.workspace.borrow();
        let Some(buf) = ws.active_buffer() else {
            self.completion = None;
            return;
        };
        let prefix = buf
            .get_line_text(buf.cursor_line)
            .map(|line| editor::autocomplete::prefix_at_line(&line, buf.cursor_col))
            .unwrap_or_default();
        let candidates = if editor::autocomplete::should_offer(
            &prefix,
            buf.cursor_count() == 1,
            !buf.is_read_only(),
            buf.selected_range().is_none(),
        ) {
            ws.autocomplete_dictionary()
                .rank(&prefix, editor::autocomplete::MAX_CANDIDATES)
        } else {
            Vec::new()
        };
        if candidates.is_empty() {
            self.completion = None;
            return;
        }
        let anchor = (buf.id, buf.cursor_line, buf.cursor_col);
        self.completion = Some(CompletionPopup {
            prefix,
            candidates,
            selected: 0,
            anchor_buf: anchor.0,
            anchor_line: anchor.1,
            anchor_col: anchor.2,
        });
    }

    /// ed-19b: insert the selected candidate at the caret. Same-case matches
    /// append only the suffix; a spelling with different casing replaces the
    /// whole prefix (delete_word_left removes exactly the word-prefix the
    /// model matched, undo still collapses to few steps).
    fn completion_accept(&mut self) {
        let Some(popup) = self.completion.take() else {
            return;
        };
        let Some(cand) = popup.candidates.get(popup.selected) else {
            return;
        };
        let mut ws = self.workspace.borrow_mut();
        if !ws
            .active_buffer()
            .is_some_and(|b| b.id == popup.anchor_buf && b.cursor_count() == 1)
        {
            return;
        }
        if let Some(buf) = ws.active_buffer_mut() {
            match cand.suffix_for(&popup.prefix) {
                Some(suffix) => buf.insert_str(suffix),
                None => {
                    buf.delete_word_left();
                    buf.insert_str(&cand.word);
                }
            }
        }
        ws.promote_active_preview();
    }
}

#[cfg(target_os = "windows")]
fn apply_win32_taskbar_icon(window: &Window) {
    use std::os::windows::ffi::OsStrExt;
    extern "system" {
        fn GetModuleHandleW(lpModuleName: *const u16) -> isize;
        fn ExtractIconW(hInst: isize, pszExeFileName: *const u16, nIconIndex: u32) -> isize;
        fn SendMessageW(hWnd: isize, Msg: u32, wParam: usize, lParam: isize) -> isize;
        fn SetClassLongPtrW(hWnd: isize, nIndex: i32, dwNewLong: isize) -> isize;
    }
    const WM_SETICON: u32 = 0x0080;
    const ICON_SMALL: usize = 0;
    const ICON_BIG: usize = 1;
    const GCLP_HICON: i32 = -14;
    const GCLP_HICONSM: i32 = -34;

    let Ok(handle) = window.window_handle() else {
        return;
    };
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return;
    };
    let hwnd = win32.hwnd.get();
    let Ok(exe_path) = std::env::current_exe() else {
        return;
    };
    let wide: Vec<u16> = exe_path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        let hicon = ExtractIconW(hinst, wide.as_ptr(), 0);
        if hicon != 0 && hicon != 1 {
            SetClassLongPtrW(hwnd, GCLP_HICON, hicon);
            SetClassLongPtrW(hwnd, GCLP_HICONSM, hicon);
            SendMessageW(hwnd, WM_SETICON, ICON_BIG, hicon);
            SendMessageW(hwnd, WM_SETICON, ICON_SMALL, hicon);
        }
    }
}

fn editor_left_offset(show_line_numbers: bool, line_count: usize) -> f32 {
    if !show_line_numbers {
        return 16.0;
    }
    let digits = line_count.max(1).to_string().len().max(2) as f32;
    (digits * 10.0 + 24.0).max(46.0) + 12.0
}

fn load_window_icon(target_size: u32) -> Option<Icon> {
    let img = image::load_from_memory(include_bytes!("../assets/logo.png")).ok()?;
    let resized = img
        .resize_exact(target_size, target_size, image::imageops::FilterType::Lanczos3)
        .into_rgba8();
    let (w, h) = resized.dimensions();
    Icon::from_rgba(resized.into_raw(), w, h).ok()
}

fn resolve_font_family(name: &str) -> Family<'_> {
    let lower = name.trim().to_ascii_lowercase();
    match lower.as_str() {
        "monospace" | "mono" => Family::Monospace,
        "hack" => Family::Name("Hack"),
        "fira-code" | "firacode" | "fira code" => Family::Name("Fira Code"),
        _ => Family::Name(name),
    }
}

/// Double/triple-click window for editor clicks, in milliseconds (ed-02).
const CLICK_REPEAT_WINDOW_MS: u128 = 400;

/// Click-to-select counting: 1 -> 2 (select word) -> 3 (select line), then back to
/// a fresh single click. A different spot, a click that lands after the repeat
/// window, or a modifier click restarts the count at 1.
fn next_click_count(prev_count: Option<u8>, same_spot: bool) -> u8 {
    match prev_count {
        Some(c) if same_spot && c >= 1 => (c % 3) + 1,
        _ => 1,
    }
}

/// What an editor mouse-press does, given the modifier state and the click count
/// (ed-06 wiring contract). Kept pure so the multi-cursor / box-select / word-and-
/// line-click rules are unit-testable without a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditorClickAction {
    /// Alt+Shift: start a column (box) drag.
    ColumnBox,
    /// Ctrl+Click: add another caret here.
    AddCaret,
    /// Plain press, or Shift+press to extend the selection.
    MoveCaret { extend: bool },
    /// Second click in the repeat window: select the word.
    SelectWord,
    /// Third click in the repeat window: select the line.
    SelectLine,
}

fn editor_click_action(shift: bool, ctrl: bool, alt: bool, click_count: u8) -> EditorClickAction {
    if shift && alt {
        EditorClickAction::ColumnBox
    } else if ctrl && !shift {
        EditorClickAction::AddCaret
    } else if shift {
        EditorClickAction::MoveCaret { extend: true }
    } else {
        match click_count {
            2 => EditorClickAction::SelectWord,
            3 => EditorClickAction::SelectLine,
            _ => EditorClickAction::MoveCaret { extend: false },
        }
    }
}

fn format_key_chord(ctrl: bool, shift: bool, alt: bool, key: &Key) -> Option<String> {
    let mut is_fn_key = false;
    let key_name = match key {
        Key::Character(c) => c.to_ascii_lowercase(),
        Key::Named(NamedKey::Space) => "space".to_string(),
        Key::Named(NamedKey::Tab) => "tab".to_string(),
        Key::Named(NamedKey::Home) => "home".to_string(),
        Key::Named(NamedKey::End) => "end".to_string(),
        Key::Named(NamedKey::PageUp) => "pageup".to_string(),
        Key::Named(NamedKey::PageDown) => "pagedown".to_string(),
        Key::Named(NamedKey::Enter) => "enter".to_string(),
        Key::Named(NamedKey::Escape) => "escape".to_string(),
        Key::Named(NamedKey::Backspace) => "backspace".to_string(),
        Key::Named(NamedKey::Delete) => "delete".to_string(),
        Key::Named(NamedKey::ArrowUp) => "up".to_string(),
        Key::Named(NamedKey::ArrowDown) => "down".to_string(),
        Key::Named(NamedKey::ArrowLeft) => "left".to_string(),
        Key::Named(NamedKey::ArrowRight) => "right".to_string(),
        Key::Named(NamedKey::F1) => { is_fn_key = true; "f1".to_string() }
        Key::Named(NamedKey::F2) => { is_fn_key = true; "f2".to_string() }
        Key::Named(NamedKey::F3) => { is_fn_key = true; "f3".to_string() }
        Key::Named(NamedKey::F4) => { is_fn_key = true; "f4".to_string() }
        Key::Named(NamedKey::F5) => { is_fn_key = true; "f5".to_string() }
        Key::Named(NamedKey::F6) => { is_fn_key = true; "f6".to_string() }
        Key::Named(NamedKey::F7) => { is_fn_key = true; "f7".to_string() }
        Key::Named(NamedKey::F8) => { is_fn_key = true; "f8".to_string() }
        Key::Named(NamedKey::F9) => { is_fn_key = true; "f9".to_string() }
        Key::Named(NamedKey::F10) => { is_fn_key = true; "f10".to_string() }
        Key::Named(NamedKey::F11) => { is_fn_key = true; "f11".to_string() }
        Key::Named(NamedKey::F12) => { is_fn_key = true; "f12".to_string() }
        _ => return None,
    };
    if !ctrl && !alt && !is_fn_key {
        return None;
    }
    let mut parts = Vec::new();
    if ctrl {
        parts.push("ctrl");
    }
    if alt {
        parts.push("alt");
    }
    if shift {
        parts.push("shift");
    }
    parts.push(&key_name);
    Some(parts.join("+"))
}

/// m2-01c: shape a winit key press into the fields the app hands to the shared
/// Popup TUI dispatch entry `LuaVm::dispatch_tui_key` (a plugin popup's
/// `on_key(ev)` event). Extracted verbatim from `PyroApp::handle_tui_key` so
/// the app's winit handler and the key-input harness feed Popup TUIs through
/// ONE spelling; pinned by `harness::tests::test_syn_tui_event_matches_app_handler`.
///
/// Contract (identical to the old inline match): named navigation keys keep
/// their popup name, `Space` carries a single space, Ctrl/Alt character chords
/// report `Char` with the logical character, and everything else falls through
/// to `Char` with the printable text (control characters dropped).
pub fn tui_key_event_fields<'a>(
    key: &'a Key,
    text: Option<&'a str>,
    ctrl: bool,
    alt: bool,
) -> (&'static str, Option<&'a str>) {
    match key {
        Key::Named(NamedKey::Escape) => ("Escape", None),
        Key::Named(NamedKey::ArrowUp) => ("Up", None),
        Key::Named(NamedKey::ArrowDown) => ("Down", None),
        Key::Named(NamedKey::ArrowLeft) => ("Left", None),
        Key::Named(NamedKey::ArrowRight) => ("Right", None),
        Key::Named(NamedKey::Enter) => ("Enter", None),
        Key::Named(NamedKey::Backspace) => ("Backspace", None),
        Key::Named(NamedKey::Tab) => ("Tab", None),
        Key::Named(NamedKey::PageUp) => ("PageUp", None),
        Key::Named(NamedKey::PageDown) => ("PageDown", None),
        Key::Named(NamedKey::Home) => ("Home", None),
        Key::Named(NamedKey::End) => ("End", None),
        Key::Named(NamedKey::Space) => ("Space", Some(" ")),
        Key::Character(c) if ctrl || alt => ("Char", Some(c.as_str())),
        _ => {
            let txt = text.filter(|t| !t.chars().any(|c| c.is_control()));
            ("Char", txt)
        }
    }
}

pub(crate) fn diag_log_path() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        return std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .map(|p| p.join("pyro").join("pyro.log"));
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(xdg) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(xdg).join("pyro").join("pyro.log"));
        }
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|h| PathBuf::from(h).join(".local").join("state").join("pyro").join("pyro.log"))
    }
}

pub(crate) fn log_diag(line: &str) {
    let lower = line.to_ascii_lowercase();
    let stream = if lower.contains("panic") || lower.contains("error") || lower.contains("failed") {
        crate::console::LogStream::Stderr
    } else {
        crate::console::LogStream::Info
    };
    crate::console::log_stream_no_echo(stream, line);
    let Some(path) = diag_log_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        use std::io::Write;
        let _ = writeln!(f, "[{ts}] {line}");
    }
}

fn main() {
    // log_diag writes to both pyro.log and the in-app ConsoleLog ring buffer.
    log_diag(&format!("pyro v{} started", env!("CARGO_PKG_VERSION")));
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let bt = std::backtrace::Backtrace::force_capture();
        let msg = format!("[pyro panic] {info}\n{bt}\n");
        eprintln!("{msg}");
        log_diag(&msg);
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let _ = std::fs::write(dir.join("pyro_crash.log"), &msg);
            }
        }
        #[cfg(target_os = "windows")]
        {
            let _ = rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Error)
                .set_title("pyro Crash Report")
                .set_description(&format!("{info}\n\nSaved details to pyro_crash.log"))
                .show();
        }
        prev_hook(info);
    }));
    let mut args = std::env::args().skip(1);
    let mut target: Option<PathBuf> = None;
    let mut screenshot_out: Option<PathBuf> = None;
    #[cfg(feature = "shot")]
    let mut shot_script: Option<PathBuf> = None;
    while let Some(arg) = args.next() {
        if arg == "--screenshot" {
            screenshot_out = args.next().map(PathBuf::from);
        } else if cfg!(feature = "shot") && arg == "--shot" {
            #[cfg(feature = "shot")]
            {
                shot_script = args.next().map(PathBuf::from);
            }
        } else if target.is_none() {
            target = Some(PathBuf::from(arg));
        }
    }
    #[cfg(feature = "shot")]
    if let Some(script_path) = shot_script {
        if let Err(e) = shot::run_shot_cli(&script_path) {
            eprintln!("[pyro-shot] ERROR: {e}");
            std::process::exit(1);
        }
        return;
    }
    let (project_root, initial_file) = match target {
        Some(p) if p.is_dir() => (Some(p), None),
        Some(p) => (None, Some(p)),
        None => (None, None),
    };

    // If started with a file argument (e.g. explorer double-click), hand it off
    // to the most-recently-active live Pyro instance if one answers.
    if screenshot_out.is_none() {
        if let Some(ref path) = initial_file {
            if instance_ipc::forward_to_last_instance(
                &instance_ipc::registry_path(),
                path,
                std::process::id(),
            ) {
                return;
            }
        }
    }

    let event_loop = EventLoop::<UserEvent>::with_user_event()
        .build()
        .expect("Failed to create event loop");
    event_loop.set_control_flow(ControlFlow::Wait);
    let proxy = event_loop.create_proxy();

    let mut app = PyroApp::new(project_root, initial_file, screenshot_out);
    app.event_proxy = Some(proxy.clone());
    app.lua_vm.set_pnt_wake_callback(std::sync::Arc::new(move || {
        let _ = proxy.send_event(UserEvent::PntWake);
    }));
    event_loop.run_app(&mut app).expect("Event loop error");
    if app.ipc_registered {
        instance_ipc::unregister_instance(&instance_ipc::registry_path(), std::process::id());
    }
}

#[derive(Debug, PartialEq, Eq)]
enum QuitStep {
    Deferred,
    PromptDirty { tab_idx: usize, title: String },
    ExitNow,
}

fn plan_quit_step(workspace: &RefCell<Workspace>, pending_quit: &mut bool) -> QuitStep {
    let dirty_first = match workspace.try_borrow() {
        Ok(ws) => ws.tabs.iter().enumerate().find_map(|(i, t)| {
            t.buffer_id().and_then(|bid| {
                ws.buffers
                    .iter()
                    .find(|b| b.id == bid && b.dirty)
                    .map(|b| (i, b.title()))
            })
        }),
        Err(_) => {
            *pending_quit = true;
            return QuitStep::Deferred;
        }
    };
    if let Some((tab_idx, title)) = dirty_first {
        match workspace.try_borrow_mut() {
            Ok(mut ws) => ws.switch_tab(tab_idx),
            Err(_) => {
                *pending_quit = true;
                return QuitStep::Deferred;
            }
        }
        QuitStep::PromptDirty { tab_idx, title }
    } else {
        QuitStep::ExitNow
    }
}

fn encode_terminal_key_bytes(key: &Key, text: Option<&str>, ctrl: bool, shift: bool, alt: bool) -> Vec<u8> {
    let mut bytes = Vec::new();
    let xterm_mod = 1 + (if shift { 1 } else { 0 }) + (if alt { 2 } else { 0 }) + (if ctrl { 4 } else { 0 });
    let push_arrow = |b: &mut Vec<u8>, dir: char| {
        if xterm_mod == 1 {
            b.extend_from_slice(format!("\x1b[{dir}").as_bytes());
        } else {
            b.extend_from_slice(format!("\x1b[1;{xterm_mod}{dir}").as_bytes());
        }
    };
    match key {
        Key::Named(NamedKey::Enter) => bytes.extend_from_slice(b"\r"),
        Key::Named(NamedKey::Backspace) => {
            if ctrl {
                bytes.push(0x17);
            } else if alt {
                bytes.extend_from_slice(b"\x1b\x7f");
            } else {
                bytes.push(0x7f);
            }
        }
        Key::Named(NamedKey::Tab) => {
            if shift {
                bytes.extend_from_slice(b"\x1b[Z");
            } else {
                bytes.push(b'\t');
            }
        }
        Key::Named(NamedKey::Escape) => bytes.push(0x1b),
        Key::Named(NamedKey::ArrowUp) => push_arrow(&mut bytes, 'A'),
        Key::Named(NamedKey::ArrowDown) => push_arrow(&mut bytes, 'B'),
        Key::Named(NamedKey::ArrowRight) => push_arrow(&mut bytes, 'C'),
        Key::Named(NamedKey::ArrowLeft) => push_arrow(&mut bytes, 'D'),
        Key::Named(NamedKey::Home) => {
            if ctrl {
                bytes.extend_from_slice(b"\x1b[1;5H");
            } else {
                bytes.extend_from_slice(b"\x1b[H");
            }
        }
        Key::Named(NamedKey::End) => {
            if ctrl {
                bytes.extend_from_slice(b"\x1b[1;5F");
            } else {
                bytes.extend_from_slice(b"\x1b[F");
            }
        }
        Key::Named(NamedKey::Insert) => bytes.extend_from_slice(b"\x1b[2~"),
        Key::Named(NamedKey::Delete) => {
            if ctrl {
                bytes.extend_from_slice(b"\x1b[3;5~");
            } else {
                bytes.extend_from_slice(b"\x1b[3~");
            }
        }
        Key::Named(NamedKey::PageUp) => bytes.extend_from_slice(b"\x1b[5~"),
        Key::Named(NamedKey::PageDown) => bytes.extend_from_slice(b"\x1b[6~"),
        Key::Named(NamedKey::F1) => bytes.extend_from_slice(b"\x1bOP"),
        Key::Named(NamedKey::F2) => bytes.extend_from_slice(b"\x1bOQ"),
        Key::Named(NamedKey::F3) => bytes.extend_from_slice(b"\x1bOR"),
        Key::Named(NamedKey::F4) => bytes.extend_from_slice(b"\x1bOS"),
        Key::Named(NamedKey::F5) => bytes.extend_from_slice(b"\x1b[15~"),
        Key::Named(NamedKey::F6) => bytes.extend_from_slice(b"\x1b[17~"),
        Key::Named(NamedKey::F7) => bytes.extend_from_slice(b"\x1b[18~"),
        Key::Named(NamedKey::F8) => bytes.extend_from_slice(b"\x1b[19~"),
        Key::Named(NamedKey::F9) => bytes.extend_from_slice(b"\x1b[20~"),
        Key::Named(NamedKey::F10) => bytes.extend_from_slice(b"\x1b[21~"),
        Key::Named(NamedKey::F11) => bytes.extend_from_slice(b"\x1b[23~"),
        Key::Named(NamedKey::F12) => bytes.extend_from_slice(b"\x1b[24~"),
        Key::Named(NamedKey::Space) => {
            if ctrl {
                bytes.push(0x00);
            } else {
                bytes.push(b' ');
            }
        }
        Key::Character(c) if ctrl && !alt => {
            let ch = c.chars().next().unwrap_or('\0').to_ascii_lowercase();
            if ('a'..='z').contains(&ch) {
                bytes.push((ch as u8) - b'a' + 1);
            }
        }
        Key::Character(c) if alt && !ctrl => {
            bytes.push(0x1b);
            bytes.extend_from_slice(c.as_bytes());
        }
        _ => {
            if let Some(t) = text {
                if !ctrl && !alt && !t.chars().any(|ch| ch.is_control()) {
                    bytes.extend_from_slice(t.as_bytes());
                }
            }
        }
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prow(name: &str, version: &str, origin: &str, state: &str, perms: &str) -> PluginListRow {
        PluginListRow {
            name: name.into(),
            version: version.into(),
            origin: origin.into(),
            state: state.into(),
            perms: perms.into(),
        }
    }

    // --- ed-10 hot exit: throttled session persistence decision ---

    #[test]
    fn test_hot_exit_due_first_and_debounce() {
        // Content newer than the last persisted snapshot with no save yet => persist now.
        assert!(hot_exit_due(5, 0, None));
        // Snapshot current => never persist, however old the last save is (idle = no writes).
        assert!(!hot_exit_due(5, 5, None));
        assert!(!hot_exit_due(5, 5, Some(10_000)));
        // Stamped but still inside the debounce window => wait.
        assert!(!hot_exit_due(7, 5, Some(0)));
        assert!(!hot_exit_due(7, 5, Some(HOT_EXIT_DEBOUNCE_MS - 1)));
        // Window elapsed => persist once; the save refreshes `saved` so this
        // flips back to false until the next change.
        assert!(hot_exit_due(7, 5, Some(HOT_EXIT_DEBOUNCE_MS)));
        assert!(hot_exit_due(7, 5, Some(HOT_EXIT_DEBOUNCE_MS * 3)));
    }

    fn col_positions(line: &str, ch: char) -> Vec<usize> {
        line.chars().enumerate().filter(|(_, c)| *c == ch).map(|(i, _)| i).collect()
    }

    #[test]
    fn plugin_table_sizes_columns_to_content_and_aligns() {
        let rows = vec![prow("tetris", "0.1.0", "installed", "idle", "none")];
        let table = format_plugin_table(&rows);
        let lines: Vec<&str> = table.lines().collect();
        assert_eq!(lines.len(), 3);
        // Name column is 6 (len("tetris")), not the old fixed 20; separator has
        // no trailing dashes past the widest permissions value.
        assert_eq!(lines[0], "Name   | Version | Origin    | State | Permissions");
        assert_eq!(lines[1], "-------+---------+-----------+-------+------------");
        assert_eq!(lines[2], "tetris | 0.1.0   | installed | idle  | none");
        // Separator '+' marks sit exactly under the data pipes.
        assert_eq!(col_positions(lines[0], '|'), col_positions(lines[1], '+'));
        assert_eq!(col_positions(lines[0], '|'), col_positions(lines[2], '|'));
        // Longest line equals the minimal needed width (sum of cols + 4 gaps).
        let need = plugin_table_line_cols(&rows);
        assert_eq!(lines.iter().map(|l| l.chars().count()).max().unwrap(), need);
    }

    #[test]
    fn plugin_table_widens_for_long_plugin_names() {
        let rows = vec![
            prow("a", "1.0", "local", "loaded", "ffi,net"),
            prow("super-long-plugin-name", "10.23.456", "builtin", "idle", "none"),
        ];
        let table = format_plugin_table(&rows);
        let lines: Vec<&str> = table.lines().collect();
        assert_eq!(lines[0].chars().next().unwrap(), 'N');
        assert_eq!(col_positions(&lines[0], '|'), col_positions(&lines[1], '+'));
        assert_eq!(col_positions(&lines[0], '|'), col_positions(&lines[2], '|'));
        assert_eq!(col_positions(&lines[0], '|'), col_positions(&lines[3], '|'));
        // Version/origin/state columns size to the longest values, not fixed pads.
        assert!(lines[3].starts_with("super-long-plugin-name | 10.23.456 | builtin | idle   | none"));
    }

    #[test]
    fn plugin_table_fits_default_modal_and_narrow_falls_back() {
        let rows = vec![prow("tetris", "0.1.0", "installed", "idle", "none")];
        // Default 1100px window: 560px box, 528px body; 51-cell table * 9px fits.
        assert!(plugin_table_fits(&rows, modal_body_avail_w(1100.0)));
        // Narrow 400px window: 328px body cannot hold 459px without wrapping.
        assert!(!plugin_table_fits(&rows, modal_body_avail_w(400.0)));
        // A wide table must NOT be table-laid-out even in a default window.
        let big: Vec<PluginListRow> = (0..12)
            .map(|i| prow(&format!("plugin-number-{i}"), "0.1.0", "installed", "loaded", "ffi,process,net,fs"))
            .collect();
        assert!(!plugin_table_fits(&big, modal_body_avail_w(1100.0)));
        // Fallback blocks render every field per plugin with no table pipes.
        let blocks = format_plugin_blocks(&big[..1]);
        assert_eq!(blocks, "plugin-number-0\n  version: 0.1.0\n  origin: installed\n  state: loaded\n  permissions: ffi,process,net,fs");
    }

    /// Shapes the modal body with the same cosmic-text stack, font, metrics and
    /// width as the modal draw path: the content-sized table must occupy exactly
    /// one layout line per body line at the default window size, while the old
    /// fixed-width table body proves itself to have wrapped there.
    #[test]
    fn plugin_list_modal_body_does_not_wrap_at_default_window() {
        fn shaped_line_count(body: &str, width: f32) -> usize {
            let mut db = fontdb::Database::new();
            db.load_font_data(include_bytes!("../assets/fonts/FiraCode-Regular.ttf").to_vec());
            db.load_font_data(include_bytes!("../assets/fonts/Hack-Regular.ttf").to_vec());
            db.load_font_data(include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf").to_vec());
            db.set_monospace_family("JetBrains Mono");
            let mut font_system = FontSystem::new_with_locale_and_db("en-US".to_string(), db);
            let mut tb = TextBuffer::new(&mut font_system, Metrics::new(14.0, 20.0));
            tb.set_size(&mut font_system, Some(width), None);
            tb.set_text(
                &mut font_system,
                body,
                Attrs::new().family(Family::Name("Fira Code")),
                Shaping::Advanced,
            );
            tb.shape_until_scroll(&mut font_system, false);
            // Count physical layout lines: cosmic-text keeps line_i at the
            // logical line while wrapped runs advance line_top.
            let mut tops: Vec<f32> = Vec::new();
            for run in tb.layout_runs() {
                if !run.glyphs.is_empty() {
                    if !tops.iter().any(|t| (t - run.line_top).abs() < 0.01) {
                        tops.push(run.line_top);
                    }
                }
            }
            tops.len().max(usize::from(!body.is_empty()))
        }

        let rows = vec![
            prow("tetris", "0.1.0", "installed", "idle", "none"),
            prow("lsp-bridge", "1.2.0", "builtin", "loaded", "ffi,fs"),
            prow("transparency", "0.3.1", "local", "idle", "net,process"),
        ];
        let avail = modal_body_avail_w(1100.0);
        let body = format_plugin_table(&rows);
        assert!(plugin_table_fits(&rows, avail));
        assert_eq!(
            shaped_line_count(&body, avail),
            body.lines().count(),
            "fixed table body wrapped at default window modal width"
        );

        // Root-cause sanity: the pre-fix fixed-width body (65/71-char lines)
        // wrapped inside the very same 528px modal body.
        let old_body = "Name                 | Version | Origin    | State  | Permissions\n---------------------+---------+-----------+--------+------------------\ntetris               | 0.1.0   | installed | idle   | none";
        assert!(
            shaped_line_count(old_body, avail) > old_body.lines().count(),
            "pre-fix body expected to wrap at default window modal width"
        );
    }

    #[test]
    fn modal_body_avail_w_bounded_by_window() {
        // Normal window: 560px box minus 32px padding.
        assert_eq!(modal_body_avail_w(1100.0), 528.0);
        // Narrow window: box shrinks with the window (w - 40).
        assert_eq!(modal_body_avail_w(400.0), 400.0 - 40.0 - 32.0);
        // Tiny window clamps to the 240px minimum box.
        assert_eq!(modal_body_avail_w(100.0), 240.0 - 32.0);
    }

    #[test]
    fn test_goto_file_query_parsing() {
        assert_eq!(parse_goto_file_query("main.rs:42"), ("main.rs", Some(42)));
        assert_eq!(parse_goto_file_query(":120"), ("", Some(120)));
        assert_eq!(parse_goto_file_query("buffer.rs"), ("buffer.rs", None));
        assert_eq!(parse_goto_file_query("C:\\work\\foo.rs:15"), ("C:\\work\\foo.rs", Some(15)));
    }

    #[test]
    fn test_find_visual_cursor_with_trailing_empty_line() {
        let runs = vec![
            VisualRunInfo {
                line_i: 0,
                start: 0,
                end: 5,
                last_start: 4,
                line_top: 0.0,
                line_height: 24.0,
                glyphs: vec![(0, 5, 0.0, 40.0)],
            },
            VisualRunInfo {
                line_i: 1,
                start: 0,
                end: 0,
                last_start: 0,
                line_top: 24.0,
                line_height: 24.0,
                glyphs: Vec::new(),
            },
        ];
        let (idx, x) = GpuState::find_visual_cursor(&runs, 1, 0).expect("trailing empty line must be found");
        assert_eq!(idx, 1);
        assert_eq!(x, 0.0);
    }

    #[test]
    fn test_pick_byte_at_x() {
        let run = VisualRunInfo {
            line_i: 0,
            start: 0,
            end: 3,
            last_start: 2,
            line_top: 0.0,
            line_height: 24.0,
            glyphs: vec![(0, 1, 0.0, 10.0), (1, 2, 10.0, 10.0), (2, 3, 20.0, 10.0)],
        };
        assert_eq!(GpuState::pick_byte_at_x(&run, 2.0, false), 0);
        assert_eq!(GpuState::pick_byte_at_x(&run, 8.0, false), 1);
        assert_eq!(GpuState::pick_byte_at_x(&run, 27.0, false), 3);
        assert_eq!(GpuState::pick_byte_at_x(&run, 27.0, true), 2);
    }

    #[test]
    fn test_wrapped_line_up_down_does_not_get_stuck_at_wrap_boundary() {
        let runs = vec![
            VisualRunInfo {
                line_i: 0,
                start: 0,
                end: 4,
                last_start: 3,
                line_top: 0.0,
                line_height: 24.0,
                glyphs: vec![(0, 1, 0.0, 10.0), (1, 2, 10.0, 10.0), (2, 3, 20.0, 10.0), (3, 4, 30.0, 10.0)],
            },
            VisualRunInfo {
                line_i: 0,
                start: 4,
                end: 6,
                last_start: 5,
                line_top: 24.0,
                line_height: 24.0,
                glyphs: vec![(4, 5, 0.0, 10.0), (5, 6, 10.0, 10.0)],
            },
            VisualRunInfo {
                line_i: 0,
                start: 6,
                end: 10,
                last_start: 9,
                line_top: 48.0,
                line_height: 24.0,
                glyphs: vec![(6, 7, 0.0, 10.0), (7, 8, 10.0, 10.0), (8, 9, 20.0, 10.0), (9, 10, 30.0, 10.0)],
            },
        ];
        // From Run 2 (byte 9, x=30.0), ArrowUp must land on Run 1 (byte 5, NOT byte 6!)
        let (l, b, vx) = GpuState::visual_move_vertical_runs(&runs, 0, 9, -1, Some(30.0)).unwrap();
        assert_eq!((l, b), (0, 5));
        // Next ArrowUp from byte 5 must reach Run 0 (byte 3)
        let (l2, b2, _) = GpuState::visual_move_vertical_runs(&runs, l, b, -1, Some(vx)).unwrap();
        assert_eq!((l2, b2), (0, 3));
    }

    #[test]
    fn test_visual_vertical_move_and_preferred_x_across_wrapped_and_empty_lines() {
        // Line 0 wraps into 2 visual runs: bytes 0..4 and 4..8; Line 1 is trailing empty line
        let runs = vec![
            VisualRunInfo {
                line_i: 0,
                start: 0,
                end: 4,
                last_start: 3,
                line_top: 0.0,
                line_height: 24.0,
                glyphs: vec![(0, 1, 0.0, 10.0), (1, 2, 10.0, 10.0), (2, 3, 20.0, 10.0), (3, 4, 30.0, 10.0)],
            },
            VisualRunInfo {
                line_i: 0,
                start: 4,
                end: 8,
                last_start: 7,
                line_top: 24.0,
                line_height: 24.0,
                glyphs: vec![(4, 5, 0.0, 10.0), (5, 6, 10.0, 10.0), (6, 7, 20.0, 10.0), (7, 8, 30.0, 10.0)],
            },
            VisualRunInfo {
                line_i: 1,
                start: 0,
                end: 0,
                last_start: 0,
                line_top: 48.0,
                line_height: 24.0,
                glyphs: Vec::new(),
            },
        ];
        // Move down from (line 0, byte 2, x=20.0) -> wrapped run (line 0, byte 6)
        let (l, b, vx) = GpuState::visual_move_vertical_runs(&runs, 0, 2, 1, None).unwrap();
        assert_eq!((l, b, vx), (0, 6, 20.0));
        // Move down again -> trailing empty line (line 1, byte 0), preserving vx=20.0
        let (l2, b2, vx2) = GpuState::visual_move_vertical_runs(&runs, l, b, 1, Some(vx)).unwrap();
        assert_eq!((l2, b2, vx2), (1, 0, 20.0));
        // Move up from trailing empty line -> back to (line 0, byte 6) using preserved vx=20.0!
        let (l3, b3, _) = GpuState::visual_move_vertical_runs(&runs, l2, b2, -1, Some(vx2)).unwrap();
        assert_eq!((l3, b3), (0, 6));
    }

    #[test]
    fn test_smart_home_and_visual_end() {
        let runs = vec![
            VisualRunInfo {
                line_i: 0,
                start: 0,
                end: 6,
                last_start: 5,
                line_top: 0.0,
                line_height: 24.0,
                glyphs: vec![(0, 4, 0.0, 40.0), (4, 5, 40.0, 10.0), (5, 6, 50.0, 10.0)],
            },
            VisualRunInfo {
                line_i: 0,
                start: 6,
                end: 9,
                last_start: 8,
                line_top: 24.0,
                line_height: 24.0,
                glyphs: vec![(6, 7, 0.0, 10.0), (7, 8, 10.0, 10.0), (8, 9, 20.0, 10.0)],
            },
        ];
        let line_text = "    abcdef";
        // Smart Home on first run: col 5 -> col 4 (first non-whitespace), then col 4 -> col 0
        assert_eq!(GpuState::visual_home_runs(&runs, 0, 5, line_text), Some((0, 4)));
        assert_eq!(GpuState::visual_home_runs(&runs, 0, 4, line_text), Some((0, 0)));
        // Visual Home on second wrapped run: col 8 -> run start (6) -> first non-whitespace (4)
        assert_eq!(GpuState::visual_home_runs(&runs, 0, 8, line_text), Some((0, 6)));
        assert_eq!(GpuState::visual_home_runs(&runs, 0, 6, line_text), Some((0, 4)));
        // Visual End on first run: col 2 -> visual_end_byte (5, false), then 5 -> run.end (6, true)
        assert_eq!(GpuState::visual_end_runs(&runs, 0, 2), Some((0, 5, false)));
        assert_eq!(GpuState::visual_end_runs(&runs, 0, 5), Some((0, 6, true)));
    }

    #[test]
    fn test_visual_page_move_runs() {
        let runs: Vec<VisualRunInfo> = (0..10)
            .map(|i| VisualRunInfo {
                line_i: i,
                start: 0,
                end: 1,
                last_start: 0,
                line_top: i as f32 * 24.0,
                line_height: 24.0,
                glyphs: vec![(0, 1, 0.0, 10.0)],
            })
            .collect();
        // Viewport height = 96.0 (4 lines), page_h = 72.0 (3 lines)
        let (l, b, _, scroll_d) = GpuState::visual_page_move_runs(&runs, 96.0, 24.0, 1, 0, true, None).unwrap();
        assert_eq!((l, b, scroll_d), (4, 0, 72.0));
        let (l2, b2, _, scroll_d2) = GpuState::visual_page_move_runs(&runs, 96.0, 24.0, l, b, false, None).unwrap();
        assert_eq!((l2, b2, scroll_d2), (1, 0, -72.0));
    }

    #[test]
    fn test_debug1_txt_cursor_navigation_and_shaping() {
        use crate::editor::buffer::Buffer;
        let Ok(content) = std::fs::read_to_string("testdoc/debug1.txt") else {
            return;
        };
        let mut buf = Buffer::new(1);
        buf.set_text(&content);
        let line_count = buf.rope.len_lines();
        let ends_nl = content.ends_with('\n');

        let mut font_system = FontSystem::new();
        let mut tb = TextBuffer::new(&mut font_system, Metrics::new(16.0, 24.0));
        tb.set_size(&mut font_system, Some(420.0), None);
        tb.set_text(
            &mut font_system,
            &content,
            Attrs::new().family(Family::Monospace),
            Shaping::Advanced,
        );
        tb.shape_until_scroll(&mut font_system, false);

        let mut runs: Vec<VisualRunInfo> = tb
            .layout_runs()
            .map(|run| {
                let start = run.glyphs.first().map(|g| g.start).unwrap_or(0);
                let end = run.glyphs.last().map(|g| g.end).unwrap_or(0);
                let last_start = run.glyphs.last().map(|g| g.start).unwrap_or(start);
                let glyphs = run.glyphs.iter().map(|g| (g.start, g.end, g.x, g.w)).collect();
                VisualRunInfo {
                    line_i: run.line_i,
                    start,
                    end,
                    last_start,
                    line_top: run.line_top,
                    line_height: run.line_height,
                    glyphs,
                }
            })
            .collect();
        if ends_nl {
            if let Some(last) = runs.last() {
                if last.line_i + 1 < line_count {
                    runs.push(VisualRunInfo {
                        line_i: line_count - 1,
                        start: 0,
                        end: 0,
                        last_start: 0,
                        line_top: last.line_top + last.line_height,
                        line_height: 24.0,
                        glyphs: Vec::new(),
                    });
                }
            }
        }

        // Walk down from line 0 all the way to the last line!
        let mut pref_x = None;
        let mut steps = 0;
        while steps < runs.len() + 5 {
            let line = buf.cursor_line;
            let line_slice = buf.rope.line(line);
            let cbyte = line_slice.char_to_byte(buf.cursor_col);
            if let Some((nl, nb, vx)) = GpuState::visual_move_vertical_runs(&runs, line, cbyte, 1, pref_x) {
                pref_x = Some(vx);
                buf.move_to_line_byte(nl, nb, false);
                steps += 1;
            } else {
                break;
            }
        }
        assert_eq!(buf.cursor_line, line_count - 1, "ArrowDown must reach the very last line of debug1.txt (steps={steps}, runs={})", runs.len());

        // Walk all the way back up to line 0!
        let mut up_steps = 0;
        while up_steps < runs.len() + 5 {
            let line = buf.cursor_line;
            let line_slice = buf.rope.line(line);
            let cbyte = line_slice.char_to_byte(buf.cursor_col);
            if let Some((nl, nb, vx)) = GpuState::visual_move_vertical_runs(&runs, line, cbyte, -1, pref_x) {
                pref_x = Some(vx);
                buf.move_to_line_byte(nl, nb, false);
                up_steps += 1;
            } else {
                break;
            }
        }
        assert_eq!(buf.cursor_line, 0, "ArrowUp must return all the way to line 0");

        // Verify Left/Right across lines 6..=9 (1-based 7..=10)
        buf.set_cursor_clamped(6, 0);
        for _ in 0..300 {
            buf.move_right(false);
        }
        assert!(buf.cursor_line >= 9, "move_right must advance past lines 7, 8, 9");
        for _ in 0..300 {
            buf.move_left(false);
        }
        assert!(buf.cursor_line <= 6, "move_left must walk back past lines 9, 8, 7");
    }

    #[test]
    fn test_cosmic_text_crlf_line_count() {
        use crate::editor::buffer::Buffer;
        let mut buf = Buffer::new(1);
        buf.set_text("\r\n\r\nhello\r\nworld\r\n");
        assert!(buf.has_crlf());
        let (disp, _) = buf.display_text("");
        assert!(!disp.contains('\r'));

        let mut font_system = FontSystem::new();
        let mut tb = TextBuffer::new(&mut font_system, Metrics::new(16.0, 24.0));
        tb.set_size(&mut font_system, Some(700.0), None);
        let engine = SyntaxEngine::new(&PathBuf::from("."));
        let mut cache = IncrementalHighlightCache::default();
        let hl_spans = engine.highlight(&disp, Some(Path::new("debug1.txt")), &mut cache);
        let default_attrs = Attrs::new().family(Family::Monospace);
        if hl_spans.is_empty() {
            tb.set_text(&mut font_system, &disp, default_attrs, Shaping::Advanced);
        } else {
            let rich: Vec<(&str, Attrs)> = hl_spans.into_iter().map(|(s, c)| (s, default_attrs.color(c))).collect();
            tb.set_rich_text(&mut font_system, rich, default_attrs, Shaping::Advanced);
        }
        tb.shape_until_scroll(&mut font_system, false);
        let run_lines: Vec<usize> = tb.layout_runs().map(|r| r.line_i).collect();
        assert_eq!(run_lines, vec![0, 1, 2, 3], "CRLF must never split into 2 lines in cosmic-text");
    }

    #[test]
    fn test_format_key_chord_two_key_chords_and_fn_keys() {
        assert_eq!(
            format_key_chord(true, false, false, &Key::Character("k".into())).as_deref(),
            Some("ctrl+k")
        );
        assert_eq!(
            format_key_chord(false, false, false, &Key::Named(NamedKey::F9)).as_deref(),
            Some("f9")
        );
        assert_eq!(
            format_key_chord(true, true, false, &Key::Named(NamedKey::ArrowUp)).as_deref(),
            Some("ctrl+shift+up")
        );
        assert_eq!(
            format_key_chord(false, false, false, &Key::Character("a".into())),
            None
        );
    }

    #[test]
    fn test_next_click_count_cycles_word_then_line() {
        // ed-02: click 2 selects the word, click 3 the line, click 4 starts over
        assert_eq!(next_click_count(None, true), 1);
        assert_eq!(next_click_count(Some(1), true), 2);
        assert_eq!(next_click_count(Some(2), true), 3);
        assert_eq!(next_click_count(Some(3), true), 1);
        // A different spot, a slow click, or a modifier click restarts at 1
        for prev in [1u8, 2, 3] {
            assert_eq!(next_click_count(Some(prev), false), 1);
        }
        assert_eq!(next_click_count(Some(0), true), 1);
    }

    #[test]
    fn test_selection_key_chord_wiring() {
        // ed-02 wiring contract. (1) Plain Shift+navigation is NOT a key-map
        // command: it must fall through to the movement handlers, which pass shift
        // as `extend`. If format_key_chord ever starts emitting shift-only chords,
        // Shift+arrows/Home/End/PgUp/PgDn would silently stop selecting.
        let shift_none = |k: NamedKey| {
            assert_eq!(format_key_chord(false, true, false, &Key::Named(k)), None)
        };
        shift_none(NamedKey::ArrowLeft);
        shift_none(NamedKey::ArrowRight);
        shift_none(NamedKey::ArrowUp);
        shift_none(NamedKey::ArrowDown);
        shift_none(NamedKey::Home);
        shift_none(NamedKey::End);
        shift_none(NamedKey::PageUp);
        shift_none(NamedKey::PageDown);
        let kb = config::default_keybindings_map();
        // (2) Ctrl+Shift+Left/Right are unbound so the editor owns word selection
        assert_eq!(kb.get("ctrl+shift+left"), None);
        assert_eq!(kb.get("ctrl+shift+right"), None);
        // (3) Ctrl+Shift+Home/End select to the buffer edges; Ctrl+L expands to lines
        for (chord, want) in [
            ("ctrl+home", "doc_start"),
            ("ctrl+shift+home", "doc_start_select"),
            ("ctrl+end", "doc_end"),
            ("ctrl+shift+end", "doc_end_select"),
            ("ctrl+l", "select_line"),
        ] {
            assert_eq!(kb.get(chord).map(String::as_str), Some(want), "{chord}");
            // the shipped default keybindings.toml agrees with the built-in map
            assert!(
                config::DEFAULT_KEYBINDINGS_MOON.contains(&format!("[\"{chord}\"]: \"{want}\"")),
                "{chord} missing from the default key-bindings file"
            );
        }
        // and those map keys are exactly what the chord builder produces
        assert_eq!(
            format_key_chord(true, true, false, &Key::Named(NamedKey::Home)).as_deref(),
            Some("ctrl+shift+home")
        );
        assert_eq!(
            format_key_chord(true, false, false, &Key::Named(NamedKey::End)).as_deref(),
            Some("ctrl+end")
        );
        assert_eq!(
            format_key_chord(true, false, false, &Key::Character("l".into())).as_deref(),
            Some("ctrl+l")
        );
    }

    // ---- ed-17b2c: unfocused split pane overlay (selection + dim caret) ----

    fn run_at(line_i: usize, top: f32, start: usize, text: &str) -> VisualRunInfo {
        // 10px-wide glyphs, 20px rows; one glyph per char, bytes == chars.
        let glyphs = text
            .char_indices()
            .map(|(i, c)| (start + i, start + i + c.len_utf8(), i as f32 * 10.0, 10.0))
            .collect();
        VisualRunInfo {
            line_i,
            start,
            end: start + text.len(),
            last_start: start,
            line_top: top,
            line_height: 20.0,
            glyphs,
        }
    }

    fn pane_fixture() -> (Vec<VisualRunInfo>, Vec<usize>) {
        // three lines: "hello" / "world!" / "tail"
        (
            vec![
                run_at(0, 0.0, 0, "hello"),
                run_at(1, 20.0, 0, "world!"),
                run_at(2, 40.0, 0, "tail"),
            ],
            vec![0, 6, 13],
        )
    }

    fn geom(scroll_y: f32, scroll_x: f32) -> PaneGeom {
        PaneGeom {
            left: 100.0,
            top: 10.0,
            clip_l: 96.0,
            clip_r: 300.0,
            clip_t: 0.0,
            clip_b: 70.0,
            scroll_x,
            scroll_y,
        }
    }

    fn inactive(line: usize, byte: usize, sel: Option<(usize, usize)>) -> InactivePane {
        InactivePane { pane: 1, caret_line: line, caret_byte_in_line: byte, sel, scroll_y: 0.0, scroll_x: 0.0 }
    }

    #[test]
    fn pane_overlay_caret_lands_in_the_panes_own_rect_dimmed() {
        let (runs, starts) = pane_fixture();
        let r = pane_overlay_rects(&runs, &starts, &inactive(1, 3, None), &geom(0.0, 0.0), false, [1.0, 1.0, 1.0]);
        assert_eq!(r.len(), 1);
        // line 1 row top = 10 + 20, glyph 3 at x = 100 + 30
        assert_eq!((r[0].x, r[0].y, r[0].w, r[0].h), (130.0, 30.0, 2.0, 20.0));
        assert!(r[0].color[3] < 0.5, "unfocused caret is dimmed");
    }

    #[test]
    fn pane_overlay_scroll_moves_content_independently() {
        let (runs, starts) = pane_fixture();
        let a = pane_overlay_rects(&runs, &starts, &inactive(1, 0, None), &geom(0.0, 0.0), false, [1.0; 3]);
        let b = pane_overlay_rects(&runs, &starts, &inactive(1, 0, None), &geom(20.0, 0.0), false, [1.0; 3]);
        assert_eq!(a[0].y - b[0].y, 20.0);
        // horizontal scroll shifts x (caret at col 4 -> x = 100 + 40 - 30)
        let c = pane_overlay_rects(&runs, &starts, &inactive(0, 4, None), &geom(0.0, 30.0), false, [1.0; 3]);
        assert_eq!(c[0].x, 110.0);
    }

    #[test]
    fn pane_overlay_clips_to_the_pane_rect() {
        let (runs, starts) = pane_fixture();
        // Scrolled so the caret row is above the pane top: no caret rect.
        let above = pane_overlay_rects(&runs, &starts, &inactive(0, 0, None), &geom(40.0, 0.0), false, [1.0; 3]);
        assert!(above.is_empty());
        // Row half below the pane bottom is clipped to it.
        let g = PaneGeom { clip_b: 45.0, ..geom(0.0, 0.0) };
        let half = pane_overlay_rects(&runs, &starts, &inactive(1, 0, None), &g, false, [1.0; 3]);
        assert_eq!(half.len(), 1);
        assert!(half[0].y + half[0].h <= 45.0 + 1e-3);
        // Caret scrolled out to the right of the pane: dropped, not drawn over the neighbour.
        let right = pane_overlay_rects(&runs, &starts, &inactive(1, 5, None), &PaneGeom { clip_r: 140.0, ..geom(0.0, 0.0) }, false, [1.0; 3]);
        assert!(right.is_empty());
        // Selection is clamped to the clip's right edge.
        let g = PaneGeom { clip_r: 130.0, ..geom(0.0, 0.0) };
        let sel = pane_overlay_rects(&runs, &starts, &inactive(2, 0, Some((0, 5))), &g, false, [1.0; 3]);
        assert!(sel.iter().all(|r| r.x >= g.clip_l && r.x + r.w <= g.clip_r + 1e-3), "sel rects out of clip");
    }

    #[test]
    fn pane_overlay_selection_spans_lines_and_uses_global_bytes() {
        let (runs, starts) = pane_fixture();
        // global bytes 3..9 = "lo\n" tail of line 0 ("lo") + "wor" of line 1 ("world!" starts at 6)
        let r = pane_overlay_rects(&runs, &starts, &inactive(2, 0, Some((3, 9))), &geom(0.0, 0.0), false, [1.0; 3]);
        let sels: Vec<_> = r.iter().filter(|x| x.h > 0.0 && x.w > 2.0).collect();
        assert_eq!(sels.len(), 2, "want 2 selection rects, got {}", r.len());
        // line 0: glyphs 3..5 -> x 130..150
        assert_eq!((sels[0].x, sels[0].w), (130.0, 20.0));
        // line 1: glyphs 0..3 -> x 100..130
        assert_eq!((sels[1].x, sels[1].w), (100.0, 30.0));
        // selection is dimmer than the focused pane's (0.75)
        assert!(sels[0].color[3] < 0.75);
    }

    #[test]
    fn pane_overlay_empty_body_still_shows_a_caret_stub() {
        let runs = vec![VisualRunInfo { line_i: 0, start: 0, end: 0, last_start: 0, line_top: 0.0, line_height: 20.0, glyphs: vec![] }];
        let r = pane_overlay_rects(&runs, &[0], &inactive(0, 0, None), &geom(0.0, 0.0), true, [1.0; 3]);
        assert_eq!(r.len(), 1);
        assert_eq!((r[0].x, r[0].w), (100.0, 2.0));
    }

    #[test]
    fn split_container_matches_what_hit_testing_uses() {
        // Whole editor area: right of the sidebar, left of the scrollbar,
        // between the tab bar and the status bar. Never zero-sized.
        assert_eq!(split_container_px(1200.0, 726.0, 64.0, 220.0), (970, 662));
        assert_eq!(split_container_px(0.0, 0.0, 64.0, 220.0), (1, 1));
    }

    #[test]
    fn test_split_view_key_chord_wiring() {
        // ed-17b2a: the five ed-17b1 View commands get default chords. Pinned
        // against the layout traps: shift+\\ spells "|" on some layouts (so
        // split-down is ctrl+alt+\\, never ctrl+shift+\\), and ctrl+alt+up /
        // ctrl+alt+down already add extra cursors (panes cycle sideways).
        let kb = config::default_keybindings_map();
        for (chord, want) in [
            ("ctrl+\\", "split_right"),
            ("ctrl+alt+\\", "split_down"),
            ("ctrl+alt+left", "focus_prev_pane"),
            ("ctrl+alt+right", "focus_next_pane"),
            ("ctrl+alt+w", "close_pane"),
        ] {
            assert_eq!(kb.get(chord).map(String::as_str), Some(want), "{chord}");
            // the shipped file spells the key as a Lua string (escaped \\)
            // and must parse back to this exact chord;
            assert!(
                config::DEFAULT_KEYBINDINGS_MOON
                    .contains(&format!("[\"{}\"]: \"{want}\"", chord.replace('\\', "\\\\"))),
                "{chord} missing from the shipped keybindings file"
            );
        }
        // no chord drift onto existing bindings
        assert_eq!(kb.get("ctrl+alt+up").map(String::as_str), Some("add_cursor_up"));
        assert_eq!(kb.get("ctrl+alt+down").map(String::as_str), Some("add_cursor_down"));
        assert_eq!(kb.get("ctrl+shift+\\"), None, "shift+\\ is layout-dependent");
        // the chord builder spells single-key chords exactly like the map
        assert_eq!(
            format_key_chord(true, false, false, &Key::Character("\\".into())).as_deref(),
            Some("ctrl+\\")
        );
        assert_eq!(
            format_key_chord(true, false, true, &Key::Character("\\".into())).as_deref(),
            Some("ctrl+alt+\\")
        );
        assert_eq!(
            format_key_chord(true, false, true, &Key::Named(NamedKey::ArrowRight)).as_deref(),
            Some("ctrl+alt+right")
        );
        // and each chord round-trips through the harness's synthetic press
        // parser (the shared chord-resolution proof for all defaults).
        for (chord, _) in [
            ("ctrl+\\", "split_right"),
            ("ctrl+alt+\\", "split_down"),
            ("ctrl+alt+left", "focus_prev_pane"),
            ("ctrl+alt+right", "focus_next_pane"),
            ("ctrl+alt+w", "close_pane"),
        ] {
            let ev = harness::SynKey::parse(chord).unwrap_or_else(|| panic!("{chord} parses"));
            assert_eq!(ev.chord().as_deref(), Some(chord), "{chord} round-trip");
        }
    }

    #[test]
    fn test_line_ops_key_chord_wiring() {
        // ed-05 wiring contract: every line op has a default chord, the shipped
        // keybindings file agrees, and the chord builder produces those exact keys.
        let kb = config::default_keybindings_map();
        for (chord, want) in [
            ("ctrl+shift+d", "duplicate_line"),
            ("ctrl+shift+k", "delete_line"),
            ("ctrl+j", "join_lines"),
            ("ctrl+/", "toggle_comment"),
            ("ctrl+]", "indent_lines"),
            ("ctrl+[", "unindent_lines"),
            ("ctrl+shift+up", "move_line_up"),
            ("ctrl+shift+down", "move_line_down"),
        ] {
            assert_eq!(kb.get(chord).map(String::as_str), Some(want), "{chord}");
            assert!(
                config::DEFAULT_KEYBINDINGS_MOON.contains(&format!("[\"{chord}\"]: \"{want}\"")),
                "{chord} missing from the default key-bindings file"
            );
        }
        assert_eq!(
            format_key_chord(true, true, false, &Key::Character("d".into())).as_deref(),
            Some("ctrl+shift+d")
        );
        assert_eq!(
            format_key_chord(true, false, false, &Key::Character("/".into())).as_deref(),
            Some("ctrl+/")
        );
        assert_eq!(
            format_key_chord(true, false, false, &Key::Character("]".into())).as_deref(),
            Some("ctrl+]")
        );
        assert_eq!(
            format_key_chord(true, true, false, &Key::Named(NamedKey::ArrowUp)).as_deref(),
            Some("ctrl+shift+up")
        );
        // Alt+Up/Down stay out of the key map so the editor's hardcoded move-line
        // handler owns them; Alt+Shift+Up is multi-cursor (ed-06), not line movement.
        assert_eq!(kb.get("alt+up"), None);
        assert_eq!(kb.get("alt+down"), None);
        assert_eq!(kb.get("alt+shift+up").map(String::as_str), Some("add_cursor_up"));
    }

    #[test]
    fn test_column_selection_key_wiring() {
        // ed-07 wiring contract: Alt+Shift+Left/Right stay out of the key map so
        // the editor's hardcoded column-select handler owns them, the chord
        // builder produces those exact keys, and Alt+Shift+Up/Down keep their
        // add_cursor commands (which extend the box while one is active).
        let kb = config::default_keybindings_map();
        assert_eq!(kb.get("alt+shift+left"), None);
        assert_eq!(kb.get("alt+shift+right"), None);
        assert_eq!(kb.get("alt+shift+up").map(String::as_str), Some("add_cursor_up"));
        assert_eq!(kb.get("alt+shift+down").map(String::as_str), Some("add_cursor_down"));
        assert_eq!(
            format_key_chord(false, true, true, &Key::Named(NamedKey::ArrowLeft)).as_deref(),
            Some("alt+shift+left")
        );
        assert_eq!(
            format_key_chord(false, true, true, &Key::Named(NamedKey::ArrowRight)).as_deref(),
            Some("alt+shift+right")
        );
    }

    #[test]
    fn test_multi_cursor_key_chord_wiring() {
        // ed-06 wiring contract: add-next-occurrence / skip / select-all have their
        // default chords, the shipped keybindings file agrees, the chord builder
        // produces those exact keys, and Esc stays unbound so the editor owns it
        // for the "back to one caret" collapse.
        let kb = config::default_keybindings_map();
        for (chord, want) in [
            ("ctrl+d", "select_word"),
            ("ctrl+k ctrl+d", "skip_and_select_next"),
            ("alt+f3", "select_all_occurrences"),
            ("alt+shift+up", "add_cursor_up"),
            ("alt+shift+down", "add_cursor_down"),
            ("ctrl+alt+up", "add_cursor_up"),
            ("ctrl+alt+down", "add_cursor_down"),
        ] {
            assert_eq!(kb.get(chord).map(String::as_str), Some(want), "{chord}");
            assert!(
                config::DEFAULT_KEYBINDINGS_MOON.contains(&format!("[\"{chord}\"]: \"{want}\"")),
                "{chord} missing from the default key-bindings file"
            );
        }
        assert_eq!(
            format_key_chord(true, false, false, &Key::Character("d".into())).as_deref(),
            Some("ctrl+d")
        );
        assert_eq!(
            format_key_chord(false, true, true, &Key::Named(NamedKey::ArrowUp)).as_deref(),
            Some("alt+shift+up")
        );
        // Esc must not be swallowed by the key map (the editor collapses carets with it)
        assert_eq!(kb.get("escape"), None);
    }

    #[test]
    fn test_editor_click_action_rules() {
        use EditorClickAction::*;
        // plain press places the caret; in the repeat window the 2nd/3rd click
        // escalates to word/line selection (the counter itself is ed-02's)
        assert_eq!(editor_click_action(false, false, false, 1), MoveCaret { extend: false });
        assert_eq!(editor_click_action(false, false, false, 2), SelectWord);
        assert_eq!(editor_click_action(false, false, false, 3), SelectLine);
        // Ctrl+Click ALWAYS adds a caret: it never moves the only caret and never
        // turns into a word/line selection on a rapid second click
        assert_eq!(editor_click_action(false, true, false, 1), AddCaret);
        assert_eq!(editor_click_action(false, true, false, 2), AddCaret);
        assert_eq!(editor_click_action(false, true, false, 3), AddCaret);
        // Shift extends, and Ctrl+Shift does not hijack it into a new caret; while
        // extending, a rapid repeat click must stay a plain extend press
        assert_eq!(editor_click_action(true, false, false, 1), MoveCaret { extend: true });
        assert_eq!(editor_click_action(true, false, false, 2), MoveCaret { extend: true });
        assert_eq!(editor_click_action(true, true, false, 3), MoveCaret { extend: true });
        // Alt+Shift drags a column box (ed-07) and wins over Ctrl
        assert_eq!(editor_click_action(true, false, true, 1), ColumnBox);
        assert_eq!(editor_click_action(true, true, true, 2), ColumnBox);
        // Alt alone is not a modifier binding yet: behaves as a plain press
        assert_eq!(editor_click_action(false, false, true, 1), MoveCaret { extend: false });
    }

    #[test]
    fn test_fuzzy_score_ranking() {
        let s1 = fuzzy_score("ebuf", "src/editor/buffer.rs");
        let s2 = fuzzy_score("ebuf", "src/very_long_unrelated_file_name_b_u_f.rs");
        assert!(s1.is_some());
        assert!(s2.is_some());
        assert!(s1.unwrap() > s2.unwrap());
        assert!(fuzzy_score("xyz", "src/main.rs").is_none());
        assert_eq!(fuzzy_score("", "src/main.rs"), Some(0));
    }

    #[test]
    fn test_recency_bonus_window() {
        // ed-14: newest gets the biggest boost, strictly decreasing inside
        // the 8-entry window, zero outside/unknown, and always 0 for None.
        assert_eq!(recency_bonus(None), 0);
        assert_eq!(recency_bonus(Some(0)), 8000);
        assert_eq!(recency_bonus(Some(7)), 1000);
        assert_eq!(recency_bonus(Some(8)), 0);
        assert_eq!(recency_bonus(Some(100)), 0);
        assert!(recency_bonus(Some(3)) > recency_bonus(Some(4)));
    }

    #[test]
    fn test_file_open_score_recent_ranks_up() {
        // A recent file outranks a lexically earlier-but-not-recent match.
        let recent = file_open_score("ma", "docs/main_window.rs", Some(2)).unwrap();
        let plain = file_open_score("ma", "docs/maybe.md", None).unwrap();
        assert!(recent > plain, "recent match must rank up: {recent} vs {plain}");
        // A stale entry (outside the window) loses to the better fuzzy.
        let stale = file_open_score("ebuf", "src/very_long_unrelated_file_name_b_u_f.rs", Some(20)).unwrap();
        let better = file_open_score("ebuf", "src/editor/buffer.rs", None).unwrap();
        assert!(better > stale);
        // Recency never bypasses matching.
        assert!(file_open_score("zzz", "src/main.rs", Some(0)).is_none());
    }

    fn ed14_files_palette(recent: Vec<String>) -> CommandPalette {
        let items = vec![
            PaletteItem { id: "/p/docs/maybe.md".into(), label: "docs/maybe.md".into() },
            PaletteItem { id: "/p/src/main.rs".into(), label: "src/main.rs".into() },
            PaletteItem { id: "/p/src/app.rs".into(), label: "src/app.rs".into() },
        ];
        CommandPalette::new(items, PaletteMode::Files).with_recent(recent)
    }

    #[test]
    fn test_palette_files_recent_first_without_query() {
        // ed-14: opening Ctrl+P shows recently used files on top, MRU order,
        // the rest still alphabetical below them.
        let mut pal = ed14_files_palette(vec![
            "/p/src/main.rs".into(),
            "/p/docs/maybe.md".into(),
        ]);
        pal.refilter();
        let ids: Vec<&str> = pal.filtered.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["/p/src/main.rs", "/p/docs/maybe.md", "/p/src/app.rs"]
        );
    }

    #[test]
    fn test_palette_files_recent_first_with_query() {
        // "ma" fuzzy-matches both files and src/main.rs scores higher on
        // fuzzy alone; making the weaker docs/maybe.md the recent file must
        // flip the order.
        let mut pal = ed14_files_palette(vec!["/p/docs/maybe.md".into()]);
        pal.query = "ma".into();
        pal.refilter();
        assert_eq!(pal.filtered.first().map(|i| i.id.as_str()), Some("/p/docs/maybe.md"));
        assert_eq!(pal.filtered.len(), 2);
        // Without any recent entry the pure fuzzy winner leads.
        let mut plain = ed14_files_palette(Vec::new());
        plain.query = "ma".into();
        plain.refilter();
        assert_eq!(plain.filtered.first().map(|i| i.id.as_str()), Some("/p/src/main.rs"));
    }

    #[test]
    #[ignore = "release perf benchmark: run with `cargo test --release -- --ignored --nocapture`"]
    fn perf_fuzzy_score_10k() {
        let t0 = std::time::Instant::now();
        let mut matched = 0_usize;
        for _ in 0..10_000 {
            if fuzzy_score("ebuf", "src/editor/buffer.rs").is_some() {
                matched += 1;
            }
        }
        let elapsed = t0.elapsed();
        assert_eq!(matched, 10_000);
        eprintln!("perf_fuzzy_score_10k: {elapsed:?}");
    }

    #[test]
    fn test_find_url_at_byte() {
        let body = "GitHub : https://github.com/movablecode/pyro\nWeb    : https://www.billycrew.com/\n";
        let gh_idx = body.find("movablecode").unwrap();
        assert_eq!(find_url_at_byte(body, gh_idx), Some("https://github.com/movablecode/pyro"));
        let web_idx = body.find("billycrew").unwrap();
        assert_eq!(find_url_at_byte(body, web_idx), Some("https://www.billycrew.com/"));
        let http_body = "Local: http://127.0.0.1:8080/api ok";
        let http_idx = http_body.find("127.0.0.1").unwrap();
        assert_eq!(find_url_at_byte(http_body, http_idx), Some("http://127.0.0.1:8080/api"));
        assert_eq!(find_url_at_byte(body, 0), None);
    }

    #[test]
    fn test_semver_and_release_tag_parsing() {
        assert!(is_newer_version("v0.4.3", "0.4.2"));
        assert!(is_newer_version("v0.5.0", "0.4.9"));
        assert!(!is_newer_version("v0.4.2", "0.4.2"));
        assert!(!is_newer_version("v0.4.0", "0.4.2"));
        let hdr = "HTTP/2 302\r\nlocation: https://github.com/movablecode/pyro/releases/tag/v0.4.0\r\n";
        assert_eq!(extract_release_tag_from_headers(hdr).as_deref(), Some("v0.4.0"));
    }

    #[test]
    fn test_release_asset_url_and_content_length_parsing() {
        let (ext, bin, url) = release_asset_info("v0.5.2");
        assert!(url.starts_with("https://github.com/movablecode/pyro/releases/download/v0.5.2/pyro-v0.5.2-"));
        assert!(url.ends_with(ext));
        assert!(!bin.is_empty());
        let hdr = "HTTP/2 302\r\ncontent-length: 0\r\nHTTP/2 200\r\nContent-Length: 4194304\r\n";
        assert_eq!(extract_content_length_from_headers(hdr), Some(4_194_304));
    }

    #[test]
    fn test_mouse_wheel_scroll_and_tab_rename() {
        let ws_rc = Rc::new(RefCell::new(Workspace::new(None)));
        // Verify single-borrow scroll update on editor buffer does not double-borrow
        {
            let mut ws = ws_rc.borrow_mut();
            if let Some(_t) = ws.active_terminal_mut() {
                panic!("initial tab should be editor");
            } else if let Some(b) = ws.active_buffer_mut() {
                b.scroll_y = (b.scroll_y + 180.0).max(0.0);
            }
        }
        // Verify terminal tab rename & Tools menu presence
        let tid = ws_rc.borrow_mut().open_terminal_tab("ssh:old", 80, 24);
        {
            let mut ws = ws_rc.borrow_mut();
            ws.terminal_by_id_mut(tid).unwrap().title = "ssh:prod-renamed".into();
            let titles = ws.tab_titles();
            assert!(titles.iter().any(|(t, _, _)| t == "ssh:prod-renamed"));
        }
        assert!(TOP_MENUS.iter().any(|m| m.title == "Tools"));

        // Functional smoke check for cosmic-text shaping (Advanced + Basic)
        let mut fs = FontSystem::new();
        let mut buf = TextBuffer::new(&mut fs, Metrics::new(16.0, 22.0));
        buf.set_size(&mut fs, Some(900.0), None);
        buf.set_text(&mut fs, include_str!("../CHANGELOG.md"), Attrs::new().family(Family::Name("Fira Code")), Shaping::Advanced);
        buf.shape_until_scroll(&mut fs, false);
        assert!(buf.lines.len() > 10);

        let mut ascii_src = String::new();
        for i in 0..200 {
            ascii_src.push_str(&format!("fn item_{i}(v: usize) -> usize {{ v + {i} }}\n"));
        }
        buf.set_text(&mut fs, &ascii_src, Attrs::new().family(Family::Name("Fira Code")), Shaping::Basic);
        buf.shape_until_scroll(&mut fs, false);
        assert_eq!(buf.lines.len(), 200);
    }

    #[test]
    #[ignore = "release perf benchmark: run with `cargo test --release -- --ignored --nocapture`"]
    fn perf_cosmic_text_shaping_basic_vs_advanced() {
        let mut fs = FontSystem::new();
        let mut ascii_src = String::new();
        for i in 0..2000 {
            ascii_src.push_str(&format!("fn item_{i}(v: usize) -> usize {{ v + {i} }}\n"));
        }
        let mut buf = TextBuffer::new(&mut fs, Metrics::new(16.0, 22.0));
        buf.set_size(&mut fs, Some(900.0), None);

        let t_adv = std::time::Instant::now();
        buf.set_text(&mut fs, &ascii_src, Attrs::new().family(Family::Name("Fira Code")), Shaping::Advanced);
        buf.shape_until_scroll(&mut fs, false);
        let adv_elapsed = t_adv.elapsed();

        let t_basic = std::time::Instant::now();
        buf.set_text(&mut fs, &ascii_src, Attrs::new().family(Family::Name("Fira Code")), Shaping::Basic);
        buf.shape_until_scroll(&mut fs, false);
        let basic_elapsed = t_basic.elapsed();

        eprintln!("perf_cosmic_text_shaping_basic_vs_advanced: basic={basic_elapsed:?}, advanced={adv_elapsed:?}");
        assert!(
            basic_elapsed <= adv_elapsed,
            "Shaping::Basic should be at least as fast as Shaping::Advanced: basic={basic_elapsed:?}, adv={adv_elapsed:?}"
        );
    }

    #[test]
    fn test_find_in_files_search_perf() {
        let tmp = std::env::temp_dir().join(format!("pyro_find_in_files_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        let f1 = tmp.join("a.rs");
        let f2 = tmp.join("b.bin");
        std::fs::write(&f1, "fn alpha() {}\nfn pyro_find_target() { let x = 1; }\n").unwrap();
        std::fs::write(&f2, b"\x00\x01\x02pyro_find_target\x00").unwrap();
        let files = vec![
            PaletteItem { id: f1.to_string_lossy().into_owned(), label: "a.rs".into() },
            PaletteItem { id: f2.to_string_lossy().into_owned(), label: "b.bin".into() },
        ];
        let (hits, header) = search_files_for_query(&files, "PYRO_FIND_TARGET", 50);
        let _ = std::fs::remove_dir_all(&tmp);
        assert_eq!(hits.len(), 1);
        assert!(hits[0].label.contains("a.rs:2:"));
        assert!(hits[0].id.ends_with("|2"));
        // ed-15b2: the results header carries the same counts the list does.
        assert_eq!(header.as_deref(), Some("1 hit in 1 file"));
    }

    #[test]
    fn test_find_in_files_results_header() {
        let tmp = std::env::temp_dir().join(format!("pyro_find_header_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        std::fs::write(tmp.join("a.rs"), "pyro_hdr one\npyro_hdr two\n").unwrap();
        std::fs::write(tmp.join("b.rs"), "x pyro_hdr y\n").unwrap();
        let files = vec![
            PaletteItem { id: tmp.join("a.rs").to_string_lossy().into_owned(), label: "a.rs".into() },
            PaletteItem { id: tmp.join("b.rs").to_string_lossy().into_owned(), label: "b.rs".into() },
        ];
        let (hits, header) = search_files_for_query(&files, "pyro_hdr", 50);
        assert_eq!(hits.len(), 3);
        assert_eq!(header.as_deref(), Some("3 hits in 2 files"));
        // Short queries search nothing and show no header ("No results" for
        // an empty query would be noise while the box is still empty).
        let (none_hits, none_header) = search_files_for_query(&files, "p", 50);
        assert!(none_hits.is_empty());
        assert_eq!(none_header, None);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_should_reload_after_replace() {
        use std::path::PathBuf;
        let written = vec![PathBuf::from("/p/a.rs"), PathBuf::from("/p/b.rs")];
        // Clean buffer over a rewritten file: reload.
        assert!(should_reload_after_replace(false, Some(&PathBuf::from("/p/a.rs")), &written));
        // Dirty buffer: never silently revert unsaved work (ed-12 handles it).
        assert!(!should_reload_after_replace(true, Some(&PathBuf::from("/p/a.rs")), &written));
        // Clean but the file was not replaced / untitled buffer: no-op.
        assert!(!should_reload_after_replace(false, Some(&PathBuf::from("/p/c.rs")), &written));
        assert!(!should_reload_after_replace(false, None, &written));
        // Exact path matching: a relative spelling never matches (safe no-op).
        assert!(!should_reload_after_replace(false, Some(&PathBuf::from("a.rs")), &written));
    }

    #[test]
    fn test_replace_summary_body() {
        use editor::find_files::ApplySummary;
        let s = ApplySummary { files_changed: 2, replacements: 7, files_skipped: 1, files_errored: 0 };
        let body = replace_summary_body(&s, 1);
        assert!(body.starts_with("Replaced 7 occurrences in 2 files"));
        assert!(body.contains("1 file(s) skipped (changed since planning)."));
        assert!(!body.contains("could not be written"));
        assert!(body.contains("1 open buffer(s) reloaded from disk"));
        // Nothing changed: no reload notice, whatever the reload count says.
        assert_eq!(replace_summary_body(&ApplySummary::default(), 3), "Nothing replaced");
        // Write errors surface only when they happened.
        let err = ApplySummary { files_changed: 1, replacements: 1, files_skipped: 0, files_errored: 2 };
        let body = replace_summary_body(&err, 0);
        assert!(body.contains("2 file(s) could not be written."));
        assert!(body.contains("0 open buffer(s) reloaded from disk"));
    }

    #[test]
    fn test_encode_terminal_key_bytes_modifiers() {
        assert_eq!(encode_terminal_key_bytes(&Key::Named(NamedKey::ArrowLeft), None, true, false, false), b"\x1b[1;5D");
        assert_eq!(encode_terminal_key_bytes(&Key::Named(NamedKey::ArrowRight), None, true, false, false), b"\x1b[1;5C");
        assert_eq!(encode_terminal_key_bytes(&Key::Named(NamedKey::ArrowLeft), None, false, false, true), b"\x1b[1;3D");
        assert_eq!(encode_terminal_key_bytes(&Key::Named(NamedKey::Backspace), None, true, false, false), b"\x17");
        assert_eq!(encode_terminal_key_bytes(&Key::Named(NamedKey::Backspace), None, false, false, true), b"\x1b\x7f");
        assert_eq!(encode_terminal_key_bytes(&Key::Named(NamedKey::Delete), None, true, false, false), b"\x1b[3;5~");
        assert_eq!(encode_terminal_key_bytes(&Key::Named(NamedKey::Home), None, true, false, false), b"\x1b[1;5H");
        assert_eq!(encode_terminal_key_bytes(&Key::Named(NamedKey::F5), None, false, false, false), b"\x1b[15~");
        assert_eq!(encode_terminal_key_bytes(&Key::Character("b".into()), None, false, false, true), b"\x1bb");
    }

    #[test]
    fn test_all_menu_actions_and_palette_commands_no_double_borrow() {
        let tmp = std::env::temp_dir().join(format!("pyro_menu_palette_regression_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        let sample_file = tmp.join("sample.rs");
        std::fs::write(&sample_file, "fn alpha() {\n    let x = 1;\n    let y = 2;\n}\n").unwrap();

        let mut app = PyroApp::new(None, Some(sample_file.clone()), None);

        let seed_selection = |app: &mut PyroApp| {
            let mut ws = app.workspace.borrow_mut();
            if ws.active_buffer().is_none() {
                let _ = ws.open_file(sample_file.clone());
            }
            if let Some(buf) = ws.active_buffer_mut() {
                if buf.rope.len_lines() < 2 {
                    buf.set_text("fn alpha() {\n    let x = 1;\n    let y = 2;\n}\n");
                }
                buf.select_all();
            }
        };

        // Every MenuAction except blocking OS native file-dialog pickers (rfd::FileDialog)
        let all_menu_actions = [
            MenuAction::NewTab,
            MenuAction::CloseTab,
            MenuAction::SaveAll,
            MenuAction::Quit,
            MenuAction::Undo,
            MenuAction::Redo,
            MenuAction::Cut,
            MenuAction::Copy,
            MenuAction::Paste,
            MenuAction::SelectAll,
            MenuAction::Find,
            MenuAction::Replace,
            MenuAction::GotoLine,
            MenuAction::SplitIntoLines,
            MenuAction::AddCursorUp,
            MenuAction::AddCursorDown,
            MenuAction::ExpandToLine,
            MenuAction::ExpandToWord,
            MenuAction::ExpandToBrackets,
            MenuAction::SingleSelection,
            MenuAction::ToggleSidebar,
            MenuAction::OpenSettings,
            MenuAction::OpenKeyBindings,
            MenuAction::SelectColorScheme,
            MenuAction::SelectUiTheme,
            MenuAction::CommandPalette,
            MenuAction::DocumentStats,
            MenuAction::ToggleMenuBar,
            MenuAction::OpenFileTui,
            MenuAction::OpenConsole,
            MenuAction::SshTerminals,
            MenuAction::SshQuickConnect,
            MenuAction::FtpSftp,
            MenuAction::CheckUpdates,
            MenuAction::About,
        ];
        for action in all_menu_actions {
            seed_selection(&mut app);
            app.modal = None;
            app.palette = None;
            app.execute_action(action, None);
        }

        // Every built-in Command Palette command except blocking OS file-dialog pickers
        app.open_command_palette();
        let palette_ids: Vec<String> = app
            .palette
            .as_ref()
            .expect("palette should open")
            .all_items
            .iter()
            .map(|it| it.id.clone())
            .collect();
        app.palette = None;

        for cmd_id in palette_ids {
            if matches!(
                cmd_id.as_str(),
                "open"
                    | "save"
                    | "save_as"
                    | "add_folder"
                    | "open_project"
                    | "save_project"
                    | "console:save"
            ) {
                continue;
            }
            seed_selection(&mut app);
            app.modal = None;
            app.palette = None;
            let _ = app.execute_command(&cmd_id, None);
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    // --- bug-01: Linux clipboard — every op goes through the app-owned clipboard ---

    fn app_with_fake_clipboard() -> (PyroApp, std::rc::Rc<RefCell<clipboard::fake::FakeState>>) {
        let mut app = PyroApp::new(None, None, None);
        // bug-01 tests assert exact buffer contents: neutralize any session
        // restored from the exe-dir session file (other tests save sessions
        // next to the test binary; same cwd for every test in the harness).
        if let Some(buf) = app.workspace.borrow_mut().active_buffer_mut() {
            buf.set_text("");
        }
        let (cb, st) = clipboard::fake::fake_clipboard();
        let cb = Rc::new(cb);
        app.lua_vm.set_clipboard(cb.clone());
        app.clipboard = cb;
        (app, st)
    }

    fn active_text(app: &PyroApp) -> String {
        app.workspace.borrow().active_buffer().map(|b| b.display_text("").0).unwrap_or_default()
    }

    #[test]
    fn test_bug01_paste_menu_and_key_route_through_app_clipboard() {
        let (mut app, st) = app_with_fake_clipboard();
        st.borrow_mut().text = Some("pasted".to_string());
        // Menu Paste and the `paste` command (Ctrl+V keymap target) share the action.
        app.execute_action(MenuAction::Paste, None);
        assert!(app.execute_command("paste", None));
        assert_eq!(active_text(&app), "pastedpasted");
        assert_eq!(st.borrow().reads, 2);
        assert!(app.clipboard.notice().is_none());
        // paste_and_indent also reads from the same instance
        assert!(app.execute_command("paste_and_indent", None));
        assert_eq!(st.borrow().reads, 3);
    }

    #[test]
    fn test_bug01_copy_and_cut_write_through_app_clipboard() {
        let (mut app, st) = app_with_fake_clipboard();
        app.workspace.borrow_mut().active_buffer_mut().unwrap().paste_str("hello");
        app.execute_action(MenuAction::SelectAll, None);
        app.execute_action(MenuAction::Copy, None);
        assert_eq!(st.borrow().text.as_deref(), Some("hello"));
        assert_eq!(st.borrow().writes, 1);
        st.borrow_mut().text = None;
        app.execute_action(MenuAction::Cut, None);
        assert_eq!(st.borrow().text.as_deref(), Some("hello"));
        assert_eq!(active_text(&app), "");
        // and the text round-trips back with Paste
        app.execute_action(MenuAction::Paste, None);
        assert_eq!(active_text(&app), "hello");
    }

    #[test]
    fn test_bug01_failed_paste_read_sets_status_notice() {
        let (mut app, st) = app_with_fake_clipboard();
        st.borrow_mut().fail_read = true;
        app.execute_action(MenuAction::Paste, None);
        assert_eq!(active_text(&app), "");
        let n = app.clipboard.notice().expect("failed read must leave a status notice");
        assert!(n.contains("Paste failed"), "{n}");
        // a later successful paste clears it
        {
            let mut s = st.borrow_mut();
            s.fail_read = false;
            s.text = Some("ok".into());
        }
        app.execute_action(MenuAction::Paste, None);
        assert_eq!(active_text(&app), "ok");
        assert!(app.clipboard.notice().is_none());
    }

    #[test]
    fn test_bug01_modal_copy_uses_app_clipboard() {
        let (app, st) = app_with_fake_clipboard();
        let mut m = ModalDialog::new("t", "modal body");
        m.copy_to_clipboard(&app.clipboard);
        assert_eq!(st.borrow().text.as_deref(), Some("modal body"));
        assert!(m.copied_feedback);
    }

    #[test]
    fn test_pnt_show_stats_inactive_does_not_spawn_pnt() {
        let mut app = PyroApp::new(None, None, None);
        assert!(!app.lua_vm.is_pnt_active());
        assert!(app.execute_command("pnt_show_stats", None));
        assert!(!app.lua_vm.is_pnt_active());
        let modal = app.modal.as_ref().expect("PNT stats modal should open");
        assert!(modal.body.contains("PNT inactive (0 bytes)"));
    }

    #[test]
    fn test_line_starts_indents_and_chord_prefixes() {
        let text = "  alpha\n\t  beta\r\ngamma\n";
        let (starts, indents) = compute_line_starts_and_indents(text, 4, 4);
        assert_eq!(starts, vec![0, 8, 17, 23]);
        assert_eq!(indents, vec![2, 6, 0, 0]);

        let (e_starts, e_indents) = compute_line_starts_and_indents("", 1, 4);
        assert_eq!(e_starts, vec![0]);
        assert_eq!(e_indents, vec![0]);

        let mut kb = HashMap::new();
        kb.insert("ctrl+k ctrl+b".into(), "toggle_sidebar".into());
        kb.insert("ctrl+c".into(), "copy".into());
        let prefixes = build_chord_prefixes(&kb);
        assert!(prefixes.contains("ctrl+k"));
        assert!(!prefixes.contains("ctrl+c"));
    }

    #[test]
    fn test_ui_theme_light_line_highlight_blended_and_readable() {
        let mut engine = SyntaxEngine::new(Path::new("."));
        assert!(engine.set_color_scheme("InspiredGitHub", Path::new("."), Path::new(".")));
        let mut ui = UiTheme::pyro_dark();
        ui.apply_color_scheme_canvas(engine.active_theme());
        assert!(ui.editor_bg[0] > 0.8 && ui.editor_bg[1] > 0.8 && ui.editor_bg[2] > 0.8);
        assert!(
            ui.current_line_bg[0] > 0.7 && ui.current_line_bg[1] > 0.7 && ui.current_line_bg[2] > 0.7,
            "light theme current_line_bg must stay light, got {:?}",
            ui.current_line_bg
        );
    }

    #[test]
    fn test_fuzzy_score_and_url_boundaries() {
        assert_eq!(fuzzy_score("", ""), Some(0));
        assert!(fuzzy_score("longer_than_target", "short").is_none());
        assert!(fuzzy_score("PYRO", "src/pyro_app.rs").is_some());

        let punctuated = "See (https://example.com/docs/v1.0).";
        let idx = punctuated.find("example").unwrap();
        assert_eq!(
            find_url_at_byte(punctuated, idx),
            Some("https://example.com/docs/v1.0")
        );
        assert_eq!(find_url_at_byte(punctuated, punctuated.len() + 10), None);
        assert_eq!(find_url_at_byte("", 0), None);
    }

    /// Regression: rich (syntax-colored) spans must be shaped so glyph byte
    /// offsets stay line-absolute and monotonic. With cosmic-text 0.12.1's
    /// Shaping::Basic, offset spans produced run-relative glyph bytes, so on
    /// indented lines the caret jumped past the first non-blank, one-character
    /// selections painted too wide, and clicking the right margin resolved to
    /// a span boundary (byte 3) instead of the true line end. Asserts the
    /// actual rendered layout geometry through the same pipeline the editor
    /// uses: SyntaxEngine::highlight -> editor_shaping dispatch ->
    /// set_rich_text -> collect_visual_runs mapping -> find_visual_cursor /
    /// pick_byte_at_x, plus a plain-text control that keeps Shaping::Basic.
    #[test]
    fn test_rich_span_shaping_caret_geometry() {
        fn bundled_font_system() -> FontSystem {
            let mut db = fontdb::Database::new();
            db.load_font_data(include_bytes!("../assets/fonts/FiraCode-Regular.ttf").to_vec());
            db.load_font_data(include_bytes!("../assets/fonts/Hack-Regular.ttf").to_vec());
            db.load_font_data(include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf").to_vec());
            db.set_monospace_family("JetBrains Mono");
            FontSystem::new_with_locale_and_db("en-US".to_string(), db)
        }

        // Same glyph mapping as GpuState::collect_visual_runs.
        fn collect_like_editor(buffer: &TextBuffer) -> Vec<VisualRunInfo> {
            buffer
                .layout_runs()
                .map(|run| VisualRunInfo {
                    line_i: run.line_i,
                    start: run.glyphs.first().map(|g| g.start).unwrap_or(0),
                    end: run.glyphs.last().map(|g| g.end).unwrap_or(0),
                    last_start: run.glyphs.last().map(|g| g.start).unwrap_or(0),
                    line_top: run.line_top,
                    line_height: run.line_height,
                    glyphs: run.glyphs.iter().map(|g| (g.start, g.end, g.x, g.w)).collect(),
                })
                .collect()
        }

        // Mirrors the editor buffer build in GpuState: highlight spans, then
        // shape via the production editor_shaping dispatch (Shaping::Advanced;
        // Shaping::Basic produces word-relative glyph byte offsets in
        // cosmic-text 0.12.1 and breaks all caret/selection geometry).
        fn shape_like_editor(
            fs: &mut FontSystem,
            text: &str,
            spans: &[(&str, TextColor)],
            wrap_w: Option<f32>,
        ) -> (Shaping, Vec<VisualRunInfo>) {
            let mut buf = TextBuffer::new(fs, Metrics::new(16.0, 22.0));
            buf.set_size(fs, wrap_w, None);
            let attrs = Attrs::new().family(Family::Name("JetBrains Mono"));
            let shaping = editor_shaping();
            if spans.is_empty() {
                buf.set_text(fs, text, attrs, shaping);
            } else {
                let rich: Vec<(&str, Attrs)> = spans.iter().map(|(s, c)| (*s, attrs.color(*c))).collect();
                buf.set_rich_text(fs, rich, attrs, shaping);
            }
            buf.shape_until_scroll(fs, false);
            (shaping, collect_like_editor(&buf))
        }

        // Every visual row of `line`: line-absolute monotonic byte ranges and
        // strictly increasing glyph x. Before the fix, any line split into
        // whitespace-delimited words produced chunk-relative byte ranges here.
        // When wrapping is enabled, line-breaking may trim whitespace at the
        // break, so wrapped rows may only gap over whitespace; without
        // wrapping rows must tile the line contiguously.
        fn assert_rows_geometry(runs: &[VisualRunInfo], line: usize, label: &str, text: &str, allow_trimmed_gaps: bool) {
            let line_text = text.lines().nth(line).unwrap_or("");
            let rows: Vec<&VisualRunInfo> = runs.iter().filter(|r| r.line_i == line).collect();
            assert!(!rows.is_empty(), "{label}: no visual rows for line {line}");
            let mut expect_start = 0usize;
            for r in &rows {
                assert!(!r.glyphs.is_empty(), "{label}: empty row on line {line}");
                assert_eq!(r.glyphs.first().unwrap().0, r.start, "{label}: run.start not line-absolute");
                assert_eq!(r.glyphs.last().unwrap().1, r.end, "{label}: run.end not line-absolute");
                if allow_trimmed_gaps {
                    assert!(r.start >= expect_start, "{label}: wrapped rows out of order ({} after {expect_start})", r.start);
                    for &b in line_text.as_bytes().get(expect_start..r.start.min(line_text.len())).unwrap_or_default() {
                        assert_eq!(b, b' ', "{label}: gap between wrapped rows must be line-break-trimmed whitespace only");
                    }
                } else {
                    assert_eq!(r.start, expect_start, "{label}: visual rows must tile the line contiguously");
                }
                let mut prev: Option<(usize, f32)> = None;
                for &(gs, ge, gx, gw) in &r.glyphs {
                    assert!(ge >= gs, "{label}: inverted glyph byte range {gs}..{ge}");
                    assert!(gw > 0.0, "{label}: zero-width glyph at byte {gs}");
                    if let Some((pgs, pgx)) = prev {
                        assert!(gs >= pgs, "{label}: glyph byte offsets not monotonic ({pgs} then {gs})");
                        assert!(gx > pgx, "{label}: glyph x not increasing at byte {gs}");
                    }
                    prev = Some((gs, gx));
                }
                expect_start = r.end;
            }
        }

        let syntax_dir = std::env::temp_dir().join(format!("pyro-caret-regress-syntax-{}", std::process::id()));
        let engine = SyntaxEngine::new(&syntax_dir);
        let mut cache = IncrementalHighlightCache::default();
        let mut fs = bundled_font_system();

        let json = "{\n  \"font_size\": 18,\n  \"color_scheme\": \"base16-ocean.dark\"\n}\n";
        let moon = "ui\n    color_scheme: \"base16-ocean.dark\"   \n  font_size: 18\n";

        let json_spans = engine.highlight(json, Some(Path::new("cfg.json")), &mut cache);
        let moon_spans = engine.highlight(moon, Some(Path::new("init.moon")), &mut cache);
        assert!(!json_spans.is_empty() && !moon_spans.is_empty(), "syntax highlighting must produce colored spans for the regression text");

        for (label, text, spans, line) in [
            ("json", json, &json_spans, 1usize),
            ("moon", moon, &moon_spans, 1usize),
        ] {
            let (shaping, runs) = shape_like_editor(&mut fs, text, spans, None);
            assert!(matches!(shaping, Shaping::Advanced), "{label}: editor rich text must shape with Shaping::Advanced (editor_shaping dispatch)");
            assert_rows_geometry(&runs, line, &format!("{label} rich"), text, false);

            let line_text = text.lines().nth(line).unwrap();
            let len = line_text.len();
            let x = |b: usize| -> f32 {
                GpuState::find_visual_cursor(&runs, line, b)
                    .unwrap_or_else(|| panic!("{label}: no caret position for byte {b} of line {line}"))
                    .1
            };

            // Caret at column 0 sits at x=0; Right from byte 0 must advance by
            // exactly one character column, not to the first non-blank glyph.
            assert_eq!(x(0), 0.0, "{label}: caret at line start must be x=0");
            let d0 = x(1) - x(0);
            let d1 = x(2) - x(1);
            assert!(d0 > 0.0, "{label}: zero-width first column");
            assert!((d0 - d1).abs() <= 1e-3, "{label}: caret after one leading space must advance one column (d0={d0}, d1={d1})");

            // One-character selection width equals a single glyph advance.
            let one_char_w = x(1) - x(0);
            let avg_col_w = (x(len) - x(0)) / len as f32;
            assert!((one_char_w - avg_col_w).abs() <= 1e-3, "{label}: one-char selection {one_char_w} != average column {avg_col_w}");

            // Monotonic caret across every byte of the line.
            for b in 0..len {
                assert!(x(b + 1) > x(b) - 1e-6, "{label}: caret x decreased at byte {b}");
            }

            // Clicking blank space beyond the right edge resolves to the true
            // end of the line, including trailing whitespace on this line.
            let idx: Vec<usize> = runs.iter().enumerate().filter(|(_, r)| r.line_i == line).map(|(i, _)| i).collect();
            let last_i = *idx.last().unwrap();
            let has_next_same_line = runs.get(last_i + 1).map_or(false, |r| r.line_i == line);
            assert!(!has_next_same_line, "{label}: no-wrap case expected a single visual row");
            let picked = GpuState::pick_byte_at_x(&runs[last_i], 10_000.0, false);
            assert_eq!(picked, len, "{label}: right-margin click must resolve to line end (line {line_text:?})");

            // Plain-text control (syntax-highlight off / .txt): same bytes
            // through the plain branch must render identical, correct
            // geometry. With the broken Shaping::Basic this fails too, which
            // is why the editor never selects Basic.
            let (plain_shaping, plain_runs) = shape_like_editor(&mut fs, text, &[], None);
            assert!(matches!(plain_shaping, Shaping::Advanced), "{label}: plain editor text must not select the broken Shaping::Basic");
            assert_rows_geometry(&plain_runs, line, &format!("{label} plain"), text, false);
            let x_plain = |b: usize| -> f32 { GpuState::find_visual_cursor(&plain_runs, line, b).unwrap().1 };
            for b in 0..=len {
                assert!((x(b) - x_plain(b)).abs() <= 1e-3, "{label}: rich vs plain caret mismatch at byte {b}: {} vs {}", x(b), x_plain(b));
            }
        }

        // Wrapped rows keep their intended behavior: contiguous byte tiling,
        // per-row monotonic geometry, and the final row's right edge maps to
        // the true line end while mid-line rows never claim the line end.
        let (_, wrapped) = shape_like_editor(&mut fs, moon, &moon_spans, Some(120.0));
        let widx: Vec<usize> = wrapped.iter().enumerate().filter(|(_, r)| r.line_i == 1).map(|(i, _)| i).collect();
        assert!(widx.len() >= 2, "narrow wrap must split the moon line into multiple visual rows");
        assert_rows_geometry(&wrapped, 1, "moon wrapped", moon, true);
        let moon_line_len = moon.lines().nth(1).unwrap().len();
        for (k, &i) in widx.iter().enumerate() {
            let is_last = k + 1 == widx.len();
            let has_next = !is_last;
            let picked = GpuState::pick_byte_at_x(&wrapped[i], 10_000.0, has_next);
            if is_last {
                // Line-breaking trims trailing whitespace at the final wrap
                // point, so the last row ends at its last laid-out glyph
                // (before the trimmed spaces); clicks still resolve to the
                // row's end, never a span/byte-offset boundary.
                assert_eq!(picked, wrapped[i].end, "wrapped: last row right edge must resolve to its laid-out end");
                assert!(picked <= moon_line_len, "wrapped: pick beyond line end {moon_line_len} (got {picked})");
                // Caret at the logical end of the wrapped line still maps to
                // the last laid-out column.
                let x_end = GpuState::find_visual_cursor(&wrapped, 1, moon_line_len).unwrap().1;
                let x_layout_end = GpuState::find_visual_cursor(&wrapped, 1, wrapped[i].end).unwrap().1;
                assert!((x_end - x_layout_end).abs() <= 1e-3, "wrapped: caret at logical end must sit at last column");
            } else {
                assert!(picked <= wrapped[i].end && picked < moon_line_len, "wrapped: mid-row right edge must stay inside the row (got {picked})");
            }
        }

        // Plain .txt geometry (no syntax spans at all). With the cosmic-text
        // 0.12.1 Basic path every whitespace-delimited word and whitespace run
        // is shaped chunk-locally (unicode_linebreak word splitting in
        // ShapeSpan::new_in_buffer -> shape_skip), so even a single-line plain
        // "hello world foo" yields glyph bytes 0..5,0..1,0..5,0..1,0..3 and
        // the caret/click geometry below collapses (byte 1 at x=28.9, right
        // edge picking byte 3). Assert observable geometry only.
        let txt = "hello world foo\n  indented words here   \n";
        let (txt_shaping, txt_runs) = shape_like_editor(&mut fs, txt, &[], None);
        assert!(matches!(txt_shaping, Shaping::Advanced), "plain editor text must not select Shaping::Basic");
        for (line, len) in [(0usize, 15usize), (1, 24)] {
            assert_rows_geometry(&txt_runs, line, &format!("txt line{line}"), txt, false);
            assert_eq!(txt_runs.iter().filter(|r| r.line_i == line).last().unwrap().end, len, "txt line {line}: laid-out end");
            let x = |b: usize| GpuState::find_visual_cursor(&txt_runs, line, b).unwrap().1;
            // Right / Shift+Right: every single-byte column step is exactly one
            // monospace advance (monospace font; spaces included).
            let col = x(1) - x(0);
            assert!(col > 0.0);
            for b in 0..len {
                assert!(((x(b + 1) - x(b)) - col).abs() <= 1e-3, "txt line {line}: byte {b} column width not one advance ({} -> {})", x(b), x(b + 1));
            }
            // EOL: click past the last glyph resolves to the true line end
            // including trailing spaces on line 1.
            let idx: Vec<usize> = txt_runs.iter().enumerate().filter(|(_, r)| r.line_i == line).map(|(i, _)| i).collect();
            let last_i = *idx.last().unwrap();
            let picked = GpuState::pick_byte_at_x(&txt_runs[last_i], 10_000.0, false);
            assert_eq!(picked, len, "txt line {line}: right-margin click must resolve to line end");
        }
        // Production default is word_wrap = true, so also shape the plain text
        // through the wrapping path and check rows still tile each line.
        let (_, txt_wrapped) = shape_like_editor(&mut fs, txt, &[], Some(120.0));
        assert_rows_geometry(&txt_wrapped, 0, "txt wrapped line0", txt, true);
        assert_rows_geometry(&txt_wrapped, 1, "txt wrapped line1", txt, true);

        let _ = std::fs::remove_dir_all(&syntax_dir);
    }

    // --- ed-16b2: sidebar context-menu content + name-prompt chrome ---

    #[test]
    fn test_sidebar_context_entries_matrix() {
        // A file row renames/deletes only: there is no folder to create in.
        assert_eq!(sidebar_context_entries(false, false), vec!["Rename...", "Delete..."]);
        // A plain folder owns the two New entries before Rename/Delete.
        assert_eq!(
            sidebar_context_entries(true, false),
            vec!["New File", "New Folder", "Rename...", "Delete..."]
        );
        // A project ROOT folder additionally leaves the project (Remove),
        // and the model still refuses to plan-delete it from disk.
        assert_eq!(
            sidebar_context_entries(true, true),
            vec!["New File", "New Folder", "Rename...", "Delete...", "Remove Folder"]
        );
        // Remove Folder is a workspace action, so it never shows on files
        // even if callers ever pass a weird (file, root) pair.
        assert!(!sidebar_context_entries(false, true).contains(&"Remove Folder"));
    }

    #[test]
    fn test_tree_prompt_header_and_titles() {
        assert_eq!(tree_prompt_header(TreeOp::NewFile, None), "New file name: ");
        assert_eq!(tree_prompt_header(TreeOp::NewFolder, None), "New folder name: ");
        // Rename quotes the old name so the prompt reads while prefilled text
        // is being edited.
        assert_eq!(tree_prompt_header(TreeOp::Rename, Some("old.rs")), r#"Rename "old.rs" to: "#);
        assert_eq!(tree_prompt_header(TreeOp::Rename, None), "Rename to: ");
        assert_eq!(tree_op_title(TreeOp::NewFile), "New File");
        assert_eq!(tree_op_title(TreeOp::NewFolder), "New Folder");
        assert_eq!(tree_op_title(TreeOp::Rename), "Rename");
    }
}


/// g-02 frame-time benchmark + legacy comparison (manual:
/// `cargo test --bin pyro g02_bench -- --ignored --nocapture`).
#[cfg(test)]
mod g02_bench {
    use super::*;
    use std::time::Instant;

    /// The pre-g-02 text pass, kept verbatim as the benchmark baseline: group
    /// same-colour cells into spans, shape each span with cosmic-text, draw the
    /// shaped run.
    fn legacy_paint_tui_text(
        frame: &mut [u32], bw: u32, bh: u32, s: f32, tx0: f32, ty0: f32, cell_w: f32, cell_h: f32,
        tui: &PopupTui, font_system: &mut FontSystem, swash_cache: &mut SwashCache,
        tui_buffer: &mut TextBuffer,
    ) {
        let tui_w = tui.cols as f32 * cell_w;
        let tui_h = tui.rows as f32 * cell_h;
        let wide = |c: char| crate::tui::is_wide_char(c);
        let tui_clip = ClipBounds {
            left: (tx0 * s) as i32, top: (ty0 * s) as i32,
            right: ((tx0 + tui_w) * s) as i32, bottom: ((ty0 + tui_h) * s) as i32,
        };
        for row in 0..tui.rows {
            let mut col = 0;
            while col < tui.cols {
                let cell = tui.cells[row * tui.cols + col];
                if cell.ch == ' ' || cell.ch == '\0' {
                    col += 1;
                    continue;
                }
                let start_col = col;
                let fg = cell.fg;
                let mut span = String::new();
                if wide(cell.ch) {
                    span.push(cell.ch);
                    col += 2;
                } else {
                    while col < tui.cols {
                        let c2 = tui.cells[row * tui.cols + col];
                        if c2.ch == '\0' || c2.fg != fg || wide(c2.ch) {
                            break;
                        }
                        if c2.ch == ' ' {
                            let next_same = tui.cells.get(row * tui.cols + col + 1)
                                .map_or(false, |n| n.ch != ' ' && n.ch != '\0' && n.fg == fg && !wide(n.ch));
                            if !next_same {
                                break;
                            }
                        }
                        span.push(c2.ch);
                        col += 1;
                    }
                }
                let rgb = fg.rgb();
                tui_buffer.set_size(font_system, Some(tui_w), Some(cell_h));
                tui_buffer.set_text(
                    font_system, &span, Attrs::new().family(Family::Name("Fira Code")), Shaping::Advanced,
                );
                tui_buffer.shape_until_scroll(font_system, false);
                draw_text_buffer(
                    frame, bw, bh, font_system, swash_cache, tui_buffer,
                    (tx0 + start_col as f32 * cell_w) * s, (ty0 + row as f32 * cell_h + 1.0) * s, s,
                    TextColor::rgb(rgb[0], rgb[1], rgb[2]), tui_clip,
                );
            }
        }
    }

    /// Font stack without a window: bundled fonts (+ one OS CJK face when
    /// present, so wide-char fallback is exercised).
    pub(super) struct Rig {
        pub(super) fs: FontSystem,
        pub(super) swash: SwashCache,
        pub(super) buf: TextBuffer,
        pub(super) cache: GlyphCache,
    }

    impl Rig {
        pub(super) fn new() -> Self {
            let mut db = fontdb::Database::new();
            db.load_font_data(include_bytes!("../assets/fonts/FiraCode-Regular.ttf").to_vec());
            db.load_font_data(include_bytes!("../assets/fonts/Hack-Regular.ttf").to_vec());
            db.load_font_data(include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf").to_vec());
            db.set_monospace_family("JetBrains Mono");
            for p in [
                "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
                "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
                "/System/Library/Fonts/AppleSDGothicNeo.ttc",
                r"C:\Windows\Fonts\malgun.ttf",
            ] {
                if Path::new(p).exists() {
                    let _ = db.load_font_file(p);
                    break;
                }
            }
            let mut fs = FontSystem::new_with_locale_and_db("en-US".to_string(), db);
            let buf = TextBuffer::new(&mut fs, Metrics::new(14.0, 20.0));
            Self { fs, swash: SwashCache::new(), buf, cache: GlyphCache::new(TUI_FONT_FAMILY) }
        }
    }

    /// Cells that each start their own legacy span (colour alternates per
    /// cell, wide chars are always their own span) must come out
    /// pixel-identical from the glyph cache: same origin, same sub-pixel bin,
    /// same swash raster, same blend - at both DPI scales.
    #[test]
    fn glyph_cache_matches_legacy_pixels_for_single_cell_spans() {
        let mut rig = Rig::new();
        let (cols, rows) = (60usize, 6usize);
        let mut tui = PopupTui::new();
        tui.open(cols, rows, false, "eq".into(), None);
        tui.clear(7, 1);
        let text = [
            "AaBbCcDdEeFfGgHhIiJjKkLlMmNnOoPpQqRrSsTtUuVvWwXxYyZz0123456789",
            "{}[]()<>+-*/=!?;:,._~^|\\@#$%&'\"`iIlL1| oO0 ─│┌┐└┘├┤┬┴┼ ░▒▓█",
            "한글 가나다 日本語 漢字 カタカナ 中文 mixed a한b漢c Ａ Ｂ",
        ];
        for (r, line) in text.iter().enumerate() {
            let mut x = 0;
            for (i, ch) in line.chars().enumerate() {
                if x >= cols { break; }
                let fg: u8 = if i % 2 == 0 { 7 } else { 11 };
                let mut b = [0u8; 4];
                tui.print(x, r, ch.encode_utf8(&mut b), fg, 1u8);
                x += crate::glyph_cache::cell_span(ch);
            }
        }
        for &s in &[1.0f32, 1.5, 2.0] {
            let (cw, ch) = (8.4f32, 20.0f32);
            let bw = ((cols as f32 * cw + 16.0) * s) as u32;
            let bh = ((rows as f32 * ch + 16.0) * s) as u32;
            let mut a = vec![0u32; (bw * bh) as usize];
            let mut b = a.clone();
            paint_tui_cells(&mut a, bw, bh, s, 8.0, 8.0, cw, ch, &tui);
            b.copy_from_slice(&a);
            legacy_paint_tui_text(&mut a, bw, bh, s, 8.0, 8.0, cw, ch, &tui, &mut rig.fs, &mut rig.swash, &mut rig.buf);
            paint_tui_text(&mut b, bw, bh, s, 8.0, 8.0, cw, ch, &tui, &mut rig.fs, &mut rig.swash, &mut rig.buf, &mut rig.cache);
            let diff = a.iter().zip(&b).filter(|(x, y)| x != y).count();
            assert!(a.iter().any(|&p| p != a[0]), "legacy drew something");
            assert_eq!(diff, 0, "scale {s}: {diff} differing pixels between legacy and glyph cache");
        }
    }

    fn fixture(cols: usize, rows: usize) -> PopupTui {
        let mut t = PopupTui::new();
        t.open(cols, rows, false, "bench".into(), None);
        t.clear(7, 1);
        let lines = [
            "SYMBOL      PRICE      CHG     VOL     삼성전자 71,300 ▲ 1.2%   -> status: ok != fail",
            "AAPL      189.42    +1.07%  52.1M     日本語テスト 漢字 한글 가나다라마바사 ─│┌┐└┘",
            "The quick brown fox jumps over the lazy dog 0123456789 {}[]() <= >= && ||",
        ];
        for r in 0..rows {
            let line = lines[r % lines.len()];
            let mut x = 0;
            for (i, word) in line.split_inclusive(' ').enumerate() {
                let fg: tui::TuiColor = match (i + r) % 4 {
                    0 => 7u8.into(), 1 => 11u8.into(), 2 => tui::TuiColor::Rgb([86, 211, 100]),
                    _ => tui::TuiColor::Rgb([248, 81, 73]),
                };
                if x + 1 >= cols { break; }
                t.print(x, r, word, fg, 1u8);
                x += word.chars().map(|c| crate::tui::is_wide_char(c) as usize + 1).sum::<usize>();
            }
        }
        t
    }

    fn stats(mut v: Vec<f64>) -> (f64, f64) {
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        (v[v.len() / 2], v[(v.len() * 95 / 100).min(v.len() - 1)])
    }

    #[test]
    #[ignore]
    fn g02_bench() {
        let mut gpu = Rig::new();
        let iters = 200;
        for &(cols, rows) in &[(80usize, 24usize), (200, 60)] {
            for &s in &[1.0f32, 2.0] {
                let tui = fixture(cols, rows);
                let (cw, ch) = (8.4f32, 20.0f32);
                let bw = ((cols as f32 * cw + 16.0) * s) as u32;
                let bh = ((rows as f32 * ch + 16.0) * s) as u32;
                let mut frame = vec![0u32; bw as usize * bh as usize];
                let (mut old_text, mut new_text, mut old_full, mut new_full) = (vec![], vec![], vec![], vec![]);
                // warm-up (fills the glyph cache; the cache is warm in steady state)
                for _ in 0..3 {
                    render_tui_to_frame(&mut frame, bw, bh, s, 8.0, 8.0, cw, ch, &tui,
                        &mut gpu.fs, &mut gpu.swash, &mut gpu.buf, &mut gpu.cache);
                }
                for _ in 0..iters {
                    let t = Instant::now();
                    legacy_paint_tui_text(&mut frame, bw, bh, s, 8.0, 8.0, cw, ch, &tui,
                        &mut gpu.fs, &mut gpu.swash, &mut gpu.buf);
                    old_text.push(t.elapsed().as_secs_f64() * 1e3);
                    let t = Instant::now();
                    paint_tui_text(&mut frame, bw, bh, s, 8.0, 8.0, cw, ch, &tui,
                        &mut gpu.fs, &mut gpu.swash, &mut gpu.buf, &mut gpu.cache);
                    new_text.push(t.elapsed().as_secs_f64() * 1e3);
                    let t = Instant::now();
                    paint_tui_cells(&mut frame, bw, bh, s, 8.0, 8.0, cw, ch, &tui);
                    legacy_paint_tui_text(&mut frame, bw, bh, s, 8.0, 8.0, cw, ch, &tui,
                        &mut gpu.fs, &mut gpu.swash, &mut gpu.buf);
                    old_full.push(t.elapsed().as_secs_f64() * 1e3);
                    let t = Instant::now();
                    render_tui_to_frame(&mut frame, bw, bh, s, 8.0, 8.0, cw, ch, &tui,
                        &mut gpu.fs, &mut gpu.swash, &mut gpu.buf, &mut gpu.cache);
                    new_full.push(t.elapsed().as_secs_f64() * 1e3);
                }
                let (a, b) = stats(old_text);
                let (c, d) = stats(new_text);
                let (e, f) = stats(old_full);
                let (g, h) = stats(new_full);
                println!(
                    "G02BENCH {cols}x{rows} scale {s}: text-pass before med {a:.3} p95 {b:.3} ms | after med {c:.3} p95 {d:.3} ms | FRAME before med {e:.3} p95 {f:.3} ms | after med {g:.3} p95 {h:.3} ms | speedup(frame) {:.1}x  cache {} glyphs {} KiB",
                    e / g, gpu.cache.len(), gpu.cache.bytes() / 1024
                );
            }
        }
        let t = Instant::now();
        let mut cold_gpu = Rig::new();
        let tui = fixture(80, 24);
        let (bw, bh) = (700u32, 500u32);
        let mut frame = vec![0u32; (bw * bh) as usize];
        let t0 = Instant::now();
        render_tui_to_frame(&mut frame, bw, bh, 1.0, 8.0, 8.0, 8.4, 20.0, &tui,
            &mut cold_gpu.fs, &mut cold_gpu.swash, &mut cold_gpu.buf, &mut cold_gpu.cache);
        println!("G02BENCH cold first frame 80x24 (cache empty): {:.3} ms (setup {:.1} ms), {} glyphs", t0.elapsed().as_secs_f64() * 1e3, t.elapsed().as_secs_f64() * 1e3, cold_gpu.cache.len());
    }
}

/// g-04: pixel layer through the REAL paint passes (Popup TUI + Workarea
/// TUI) and a frame-time bench for chart-like command lists.
#[cfg(test)]
mod g04_px {
    use super::g02_bench::Rig;
    use super::*;
    use crate::tui::{PxCommand, TuiColor};
    use std::time::Instant;

    fn white() -> TuiColor {
        TuiColor::Rgb([255, 255, 255])
    }

    fn px(frame: &[u32], bw: u32, x: u32, y: u32) -> u32 {
        frame[(y * bw + x) as usize] & 0x00FF_FFFF
    }

    fn popup(cols: usize, rows: usize, cmds: Vec<PxCommand>) -> PopupTui {
        let mut t = PopupTui::new();
        t.open(cols, rows, false, "g04".into(), None);
        t.clear(7, 1);
        t.px_cmds = cmds;
        t
    }

    fn render_popup(tui: &PopupTui, s: f32, rig: &mut Rig, bw: u32, bh: u32) -> Vec<u32> {
        let mut frame = vec![0x00_0A_0B_0Cu32; (bw * bh) as usize];
        render_tui_to_frame(
            &mut frame, bw, bh, s, 8.0, 8.0, 8.4, 20.0, tui,
            &mut rig.fs, &mut rig.swash, &mut rig.buf, &mut rig.cache,
        );
        frame
    }

    #[test]
    fn g04_popup_draws_shapes_clipped_to_the_tui_rect_at_both_scales() {
        let mut rig = Rig::new();
        for s in [1.0f32, 2.0] {
            let (bw, bh) = ((400.0 * s) as u32, (300.0 * s) as u32);
            // 20 cols x 10 rows = 168 x 200 logical px; the rect overshoots both edges.
            let tui = popup(20, 10, vec![PxCommand::FillRect { x: 70.0, y: 60.0, w: 500.0, h: 500.0, color: white() }]);
            let frame = render_popup(&tui, s, &mut rig, bw, bh);
            // TUI origin (8,8): logical px (75,70) is inside, (84+8+1, ..) is outside.
            let inside = px(&frame, bw, ((8.0 + 80.0) * s) as u32, ((8.0 + 70.0) * s) as u32);
            assert_eq!(inside, 0x00FF_FFFF, "scale {s}: inside the TUI rect");
            let right_out = px(&frame, bw, ((8.0 + 168.0 + 3.0) * s) as u32, ((8.0 + 70.0) * s) as u32);
            assert_ne!(right_out, 0x00FF_FFFF, "scale {s}: clipped at the right edge");
            let bottom_out = px(&frame, bw, ((8.0 + 80.0) * s) as u32, ((8.0 + 200.0 + 3.0) * s) as u32);
            assert_ne!(bottom_out, 0x00FF_FFFF, "scale {s}: clipped at the bottom edge");
            let left_of = px(&frame, bw, ((8.0 + 60.0) * s) as u32, ((8.0 + 70.0) * s) as u32);
            assert_ne!(left_of, 0x00FF_FFFF, "scale {s}: the rect starts at x=70");
        }
    }

    #[test]
    fn g04_popup_alpha_blends_over_cells_and_empty_list_changes_nothing() {
        let mut rig = Rig::new();
        let (bw, bh) = (300u32, 260u32);
        let base = popup(20, 10, vec![]);
        let plain = render_popup(&base, 1.0, &mut rig, bw, bh);
        let half = popup(
            20, 10,
            vec![PxCommand::FillRect { x: 2.0, y: 2.0, w: 30.0, h: 30.0, color: TuiColor::Rgba([255, 255, 255, 128]) }],
        );
        let blended = render_popup(&half, 1.0, &mut rig, bw, bh);
        let (p, b) = (px(&plain, bw, 8 + 20, 8 + 20), px(&blended, bw, 8 + 20, 8 + 20));
        assert_ne!(p, b);
        let ch = |v: u32, sh: u32| ((v >> sh) & 0xFF) as i32;
        for sh in [16, 8, 0] {
            let want = (ch(p, sh) + 255) / 2;
            assert!((ch(b, sh) - want).abs() <= 2, "channel {sh}: {} vs {want}", ch(b, sh));
        }
        // Pixels outside the shape equal the no-pixel-layer render.
        assert_eq!(px(&plain, bw, 8 + 60, 8 + 60), px(&blended, bw, 8 + 60, 8 + 60));
        // Empty list == identical frames (the pass is a no-op).
        let again = render_popup(&base, 1.0, &mut rig, bw, bh);
        assert_eq!(plain, again);
    }

    #[test]
    fn g04_popup_text_prim_and_shapes_keep_command_order() {
        let mut rig = Rig::new();
        let (bw, bh) = (300u32, 260u32);
        // A big blue rect painted AFTER the text must cover the text pixels.
        let tui = popup(20, 10, vec![
            PxCommand::Text { x: 4.0, y: 4.0, text: "HELLO".into(), size: 24.0, color: white() },
            PxCommand::FillRect { x: 0.0, y: 0.0, w: 80.0, h: 40.0, color: TuiColor::Rgb([0, 0, 255]) },
        ]);
        let frame = render_popup(&tui, 1.0, &mut rig, bw, bh);
        for y in 8..48u32 {
            for x in 8..88u32 {
                assert_eq!(px(&frame, bw, x, y), 0x0000_00FF, "({x},{y}) rect hides earlier text");
            }
        }
        // Reverse order: the text shows over the rect.
        let tui = popup(20, 10, vec![
            PxCommand::FillRect { x: 0.0, y: 0.0, w: 80.0, h: 40.0, color: TuiColor::Rgb([0, 0, 255]) },
            PxCommand::Text { x: 4.0, y: 4.0, text: "HELLO".into(), size: 24.0, color: white() },
        ]);
        let frame = render_popup(&tui, 1.0, &mut rig, bw, bh);
        let lit = (8..48u32).flat_map(|y| (8..88u32).map(move |x| (x, y)))
            .filter(|&(x, y)| px(&frame, bw, x, y) != 0x0000_00FF)
            .count();
        assert!(lit > 40, "text pixels survive on top of the rect ({lit})");
    }

    fn workarea_frame(term: &TerminalSession, s: f32, rig: &mut Rig, bw: u32, bh: u32) -> Vec<u32> {
        let mut frame = vec![0x00_0A_0B_0Cu32; (bw * bh) as usize];
        let theme = theme::UiTheme::default();
        let (tw, th) = (term.cols as f32 * 8.4, term.rows as f32 * 20.0);
        render_terminal_to_frame(
            &mut frame, bw, bh, s, 20.0, 10.0, tw, th, term, &theme,
            &mut rig.fs, &mut rig.swash, &mut rig.buf, &mut rig.cache, "",
        );
        frame
    }

    #[test]
    fn g04_workarea_tui_renders_the_pixel_layer_and_clips_to_its_grid() {
        let mut rig = Rig::new();
        for s in [1.0f32, 2.0] {
            let (bw, bh) = ((600.0 * s) as u32, (300.0 * s) as u32);
            let mut term = TerminalSession::new(1, "wa", 40, 10);
            let none = workarea_frame(&term, s, &mut rig, bw, bh);
            term.px_cmds = vec![
                PxCommand::FillRect { x: 10.0, y: 10.0, w: 4000.0, h: 40.0, color: white() },
                PxCommand::FillRoundRect { x: 20.0, y: 80.0, w: 60.0, h: 30.0, radius: 8.0, color: TuiColor::Rgb([255, 0, 0]) },
            ];
            let frame = workarea_frame(&term, s, &mut rig, bw, bh);
            // grid origin (20,10): rect interior at logical (20+30, 10+30)
            assert_eq!(px(&frame, bw, (50.0 * s) as u32, (40.0 * s) as u32), 0x00FF_FFFF, "scale {s}");
            // grid is 40*8.4 = 336 wide -> x = 20+336 = 356 is the clip edge
            assert_ne!(px(&frame, bw, (360.0 * s) as u32, (40.0 * s) as u32), 0x00FF_FFFF, "clipped right");
            assert_eq!(px(&frame, bw, (340.0 * s) as u32, (40.0 * s) as u32), 0x00FF_FFFF, "up to the edge");
            // rounded corner: the very corner pixel stays background, the center is red
            let red = px(&frame, bw, (20.0 + 50.0) as u32 * s as u32, ((10.0 + 95.0) * s) as u32);
            assert_eq!(red, 0x00FF_0000);
            let corner = px(&frame, bw, ((20.0 + 20.0) * s) as u32, ((10.0 + 80.0) * s) as u32);
            assert_eq!(corner, px(&none, bw, ((20.0 + 20.0) * s) as u32, ((10.0 + 80.0) * s) as u32), "AA round corner leaves the extreme corner");
        }
    }

    /// Chart-like list: 2 polylines x 200 pts + 60 bars + gridlines + labels-free.
    fn chart_cmds(w: f32, h: f32) -> Vec<PxCommand> {
        let mut v = Vec::new();
        for i in 0..8 {
            let y = h * (i as f32 + 1.0) / 9.0;
            v.push(PxCommand::Line { x1: 0.0, y1: y, x2: w, y2: y, color: TuiColor::Rgba([255, 255, 255, 40]) });
        }
        for b in 0..60 {
            let bw = w / 60.0;
            let bh = 10.0 + ((b * 37) % 50) as f32;
            v.push(PxCommand::FillRect { x: b as f32 * bw + 1.0, y: h - bh, w: bw - 2.0, h: bh, color: TuiColor::Rgba([86, 211, 100, 160]) });
        }
        for (k, col) in [[56u8, 139, 253], [248, 81, 73]].iter().enumerate() {
            let pts: Vec<(f32, f32)> = (0..200)
                .map(|i| {
                    let x = w * i as f32 / 199.0;
                    let y = h * 0.5 + (h * 0.3) * ((i as f32 * 0.07 + k as f32).sin());
                    (x, y)
                })
                .collect();
            v.push(PxCommand::Poly { pts, closed: false, width: 1.5, color: TuiColor::Rgb(*col) });
        }
        v
    }

    /// Where the pixel-layer time goes (layout / per-kind raster / composite).
    #[test]
    #[ignore]
    fn g04_bench_split() {
        use crate::tui::PxPrim;
        for &s in &[1.0f32, 2.0] {
            let (tw, th) = (120.0 * 8.4, 36.0 * 20.0);
            let cmds = chart_cmds(tw, th);
            let (pw, ph) = ((tw * s) as u32, (th * s) as u32);
            let mut pm = tiny_skia::Pixmap::new(pw, ph).unwrap();
            let mut frame = vec![0u32; (pw * ph) as usize];
            let tf = tiny_skia::Transform::identity();
            let n = 100;
            let t = Instant::now();
            let mut prims = vec![];
            for _ in 0..n {
                prims = crate::tui::layout_px_cmds(&cmds, tw, th, s);
            }
            let layout = t.elapsed().as_secs_f64() * 1e3 / n as f64;
            let (mut lines, mut bars, mut polys) = (0.0, 0.0, 0.0);
            for _ in 0..n {
                for p in &prims {
                    let t = Instant::now();
                    crate::pixel_layer::draw_prim(&mut pm, p, tf);
                    let d = t.elapsed().as_secs_f64() * 1e3;
                    match p {
                        PxPrim::Stroke { shape: crate::tui::PxShape::Poly { pts, .. }, .. } if pts.len() > 2 => polys += d,
                        PxPrim::Stroke { .. } => lines += d,
                        _ => bars += d,
                    }
                }
                pm.fill(tiny_skia::Color::TRANSPARENT);
            }
            let t = Instant::now();
            for _ in 0..n {
                crate::pixel_layer::composite_pixmap(&mut frame, pw, &pm, 0, 0);
            }
            let comp = t.elapsed().as_secs_f64() * 1e3 / n as f64;
            let t = Instant::now();
            for _ in 0..n {
                pm.fill(tiny_skia::Color::TRANSPARENT);
            }
            let clr = t.elapsed().as_secs_f64() * 1e3 / n as f64;
            println!(
                "G04SPLIT scale {s}: layout {layout:.3} ms | raster: gridlines {:.3} bars {:.3} polylines {:.3} | composite(empty-ish) {comp:.3} | pixmap clear {clr:.3}",
                lines / n as f64, bars / n as f64, polys / n as f64
            );
        }
    }

    #[test]
    #[ignore]
    fn g04_bench() {
        let mut rig = Rig::new();
        for &s in &[1.0f32, 2.0] {
            let (cols, rows) = (120usize, 36usize);
            let (tw, th) = (cols as f32 * 8.4, rows as f32 * 20.0);
            let tui = popup(cols, rows, chart_cmds(tw, th));
            let (bw, bh) = (((tw + 16.0) * s) as u32, ((th + 16.0) * s) as u32);
            let mut frame = vec![0u32; (bw * bh) as usize];
            let empty = popup(cols, rows, vec![]);
            let (mut with, mut without, mut layer_only) = (vec![], vec![], vec![]);
            for _ in 0..3 {
                render_tui_to_frame(&mut frame, bw, bh, s, 8.0, 8.0, 8.4, 20.0, &tui, &mut rig.fs, &mut rig.swash, &mut rig.buf, &mut rig.cache);
            }
            for _ in 0..200 {
                let t = Instant::now();
                render_tui_to_frame(&mut frame, bw, bh, s, 8.0, 8.0, 8.4, 20.0, &empty, &mut rig.fs, &mut rig.swash, &mut rig.buf, &mut rig.cache);
                without.push(t.elapsed().as_secs_f64() * 1e3);
                let t = Instant::now();
                render_tui_to_frame(&mut frame, bw, bh, s, 8.0, 8.0, 8.4, 20.0, &tui, &mut rig.fs, &mut rig.swash, &mut rig.buf, &mut rig.cache);
                with.push(t.elapsed().as_secs_f64() * 1e3);
                let t = Instant::now();
                paint_tui_pixel_layer(&mut frame, bw, bh, s, 8.0, 8.0, 8.4, 20.0, &tui, &mut rig.fs, &mut rig.swash, &mut rig.buf);
                layer_only.push(t.elapsed().as_secs_f64() * 1e3);
            }
            let med = |mut v: Vec<f64>| {
                v.sort_by(|a, b| a.partial_cmp(b).unwrap());
                (v[v.len() / 2], v[v.len() * 95 / 100])
            };
            let (a, ap) = med(without);
            let (b, bp) = med(with);
            let (c, cp) = med(layer_only);
            println!(
                "G04BENCH {cols}x{rows} cells, frame {bw}x{bh}, scale {s}, {} cmds: pixel layer alone med {c:.3} p95 {cp:.3} ms | full frame empty-list med {a:.3} p95 {ap:.3} | full frame with chart med {b:.3} p95 {bp:.3} ms",
                tui.px_cmds.len()
            );
        }
    }

    #[test]
    fn test_request_quit_reentry_while_workspace_borrowed_defers_without_panic() {
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let mut pending_quit = false;

        // Simulate Win32 CallWindowProcW re-entering request_quit while workspace is mutably borrowed.
        {
            let mut guard = ws.borrow_mut();
            if let Some(b) = guard.active_buffer_mut() {
                b.dirty = true;
            }
            let step = plan_quit_step(&ws, &mut pending_quit);
            assert_eq!(step, QuitStep::Deferred);
            assert!(pending_quit);
        }

        // Once the outer borrow drops, retrying quit sees the dirty buffer cleanly.
        pending_quit = false;
        match plan_quit_step(&ws, &mut pending_quit) {
            QuitStep::PromptDirty { tab_idx: 0, .. } => assert!(!pending_quit),
            other => panic!("expected PromptDirty after borrow released, got {other:?}"),
        }

        // Clean workspace exits normally.
        ws.borrow_mut().active_buffer_mut().unwrap().dirty = false;
        assert_eq!(plan_quit_step(&ws, &mut pending_quit), QuitStep::ExitNow);
        assert!(!pending_quit);
    }

    #[test]
    fn m2_build_package_install_items_badges_and_sorts_installed_last() {
        let pkg = |name: &str, ver: &str| crate::package_mgr::IndexPackage {
            name: name.to_string(),
            version: ver.to_string(),
            description: format!("{name} desc"),
            author: "author".to_string(),
            repo: "example/pkg".to_string(),
            tag: format!("v{ver}"),
            tarball_url: "https://example.com/a.tar.gz".to_string(),
            sha256: "0".repeat(64),
            pak_url: None,
            pak_sha256: None,
            paks: Vec::new(),
            min_pyro: None,
            max_pyro: None,
            vm: "lua".to_string(),
            permissions: Vec::new(),
            tags: Vec::new(),
            channel: "official".to_string(),
            dependencies: std::collections::BTreeMap::new(),
        };
        let packages = vec![
            pkg("alpha", "1.0.0"),
            pkg("beta", "2.0.0"),
            pkg("gamma", "1.2.0"),
            pkg("delta", "0.5.0"),
        ];
        let mut lock = std::collections::HashMap::new();
        lock.insert("alpha".to_string(), "1.0.0".to_string());
        lock.insert("gamma".to_string(), "1.1.0".to_string());

        let items = build_package_install_items(packages, &lock, "0.8.0");
        let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        // Uninstalled first (preserving order), installed at bottom (preserving order).
        assert_eq!(ids, vec!["beta", "delta", "alpha", "gamma"]);
        assert!(!items[0].label.contains("[installed"));
        assert!(!items[1].label.contains("[installed"));
        assert!(items[2].label.ends_with(" [installed v1.0.0]"));
        assert!(items[3].label.ends_with(" [installed v1.1.0]"));
    }

    #[test]
    fn m2_format_plugin_command_label_variants() {
        assert_eq!(
            format_plugin_command_label("foo:run", "Run Foo", "foo"),
            "Plugin: foo:run  —  Run Foo  [foo]"
        );
        assert_eq!(
            format_plugin_command_label("foo:run", "", "foo"),
            "Plugin: foo:run  [foo]"
        );
        assert_eq!(
            format_plugin_command_label("legacy:run", "Legacy", ""),
            "Plugin: legacy:run  —  Legacy"
        );
        assert_eq!(
            format_plugin_command_label("legacy:run", "", ""),
            "Plugin: legacy:run"
        );
    }

    #[test]
    fn m2_open_plugin_and_command_filtering_helpers() {
        use crate::plugin_manifest::{ManifestPermissions, PluginOrigin};
        let summary = vec![
            ("zeta".into(), "0.1.0".into(), PluginOrigin::Installed, false, ManifestPermissions::default()),
            ("alpha".into(), "1.0.0".into(), PluginOrigin::Builtin, true, ManifestPermissions::default()),
            ("mid".into(), "0.2.0".into(), PluginOrigin::Local, false, ManifestPermissions::default()),
        ];
        let plugins = build_open_plugin_items(summary);
        let ids: Vec<&str> = plugins.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["alpha", "mid", "zeta"]);
        assert_eq!(plugins[0].label, "alpha  (v1.0.0, builtin)");
        assert_eq!(plugins[1].label, "mid  (v0.2.0, local)");
        assert_eq!(plugins[2].label, "zeta  (v0.1.0, installed)");

        let cmds = vec![
            ("alpha:one".into(), "One".into(), "alpha".into()),
            ("alpha:two".into(), "".into(), "alpha".into()),
            ("zeta:run".into(), "Run Zeta".into(), "zeta".into()),
        ];
        let alpha_cmds = build_plugin_commands_for_plugin(&cmds, "alpha");
        assert_eq!(alpha_cmds.len(), 2);
        assert_eq!(alpha_cmds[0].id, "alpha:one");
        assert_eq!(alpha_cmds[0].label, "alpha:one — One");
        assert_eq!(alpha_cmds[1].id, "alpha:two");
        assert_eq!(alpha_cmds[1].label, "alpha:two");

        let zeta_cmds = build_plugin_commands_for_plugin(&cmds, "zeta");
        assert_eq!(zeta_cmds.len(), 1);
        assert_eq!(zeta_cmds[0].id, "zeta:run");

        let empty_cmds = build_plugin_commands_for_plugin(&cmds, "mid");
        assert!(empty_cmds.is_empty());
    }

    #[test]
    fn test_dropdown_buffers_reset_size_and_wrap_after_modal_shrink() {
        let mut db = fontdb::Database::new();
        db.load_font_data(include_bytes!("../assets/fonts/FiraCode-Regular.ttf").to_vec());
        db.load_font_data(include_bytes!("../assets/fonts/Hack-Regular.ttf").to_vec());
        db.load_font_data(include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf").to_vec());
        db.set_monospace_family("JetBrains Mono");
        let mut font_system = FontSystem::new_with_locale_and_db("en-US".to_string(), db);

        // Simulate modal button shrinking shared dropdown_buffers slots (e.g., OK=76px, Later=72px).
        let mut buf_toggle = TextBuffer::new(&mut font_system, Metrics::new(14.0, 20.0));
        prepare_single_line_buffer(&mut buf_toggle, &mut font_system, 76.0, 28.0, "OK");
        let mut buf_check = TextBuffer::new(&mut font_system, Metrics::new(14.0, 20.0));
        prepare_single_line_buffer(&mut buf_check, &mut font_system, 72.0, 28.0, "Later");

        // Reopen Help menu labels on the same buffers.
        prepare_single_line_buffer(
            &mut buf_toggle,
            &mut font_system,
            DROPDOWN_WIDTH - 16.0,
            DROPDOWN_ITEM_HEIGHT,
            "Toggle Menu Bar",
        );
        prepare_single_line_buffer(
            &mut buf_check,
            &mut font_system,
            DROPDOWN_WIDTH - 16.0,
            DROPDOWN_ITEM_HEIGHT,
            "Check for Updates...",
        );

        let toggle_runs: Vec<_> = buf_toggle.layout_runs().collect();
        let check_runs: Vec<_> = buf_check.layout_runs().collect();
        assert_eq!(toggle_runs.len(), 1, "Toggle Menu Bar must stay on 1 line");
        assert_eq!(check_runs.len(), 1, "Check for Updates... must stay on 1 line");
        assert_eq!(toggle_runs[0].text, "Toggle Menu Bar");
        assert_eq!(check_runs[0].text, "Check for Updates...");

        // Every menu label across all TOP_MENUS must fit on 1 line inside DROPDOWN_WIDTH - 16.0
        // (and within the clip padding DROPDOWN_WIDTH - 20.0).
        let usable_w = DROPDOWN_WIDTH - 20.0;
        let mut probe = TextBuffer::new(&mut font_system, Metrics::new(14.0, 20.0));
        for menu in TOP_MENUS {
            for item in menu.items {
                prepare_single_line_buffer(
                    &mut probe,
                    &mut font_system,
                    DROPDOWN_WIDTH - 16.0,
                    DROPDOWN_ITEM_HEIGHT,
                    item.label,
                );
                let runs: Vec<_> = probe.layout_runs().collect();
                assert_eq!(
                    runs.len(),
                    1,
                    "Menu item {:?} in {:?} wrapped to {} lines",
                    item.label,
                    menu.title,
                    runs.len()
                );
                let line_w = runs[0].line_w;
                assert!(
                    line_w <= usable_w,
                    "Menu item {:?} in {:?} width {:.1}px exceeds usable DROPDOWN_WIDTH {:.1}px",
                    item.label,
                    menu.title,
                    line_w,
                    usable_w
                );
            }
        }

        // Verify Tools menu contains Plugin: Refresh Index and Plugin: Update wired to the right actions.
        let tools = TOP_MENUS.iter().find(|m| m.title == "Tools").expect("Tools menu missing");
        let refresh = tools.items.iter().find(|it| it.label == "Plugin: Refresh Index");
        let update = tools.items.iter().find(|it| it.label == "Plugin: Update");
        assert_eq!(refresh.map(|it| it.action), Some(MenuAction::PackageRefreshIndex));
        assert_eq!(update.map(|it| it.action), Some(MenuAction::PackageUpdatePlugins));
    }

    #[cfg(feature = "shot")]
    fn make_zorder_test_app() -> (PyroApp, usize) {
        let mut app = PyroApp::new(None, None, None);
        app.gpu = Some(GpuState::new_headless(1280, 720, 1.0));
        app.config.borrow_mut().show_menu_bar = true;
        app.config.borrow_mut().show_sidebar = false;
        let id: usize = app
            .lua_vm
            .lua
            .load(
                r#"
                local id = pyro.term.create({ title = "GameTUI", cols = 100, rows = 28 })
                pyro.term.clear(id)
                local e = string.char(27)
                local border = "+" .. string.rep("-", 94) .. "+"
                pyro.term.write(id, e .. "[1;36m" .. border .. e .. "[0m\r\n")
                pyro.term.write(id, e .. "[1;33m|  ACTIVE WORKAREA TUI GAME GRID (hover + click subscribed via pyro.term.on_mouse)            |" .. e .. "[0m\r\n")
                pyro.term.write(id, e .. "[1;32m|  Help > Check for Updates... overlaps right here (rows 2..6, cols 49..82)                    |" .. e .. "[0m\r\n")
                pyro.term.write(id, e .. "[1;37m|  Expected: clicks & hovers on the menu go to UI; plugin receives 0 callbacks.                |" .. e .. "[0m\r\n")
                for r = 1, 18 do
                    pyro.term.write(id, e .. "[34m|  [cell grid row " .. string.format("%02d", r) .. "]  . . . . . . . . . . . . . . . . . . . . . . . . . . . . . . . . . .  |" .. e .. "[0m\r\n")
                end
                pyro.term.write(id, e .. "[1;36m" .. border .. e .. "[0m\r\n")
                _zorder_evs = {}
                pyro.term.on_mouse(id, function(ev)
                    table.insert(_zorder_evs, ev.type .. ":" .. tostring(ev.col) .. "," .. tostring(ev.row))
                end, { hover = true })
                return id
                "#,
            )
            .eval()
            .expect("create Workarea TUI tab");
        app.flush_lua_effects();
        assert_eq!(app.workspace.borrow().active_terminal_tab_id(), Some(id));
        (app, id)
    }

    #[cfg(feature = "shot")]
    fn zorder_events(app: &PyroApp) -> Vec<String> {
        app.lua_vm
            .lua
            .load("return _zorder_evs")
            .eval()
            .expect("read _zorder_evs")
    }

    #[cfg(feature = "shot")]
    fn clear_zorder_events(app: &PyroApp) {
        app.lua_vm
            .lua
            .load("_zorder_evs = {}")
            .exec()
            .expect("clear _zorder_evs");
    }

    #[cfg(feature = "shot")]
    fn synthetic_move(x: f64, y: f64) -> WindowEvent {
        WindowEvent::CursorMoved {
            device_id: winit::event::DeviceId::dummy(),
            position: winit::dpi::PhysicalPosition::new(x, y),
        }
    }

    #[cfg(feature = "shot")]
    fn synthetic_button(button: MouseButton, state: ElementState) -> WindowEvent {
        WindowEvent::MouseInput {
            device_id: winit::event::DeviceId::dummy(),
            state,
            button,
        }
    }

    #[cfg(feature = "shot")]
    fn synthetic_wheel(dy: f32) -> WindowEvent {
        WindowEvent::MouseWheel {
            device_id: winit::event::DeviceId::dummy(),
            delta: MouseScrollDelta::LineDelta(0.0, dy),
            phase: winit::event::TouchPhase::Moved,
        }
    }

    #[cfg(feature = "shot")]
    fn reset_overlays(app: &mut PyroApp) {
        app.open_menu = None;
        app.collapsed_menu_open = false;
        app.plugins_submenu_open = false;
        app.hover_dropdown = None;
        app.hover_submenu = None;
        app.context_menu = None;
        app.tab_fm = None;
        app.editor_fm = None;
        app.modal = None;
        app.palette = None;
        app.search_bar = None;
        app.completion = None;
        app.tui.borrow_mut().close();
        app.config.borrow_mut().show_menu_bar = true;
        app.config.borrow_mut().show_sidebar = false;
        app.wa_mouse.reset();
        app.tui_mouse.reset();
    }

    #[cfg(feature = "shot")]
    #[test]
    fn zorder_all_overlays_block_workarea_mouse_and_hover() {
        let (mut app, _id) = make_zorder_test_app();
        let help_idx = TOP_MENUS.iter().position(|m| m.title == "Help").unwrap();
        let tools_idx = TOP_MENUS.iter().position(|m| m.title == "Tools").unwrap();

        // Overlapping point inside Workarea TUI grid AND under Help > Check for Updates...
        // Help dropdown: x=414..694, y=28..158; item 3 (Check for Updates...) is y=106..132.
        let hit_pos = (480.0_f64, 118.0_f64);
        // Outside-menu point inside Workarea TUI grid (would dismiss menu).
        let outside_pos = (760.0_f64, 300.0_f64);

        // Sanity: with NO overlay, the exact same route call delivers move + press + release + wheel.
        assert!(app.route_main_window_mouse_with_loop(&synthetic_move(hit_pos.0, hit_pos.1), None));
        assert!(app.route_main_window_mouse_with_loop(&synthetic_button(MouseButton::Left, ElementState::Pressed), None));
        assert!(app.route_main_window_mouse_with_loop(&synthetic_button(MouseButton::Left, ElementState::Released), None));
        assert!(app.route_main_window_mouse_with_loop(&synthetic_wheel(1.0), None));
        let baseline = zorder_events(&app);
        assert!(
            baseline.iter().any(|e| e.starts_with("move:"))
                && baseline.iter().any(|e| e.starts_with("press:"))
                && baseline.iter().any(|e| e.starts_with("release:"))
                && baseline.iter().any(|e| e.starts_with("wheel:")),
            "baseline without overlay must reach plugin: {baseline:?}"
        );

        let check_blocked = |app: &mut PyroApp, label: &str, expected: TopOverlay, inside: (f64, f64), outside: (f64, f64)| {
            app.wa_mouse.reset();
            clear_zorder_events(app);
            assert_eq!(app.top_overlay(), Some(expected), "{label}: wrong top_overlay()");
            // Move, press, release, wheel at overlapping coordinate -> 0 callbacks.
            assert!(!app.route_main_window_mouse_with_loop(&synthetic_move(inside.0, inside.1), None), "{label}: move inside must not route to plugin");
            assert!(!app.route_main_window_mouse_with_loop(&synthetic_button(MouseButton::Left, ElementState::Pressed), None), "{label}: press inside must not route to plugin");
            assert!(!app.route_main_window_mouse_with_loop(&synthetic_button(MouseButton::Left, ElementState::Released), None), "{label}: release inside must not route to plugin");
            assert!(!app.route_main_window_mouse_with_loop(&synthetic_wheel(1.0), None), "{label}: wheel inside must not route to plugin");
            // Outside click (menu dismissal) -> 0 callbacks.
            assert!(!app.route_main_window_mouse_with_loop(&synthetic_move(outside.0, outside.1), None), "{label}: move outside must not route to plugin");
            assert!(!app.route_main_window_mouse_with_loop(&synthetic_button(MouseButton::Left, ElementState::Pressed), None), "{label}: press outside must not route to plugin");
            assert!(!app.route_main_window_mouse_with_loop(&synthetic_button(MouseButton::Left, ElementState::Released), None), "{label}: release outside must not route to plugin");
            let evs = zorder_events(app);
            assert!(evs.is_empty(), "{label}: plugin must receive 0 callbacks while overlay is open, got {evs:?}");
        };

        // 1. OpenMenu (Help > Check for Updates...)
        reset_overlays(&mut app);
        app.open_menu = Some(help_idx);
        check_blocked(&mut app, "OpenMenu(Help)", TopOverlay::OpenMenu, hit_pos, outside_pos);

        // 2. OpenMenu with Plugins submenu open
        reset_overlays(&mut app);
        app.open_menu = Some(tools_idx);
        app.plugins_submenu_open = true;
        check_blocked(&mut app, "OpenMenu(Tools+PluginsSubmenu)", TopOverlay::OpenMenu, (650.0, 170.0), outside_pos);

        // 3. CollapsedMenu (menu bar hidden)
        reset_overlays(&mut app);
        app.config.borrow_mut().show_menu_bar = false;
        app.collapsed_menu_open = true;
        app.open_menu = Some(help_idx);
        check_blocked(&mut app, "CollapsedMenu", TopOverlay::CollapsedMenu, (180.0, 180.0), outside_pos);

        // 4. ContextMenu (sidebar context menu overlapping grid)
        reset_overlays(&mut app);
        app.context_menu = Some(SidebarContextMenu {
            x: 420.0,
            y: 100.0,
            target: PathBuf::from("/tmp"),
            entries: vec!["New File", "Rename"],
        });
        check_blocked(&mut app, "ContextMenu", TopOverlay::ContextMenu, (450.0, 115.0), outside_pos);

        // 5. TabFloatingMenu
        reset_overlays(&mut app);
        app.tab_fm = Some(TabFloatingMenu { x: 420.0, y: 100.0, tab_idx: 0 });
        check_blocked(&mut app, "TabFloatingMenu", TopOverlay::TabFloatingMenu, (460.0, 115.0), outside_pos);

        // 6. EditorFloatingMenu
        reset_overlays(&mut app);
        app.editor_fm = Some(EditorFloatingMenu { x: 420.0, y: 100.0 });
        check_blocked(&mut app, "EditorFloatingMenu", TopOverlay::EditorFloatingMenu, (460.0, 115.0), outside_pos);

        // 7. Modal
        reset_overlays(&mut app);
        app.modal = Some(ModalDialog::new("Update", "Checking..."));
        check_blocked(&mut app, "Modal", TopOverlay::Modal, hit_pos, outside_pos);

        // 8. Palette
        reset_overlays(&mut app);
        app.palette = Some(CommandPalette::new(Vec::new(), PaletteMode::Commands));
        check_blocked(&mut app, "Palette", TopOverlay::Palette, (500.0, 80.0), outside_pos);

        // 9. SearchBar
        reset_overlays(&mut app);
        app.search_bar = Some(SearchBar {
            mode: SearchMode::Find,
            query: "foo".to_string(),
            replace_query: String::new(),
            focus_replace: false,
            case_sensitive: false,
            whole_word: false,
            regex: false,
            status_note: String::new(),
            match_pos: (0, 0),
        });
        check_blocked(&mut app, "SearchBar", TopOverlay::SearchBar, (980.0, 90.0), outside_pos);

        // 10. Completion (autocomplete popup)
        reset_overlays(&mut app);
        app.completion = Some(CompletionPopup {
            prefix: "pr".to_string(),
            candidates: vec![editor::autocomplete::Candidate { word: "print".to_string(), score: 1, case_exact: true }],
            selected: 0,
            anchor_buf: 0,
            anchor_line: 0,
            anchor_col: 0,
        });
        check_blocked(&mut app, "Completion", TopOverlay::Completion, hit_pos, outside_pos);

        // 11. PopupTui overlay (unsubscribed -> Workarea TUI still receives 0 callbacks)
        reset_overlays(&mut app);
        app.tui.borrow_mut().open(40, 10, false, "Popup".to_string(), None);
        check_blocked(&mut app, "PopupTui", TopOverlay::PopupTui, (640.0, 360.0), outside_pos);

        // PopupTui in its own OS window does NOT block main window.
        reset_overlays(&mut app);
        app.tui.borrow_mut().open(40, 10, true, "PopupWin".to_string(), None);
        assert_eq!(app.top_overlay(), None);
        clear_zorder_events(&mut app);
        assert!(app.route_main_window_mouse_with_loop(&synthetic_move(hit_pos.0, hit_pos.1), None));
        assert!(zorder_events(&app).iter().any(|e| e.starts_with("move:")));

        // Fixed chrome (menu bar, tab bar, sidebar, status bar, scrollbar) blocks Workarea TUI.
        reset_overlays(&mut app);
        app.config.borrow_mut().show_sidebar = true;
        for (name, (cx, cy)) in [
            ("menu_bar", (200.0, 10.0)),
            ("tab_bar", (300.0, 40.0)),
            ("sidebar", (80.0, 200.0)),
            ("status_bar", (500.0, 710.0)),
            ("scrollbar", (1276.0, 200.0)),
        ] {
            app.wa_mouse.reset();
            clear_zorder_events(&mut app);
            assert!(!app.route_main_window_mouse_with_loop(&synthetic_move(cx, cy), None), "{name}: move must be blocked");
            assert!(!app.route_main_window_mouse_with_loop(&synthetic_button(MouseButton::Left, ElementState::Pressed), None), "{name}: press must be blocked");
            assert!(zorder_events(&app).is_empty(), "{name}: plugin must receive 0 callbacks");
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn zorder_hold_and_hover_cancel_when_overlay_opens() {
        let (mut app, _id) = make_zorder_test_app();
        let help_idx = TOP_MENUS.iter().position(|m| m.title == "Help").unwrap();

        // Hover active -> open Help menu -> first event emits Leave once, then 0 callbacks.
        clear_zorder_events(&mut app);
        assert!(app.route_main_window_mouse_with_loop(&synthetic_move(480.0, 118.0), None));
        assert_eq!(zorder_events(&app).len(), 1);
        assert!(zorder_events(&app)[0].starts_with("move:"));

        clear_zorder_events(&mut app);
        app.open_menu = Some(help_idx);
        assert!(!app.route_main_window_mouse_with_loop(&synthetic_move(500.0, 118.0), None));
        let evs = zorder_events(&app);
        assert_eq!(evs.len(), 1, "should emit exactly one leave when overlay interrupts hover: {evs:?}");
        assert!(evs[0].starts_with("leave:"), "expected leave, got {evs:?}");

        clear_zorder_events(&mut app);
        assert!(!app.route_main_window_mouse_with_loop(&synthetic_move(520.0, 118.0), None));
        assert!(!app.route_main_window_mouse_with_loop(&synthetic_button(MouseButton::Left, ElementState::Pressed), None));
        assert!(zorder_events(&app).is_empty(), "subsequent events while menu open must emit 0 callbacks");

        // Button held -> open Help menu -> hold cleared cleanly, drag/release never reach plugin.
        reset_overlays(&mut app);
        clear_zorder_events(&mut app);
        assert!(app.route_main_window_mouse_with_loop(&synthetic_button(MouseButton::Left, ElementState::Pressed), None));
        assert!(app.wa_mouse.is_held());

        clear_zorder_events(&mut app);
        app.open_menu = Some(help_idx);
        assert!(!app.route_main_window_mouse_with_loop(&synthetic_move(560.0, 140.0), None));
        assert!(!app.wa_mouse.is_held(), "opening overlay while held must clear hold");
        assert!(!app.route_main_window_mouse_with_loop(&synthetic_button(MouseButton::Left, ElementState::Released), None));
        assert!(zorder_events(&app).is_empty(), "drag/release after overlay opened must emit 0 callbacks");
    }

    #[cfg(feature = "shot")]
    #[test]
    fn zorder_help_check_for_updates_headless_proof() {
        let proof_dir = PathBuf::from("/tmp/mgr/pyro_zorder/proof");
        let _ = std::fs::create_dir_all(&proof_dir);
        let (mut app, _id) = make_zorder_test_app();
        let help_idx = TOP_MENUS.iter().position(|m| m.title == "Help").unwrap();
        let check_item_idx = TOP_MENUS[help_idx]
            .items
            .iter()
            .position(|it| it.action == MenuAction::CheckUpdates)
            .expect("Help > Check for Updates... missing");

        // Open Help menu and hover Check for Updates... directly over the Workarea TUI tab.
        app.open_menu = Some(help_idx);
        app.hover_top_menu = Some(help_idx);
        app.hover_dropdown = Some(check_item_idx);
        let (dx, dy) = dropdown_origin(help_idx, true);
        let click_x = dx + 80.0;
        let click_y = dy + check_item_idx as f32 * DROPDOWN_ITEM_HEIGHT + 13.0;

        // Route hover through real main-window mouse router -> 0 plugin callbacks.
        clear_zorder_events(&mut app);
        assert!(!app.route_main_window_mouse_with_loop(&synthetic_move(click_x as f64, click_y as f64), None));
        assert!(zorder_events(&app).is_empty(), "hover over Check for Updates... must not reach plugin");

        // Capture frame 1: Workarea TUI tab with Help > Check for Updates... hovered on top.
        let p1 = proof_dir.join("01_help_menu_over_workarea_tui.png");
        app.screenshot_out = Some(p1.clone());
        app.render_current_frame();
        assert!(p1.exists(), "proof PNG 1 missing");

        // Route click at the exact overlapping coordinate -> plugin gets 0 callbacks,
        // and menu hit-test resolves to MenuAction::CheckUpdates!
        clear_zorder_events(&mut app);
        assert!(!app.route_main_window_mouse_with_loop(&synthetic_button(MouseButton::Left, ElementState::Pressed), None));
        assert!(zorder_events(&app).is_empty(), "click on Check for Updates... must not reach plugin");
        let hit = hit_dropdown_item(help_idx, true, click_x, click_y);
        assert_eq!(hit, Some(check_item_idx));
        let action = TOP_MENUS[help_idx].items[check_item_idx].action;
        assert_eq!(action, MenuAction::CheckUpdates);
        app.open_menu = None;
        app.hover_dropdown = None;
        app.modal = Some(ModalDialog::new(
            "Check for Updates",
            format!("pyro v{} — Check for Updates action received cleanly!\n\nWorkarea TUI plugin received 0 mouse callbacks while Help menu was open.", env!("CARGO_PKG_VERSION")),
        ));

        // Capture frame 2: Check for Updates modal open over Workarea TUI tab.
        let p2 = proof_dir.join("02_check_for_updates_modal_opened.png");
        app.screenshot_out = Some(p2.clone());
        app.render_current_frame();
        assert!(p2.exists(), "proof PNG 2 missing");
    }

    #[test]
    fn test_has_pending_game_window_ops() {
        let mut app = PyroApp::new(None, None, None);
        assert!(!app.has_pending_game_window_ops());
        assert!(app.game_window.is_none());

        // Synchronous pyro.game.start() during startup sets game_pending_open
        // before game_window exists; about_to_wait must detect and drain it.
        *app.lua_vm.game_pending_open.borrow_mut() = Some(game::GameOpenRequest {
            w: 320,
            h: 240,
            scale: 1,
            scale_auto: false,
            fullscreen: false,
            title: "Startup Test".to_string(),
            fps: 60,
            backend: game::GameBackendMode::Cpu,
            compositor: game::CompositorMode::Cpu,
        });
        assert!(app.has_pending_game_window_ops());
        app.sync_game_window(None);
        assert!(app.lua_vm.game_pending_open.borrow().is_none());
        assert!(!app.has_pending_game_window_ops());

        app.lua_vm.game_pending_present.set(true);
        assert!(app.has_pending_game_window_ops());
        app.sync_game_window(None);
        assert!(!app.has_pending_game_window_ops());

        app.lua_vm.game_pending_close.set(true);
        assert!(app.has_pending_game_window_ops());
        app.sync_game_window(None);
        assert!(!app.has_pending_game_window_ops());
    }

    #[test]
    fn test_close_game_window_dispatches_once_and_keeps_debug_tab() {
        let mut app = PyroApp::new(None, None, None);

        // Open manual global tab + per-game tab.
        app.open_debug_output_tab("Debug Output", 0, false);
        app.open_debug_output_tab("Debug Output: GameA", 0, false);

        // dispatch_game_close() fires at most once across close paths.
        app.lua_vm
            .lua
            .load(
                r#"
                _G.__close_calls = 0
                pyro.game.on_close(function() _G.__close_calls = _G.__close_calls + 1 end)
                "#,
            )
            .exec()
            .expect("register on_close");
        app.close_game_window("pyro.game.close()");
        app.close_game_window("window close");
        assert!(!app.lua_vm.dispatch_game_close());
        let calls: i64 = app.lua_vm.lua.globals().get("__close_calls").expect("get count");
        assert_eq!(calls, 1);

        // Both Debug Output tabs stay open so exit logs remain visible.
        assert!(app.debug_output_tabs.iter().any(|t| t.title == "Debug Output: GameA"));
        assert!(app.debug_output_tabs.iter().any(|t| t.title == "Debug Output"));
    }

    #[test]
    fn test_sync_live_debug_output_tab_sets_ensure_cursor_visible_and_tails() {
        let _guard = crate::console::test_lock();
        let mut app = PyroApp::new(None, None, None);

        app.open_debug_output_tab("Debug Output", 0, true);
        app.ensure_cursor_visible = false;

        // No new output yet: sync must be a no-op and leave ensure_cursor_visible false.
        app.sync_live_debug_output_tab();
        assert!(!app.ensure_cursor_visible);

        // Append new lines and verify sync triggers auto-tailing.
        crate::console::log_stream_no_echo(
            crate::console::LogStream::Stdout,
            "tail-check-line-1\ntail-check-line-2",
        );
        app.sync_live_debug_output_tab();
        assert!(app.ensure_cursor_visible);

        let ws = app.workspace.borrow();
        let buf = ws
            .buffers
            .iter()
            .find(|b| b.title_override.as_deref() == Some("Debug Output"))
            .expect("Debug Output buffer");
        let last_line = buf.rope.len_lines().saturating_sub(1);
        assert_eq!(buf.cursor_line, last_line);
        let text = buf.rope.to_string();
        assert!(text.contains("tail-check-line-1"));
        assert!(text.contains("tail-check-line-2"));
    }

    #[test]
    fn test_debug_output_append_only_trims_and_preserves_scroll() {
        let _guard = crate::console::test_lock();
        let mut app = PyroApp::new(None, None, None);
        app.open_debug_output_tab("Debug Output", 0, true);

        // First append while at bottom -> auto-tails.
        crate::console::log_stream_no_echo(crate::console::LogStream::Stdout, "line-a\nline-b");
        app.sync_live_debug_output_tab();
        let (line_count_1, cursor_after_tail) = {
            let ws = app.workspace.borrow();
            let buf = ws
                .buffers
                .iter()
                .find(|b| b.title_override.as_deref() == Some("Debug Output"))
                .unwrap();
            (buf.rope.len_lines(), buf.cursor_line)
        };
        assert_eq!(cursor_after_tail, line_count_1.saturating_sub(1));

        // Simulate user scrolling up to line 0.
        {
            let mut ws = app.workspace.borrow_mut();
            let buf = ws
                .buffers
                .iter_mut()
                .find(|b| b.title_override.as_deref() == Some("Debug Output"))
                .unwrap();
            buf.cursor_line = 0;
            buf.cursor_col = 0;
            buf.scroll_y = 123.0;
        }
        app.ensure_cursor_visible = false;

        // New log line arrives while user is scrolled up -> must NOT yank cursor/scroll to bottom.
        crate::console::log_stream_no_echo(crate::console::LogStream::Stdout, "line-c");
        app.sync_live_debug_output_tab();
        assert!(!app.ensure_cursor_visible);
        {
            let mut ws = app.workspace.borrow_mut();
            let buf = ws
                .buffers
                .iter_mut()
                .find(|b| b.title_override.as_deref() == Some("Debug Output"))
                .unwrap();
            assert_eq!(buf.cursor_line, 0);
            assert_eq!(buf.scroll_y, 123.0);
            assert!(buf.rope.to_string().contains("line-c"));

            // Exceed 2000-line cap -> oldest lines are trimmed from front.
            let mut bulk = String::new();
            for i in 0..2050 {
                bulk.push_str(&format!("bulk-{i}\n"));
            }
            let trimmed = buf.append_log_tail(&bulk, crate::console::MAX_CONSOLE_LINES);
            assert!(trimmed >= 50, "expected >=50 trimmed lines, got {trimmed}");
            let content = buf.rope.to_string();
            assert!(!content.contains("line-a"));
            assert!(content.contains("bulk-2049"));
            let lines = buf.rope.len_lines();
            assert!(lines <= crate::console::MAX_CONSOLE_LINES + 1, "lines={lines}");
        }
    }

    #[test]
    fn test_should_close_game_for_update() {
        assert!(!should_close_game_for_update(Some("danmaku"), &[]));
        assert!(should_close_game_for_update(Some("danmaku"), &["danmaku"]));
        assert!(should_close_game_for_update(Some("danmaku"), &["acm"]));
        assert!(should_close_game_for_update(Some("kq4"), &["adventure"]));
        assert!(!should_close_game_for_update(Some("danmaku"), &["tetris"]));
        assert!(should_close_game_for_update(None, &["tetris"]));
    }
}
