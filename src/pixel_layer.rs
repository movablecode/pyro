//! g-04: the pixel layer's CPU rasterizer (tiny-skia) + PNG/WebP image support.
//!
//! The command model and the pure DPI/clip layout live in `tui.rs`
//! ([`crate::tui::layout_px_cmds`] -> [`PxPrim`]s in PHYSICAL px relative to
//! the TUI origin). This module turns those primitives into pixels:
//!
//! * [`paint_prims`] draws shapes anti-aliased into one premultiplied
//!   `tiny_skia::Pixmap` that is allocated (from a reused scratch buffer)
//!   **only when a frame actually has shapes**, then composites it over the
//!   `0x00RRGGBB` frame. Text prims are not tiny-skia's job: the pixmap is
//!   flushed to the frame before each text prim (through a caller callback),
//!   so z-order between shapes and text is exactly the command order.
//! * [`resolve_image_path`] is the sandbox policy for `pyro.tui.px.image`:
//!   `.png` and `.webp` files whose canonical path lies under an allowed root.
//! * [`ImageCache`] decodes each PNG/WebP once (bounded LRU, invalidated when
//!   the file's mtime/size changes) into a premultiplied pixmap.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use tiny_skia::{
    FillRule, FilterQuality, LineCap, LineJoin, Paint, Path as SkPath, PathBuilder, Pattern, Pixmap,
    Rect as SkRect, SpreadMode, Stroke, Transform,
};

use crate::tui::{PxPrim, PxShape};

// ---------------------------------------------------------------- images ---

/// Largest accepted image file (PNG/WebP bytes) and edge length (px).
pub const MAX_IMAGE_FILE_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_IMAGE_DIM: u32 = 4096;
/// Decode cache bounds (entries / premultiplied pixel bytes).
pub const CACHE_MAX_ENTRIES: usize = 64;
pub const CACHE_MAX_BYTES: usize = 96 * 1024 * 1024;
/// Live `load_image` handles a plugin session may hold.
pub const MAX_HANDLES: usize = 64;

/// One decoded image, premultiplied RGBA8 (what tiny-skia samples from).
pub struct PxImage {
    pub w: u32,
    pub h: u32,
    pub pixmap: Pixmap,
}

impl PxImage {
    pub fn byte_len(&self) -> usize {
        self.pixmap.data().len()
    }
}

/// Cheap-to-clone shared image reference carried by `PxCommand::Image`.
/// Equality is identity (same decoded allocation), which is what the command
/// list needs; pixel equality of two decodes is never asked.
#[derive(Clone)]
pub struct PxImageRef(pub Arc<PxImage>);

impl PartialEq for PxImageRef {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl std::fmt::Debug for PxImageRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PxImage({}x{})", self.0.w, self.0.h)
    }
}

/// Decode PNG or WebP bytes into a premultiplied pixmap. Format is detected
/// from magic bytes and restricted to PNG/WebP. Dimension/alloc limits are
/// enforced by the decoder BEFORE it allocates the pixel buffer.
pub fn decode_image(bytes: &[u8]) -> Result<PxImage, String> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| format!("image format detection failed: {e}"))?;
    let fmt = reader.format();
    match fmt {
        Some(image::ImageFormat::Png) | Some(image::ImageFormat::WebP) => {}
        _ => return Err("image decode failed: only PNG and WebP are supported".to_string()),
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIM);
    limits.max_image_height = Some(MAX_IMAGE_DIM);
    limits.max_alloc = Some(MAX_IMAGE_DIM as u64 * MAX_IMAGE_DIM as u64 * 4);
    reader.limits(limits);
    let label = if fmt == Some(image::ImageFormat::WebP) { "WebP" } else { "PNG" };
    let rgba = reader
        .decode()
        .map_err(|e| format!("{label} decode failed: {e}"))?
        .to_rgba8();
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 {
        return Err("empty image".to_string());
    }
    let mut data = rgba.into_raw();
    for px in data.chunks_exact_mut(4) {
        let a = px[3] as u32;
        if a != 255 {
            px[0] = div255(px[0] as u32 * a) as u8;
            px[1] = div255(px[1] as u32 * a) as u8;
            px[2] = div255(px[2] as u32 * a) as u8;
        }
    }
    let size = tiny_skia::IntSize::from_wh(w, h).ok_or("bad image size")?;
    let pixmap = Pixmap::from_vec(data, size).ok_or("pixmap allocation failed")?;
    Ok(PxImage { w, h, pixmap })
}

/// Decode PNG (or WebP) bytes into a premultiplied pixmap.
/// Kept as a thin wrapper around [`decode_image`] for caller/test compatibility.
#[cfg_attr(not(test), allow(dead_code))]
pub fn decode_png(bytes: &[u8]) -> Result<PxImage, String> {
    decode_image(bytes)
}

#[inline]
fn div255(x: u32) -> u32 {
    let t = x + 128;
    (t + (t >> 8)) >> 8
}

/// Sandbox policy for image paths: the path must name an existing regular
/// `.png` or `.webp` file within `MAX_IMAGE_FILE_BYTES`. When `allow_any_root`
/// is `false`, the CANONICAL path (symlinks and `..` resolved) must also lie
/// under one of `roots` (plugins dir, working dir). Plugins granted
/// `permissions.fs = true` pass `allow_any_root = true`.
pub fn resolve_image_path_with_policy(
    raw: &str,
    roots: &[PathBuf],
    allow_any_root: bool,
) -> Result<PathBuf, String> {
    let raw = raw.trim();
    if raw.is_empty() || raw.contains('\0') {
        return Err("image path is empty or invalid".to_string());
    }
    let p = Path::new(raw);
    let supported = p
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("png") || e.eq_ignore_ascii_case("webp"));
    if !supported {
        return Err("only .png and .webp images are supported".to_string());
    }
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().map_err(|e| format!("cwd unavailable: {e}"))?.join(p)
    };
    let canon = std::fs::canonicalize(&abs).map_err(|_| format!("image not found: {raw}"))?;
    if !allow_any_root {
        let allowed = roots
            .iter()
            .filter_map(|r| std::fs::canonicalize(r).ok())
            .any(|r| canon.starts_with(&r));
        if !allowed {
            return Err("permission denied: image path is outside the allowed roots (plugins dir, working dir)".to_string());
        }
    }
    let meta = std::fs::metadata(&canon).map_err(|e| format!("image unreadable: {e}"))?;
    if !meta.is_file() {
        return Err("image path is not a regular file".to_string());
    }
    if meta.len() > MAX_IMAGE_FILE_BYTES {
        return Err(format!("image file too large (max {} MiB)", MAX_IMAGE_FILE_BYTES >> 20));
    }
    Ok(canon)
}

/// Default sandboxed image path resolver (restricted to `roots`).
pub fn resolve_image_path(raw: &str, roots: &[PathBuf]) -> Result<PathBuf, String> {
    resolve_image_path_with_policy(raw, roots, false)
}

/// Roots `pyro.tui.px.image` may read from: the plugins directory (bundled
/// assets live next to plugins) and the working directory (the project).
pub fn default_image_roots() -> Vec<PathBuf> {
    let mut v = vec![crate::config::plugins_dir_path()];
    if let Ok(cwd) = std::env::current_dir() {
        v.push(cwd);
    }
    v
}

