//! Plugin-defined OS mouse cursor API (`pyro.term.set_cursor`, `pyro.tui.set_cursor`).
//!
//! Decodes PNG/WebP plugin images safely within the plugin root (reusing
//! `pixel_layer::resolve_image_path`), scales to DPI within OS cursor limits,
//! and caches decoded RGBA frames so pointer movement never re-decodes images.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Conservative cross-OS maximum cursor dimension (logical * DPI scale).
/// Windows reliably accepts up to 128px; macOS/Linux X11/Wayland accept up to 128px+.
pub const MAX_CURSOR_SIZE: u32 = 128;

/// Default logical cursor size when `opts.size` is omitted.
pub const DEFAULT_CURSOR_SIZE: u32 = 32;

/// Declarative cursor specification stored per Workarea TUI tab or Popup TUI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CursorSpec {
    /// Restore Pyro / OS default cursor.
    Default,
    /// Hide the OS cursor while over this target's content area.
    Hidden {
        /// Owning plugin id for cleanup on unload/reload.
        owner_plugin: Option<String>,
    },
    /// Display a custom PNG/WebP image as the OS cursor.
    Image {
        /// Canonicalized path verified inside the plugin's allowed root(s).
        path: PathBuf,
        /// Hotspot X in logical pixels (relative to `size` or image width).
        hot_x: u16,
        /// Hotspot Y in logical pixels (relative to `size` or image height).
        hot_y: u16,
        /// Optional requested logical target size (square fit preserving aspect ratio).
        size: Option<u32>,
        /// Owning plugin id for cache eviction on unload/reload.
        owner_plugin: Option<String>,
    },
}

impl CursorSpec {
    /// Owning plugin id, if set (for cleanup on unload/reload).
    pub fn owner_plugin(&self) -> Option<&str> {
        match self {
            CursorSpec::Default => None,
            CursorSpec::Hidden { owner_plugin } => owner_plugin.as_deref(),
            CursorSpec::Image { owner_plugin, .. } => owner_plugin.as_deref(),
        }
    }
}

/// Cache key identifying a DPI-scaled, decoded custom cursor bitmap.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CursorCacheKey {
    pub path: PathBuf,
    pub target_px: u32,
    pub hot_x: u16,
    pub hot_y: u16,
}

impl CursorCacheKey {
    /// Build a canonical DPI-scaled cache key shared by `CursorCache` and OS handle cache.
    pub fn from_spec(
        path: &Path,
        hot_x: u16,
        hot_y: u16,
        size: Option<u32>,
        dpi_scale: f64,
    ) -> Self {
        Self {
            path: path.to_path_buf(),
            target_px: scaled_cursor_px(size, dpi_scale),
            hot_x: scale_hotspot(hot_x, dpi_scale),
            hot_y: scale_hotspot(hot_y, dpi_scale),
        }
    }
}

/// Decoded RGBA8 cursor ready to hand to `winit::window::CustomCursor::from_rgba`.
#[derive(Debug, Clone)]
pub struct DecodedCursor {
    pub width: u16,
    pub height: u16,
    pub rgba: Vec<u8>,
    pub hot_x: u16,
    pub hot_y: u16,
}

/// In-memory cache of decoded RGBA cursor bitmaps, tagged by owning plugin id.
#[derive(Default)]
pub struct CursorCache {
    entries: HashMap<CursorCacheKey, (Option<String>, DecodedCursor)>,
    generation: u64,
}

impl CursorCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn bump_generation(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Look up or decode+cache a cursor image at `dpi_scale`.
    pub fn get_or_load(
        &mut self,
        path: &Path,
        hot_x: u16,
        hot_y: u16,
        size: Option<u32>,
        dpi_scale: f64,
        owner_plugin: Option<&str>,
    ) -> Result<DecodedCursor, String> {
        let key = CursorCacheKey::from_spec(path, hot_x, hot_y, size, dpi_scale);
        if let Some((_, cached)) = self.entries.get(&key) {
            return Ok(cached.clone());
        }
        let decoded = decode_cursor_file(path, key.target_px, key.hot_x, key.hot_y)?;
        self.entries.insert(
            key,
            (owner_plugin.map(|s| s.to_string()), decoded.clone()),
        );
        Ok(decoded)
    }

    /// Evict all cached cursors owned by `plugin_id`. Returns count removed.
    pub fn evict_plugin(&mut self, plugin_id: &str) -> usize {
        let before = self.entries.len();
        self.entries
            .retain(|_, (owner, _)| owner.as_deref() != Some(plugin_id));
        let removed = before - self.entries.len();
        if removed > 0 {
            self.bump_generation();
        }
        removed
    }

    /// Evict all cached cursors for a specific canonical file path.
    pub fn evict_path(&mut self, path: &Path) -> usize {
        let before = self.entries.len();
        self.entries.retain(|k, _| k.path != path);
        let removed = before - self.entries.len();
        if removed > 0 {
            self.bump_generation();
        }
        removed
    }

    /// Clear all cached cursor bitmaps.
    pub fn clear(&mut self) {
        if !self.entries.is_empty() {
            self.entries.clear();
            self.bump_generation();
        }
    }
}