struct CacheEntry {
    img: Arc<PxImage>,
    mtime: Option<SystemTime>,
    len: u64,
    used: u64,
}

/// Decoded-image cache keyed by canonical path; bounded (entries + bytes,
/// least-recently-used evicted first). A changed mtime/size re-decodes.
pub struct ImageCache {
    entries: HashMap<PathBuf, CacheEntry>,
    tick: u64,
    bytes: usize,
    max_entries: usize,
    max_bytes: usize,
    /// Total decodes performed (cache misses) — the test hook.
    pub decodes: u64,
}

impl ImageCache {
    pub fn with_limits(max_entries: usize, max_bytes: usize) -> Self {
        Self { entries: HashMap::new(), tick: 0, bytes: 0, max_entries, max_bytes, decodes: 0 }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Image for an already-sandboxed canonical path.
    pub fn get(&mut self, canon: &Path) -> Result<Arc<PxImage>, String> {
        let meta = std::fs::metadata(canon).map_err(|e| format!("image unreadable: {e}"))?;
        let (mtime, len) = (meta.modified().ok(), meta.len());
        self.tick += 1;
        if let Some(e) = self.entries.get_mut(canon) {
            if e.mtime == mtime && e.len == len {
                e.used = self.tick;
                return Ok(e.img.clone());
            }
            let old = self.entries.remove(canon).expect("present");
            self.bytes -= old.img.byte_len();
        }
        let bytes = std::fs::read(canon).map_err(|e| format!("image unreadable: {e}"))?;
        let img = Arc::new(decode_image(&bytes)?);
        self.decodes += 1;
        self.bytes += img.byte_len();
        self.entries.insert(
            canon.to_path_buf(),
            CacheEntry { img: img.clone(), mtime, len, used: self.tick },
        );
        self.evict();
        Ok(img)
    }

    /// Evict all cached images whose canonical path starts with `prefix`.
    /// Leaves entries belonging to other plugins/tabs intact.
    pub fn evict_prefix(&mut self, prefix: &Path) -> usize {
        let before = self.entries.len();
        let mut freed = 0usize;
        self.entries.retain(|k, e| {
            if k.starts_with(prefix) {
                freed += e.img.byte_len();
                false
            } else {
                true
            }
        });
        self.bytes = self.bytes.saturating_sub(freed);
        before - self.entries.len()
    }

    fn evict(&mut self) {
        while self.entries.len() > self.max_entries || self.bytes > self.max_bytes {
            // never evict the entry just inserted (highest tick): a single
            // image bigger than the byte budget still draws.
            if self.entries.len() <= 1 {
                break;
            }
            let victim = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.used)
                .map(|(k, _)| k.clone())
                .expect("non-empty");
            if let Some(e) = self.entries.remove(&victim) {
                self.bytes -= e.img.byte_len();
            }
        }
    }
}

/// Plugin-visible handles (`px.load_image`): small integer -> decoded image.
pub struct ImageHandles {
    next: u32,
    map: HashMap<u32, Arc<PxImage>>,
}

impl ImageHandles {
    pub fn new() -> Self {
        Self { next: 1, map: HashMap::new() }
    }
    pub fn insert(&mut self, img: Arc<PxImage>) -> Result<u32, String> {
        if self.map.len() >= MAX_HANDLES {
            return Err(format!("too many live image handles (max {MAX_HANDLES}); call free_image"));
        }
        let id = self.next;
        self.next += 1;
        self.map.insert(id, img);
        Ok(id)
    }
    pub fn get(&self, id: u32) -> Option<Arc<PxImage>> {
        self.map.get(&id).cloned()
    }
    pub fn free(&mut self, id: u32) -> bool {
        self.map.remove(&id).is_some()
    }
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn len(&self) -> usize {
        self.map.len()
    }
}

/// Returns true when `(tint, gain)` is the identity lighting transform.
#[inline]
pub fn is_identity_light(tint: [f32; 3], gain: f32) -> bool {
    (tint[0] - 1.0).abs() < 1e-4
        && (tint[1] - 1.0).abs() < 1e-4
        && (tint[2] - 1.0).abs() < 1e-4
        && (gain - 1.0).abs() < 1e-4
}

/// Apply multiplicative RGB `tint` (0.0-1.0) and brightness `gain` (>= 0.0) to a
/// premultiplied RGBA8 pixmap. Output RGB stays clamped to each pixel's alpha
/// so the returned pixmap remains valid premultiplied RGBA8 for tiny-skia.
pub fn apply_light_pixmap(src: &Pixmap, tint: [f32; 3], gain: f32) -> Option<Pixmap> {
    let size = tiny_skia::IntSize::from_wh(src.width(), src.height())?;
    let mut data = src.data().to_vec();
    let mr = tint[0].clamp(0.0, 1.0) * gain.max(0.0);
    let mg = tint[1].clamp(0.0, 1.0) * gain.max(0.0);
    let mb = tint[2].clamp(0.0, 1.0) * gain.max(0.0);
    for px in data.chunks_exact_mut(4) {
        let a = px[3] as f32;
        if a > 0.0 {
            px[0] = ((px[0] as f32 * mr).round()).clamp(0.0, a) as u8;
            px[1] = ((px[1] as f32 * mg).round()).clamp(0.0, a) as u8;
            px[2] = ((px[2] as f32 * mb).round()).clamp(0.0, a) as u8;
        }
    }
    Pixmap::from_vec(data, size)
}

#[derive(Hash, PartialEq, Eq, Clone, Copy)]
struct LitCacheKey {
    ptr: usize,
    tr: u8,
    tg: u8,
    tb: u8,
    gain_q: u16,
}

struct LitCacheEntry {
    weak: std::sync::Weak<PxImage>,
    pixmap: Arc<Pixmap>,
    used: u64,
}

const LIT_CACHE_MAX_ENTRIES: usize = 32;

struct LitCache {
    entries: HashMap<LitCacheKey, LitCacheEntry>,
    tick: u64,
}

impl LitCache {
    fn new() -> Self {
        Self { entries: HashMap::new(), tick: 0 }
    }

    fn get_or_build(&mut self, img: &Arc<PxImage>, tint: [f32; 3], gain: f32) -> Option<Arc<Pixmap>> {
        let key = LitCacheKey {
            ptr: Arc::as_ptr(img) as usize,
            tr: (tint[0].clamp(0.0, 1.0) * 255.0).round() as u8,
            tg: (tint[1].clamp(0.0, 1.0) * 255.0).round() as u8,
            tb: (tint[2].clamp(0.0, 1.0) * 255.0).round() as u8,
            gain_q: (gain.clamp(0.0, 255.0) * 256.0).round() as u16,
        };
        self.tick += 1;
        if let Some(e) = self.entries.get_mut(&key) {
            if let Some(alive) = e.weak.upgrade() {
                if Arc::ptr_eq(&alive, img) {
                    e.used = self.tick;
                    return Some(e.pixmap.clone());
                }
            }
            self.entries.remove(&key);
        }
        // Drop entries whose source image has been freed.
        self.entries.retain(|_, e| e.weak.strong_count() > 0);
        let pm = Arc::new(apply_light_pixmap(&img.pixmap, tint, gain)?);
        if self.entries.len() >= LIT_CACHE_MAX_ENTRIES {
            if let Some(victim) = self.entries.iter().min_by_key(|(_, e)| e.used).map(|(k, _)| *k) {
                self.entries.remove(&victim);
            }
        }
        self.entries.insert(
            key,
            LitCacheEntry {
                weak: Arc::downgrade(img),
                pixmap: pm.clone(),
                used: self.tick,
            },
        );
        Some(pm)
    }
    /// Immediately drop cached lit pixmaps whose source image has been freed.
    fn purge_dead(&mut self) -> usize {
        let before = self.entries.len();
        self.entries.retain(|_, e| e.weak.strong_count() > 0);
        before - self.entries.len()
    }
}