/// Validate a plugin cursor spec string (`"default"`, `"none"`, or relative PNG/WebP path).
pub fn parse_cursor_spec(
    raw: &str,
    hot_x: Option<u16>,
    hot_y: Option<u16>,
    size: Option<u32>,
    roots: &[PathBuf],
    owner_plugin: Option<String>,
) -> Result<CursorSpec, String> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("default") || trimmed.is_empty() {
        return Ok(CursorSpec::Default);
    }
    if trimmed.eq_ignore_ascii_case("none") || trimmed.eq_ignore_ascii_case("hidden") {
        return Ok(CursorSpec::Hidden { owner_plugin });
    }
    // Enforce PNG/WebP extension allowlist before hitting disk.
    let lower = trimmed.to_ascii_lowercase();
    if !lower.ends_with(".png") && !lower.ends_with(".webp") {
        return Err(format!(
            "unsupported cursor image format (expected .png or .webp): {raw}"
        ));
    }
    // Resolve relative paths against allowed plugin root(s), then verify strict canonical containment.
    let raw_path = Path::new(trimmed);
    let canon = if raw_path.is_absolute() {
        crate::pixel_layer::resolve_image_path(trimmed, roots)?
    } else {
        let mut found = None;
        let mut last_err = format!("image not found: {raw}");
        for r in roots {
            let candidate = r.join(raw_path);
            let cand_str = candidate.to_string_lossy();
            match crate::pixel_layer::resolve_image_path(&cand_str, roots) {
                Ok(p) => {
                    found = Some(p);
                    break;
                }
                Err(e) => last_err = e,
            }
        }
        match found {
            Some(p) => p,
            None => return Err(last_err),
        }
    };
    if let Some(sz) = size {
        if sz == 0 {
            return Err("cursor size must be >= 1".to_string());
        }
    }
    Ok(CursorSpec::Image {
        path: canon,
        hot_x: hot_x.unwrap_or(0),
        hot_y: hot_y.unwrap_or(0),
        size,
        owner_plugin,
    })
}

/// Compute target physical pixel dimension clamped within OS cursor limits.
pub fn scaled_cursor_px(requested_logical: Option<u32>, dpi_scale: f64) -> u32 {
    let base = requested_logical.unwrap_or(DEFAULT_CURSOR_SIZE).max(1);
    let scale = if dpi_scale.is_finite() && dpi_scale > 0.0 {
        dpi_scale
    } else {
        1.0
    };
    ((base as f64) * scale).round().clamp(1.0, MAX_CURSOR_SIZE as f64) as u32
}

pub fn scale_hotspot(h: u16, dpi_scale: f64) -> u16 {
    let scale = if dpi_scale.is_finite() && dpi_scale > 0.0 {
        dpi_scale
    } else {
        1.0
    };
    ((h as f64) * scale).round().clamp(0.0, (MAX_CURSOR_SIZE - 1) as f64) as u16
}

/// Decode a PNG/WebP file from disk into RGBA8, resized to fit `target_px` if needed.
fn decode_cursor_file(
    path: &Path,
    target_px: u32,
    hot_x: u16,
    hot_y: u16,
) -> Result<DecodedCursor, String> {
    let img = image::open(path)
        .map_err(|e| format!("failed to decode cursor image '{}': {e}", path.display()))?;
    let (ow, oh) = (img.width().max(1), img.height().max(1));
    let cap = target_px.clamp(1, MAX_CURSOR_SIZE);
    let resized = if ow != cap || oh != cap {
        img.resize(cap, cap, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let rgba_img = resized.to_rgba8();
    let (w, h) = (rgba_img.width(), rgba_img.height());
    if w == 0 || h == 0 || w > MAX_CURSOR_SIZE || h > MAX_CURSOR_SIZE {
        return Err(format!("invalid cursor dimensions: {w}x{h}"));
    }
    let hx = hot_x.min((w - 1) as u16);
    let hy = hot_y.min((h - 1) as u16);
    Ok(DecodedCursor {
        width: w as u16,
        height: h as u16,
        rgba: rgba_img.into_raw(),
        hot_x: hx,
        hot_y: hy,
    })
}

/// Scope predicate: custom cursor applies ONLY when the pointer lies inside
/// the active target's content rectangle and no blocking overlay sits on top.
pub fn should_apply_custom_cursor(
    inside_content_rect: bool,
    has_blocking_overlay: bool,
    spec: Option<&CursorSpec>,
) -> bool {
    inside_content_rect && !has_blocking_overlay && spec.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pyro_cursor_test_{name}_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_tiny_png(path: &Path, w: u32, h: u32) {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba([220, 180, 90, 255]));
        img.save(path).unwrap();
    }

    #[test]
    fn parse_default_and_none() {
        assert_eq!(
            parse_cursor_spec("default", None, None, None, &[], None).unwrap(),
            CursorSpec::Default
        );
        assert_eq!(
            parse_cursor_spec("none", None, None, None, &[], Some("p1".to_string())).unwrap(),
            CursorSpec::Hidden {
                owner_plugin: Some("p1".to_string())
            }
        );
    }

    #[test]
    fn reject_bad_extension_and_traversal() {
        let root = make_temp_dir("badext");
        assert!(parse_cursor_spec("cursor.bmp", None, None, None, &[root.clone()], None).is_err());
        assert!(parse_cursor_spec("../../etc/passwd", None, None, None, &[root.clone()], None).is_err());
        assert!(parse_cursor_spec("missing.png", None, None, None, &[root.clone()], None).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cache_load_dpi_scale_and_evict() {
        let root = make_temp_dir("cache");
        let p = root.join("cur.png");
        write_tiny_png(&p, 64, 64);

        let spec = parse_cursor_spec(
            "cur.png",
            Some(8),
            Some(8),
            Some(32),
            &[root.clone()],
            Some("bequest".to_string()),
        )
        .unwrap();
        let CursorSpec::Image { path, hot_x, hot_y, size, owner_plugin } = spec else {
            panic!("expected Image spec");
        };

        let mut cache = CursorCache::new();
        let d1 = cache
            .get_or_load(&path, hot_x, hot_y, size, 2.0, owner_plugin.as_deref())
            .unwrap();
        assert_eq!(d1.width, 64);
        assert_eq!(d1.height, 64);
        assert_eq!(d1.hot_x, 16);
        assert_eq!(d1.hot_y, 16);
        assert_eq!(cache.len(), 1);

        // Second lookup hits cache even if the file is removed from disk!
        std::fs::remove_file(&p).unwrap();
        let d2 = cache
            .get_or_load(&path, hot_x, hot_y, size, 2.0, owner_plugin.as_deref())
            .unwrap();
        assert_eq!(d2.width, 64);
        assert_eq!(cache.len(), 1);

        // Unrelated plugin eviction does not drop bequest cursor.
        assert_eq!(cache.evict_plugin("other"), 0);
        assert_eq!(cache.len(), 1);

        // Owning plugin eviction clears it cleanly and bumps generation.
        let gen_before = cache.generation();
        assert_eq!(cache.evict_plugin("bequest"), 1);
        assert!(cache.is_empty());
        assert_eq!(cache.generation(), gen_before + 1);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn dpi_clamps_to_os_max_size() {
        assert_eq!(scaled_cursor_px(Some(32), 1.0), 32);
        assert_eq!(scaled_cursor_px(Some(32), 2.0), 64);
        assert_eq!(scaled_cursor_px(Some(128), 3.0), MAX_CURSOR_SIZE);
    }

    #[test]
    fn scope_predicate_blocks_chrome_and_overlays() {
        let h = CursorSpec::Hidden { owner_plugin: None };
        assert!(should_apply_custom_cursor(true, false, Some(&h)));
        assert!(!should_apply_custom_cursor(false, false, Some(&h)));
        assert!(!should_apply_custom_cursor(true, true, Some(&h)));
        assert!(!should_apply_custom_cursor(true, false, None));
    }

    #[test]
    fn cache_key_uses_dpi_scaled_hotspot() {
        let p = Path::new("/tmp/cur.png");
        let k1 = CursorCacheKey::from_spec(p, 8, 10, Some(32), 1.0);
        let k2 = CursorCacheKey::from_spec(p, 8, 10, Some(32), 2.0);
        assert_eq!((k1.target_px, k1.hot_x, k1.hot_y), (32, 8, 10));
        assert_eq!((k2.target_px, k2.hot_x, k2.hot_y), (64, 16, 20));
        assert_ne!(k1, k2);
    }

    #[test]
    fn hidden_cursor_tracks_owner_plugin() {
        let spec = parse_cursor_spec("hidden", None, None, None, &[], Some("myplug".to_string())).unwrap();
        assert_eq!(spec.owner_plugin(), Some("myplug"));
        assert_eq!(CursorSpec::Default.owner_plugin(), None);
    }

    #[test]
    fn cache_evict_bumps_generation_only_when_removed() {
        let root = make_temp_dir("gen");
        let p = root.join("cur.png");
        write_tiny_png(&p, 16, 16);
        let canon = std::fs::canonicalize(&p).unwrap();
        let mut cache = CursorCache::new();
        assert_eq!(cache.generation(), 0);
        cache.get_or_load(&canon, 0, 0, Some(16), 1.0, Some("plug_a")).unwrap();
        assert_eq!(cache.evict_plugin("plug_b"), 0);
        assert_eq!(cache.generation(), 0);
        assert_eq!(cache.evict_plugin("plug_a"), 1);
        assert_eq!(cache.generation(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }
}