thread_local! {
    static CACHE: RefCell<ImageCache> =
        RefCell::new(ImageCache::with_limits(CACHE_MAX_ENTRIES, CACHE_MAX_BYTES));
    static LIT_CACHE: RefCell<LitCache> = RefCell::new(LitCache::new());
    static HANDLES: RefCell<ImageHandles> = RefCell::new(ImageHandles::new());
    /// Reused pixmap backing store (see [`paint_prims`]).
    static SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// Sandboxed + cached image lookup used by the Lua bindings.
/// Supports both filesystem paths and virtual `<plugin>.pak/<inner>` paths.
/// Resolve, decode and cache a `.png` / `.webp` image with optional `allow_any_root`
/// (granted to plugins with `permissions.fs = true`).
pub fn load_image_with_policy(
    raw: &str,
    roots: &[PathBuf],
    allow_any_root: bool,
) -> Result<Arc<PxImage>, String> {
    if let Some((pak_path, inner_rel)) = crate::pak::split_pak_path(raw) {
        let supported = Path::new(&inner_rel)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("png") || e.eq_ignore_ascii_case("webp"));
        if !supported {
            return Err("only .png and .webp images are supported".to_string());
        }
        let archive = crate::pak::open_or_get_under_roots(&pak_path, roots)?;
        let bytes = if let Some(stack) = crate::pak::get_stack_for_pak_path(&archive.canonical_path) {
            stack.read_bytes(&inner_rel)?
        } else {
            archive.read_bytes(&inner_rel)?
        };
        let img = Arc::new(decode_image(&bytes)?);
        return Ok(img);
    }
    let canon = resolve_image_path_with_policy(raw, roots, allow_any_root)?;
    CACHE.with(|c| c.borrow_mut().get(&canon))
}

pub fn load_image(raw: &str, roots: &[PathBuf]) -> Result<Arc<PxImage>, String> {
    load_image_with_policy(raw, roots, false)
}

pub fn handle_new(img: Arc<PxImage>) -> Result<u32, String> {
    HANDLES.with(|h| h.borrow_mut().insert(img))
}
pub fn handle_get(id: u32) -> Option<Arc<PxImage>> {
    HANDLES.with(|h| h.borrow().get(id))
}
pub fn handle_free(id: u32) -> bool {
    HANDLES.with(|h| h.borrow_mut().free(id))
}

/// Release cached decoded images and lit pixmaps under `root` when a plugin
/// deactivates (e.g. its last tab closes). Entries belonging to other plugins
/// or open tabs are left intact. Returns `(evicted_images, purged_lit)`.
pub fn release_plugin_root(root: &Path) -> (usize, usize) {
    let evicted = CACHE.with(|c| c.borrow_mut().evict_prefix(root));
    let purged = LIT_CACHE.with(|c| c.borrow_mut().purge_dead());
    (evicted, purged)
}

#[cfg(test)]
pub(crate) fn cache_stats_for_test() -> (usize, usize, usize) {
    let (n, b) = CACHE.with(|c| {
        let g = c.borrow();
        (g.entries.len(), g.bytes)
    });
    let lit = LIT_CACHE.with(|c| c.borrow().entries.len());
    (n, b, lit)
}

// ------------------------------------------------------------ rasterizer ---

/// Circular-arc control-point constant for cubic Béziers.
const KAPPA: f32 = 0.552_284_75;

/// Path of a rounded rect; `r` is clamped to half the shorter side.
pub fn round_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<SkPath> {
    if !(w > 0.0 && h > 0.0) {
        return None;
    }
    let r = r.max(0.0).min(w * 0.5).min(h * 0.5);
    let mut pb = PathBuilder::new();
    if r <= 0.0 {
        pb.push_rect(SkRect::from_xywh(x, y, w, h)?);
        return pb.finish();
    }
    let k = r * KAPPA;
    let (x1, y1) = (x + w, y + h);
    pb.move_to(x + r, y);
    pb.line_to(x1 - r, y);
    pb.cubic_to(x1 - r + k, y, x1, y + r - k, x1, y + r);
    pb.line_to(x1, y1 - r);
    pb.cubic_to(x1, y1 - r + k, x1 - r + k, y1, x1 - r, y1);
    pb.line_to(x + r, y1);
    pb.cubic_to(x + r - k, y1, x, y1 - r + k, x, y1 - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

/// tiny-skia path for a layout shape (`None` = degenerate, nothing to draw).
pub fn shape_path(shape: &PxShape) -> Option<SkPath> {
    match shape {
        PxShape::Rect { x, y, w, h } => {
            let mut pb = PathBuilder::new();
            pb.push_rect(SkRect::from_xywh(*x, *y, *w, *h)?);
            pb.finish()
        }
        PxShape::RoundRect { x, y, w, h, r } => round_rect_path(*x, *y, *w, *h, *r),
        PxShape::Circle { cx, cy, r } => PathBuilder::from_circle(*cx, *cy, *r),
        PxShape::Poly { pts, closed } => {
            let mut it = pts.iter();
            let first = it.next()?;
            let mut pb = PathBuilder::new();
            pb.move_to(first.0, first.1);
            let mut n = 1;
            for p in it {
                pb.line_to(p.0, p.1);
                n += 1;
            }
            if n < 2 {
                return None;
            }
            if *closed {
                pb.close();
            }
            pb.finish()
        }
    }
}

/// Stroke style for a shape at `width` physical px: round joins/caps for
/// free-form paths (no miter spikes on chart polylines), miter corners for
/// rect outlines, butt caps while the line is hairline-thin.
pub fn stroke_for(shape: &PxShape, width: f32) -> Stroke {
    let mut s = Stroke::default();
    s.width = width.max(0.0);
    match shape {
        PxShape::Rect { .. } | PxShape::RoundRect { .. } => {
            s.line_join = LineJoin::Miter;
        }
        PxShape::Circle { .. } | PxShape::Poly { .. } => {
            s.line_join = LineJoin::Round;
            if width >= 2.0 {
                s.line_cap = LineCap::Round;
            }
        }
    }
    s
}

fn paint_rgba(color: [u8; 4]) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8(color[0], color[1], color[2], color[3]);
    p.anti_alias = true;
    p
}

/// Draw one non-text primitive into `pm` (`tf` places TUI-relative physical
/// px inside the pixmap).
pub fn draw_prim(pm: &mut Pixmap, prim: &PxPrim, tf: Transform) {
    match prim {
        PxPrim::Fill { shape, color } => {
            if let Some(path) = shape_path(shape) {
                pm.fill_path(&path, &paint_rgba(*color), FillRule::Winding, tf, None);
            }
        }
        PxPrim::Stroke { shape, width, color } => {
            if let Some(path) = shape_path(shape) {
                pm.stroke_path(&path, &paint_rgba(*color), &stroke_for(shape, *width), tf, None);
            }
        }
        PxPrim::Image { img, x, y, w, h, alpha, tint, gain } => {
            let (iw, ih) = (img.0.w as f32, img.0.h as f32);
            let Some(rect) = SkRect::from_xywh(*x, *y, *w, *h) else { return };
            if !(*w > 0.0 && *h > 0.0) {
                return;
            }
            let lit_pm = if is_identity_light(*tint, *gain) {
                None
            } else {
                LIT_CACHE.with(|c| c.borrow_mut().get_or_build(&img.0, *tint, *gain))
            };
            let pm_ref = match &lit_pm {
                Some(p) => p.as_ref().as_ref(),
                None => img.0.pixmap.as_ref(),
            };
            let (sx, sy) = (*w / iw, *h / ih);
            let quality = if (sx - 1.0).abs() < 1e-4 && (sy - 1.0).abs() < 1e-4 {
                FilterQuality::Nearest
            } else {
                FilterQuality::Bilinear
            };
            let local = Transform::from_row(sx, 0.0, 0.0, sy, *x, *y);
            let mut paint = Paint::default();
            paint.anti_alias = true;
            paint.shader = Pattern::new(
                pm_ref,
                SpreadMode::Pad,
                quality,
                alpha.clamp(0.0, 1.0),
                local,
            );
            pm.fill_rect(rect, &paint, tf, None);
        }
        PxPrim::Text { .. } => {}
    }
}

#[inline]
fn blend_premul(dst: u32, r: u8, g: u8, b: u8, a: u8) -> u32 {
    if a == 255 {
        return ((r as u32) << 16) | ((g as u32) << 8) | b as u32;
    }
    let inv = 255 - a as u32;
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;
    let or = (r as u32 + div255(dr * inv)).min(255);
    let og = (g as u32 + div255(dg * inv)).min(255);
    let ob = (b as u32 + div255(db * inv)).min(255);
    (or << 16) | (og << 8) | ob
}

/// Composite a premultiplied RGBA pixmap over `frame` with its top-left at
/// `(cx, cy)` (already clipped to the frame by construction).
pub fn composite_pixmap(frame: &mut [u32], bw: u32, pm: &Pixmap, cx: i32, cy: i32) {
    let (pw, ph) = (pm.width() as usize, pm.height() as usize);
    let src = pm.data();
    let blend = |d: &mut u32, s: &[u8]| {
        if s[3] != 0 {
            *d = blend_premul(*d, s[0], s[1], s[2], s[3]);
        }
    };
    for row in 0..ph {
        let fy = cy as usize + row;
        let dst_row = &mut frame[fy * bw as usize + cx as usize..fy * bw as usize + cx as usize + pw];
        let src_row = &src[row * pw * 4..(row + 1) * pw * 4];
        // 4 pixels at a time: most of a chart's pixmap is fully transparent,
        // so one 128-bit zero test skips four pixels without touching `dst`.
        let mut d_it = dst_row.chunks_exact_mut(4);
        let mut s_it = src_row.chunks_exact(16);
        for (d4, s16) in (&mut d_it).zip(&mut s_it) {
            if u128::from_ne_bytes(s16.try_into().expect("16 bytes")) == 0 {
                continue;
            }
            for (d, s) in d4.iter_mut().zip(s16.chunks_exact(4)) {
                blend(d, s);
            }
        }
        for (d, s) in d_it.into_remainder().iter_mut().zip(s_it.remainder().chunks_exact(4)) {
            blend(d, s);
        }
    }
}

/// Callback drawing one text prim straight into the frame:
/// `(frame, abs_x, abs_y, physical_size, text, rgba)`.
pub type TextFn<'a> = dyn FnMut(&mut [u32], f32, f32, f32, &str, [u8; 4]) + 'a;

/// Paint a layout's primitives into `frame`.
///
/// * `clip` = `(left, top, right, bottom)` in frame px (the TUI rect);
///   intersected with the frame — nothing is ever drawn outside it.
/// * `(ox, oy)` = physical position of the TUI origin (prims are relative).
/// * No shape prims -> no pixmap is touched (text-only lists cost nothing
///   here); the scratch buffer is reused across frames, never re-allocated.
pub fn paint_prims(
    frame: &mut [u32],
    bw: u32,
    bh: u32,
    clip: (i32, i32, i32, i32),
    ox: f32,
    oy: f32,
    prims: &[PxPrim],
    text: &mut TextFn<'_>,
) {
    let (l, t) = (clip.0.max(0), clip.1.max(0));
    let (r, b) = (clip.2.min(bw as i32), clip.3.min(bh as i32));
    if l >= r || t >= b || frame.len() < (bw as usize) * (bh as usize) {
        return;
    }
    let tf = Transform::from_translate(ox - l as f32, oy - t as f32);
    let mut canvas: Option<Pixmap> = None;
    let mut dirty = false;

    let flush = |canvas: &mut Option<Pixmap>, dirty: &mut bool, frame: &mut [u32]| {
        if *dirty {
            if let Some(pm) = canvas.as_mut() {
                composite_pixmap(frame, bw, pm, l, t);
                pm.fill(tiny_skia::Color::TRANSPARENT);
            }
            *dirty = false;
        }
    };

    for prim in prims {
        if let PxPrim::Text { x, y, size, text: s, color } = prim {
            flush(&mut canvas, &mut dirty, frame);
            text(frame, ox + x, oy + y, *size, s, *color);
            continue;
        }
        if canvas.is_none() {
            canvas = take_scratch_pixmap((r - l) as u32, (b - t) as u32);
            if canvas.is_none() {
                return;
            }
        }
        draw_prim(canvas.as_mut().expect("just created"), prim, tf);
        dirty = true;
    }
    flush(&mut canvas, &mut dirty, frame);
    if let Some(pm) = canvas {
        SCRATCH.with(|s| {
            let v = pm.take();
            if v.capacity() <= 64 * 1024 * 1024 {
                *s.borrow_mut() = v;
            }
        });
    }
}

fn take_scratch_pixmap(w: u32, h: u32) -> Option<Pixmap> {
    let n = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    let mut v = SCRATCH.with(|s| std::mem::take(&mut *s.borrow_mut()));
    v.clear();
    v.resize(n, 0);
    Pixmap::from_vec(v, tiny_skia::IntSize::from_wh(w, h)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::PxShape;

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pyro_g04_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Encode a tiny RGBA PNG for decode/cache/policy tests.
    fn write_png(path: &Path, w: u32, h: u32, rgba: [u8; 4]) {
        let mut img = image::RgbaImage::new(w, h);
        for p in img.pixels_mut() {
            *p = image::Rgba(rgba);
        }
        img.save_with_format(path, image::ImageFormat::Png).unwrap();
    }

    /// Encode a lossless RGBA WebP for decode/cache/policy tests.
    fn write_webp(path: &Path, w: u32, h: u32, rgba: [u8; 4]) {
        let mut img = image::RgbaImage::new(w, h);
        for p in img.pixels_mut() {
            *p = image::Rgba(rgba);
        }
        img.save_with_format(path, image::ImageFormat::WebP).unwrap();
    }

    fn no_text() -> impl FnMut(&mut [u32], f32, f32, f32, &str, [u8; 4]) {
        |_, _, _, _, _, _| panic!("no text expected")
    }

    fn px(frame: &[u32], bw: u32, x: u32, y: u32) -> [u8; 3] {
        let p = frame[(y * bw + x) as usize];
        [(p >> 16) as u8, (p >> 8) as u8, p as u8]
    }

    #[test]
    fn g04_decode_png_premultiplies_and_reports_size() {
        let d = tmpdir("dec");
        let f = d.join("a.png");
        write_png(&f, 3, 2, [200, 100, 50, 128]);
        let img = decode_png(&std::fs::read(&f).unwrap()).unwrap();
        assert_eq!((img.w, img.h), (3, 2));
        let p = img.pixmap.pixel(0, 0).unwrap();
        assert_eq!(p.alpha(), 128);
        assert_eq!(p.red() as u32, div255(200 * 128));
        assert_eq!(p.green() as u32, div255(100 * 128));
        assert!(decode_png(b"not a png").is_err());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn g04_decode_webp_premultiplies_and_handles_target_sizes() {
        let d = tmpdir("dec_webp");
        for (name, w, h, rgba) in [
            ("alpha_480x720.webp", 480u32, 720u32, [200u8, 100, 50, 128]),
            ("sq_512.webp", 512, 512, [40, 180, 220, 200]),
            ("hd_1920x1080.webp", 1920, 1080, [10, 20, 30, 255]),
        ] {
            let f = d.join(name);
            write_webp(&f, w, h, rgba);
            let img = decode_image(&std::fs::read(&f).unwrap()).unwrap();
            assert_eq!((img.w, img.h), (w, h), "{name}");
            let p = img.pixmap.pixel(0, 0).unwrap();
            assert_eq!(p.alpha(), rgba[3], "{name} alpha");
            assert_eq!(p.red() as u32, div255(rgba[0] as u32 * rgba[3] as u32), "{name} r");
            assert_eq!(p.green() as u32, div255(rgba[1] as u32 * rgba[3] as u32), "{name} g");
            assert_eq!(p.blue() as u32, div255(rgba[2] as u32 * rgba[3] as u32), "{name} b");
        }
        // Magic-byte rejection for non-PNG/non-WebP data
        assert!(decode_image(b"GIF89a\x01\x00\x01\x00\x00\x00\x00;").is_err());
        assert!(decode_image(b"\xFF\xD8\xFF\xE0not a jpeg").is_err());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn g04_image_policy_allows_webp_and_rejects_gif_jpg() {
        let root = tmpdir("pol_webp");
        write_webp(&root.join("ok.webp"), 2, 2, [1, 2, 3, 255]);
        write_webp(&root.join("UPPER.WEBP"), 2, 2, [1, 2, 3, 255]);
        std::fs::write(root.join("anim.gif"), b"GIF89a").unwrap();
        std::fs::write(root.join("photo.jpg"), b"\xFF\xD8\xFF").unwrap();
        std::fs::write(root.join("photo.jpeg"), b"\xFF\xD8\xFF").unwrap();
        let roots = vec![root.clone()];

        assert!(resolve_image_path(root.join("ok.webp").to_str().unwrap(), &roots).is_ok());
        assert!(resolve_image_path(root.join("UPPER.WEBP").to_str().unwrap(), &roots).is_ok());
        for bad in ["anim.gif", "photo.jpg", "photo.jpeg"] {
            let e = resolve_image_path(root.join(bad).to_str().unwrap(), &roots).unwrap_err();
            assert!(e.contains(".png") && e.contains(".webp"), "{bad}: {e}");
        }
        // Cache roundtrip on WebP
        let canon = root.join("ok.webp").canonicalize().unwrap();
        let mut cache = ImageCache::with_limits(4, usize::MAX);
        let a = cache.get(&canon).unwrap();
        let b = cache.get(&canon).unwrap();
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(cache.decodes, 1);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn g04_image_policy_allows_inside_roots_and_denies_outside() {
        let root = tmpdir("pol_root");
        let other = tmpdir("pol_other");
        write_png(&root.join("in.png"), 2, 2, [1, 2, 3, 255]);
        write_png(&other.join("out.png"), 2, 2, [1, 2, 3, 255]);
        std::fs::write(root.join("notes.txt"), b"x").unwrap();
        std::fs::create_dir_all(root.join("sub")).unwrap();
        write_png(&root.join("sub/deep.png"), 2, 2, [1, 2, 3, 255]);
        let roots = vec![root.clone()];

        assert!(resolve_image_path(root.join("in.png").to_str().unwrap(), &roots).is_ok());
        assert!(resolve_image_path(root.join("sub/deep.png").to_str().unwrap(), &roots).is_ok());
        let e = resolve_image_path(other.join("out.png").to_str().unwrap(), &roots).unwrap_err();
        assert!(e.contains("permission denied"), "{e}");
        // `..` escape resolves canonically and is denied.
        let sneaky = root.join("sub/../../").join(other.file_name().unwrap()).join("out.png");
        let e = resolve_image_path(sneaky.to_str().unwrap(), &roots).unwrap_err();
        assert!(e.contains("permission denied") || e.contains("not found"), "{e}");
        // Not a png / missing / empty / NUL.
        assert!(resolve_image_path(root.join("notes.txt").to_str().unwrap(), &roots).unwrap_err().contains(".png"));
        assert!(resolve_image_path(root.join("nope.png").to_str().unwrap(), &roots).unwrap_err().contains("not found"));
        assert!(resolve_image_path("", &roots).is_err());
        assert!(resolve_image_path("a\0.png", &roots).is_err());
        // No roots = nothing allowed.
        assert!(resolve_image_path(root.join("in.png").to_str().unwrap(), &[]).is_err());
        // fs-permission policy allows arbitrary paths outside roots while still enforcing ext/size/file checks.
        assert!(resolve_image_path_with_policy(other.join("out.png").to_str().unwrap(), &roots, true).is_ok());
        assert!(resolve_image_path_with_policy(root.join("notes.txt").to_str().unwrap(), &roots, true).is_err());
        assert!(resolve_image_path_with_policy(root.join("nope.png").to_str().unwrap(), &roots, true).is_err());
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(other);
    }

    #[cfg(unix)]
    #[test]
    fn g04_image_policy_denies_symlink_escape() {
        let root = tmpdir("sym_root");
        let other = tmpdir("sym_other");
        write_png(&other.join("secret.png"), 2, 2, [9, 9, 9, 255]);
        std::os::unix::fs::symlink(other.join("secret.png"), root.join("link.png")).unwrap();
        let e = resolve_image_path(root.join("link.png").to_str().unwrap(), &[root.clone()]).unwrap_err();
        assert!(e.contains("permission denied"), "{e}");
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(other);
    }

    #[test]
    fn g04_image_cache_decodes_once_invalidates_on_change_and_evicts_lru() {
        let d = tmpdir("cache");
        let (a, b, c) = (d.join("a.png"), d.join("b.png"), d.join("c.png"));
        write_png(&a, 4, 4, [255, 0, 0, 255]);
        write_png(&b, 4, 4, [0, 255, 0, 255]);
        write_png(&c, 4, 4, [0, 0, 255, 255]);
        let (a, b, c) = (a.canonicalize().unwrap(), b.canonicalize().unwrap(), c.canonicalize().unwrap());
        let mut cache = ImageCache::with_limits(2, usize::MAX);
        let i1 = cache.get(&a).unwrap();
        let i2 = cache.get(&a).unwrap();
        assert!(Arc::ptr_eq(&i1, &i2), "second lookup is the cached decode");
        assert_eq!(cache.decodes, 1);
        // File change (size differs) -> re-decode.
        write_png(&a, 5, 5, [255, 0, 0, 255]);
        let i3 = cache.get(&a).unwrap();
        assert_eq!((i3.w, i3.h), (5, 5));
        assert_eq!(cache.decodes, 2);
        // LRU: a, b cached; touch a; adding c evicts b.
        cache.get(&b).unwrap();
        cache.get(&a).unwrap();
        cache.get(&c).unwrap();
        assert_eq!(cache.len(), 2);
        let before = cache.decodes;
        cache.get(&a).unwrap();
        assert_eq!(cache.decodes, before, "a survived (recently used)");
        cache.get(&b).unwrap();
        assert_eq!(cache.decodes, before + 1, "b was evicted and re-decoded");
        // Byte bound: a budget below one image still keeps the newest one.
        let mut tiny = ImageCache::with_limits(8, 1);
        tiny.get(&a).unwrap();
        tiny.get(&b).unwrap();
        assert_eq!(tiny.len(), 1);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn g04_image_handles_are_bounded_and_freeable() {
        let d = tmpdir("hnd");
        let f = d.join("h.png");
        write_png(&f, 2, 2, [1, 1, 1, 255]);
        let img = Arc::new(decode_png(&std::fs::read(&f).unwrap()).unwrap());
        let mut h = ImageHandles::new();
        let first = h.insert(img.clone()).unwrap();
        for _ in 1..MAX_HANDLES {
            h.insert(img.clone()).unwrap();
        }
        assert!(h.insert(img.clone()).is_err(), "handle table is bounded");
        assert_eq!(h.len(), MAX_HANDLES);
        assert!(h.free(first));
        assert!(!h.free(first), "double free is a no-op false");
        assert!(h.get(first).is_none());
        assert!(h.insert(img).is_ok());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn g04_round_rect_path_geometry() {
        let p = round_rect_path(10.0, 20.0, 100.0, 40.0, 8.0).unwrap();
        let b = p.bounds();
        assert!((b.left() - 10.0).abs() < 0.01 && (b.top() - 20.0).abs() < 0.01);
        assert!((b.right() - 110.0).abs() < 0.01 && (b.bottom() - 60.0).abs() < 0.01);
        // radius clamps to half the short side: a pill, never inverted.
        let pill = round_rect_path(0.0, 0.0, 100.0, 20.0, 999.0).unwrap();
        assert!((pill.bounds().height() - 20.0).abs() < 0.01);
        // zero radius = plain rect (5 verbs: move/3 lines/close at most)
        let sq = round_rect_path(0.0, 0.0, 10.0, 10.0, 0.0).unwrap();
        assert!((sq.bounds().width() - 10.0).abs() < 0.01);
        assert!(round_rect_path(0.0, 0.0, 0.0, 10.0, 2.0).is_none(), "degenerate -> nothing");
    }

    #[test]
    fn g04_shape_path_mapping() {
        let poly = PxShape::Poly { pts: vec![(0.0, 0.0), (10.0, 5.0), (20.0, 0.0)], closed: false };
        let b = shape_path(&poly).unwrap().bounds();
        assert!((b.width() - 20.0).abs() < 0.01 && (b.height() - 5.0).abs() < 0.01);
        assert!(shape_path(&PxShape::Poly { pts: vec![(1.0, 1.0)], closed: false }).is_none());
        assert!(shape_path(&PxShape::Poly { pts: vec![], closed: true }).is_none());
        let c = shape_path(&PxShape::Circle { cx: 50.0, cy: 40.0, r: 10.0 }).unwrap().bounds();
        assert!((c.left() - 40.0).abs() < 0.01 && (c.bottom() - 50.0).abs() < 0.01);
        // stroke style: round for paths once thick, miter for rects.
        let s = stroke_for(&poly, 1.0);
        assert!(matches!(s.line_cap, LineCap::Butt) && matches!(s.line_join, LineJoin::Round));
        assert!(matches!(stroke_for(&poly, 3.0).line_cap, LineCap::Round));
        assert!(matches!(
            stroke_for(&PxShape::Rect { x: 0.0, y: 0.0, w: 1.0, h: 1.0 }, 2.0).line_join,
            LineJoin::Miter
        ));
    }

    #[test]
    fn g04_fill_rect_is_crisp_when_aligned_and_alpha_blends() {
        let (bw, bh) = (20u32, 20u32);
        let mut frame = vec![0x00_10_20_30u32; (bw * bh) as usize];
        let prims = vec![
            PxPrim::Fill { shape: PxShape::Rect { x: 2.0, y: 2.0, w: 4.0, h: 4.0 }, color: [255, 0, 0, 255] },
            PxPrim::Fill { shape: PxShape::Rect { x: 10.0, y: 2.0, w: 4.0, h: 4.0 }, color: [255, 255, 255, 128] },
        ];
        paint_prims(&mut frame, bw, bh, (0, 0, bw as i32, bh as i32), 0.0, 0.0, &prims, &mut no_text());
        assert_eq!(px(&frame, bw, 2, 2), [255, 0, 0]);
        assert_eq!(px(&frame, bw, 5, 5), [255, 0, 0]);
        assert_eq!(px(&frame, bw, 6, 2), [0x10, 0x20, 0x30], "no AA bleed past an aligned edge");
        assert_eq!(px(&frame, bw, 1, 2), [0x10, 0x20, 0x30]);
        let m = px(&frame, bw, 11, 3);
        // 50% white over (16,32,48) ~ (135,143,151)
        for (got, want) in m.iter().zip([135i32, 143, 151]) {
            assert!((*got as i32 - want).abs() <= 2, "alpha blend {m:?}");
        }
        assert_eq!(px(&frame, bw, 0, 0), [0x10, 0x20, 0x30], "untouched pixels keep the frame");
    }

    #[test]
    fn g04_composite_handles_odd_widths_and_sparse_pixels() {
        // Width 7 (not a multiple of 4) exercises the remainder lane; a lone
        // opaque pixel in an otherwise empty pixmap must land exactly once.
        let mut pm = Pixmap::new(7, 3).unwrap();
        let mut paint = Paint::default();
        paint.set_color_rgba8(255, 0, 0, 255);
        pm.fill_rect(SkRect::from_xywh(6.0, 2.0, 1.0, 1.0).unwrap(), &paint, Transform::identity(), None);
        pm.fill_rect(SkRect::from_xywh(1.0, 0.0, 1.0, 1.0).unwrap(), &paint, Transform::identity(), None);
        let mut frame = vec![0x00_01_02_03u32; 12 * 5];
        composite_pixmap(&mut frame, 12, &pm, 2, 1);
        let hits: Vec<(usize, usize)> = (0..5usize)
            .flat_map(|y| (0..12usize).map(move |x| (x, y)))
            .filter(|&(x, y)| frame[y * 12 + x] == 0x00FF0000)
            .collect();
        assert_eq!(hits, vec![(3, 1), (8, 3)]);
        assert_eq!(frame.iter().filter(|p| **p == 0x00010203).count(), 60 - 2);
    }

    #[test]
    fn g04_diagonal_line_is_antialiased() {
        let (bw, bh) = (40u32, 40u32);
        let mut frame = vec![0u32; (bw * bh) as usize];
        let prims = vec![PxPrim::Stroke {
            shape: PxShape::Poly { pts: vec![(2.0, 2.0), (38.0, 20.0)], closed: false },
            width: 1.0,
            color: [255, 255, 255, 255],
        }];
        paint_prims(&mut frame, bw, bh, (0, 0, 40, 40), 0.0, 0.0, &prims, &mut no_text());
        let mut partial = 0;
        let mut full = 0;
        for p in &frame {
            let v = p & 0xFF;
            if v > 0 && v < 255 {
                partial += 1;
            } else if v == 255 {
                full += 1;
            }
        }
        assert!(partial >= 20, "AA edges give intermediate coverage ({partial})");
        assert!(partial + full >= 36, "line is continuous across its extent");
    }

    #[test]
    fn g04_clip_rect_confines_paint_and_origin_offsets() {
        let (bw, bh) = (30u32, 30u32);
        let mut frame = vec![0u32; (bw * bh) as usize];
        // Fill rect much bigger than the clip, placed with a nonzero origin.
        let prims = vec![PxPrim::Fill {
            shape: PxShape::Rect { x: -100.0, y: -100.0, w: 500.0, h: 500.0 },
            color: [0, 255, 0, 255],
        }];
        paint_prims(&mut frame, bw, bh, (5, 6, 15, 16), 5.0, 6.0, &prims, &mut no_text());
        for y in 0..bh {
            for x in 0..bw {
                let inside = (5..15).contains(&x) && (6..16).contains(&y);
                assert_eq!(px(&frame, bw, x, y)[1] == 255, inside, "({x},{y})");
            }
        }
        // Clip past the frame edges is clamped, not a panic.
        let mut f2 = vec![0u32; (bw * bh) as usize];
        paint_prims(&mut f2, bw, bh, (-50, -50, 500, 500), 0.0, 0.0, &prims, &mut no_text());
        assert_eq!(px(&f2, bw, 29, 29)[1], 255);
        // Empty clip: untouched.
        let mut f3 = vec![0u32; (bw * bh) as usize];
        paint_prims(&mut f3, bw, bh, (10, 10, 10, 20), 0.0, 0.0, &prims, &mut no_text());
        assert!(f3.iter().all(|p| *p == 0));
    }

    #[test]
    fn g04_text_flushes_shapes_first_so_order_is_command_order() {
        let (bw, bh) = (10u32, 10u32);
        let mut frame = vec![0u32; (bw * bh) as usize];
        let prims = vec![
            PxPrim::Fill { shape: PxShape::Rect { x: 0.0, y: 0.0, w: 10.0, h: 10.0 }, color: [255, 0, 0, 255] },
            PxPrim::Text { x: 1.0, y: 2.0, size: 12.0, text: "T".into(), color: [1, 2, 3, 255] },
            PxPrim::Fill { shape: PxShape::Rect { x: 0.0, y: 0.0, w: 5.0, h: 10.0 }, color: [0, 0, 255, 255] },
        ];
        let mut seen: Vec<(u32, f32, f32)> = Vec::new();
        let mut cb = |f: &mut [u32], x: f32, y: f32, _s: f32, _t: &str, _c: [u8; 4]| {
            // At the time text is drawn the FIRST rect is already in the
            // frame, the second one is not.
            seen.push((f[(5 * bw + 4) as usize], x, y));
            seen.push((f[(5 * bw + 9) as usize], x, y));
        };
        paint_prims(&mut frame, bw, bh, (0, 0, 10, 10), 3.0, 4.0, &prims, &mut cb);
        assert_eq!(seen[0].0, 0x00FF0000, "red already composited when text runs");
        assert_eq!(seen[1].0, 0x00FF0000);
        assert_eq!(seen[0].1, 4.0, "text origin = TUI origin + relative x");
        assert_eq!(seen[0].2, 6.0);
        assert_eq!(px(&frame, bw, 4, 5), [0, 0, 255], "later shape lands on top of text order");
        assert_eq!(px(&frame, bw, 9, 5), [255, 0, 0]);
    }

    #[test]
    fn g04_empty_or_text_only_lists_never_touch_the_scratch_pixmap() {
        let (bw, bh) = (10u32, 10u32);
        let mut frame = vec![7u32; (bw * bh) as usize];
        SCRATCH.with(|s| *s.borrow_mut() = Vec::new());
        paint_prims(&mut frame, bw, bh, (0, 0, 10, 10), 0.0, 0.0, &[], &mut no_text());
        let texts = vec![PxPrim::Text { x: 0.0, y: 0.0, size: 10.0, text: "a".into(), color: [0; 4] }];
        let mut n = 0;
        paint_prims(&mut frame, bw, bh, (0, 0, 10, 10), 0.0, 0.0, &texts, &mut |_, _, _, _, _, _| n += 1);
        assert_eq!(n, 1);
        assert_eq!(SCRATCH.with(|s| s.borrow().capacity()), 0, "no pixmap was ever allocated");
        assert!(frame.iter().all(|p| *p == 7));
        // A shape frame allocates once, then the buffer is retained+reused.
        let shape = vec![PxPrim::Fill { shape: PxShape::Rect { x: 0.0, y: 0.0, w: 2.0, h: 2.0 }, color: [1, 2, 3, 255] }];
        paint_prims(&mut frame, bw, bh, (0, 0, 10, 10), 0.0, 0.0, &shape, &mut no_text());
        let cap = SCRATCH.with(|s| s.borrow().capacity());
        assert!(cap >= 10 * 10 * 4);
        paint_prims(&mut frame, bw, bh, (0, 0, 10, 10), 0.0, 0.0, &shape, &mut no_text());
        assert_eq!(SCRATCH.with(|s| s.borrow().capacity()), cap, "scratch reused, not regrown");
    }

    #[test]
    fn g04_image_draws_scaled_with_alpha() {
        let d = tmpdir("imgdraw");
        let f = d.join("sq.png");
        write_png(&f, 2, 2, [255, 0, 0, 255]);
        let img = PxImageRef(Arc::new(decode_png(&std::fs::read(&f).unwrap()).unwrap()));
        let (bw, bh) = (20u32, 20u32);
        let mut frame = vec![0u32; (bw * bh) as usize];
        let prims = vec![PxPrim::Image {
            img: img.clone(),
            x: 4.0,
            y: 4.0,
            w: 8.0,
            h: 8.0,
            alpha: 1.0,
            tint: [1.0, 1.0, 1.0],
            gain: 1.0,
        }];
        paint_prims(&mut frame, bw, bh, (0, 0, 20, 20), 0.0, 0.0, &prims, &mut no_text());
        assert_eq!(px(&frame, bw, 4, 4), [255, 0, 0], "scaled 2x2 -> 8x8 covers the target");
        assert_eq!(px(&frame, bw, 11, 11), [255, 0, 0]);
        assert_eq!(px(&frame, bw, 12, 12), [0, 0, 0], "nothing beyond w/h");
        assert_eq!(px(&frame, bw, 3, 4), [0, 0, 0]);
        // Half opacity.
        let mut f2 = vec![0u32; (bw * bh) as usize];
        let half = vec![PxPrim::Image {
            img,
            x: 0.0,
            y: 0.0,
            w: 4.0,
            h: 4.0,
            alpha: 0.5,
            tint: [1.0, 1.0, 1.0],
            gain: 1.0,
        }];
        paint_prims(&mut f2, bw, bh, (0, 0, 20, 20), 0.0, 0.0, &half, &mut no_text());
        let r = px(&f2, bw, 1, 1)[0] as i32;
        assert!((r - 128).abs() <= 3, "50% image over black ~128, got {r}");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn g04_image_tint_and_gain_multiply_and_clamp() {
        let d = tmpdir("imglight");
        let f = d.join("mid.png");
        // Base RGB = [100, 80, 60], alpha = 255
        write_png(&f, 2, 2, [100, 80, 60, 255]);
        let img = PxImageRef(Arc::new(decode_image(&std::fs::read(&f).unwrap()).unwrap()));
        let (bw, bh) = (10u32, 10u32);

        // 1. Default identity (tint=white, gain=1.0) matches base pixels exactly
        let mut f_id = vec![0u32; (bw * bh) as usize];
        let p_id = vec![PxPrim::Image {
            img: img.clone(), x: 0.0, y: 0.0, w: 4.0, h: 4.0, alpha: 1.0,
            tint: [1.0, 1.0, 1.0], gain: 1.0,
        }];
        paint_prims(&mut f_id, bw, bh, (0, 0, 10, 10), 0.0, 0.0, &p_id, &mut no_text());
        assert_eq!(px(&f_id, bw, 1, 1), [100, 80, 60]);

        // 2. gain = 2.0 doubles brightness (clamped at 255)
        let mut f_g2 = vec![0u32; (bw * bh) as usize];
        let p_g2 = vec![PxPrim::Image {
            img: img.clone(), x: 0.0, y: 0.0, w: 4.0, h: 4.0, alpha: 1.0,
            tint: [1.0, 1.0, 1.0], gain: 2.0,
        }];
        paint_prims(&mut f_g2, bw, bh, (0, 0, 10, 10), 0.0, 0.0, &p_g2, &mut no_text());
        assert_eq!(px(&f_g2, bw, 1, 1), [200, 160, 120]);

        // 3. tint = #808080 (~0.502) halves brightness
        let mut f_t = vec![0u32; (bw * bh) as usize];
        let p_t = vec![PxPrim::Image {
            img: img.clone(), x: 0.0, y: 0.0, w: 4.0, h: 4.0, alpha: 1.0,
            tint: [128.0 / 255.0, 128.0 / 255.0, 128.0 / 255.0], gain: 1.0,
        }];
        paint_prims(&mut f_t, bw, bh, (0, 0, 10, 10), 0.0, 0.0, &p_t, &mut no_text());
        assert_eq!(px(&f_t, bw, 1, 1), [50, 40, 30]);

        // 4. Combined tint + gain + alpha over black
        let mut f_mix = vec![0u32; (bw * bh) as usize];
        let p_mix = vec![PxPrim::Image {
            img, x: 0.0, y: 0.0, w: 4.0, h: 4.0, alpha: 0.5,
            tint: [1.0, 0.5, 0.0], gain: 2.0,
        }];
        paint_prims(&mut f_mix, bw, bh, (0, 0, 10, 10), 0.0, 0.0, &p_mix, &mut no_text());
        let got = px(&f_mix, bw, 1, 1);
        assert!((got[0] as i32 - 100).abs() <= 2, "r={}", got[0]);
        assert!((got[1] as i32 - 40).abs() <= 2, "g={}", got[1]);
        assert_eq!(got[2], 0, "b={}", got[2]);

        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn release_plugin_root_evicts_only_matching_plugin() {
        let base = std::env::temp_dir().join(format!("pyro_memclose_test_{}", std::process::id()));
        let dir_a = base.join("plugin_a");
        let dir_b = base.join("plugin_b");
        let _ = std::fs::create_dir_all(&dir_a);
        let _ = std::fs::create_dir_all(&dir_b);
        let path_a = dir_a.join("a.png");
        let path_b = dir_b.join("b.png");
        write_png(&path_a, 4, 4, [200, 100, 50, 255]);
        write_png(&path_b, 4, 4, [200, 100, 50, 255]);
        let canon_a = std::fs::canonicalize(&dir_a).unwrap();
        let canon_b = std::fs::canonicalize(&dir_b).unwrap();

        let img_a = load_image(path_a.to_str().unwrap(), &[canon_a.clone()]).unwrap();
        let img_b = load_image(path_b.to_str().unwrap(), &[canon_b.clone()]).unwrap();
        // Populate LIT_CACHE for both images.
        let mut frame = vec![0u32; 16];
        paint_prims(
            &mut frame, 4, 4, (0, 0, 4, 4), 0.0, 0.0,
            &[
                PxPrim::Image { img: PxImageRef(img_a.clone()), x: 0.0, y: 0.0, w: 4.0, h: 4.0, alpha: 1.0, tint: [0.8, 0.8, 0.8], gain: 1.2 },
                PxPrim::Image { img: PxImageRef(img_b.clone()), x: 0.0, y: 0.0, w: 4.0, h: 4.0, alpha: 1.0, tint: [0.8, 0.8, 0.8], gain: 1.2 },
            ],
            &mut no_text(),
        );
        drop(img_a);
        drop(img_b);
        let (n_before, b_before, lit_before) = cache_stats_for_test();
        assert!(n_before >= 2 && b_before > 0 && lit_before >= 2);

        let (evicted, purged) = release_plugin_root(&canon_a);
        assert_eq!(evicted, 1, "should evict only plugin_a image");
        assert_eq!(purged, 1, "should purge only plugin_a lit pixmap");

        let (n_after, _, _) = cache_stats_for_test();
        assert_eq!(n_after, n_before - 1);
        // plugin_b must still be cached (release_plugin_root(&canon_b) evicts 1).
        let (evicted_b, purged_b) = release_plugin_root(&canon_b);
        assert_eq!(evicted_b, 1, "plugin_b should still have been cached");
        assert_eq!(purged_b, 1, "plugin_b lit pixmap should still have been cached");

        let _ = std::fs::remove_dir_all(&base);
    }
}
