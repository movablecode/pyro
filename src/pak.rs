//! Virtual ZIP-based plugin package (`.pak`) reader, registry, packer, and verifier.
//!
//! `.pak` files are standard ZIP archives (deflate/store) that Pyro reads directly
//! in memory without extracting to disk. They are a packaging/distribution format
//! (not DRM or encryption). Development directories always take precedence over `.pak`.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use sha2::{Digest, Sha256};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

/// Safety limit for a single uncompressed entry read from a `.pak` archive.
pub const MAX_PAK_ENTRY_BYTES: usize = 64 * 1024 * 1024; // 64 MiB

/// Global registry of opened `.pak` archives keyed by canonical file path.
fn registry() -> &'static Mutex<HashMap<PathBuf, Arc<PakArchive>>> {
    static REG: OnceLock<Mutex<HashMap<PathBuf, Arc<PakArchive>>>> = OnceLock::new();
    REG.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Normalize and validate an internal `.pak` entry path.
///
/// Rejects empty paths, NUL bytes, absolute paths, drive prefixes, and `..` traversal.
pub fn normalize_entry_path(raw: &str) -> Result<String, String> {
    if raw.contains('\0') {
        return Err("pak entry path contains NUL byte".to_string());
    }
    let replaced = raw.replace('\\', "/");
    let trimmed = replaced.trim();
    if trimmed.is_empty() {
        return Err("pak entry path is empty".to_string());
    }
    if trimmed.starts_with('/') {
        return Err(format!("pak entry path must be relative: {raw}"));
    }
    let mut parts: Vec<&str> = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(format!("pak entry path traversal rejected: {raw}"));
        }
        // Reject Windows drive letter prefixes like "C:"
        if seg.len() == 2 && seg.as_bytes()[1] == b':' && seg.as_bytes()[0].is_ascii_alphabetic() {
            return Err(format!("pak entry path must not have drive prefix: {raw}"));
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        return Err("pak entry path is empty".to_string());
    }
    Ok(parts.join("/"))
}

/// Returns true if `path` has a `.pak` extension (case-insensitive).
pub fn is_pak_path(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pak"))
}

/// Splits a path like `<dir>/<name>.pak/assets/logo.png` into `(<dir>/<name>.pak, "assets/logo.png")`.
/// Returns `None` if no `.pak` boundary exists in the path.
pub fn split_pak_path(raw: &str) -> Option<(PathBuf, String)> {
    let normalized = raw.replace('\\', "/");
    let mut idx = 0usize;
    let lower = normalized.to_ascii_lowercase();
    while let Some(pos) = lower[idx..].find(".pak/") {
        let split_end = idx + pos + 4; // includes ".pak"
        let pak_part = &normalized[..split_end];
        let inner_part = &normalized[split_end + 1..];
        let pak_path = PathBuf::from(pak_part);
        if pak_path.is_file() {
            return Some((pak_path, inner_part.to_string()));
        }
        idx = split_end + 1;
    }
    None
}

/// Handle to an indexed `.pak` (ZIP) archive. Entries are read lazily into memory.
pub struct PakArchive {
    pub path: PathBuf,
    pub canonical_path: PathBuf,
    pub name: String,
    entries: HashMap<String, usize>,
    archive: Mutex<ZipArchive<BufReader<File>>>,
}

impl PakArchive {
    /// Open and index a `.pak` archive. Rejects corrupt zips and path-traversal entries.
    pub fn open(path: &Path) -> Result<Self, String> {
        let canonical_path =
            std::fs::canonicalize(path).map_err(|e| format!("pak not found '{}': {e}", path.display()))?;
        let file = File::open(&canonical_path)
            .map_err(|e| format!("failed to open pak '{}': {e}", canonical_path.display()))?;
        let mut archive = ZipArchive::new(BufReader::new(file))
            .map_err(|e| format!("invalid pak zip '{}': {e}", canonical_path.display()))?;

        let mut entries = HashMap::with_capacity(archive.len());
        for i in 0..archive.len() {
            let entry = archive
                .by_index(i)
                .map_err(|e| format!("corrupt pak entry #{i} in '{}': {e}", canonical_path.display()))?;
            if entry.is_dir() {
                continue;
            }
            let raw_name = entry
                .name()
                .map_err(|e| format!("invalid entry name #{i} in '{}': {e}", canonical_path.display()))?
                .to_string();
            let norm = normalize_entry_path(&raw_name)?;
            entries.insert(norm, i);
        }

        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("plugin")
            .to_string();

        Ok(Self {
            path: path.to_path_buf(),
            canonical_path,
            name,
            entries,
            archive: Mutex::new(archive),
        })
    }

    /// Returns true if an entry exists at normalized relative path `rel`.
    pub fn contains(&self, rel: &str) -> bool {
        normalize_entry_path(rel)
            .map(|k| self.entries.contains_key(&k))
            .unwrap_or(false)
    }

    /// Number of indexed file entries in the archive.
    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Sorted list of all normalized entry paths.
    pub fn list(&self) -> Vec<String> {
        let mut out: Vec<String> = self.entries.keys().cloned().collect();
        out.sort();
        out
    }

    /// Read raw bytes of an entry directly into memory (never writes to disk).
    pub fn read_bytes(&self, rel: &str) -> Result<Vec<u8>, String> {
        let key = normalize_entry_path(rel)?;
        let &idx = self
            .entries
            .get(&key)
            .ok_or_else(|| format!("entry not found in pak '{}': {key}", self.name))?;
        let mut archive = self
            .archive
            .lock()
            .map_err(|_| "pak archive lock poisoned".to_string())?;
        let entry = archive
            .by_index(idx)
            .map_err(|e| format!("failed reading pak entry '{key}': {e}"))?;
        if entry.size() as usize > MAX_PAK_ENTRY_BYTES {
            return Err(format!(
                "pak entry '{key}' exceeds max size ({} MiB)",
                MAX_PAK_ENTRY_BYTES >> 20
            ));
        }
        let mut buf = Vec::with_capacity(entry.size() as usize);
        let mut limited = entry.take((MAX_PAK_ENTRY_BYTES + 1) as u64);
        limited
            .read_to_end(&mut buf)
            .map_err(|e| format!("decompress error for pak entry '{key}': {e}"))?;
        if buf.len() > MAX_PAK_ENTRY_BYTES {
            return Err(format!(
                "pak entry '{key}' exceeded max size ({} MiB)",
                MAX_PAK_ENTRY_BYTES >> 20
            ));
        }
        Ok(buf)
    }

    /// Read a UTF-8 text entry directly into memory.
    pub fn read_string(&self, rel: &str) -> Result<String, String> {
        let bytes = self.read_bytes(rel)?;
        String::from_utf8(bytes).map_err(|e| format!("pak entry '{rel}' is not valid UTF-8: {e}"))
    }
}

/// Register an opened archive in the global registry.
pub fn register(archive: Arc<PakArchive>) {
    if let Ok(mut reg) = registry().lock() {
        reg.insert(archive.canonical_path.clone(), archive);
    }
}

/// Look up a registered archive by path (canonicalized on lookup).
pub fn get_registered(pak_path: &Path) -> Option<Arc<PakArchive>> {
    let canon = std::fs::canonicalize(pak_path).ok()?;
    let reg = registry().lock().ok()?;
    reg.get(&canon).cloned()
}

/// Look up a registered archive, or open it if `pak_path` is under `allowed_roots`.
pub fn open_or_get_under_roots(pak_path: &Path, allowed_roots: &[PathBuf]) -> Result<Arc<PakArchive>, String> {
    let canon = std::fs::canonicalize(pak_path)
        .map_err(|_| format!("pak not found: {}", pak_path.display()))?;
    let allowed = allowed_roots
        .iter()
        .filter_map(|r| std::fs::canonicalize(r).ok())
        .any(|r| canon.starts_with(&r));
    if !allowed {
        return Err("permission denied: pak path is outside allowed roots".to_string());
    }
    if let Ok(reg) = registry().lock() {
        if let Some(a) = reg.get(&canon) {
            return Ok(a.clone());
        }
    }
    let archive = Arc::new(PakArchive::open(&canon)?);
    register(archive.clone());
    Ok(archive)
}

/// Global registry of multi-pak overlay stacks keyed by plugin name.
fn stack_registry() -> &'static Mutex<HashMap<String, Arc<PakStack>>> {
    static SREG: OnceLock<Mutex<HashMap<String, Arc<PakStack>>>> = OnceLock::new();
    SREG.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Ordered multi-pak overlay stack for a single plugin.
///
/// Later layers override earlier layers (e.g. `[assets.pak, code.pak]` or
/// `[assets.pak, code.pak, patch.pak]`). Single-pak plugins work identically
/// as a 1-layer stack.
pub struct PakStack {
    pub plugin_name: String,
    layers: Vec<Arc<PakArchive>>,
}

impl PakStack {
    pub fn new(plugin_name: impl Into<String>, layers: Vec<Arc<PakArchive>>) -> Self {
        Self {
            plugin_name: plugin_name.into(),
            layers,
        }
    }

    /// Number of layers in the stack.
    #[allow(dead_code)]
    pub fn layer_count(&self) -> usize {
        self.layers.len()
    }

    /// Layer names in load order (earliest first, highest priority last).
    #[allow(dead_code)]
    pub fn layer_names(&self) -> Vec<&str> {
        self.layers.iter().map(|l| l.name.as_str()).collect()
    }

    /// Return the canonical file path of layer `idx`, if in bounds.
    pub fn layer_canonical_path(&self, idx: usize) -> Option<&Path> {
        self.layers.get(idx).map(|l| l.canonical_path.as_path())
    }

    /// Return the index of the highest-priority layer containing `rel`, if any.
    #[allow(dead_code)]
    pub fn resolve_entry_layer(&self, rel: &str) -> Option<usize> {
        let norm = normalize_entry_path(rel).ok()?;
        for (idx, layer) in self.layers.iter().enumerate().rev() {
            if layer.contains(&norm) {
                return Some(idx);
            }
        }
        None
    }

    /// Returns true if any layer contains `rel`.
    #[allow(dead_code)]
    pub fn contains(&self, rel: &str) -> bool {
        self.resolve_entry_layer(rel).is_some()
    }

    /// Read raw bytes from the highest-priority layer containing `rel`.
    #[allow(dead_code)]
    pub fn read_bytes(&self, rel: &str) -> Result<Vec<u8>, String> {
        let norm = normalize_entry_path(rel)?;
        for layer in self.layers.iter().rev() {
            if layer.contains(&norm) {
                return layer.read_bytes(&norm);
            }
        }
        Err(format!(
            "entry not found in pak stack '{}': {norm}",
            self.plugin_name
        ))
    }

    /// Read a UTF-8 entry from the highest-priority layer containing `rel`.
    #[allow(dead_code)]
    pub fn read_string(&self, rel: &str) -> Result<String, String> {
        let bytes = self.read_bytes(rel)?;
        String::from_utf8(bytes)
            .map_err(|e| format!("pak stack entry '{rel}' is not valid UTF-8: {e}"))
    }

    /// Sorted unique list of all entry paths across all layers.
    #[allow(dead_code)]
    pub fn list(&self) -> Vec<String> {
        let mut set = std::collections::BTreeSet::new();
        for layer in &self.layers {
            for entry in layer.list() {
                set.insert(entry);
            }
        }
        set.into_iter().collect()
    }
}

/// Register a multi-pak stack for `plugin_name`.
pub fn register_stack(stack: Arc<PakStack>) {
    if let Ok(mut reg) = stack_registry().lock() {
        reg.insert(stack.plugin_name.clone(), stack);
    }
}

/// Look up a registered multi-pak stack by `plugin_name`.
pub fn get_stack(plugin_name: &str) -> Option<Arc<PakStack>> {
    let reg = stack_registry().lock().ok()?;
    reg.get(plugin_name).cloned()
}

/// Look up a registered multi-pak stack containing the given `.pak` file path.
pub fn get_stack_for_pak_path(pak_path: &Path) -> Option<Arc<PakStack>> {
    let canon = std::fs::canonicalize(pak_path).unwrap_or_else(|_| pak_path.to_path_buf());
    let reg = stack_registry().lock().ok()?;
    for stack in reg.values() {
        if stack.layers.iter().any(|l| l.canonical_path == canon) {
            return Some(stack.clone());
        }
    }
    None
}

/// Layer priority rank for multi-pak companion naming (`<plugin>.<layer>.pak`).
/// Lower rank loads first; higher rank overrides earlier layers.
pub fn pak_layer_rank(layer_name: &str) -> u8 {
    match layer_name.to_ascii_lowercase().as_str() {
        "assets" | "asset" | "art" => 0,
        "audio" | "sound" | "music" => 1,
        "data" | "res" => 2,
        "code" | "src" | "main" => 3,
        "patch" | "hotfix" => 5,
        _ => 4,
    }
}

/// Parse a `.pak` filename stem into `(plugin_group, layer_name)`.
/// E.g. `"mygame.assets.pak"` -> `("mygame", Some("assets"))`,
///      `"mygame.pak"` -> `("mygame", None)`.
pub fn split_pak_group_and_layer(path: &Path) -> (String, Option<String>) {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("plugin");
    if let Some((prefix, suffix)) = stem.rsplit_once('.') {
        if !prefix.is_empty() && !suffix.is_empty() {
            return (prefix.to_string(), Some(suffix.to_string()));
        }
    }
    (stem.to_string(), None)
}

/// Return the highest-priority layer path in this stack.
pub fn highest_layer_path(stack: &PakStack) -> Option<PathBuf> {
    stack.layers.last().map(|l| l.path.clone())
}

/// Remove a registered multi-pak stack.
#[allow(dead_code)]
pub fn unregister_stack(plugin_name: &str) {
    if let Ok(mut reg) = stack_registry().lock() {
        reg.remove(plugin_name);
    }
}

/// Evict a registered archive when a plugin unloads.
#[allow(dead_code)]
pub fn unregister(pak_path: &Path) {
    let canon = std::fs::canonicalize(pak_path).unwrap_or_else(|_| pak_path.to_path_buf());
    if let Ok(mut reg) = registry().lock() {
        reg.remove(&canon);
    }
}

/// Read raw bytes from a `<pak_path>/<inner_rel>` virtual path, enforcing `allowed_roots`.
/// Checks any registered multi-pak `PakStack` containing `pak_path` before falling back
/// to the single archive.
#[allow(dead_code)]
pub fn read_virtual_bytes(raw: &str, allowed_roots: &[PathBuf]) -> Option<Result<Vec<u8>, String>> {
    let (pak_path, inner_rel) = split_pak_path(raw)?;
    let res = (|| {
        let archive = open_or_get_under_roots(&pak_path, allowed_roots)?;
        if let Some(stack) = get_stack_for_pak_path(&archive.canonical_path) {
            return stack.read_bytes(&inner_rel);
        }
        archive.read_bytes(&inner_rel)
    })();
    Some(res)
}

/// Summary returned by [`pack_dir`] and [`verify_pak`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackReport {
    pub files: usize,
    pub total_bytes: u64,
    pub has_manifest: bool,
}

/// Per-category SHA-256 digests supporting future split-pack (`code`/`art`/`audio`) updates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackHashes {
    pub code_sha256: String,
    pub art_sha256: String,
    pub audio_sha256: String,
}

fn classify_bucket(rel: &str) -> &'static str {
    let lower = rel.to_ascii_lowercase();
    if lower.ends_with(".wav")
        || lower.ends_with(".ogg")
        || lower.ends_with(".opus")
        || lower.ends_with(".mp3")
        || lower.ends_with(".flac")
    {
        "audio"
    } else if lower.ends_with(".png")
        || lower.ends_with(".webp")
        || lower.ends_with(".jpg")
        || lower.ends_with(".jpeg")
        || lower.ends_with(".svg")
        || lower.ends_with(".ttf")
        || lower.ends_with(".otf")
    {
        "art"
    } else {
        "code"
    }
}

fn should_skip_pack_rel(rel: &str) -> bool {
    let first = rel.split('/').next().unwrap_or("");
    matches!(first, ".git" | "saves" | "save" | "target")
        || rel == "settings.lua"
        || rel.ends_with(".pak")
}

fn collect_dir_files(root: &Path, cur: &Path, out: &mut Vec<(String, PathBuf)>) -> Result<(), String> {
    let rd = std::fs::read_dir(cur)
        .map_err(|e| format!("failed reading dir '{}': {e}", cur.display()))?;
    for entry in rd {
        let entry = entry.map_err(|e| format!("dir entry error: {e}"))?;
        let path = entry.path();
        if path.is_dir() {
            let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if matches!(name, ".git" | "saves" | "save" | "target") {
                continue;
            }
            collect_dir_files(root, &path, out)?;
        } else if path.is_file() {
            let rel_path = path
                .strip_prefix(root)
                .map_err(|e| format!("strip_prefix error: {e}"))?;
            let rel = rel_path
                .components()
                .filter_map(|c| match c {
                    Component::Normal(s) => s.to_str(),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("/");
            if should_skip_pack_rel(&rel) {
                continue;
            }
            out.push((rel, path));
        }
    }
    Ok(())
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// Compute deterministic SHA-256 hashes grouped into `code`, `art`, and `audio` buckets.
#[allow(dead_code)]
pub fn compute_pack_hashes(src_dir: &Path) -> Result<PackHashes, String> {
    let mut files = Vec::new();
    collect_dir_files(src_dir, src_dir, &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut code_h = Sha256::new();
    let mut art_h = Sha256::new();
    let mut audio_h = Sha256::new();

    for (rel, path) in files {
        let data = std::fs::read(&path)
            .map_err(|e| format!("failed reading '{}': {e}", path.display()))?;
        let h = match classify_bucket(&rel) {
            "audio" => &mut audio_h,
            "art" => &mut art_h,
            _ => &mut code_h,
        };
        h.update(rel.as_bytes());
        h.update([0u8]);
        h.update((data.len() as u64).to_le_bytes());
        h.update(&data);
    }

    Ok(PackHashes {
        code_sha256: hex_lower(&code_h.finalize()),
        art_sha256: hex_lower(&art_h.finalize()),
        audio_sha256: hex_lower(&audio_h.finalize()),
    })
}

/// Pack a plugin directory into a deterministic `.pak` (ZIP) archive.
#[allow(dead_code)]
pub fn pack_dir(src_dir: &Path, out_pak: &Path) -> Result<PackReport, String> {
    if !src_dir.is_dir() {
        return Err(format!("source is not a directory: {}", src_dir.display()));
    }
    let manifest_file = src_dir.join("pyro-plugin.moon");
    if !manifest_file.is_file() {
        return Err(format!("missing pyro-plugin.moon in {}", src_dir.display()));
    }

    let mut files = Vec::new();
    collect_dir_files(src_dir, src_dir, &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));

    if let Some(parent) = out_pak.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("failed creating output dir: {e}"))?;
        }
    }

    let file = File::create(out_pak)
        .map_err(|e| format!("failed creating '{}': {e}", out_pak.display()))?;
    let mut writer = ZipWriter::new(file);
    let mut total_bytes = 0u64;

    for (rel, path) in &files {
        let norm = normalize_entry_path(rel)?;
        let data = std::fs::read(path)
            .map_err(|e| format!("failed reading '{}': {e}", path.display()))?;
        // Store already-compressed binary media without wasting CPU re-deflating.
        let lower = norm.to_ascii_lowercase();
        let method = if lower.ends_with(".webp")
            || lower.ends_with(".png")
            || lower.ends_with(".jpg")
            || lower.ends_with(".ogg")
            || lower.ends_with(".opus")
            || lower.ends_with(".mp3")
        {
            CompressionMethod::Stored
        } else {
            CompressionMethod::Deflated
        };
        let opts = SimpleFileOptions::default().compression_method(method);
        writer
            .start_file(&norm, opts)
            .map_err(|e| format!("zip start_file '{norm}' failed: {e}"))?;
        writer
            .write_all(&data)
            .map_err(|e| format!("zip write '{norm}' failed: {e}"))?;
        total_bytes += data.len() as u64;
    }

    writer
        .finish()
        .map_err(|e| format!("zip finish failed: {e}"))?;

    Ok(PackReport {
        files: files.len(),
        total_bytes,
        has_manifest: true,
    })
}

/// Verify a `.pak` archive: valid ZIP, safe entry paths, manifest present, every entry readable.
#[allow(dead_code)]
pub fn verify_pak(pak_path: &Path) -> Result<PackReport, String> {
    let archive = PakArchive::open(pak_path)?;
    let list = archive.list();
    let has_manifest = archive.contains("pyro-plugin.moon");
    let mut total_bytes = 0u64;
    for rel in &list {
        let bytes = archive.read_bytes(rel)?;
        total_bytes += bytes.len() as u64;
    }
    Ok(PackReport {
        files: list.len(),
        total_bytes,
        has_manifest,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_tmp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("pyro_pak_test_{tag}_{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn tiny_png_bytes() -> Vec<u8> {
        let mut buf = Vec::new();
        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([255, 80, 40, 255]));
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
            .unwrap();
        buf
    }

    fn tiny_wav_bytes() -> Vec<u8> {
        // Minimal valid 16-bit mono PCM WAV (8000 Hz, 8 samples).
        let num_samples: u32 = 8;
        let data_size = num_samples * 2;
        let mut b = Vec::with_capacity(44 + data_size as usize);
        b.extend_from_slice(b"RIFF");
        b.extend_from_slice(&(36 + data_size).to_le_bytes());
        b.extend_from_slice(b"WAVE");
        b.extend_from_slice(b"fmt ");
        b.extend_from_slice(&16u32.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes()); // PCM
        b.extend_from_slice(&1u16.to_le_bytes()); // mono
        b.extend_from_slice(&44100u32.to_le_bytes());
        b.extend_from_slice(&88200u32.to_le_bytes());
        b.extend_from_slice(&2u16.to_le_bytes());
        b.extend_from_slice(&16u16.to_le_bytes());
        b.extend_from_slice(b"data");
        b.extend_from_slice(&data_size.to_le_bytes());
        for i in 0..num_samples {
            b.extend_from_slice(&((i as i16) * 1000).to_le_bytes());
        }
        b
    }

    #[test]
    fn normalize_rejects_traversal_and_absolute() {
        assert!(normalize_entry_path("../secret").is_err());
        assert!(normalize_entry_path("assets/../../secret").is_err());
        assert!(normalize_entry_path("/etc/passwd").is_err());
        assert!(normalize_entry_path("C:/windows/win.ini").is_err());
        assert!(normalize_entry_path("foo\0bar").is_err());
        assert_eq!(
            normalize_entry_path("./code\\helper.lua").unwrap(),
            "code/helper.lua"
        );
    }

    #[test]
    fn pack_verify_read_image_audio_and_hashes() {
        let root = make_tmp_dir("roundtrip");
        let src = root.join("demo");
        std::fs::create_dir_all(src.join("code")).unwrap();
        std::fs::create_dir_all(src.join("assets")).unwrap();
        std::fs::write(
            src.join("pyro-plugin.moon"),
            "{\n  name: 'pak_demo'\n  version: '0.1.0'\n  entry: 'init.lua'\n  activation: { on_event: { 'startup' } }\n}\n",
        )
        .unwrap();
        std::fs::write(
            src.join("code/helper.lua"),
            "return { greet = function() return 'from_pak_helper' end }\n",
        )
        .unwrap();
        std::fs::write(
            src.join("init.lua"),
            "local h = require('code.helper')\n_G.__PAK_DEMO_GREET = h.greet()\n",
        )
        .unwrap();
        std::fs::write(src.join("assets/dot.png"), tiny_png_bytes()).unwrap();
        std::fs::write(src.join("assets/beep.wav"), tiny_wav_bytes()).unwrap();

        let h1 = compute_pack_hashes(&src).unwrap();
        let h2 = compute_pack_hashes(&src).unwrap();
        assert_eq!(h1, h2);
        assert_ne!(h1.code_sha256, h1.art_sha256);

        let pak_path = root.join("installed").join("pak_demo.pak");
        let rep = pack_dir(&src, &pak_path).unwrap();
        assert_eq!(rep.files, 5);
        assert!(rep.has_manifest);

        let vrep = verify_pak(&pak_path).unwrap();
        assert_eq!(vrep.files, 5);

        let archive = Arc::new(PakArchive::open(&pak_path).unwrap());
        register(archive.clone());

        // Virtual image load
        let virt_img = format!("{}/assets/dot.png", pak_path.display());
        let img = crate::pixel_layer::load_image(&virt_img, &[root.clone()]).unwrap();
        assert_eq!(img.w, 4);
        assert_eq!(img.h, 4);

        // Virtual audio load
        crate::audio::load("pak_demo", Some(&pak_path), "beep", "assets/beep.wav").unwrap();
        assert!(crate::audio::unload("pak_demo", "beep"));

        // Ensure nothing was extracted beside pak
        assert!(!root.join("installed").join("pak_demo").exists());

        // Clean up
        unregister(&pak_path);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn make_vm() -> crate::lua_vm::LuaVm {
        let ws = std::rc::Rc::new(std::cell::RefCell::new(crate::Workspace::new(None)));
        let cfg = std::rc::Rc::new(std::cell::RefCell::new(crate::config::PyroConfig::default()));
        let flag = std::rc::Rc::new(std::cell::Cell::new(false));
        let tui = std::rc::Rc::new(std::cell::RefCell::new(crate::tui::PopupTui::new()));
        crate::lua_vm::LuaVm::new(ws, cfg, flag, tui).unwrap()
    }

    #[test]
    fn loader_loads_pak_requires_module_and_prefers_directory() {
        let root = make_tmp_dir("precedence");
        let inst = root.join("installed");
        let src_pak = root.join("src_pak");
        std::fs::create_dir_all(src_pak.join("code")).unwrap();
        std::fs::write(
            src_pak.join("pyro-plugin.moon"),
            "{\n  name: 'pak_prec'\n  version: '1.0.0'\n  entry: 'init.lua'\n  activation: { on_event: { 'startup' } }\n}\n",
        )
        .unwrap();
        std::fs::write(
            src_pak.join("code/msg.lua"),
            "return 'from_pak'\n",
        )
        .unwrap();
        std::fs::write(
            src_pak.join("init.lua"),
            "_G.__PAK_PREC_SRC = require('code.msg')\n",
        )
        .unwrap();

        let pak_path = inst.join("pak_prec.pak");
        pack_dir(&src_pak, &pak_path).unwrap();

        // Corrupt pak alongside it must fail-open
        std::fs::write(inst.join("corrupt.pak"), b"not a zip archive").unwrap();

        // 1) Load pak only
        let vm1 = make_vm();
        let _errs1 = vm1.load_plugins_dir(&root);
        let val1: String = vm1.lua.globals().get("__PAK_PREC_SRC").unwrap();
        assert_eq!(val1, "from_pak");

        // 2) Add directory plugin with same name — directory MUST win
        let dir_plug = inst.join("pak_prec");
        std::fs::create_dir_all(&dir_plug).unwrap();
        std::fs::write(
            dir_plug.join("pyro-plugin.moon"),
            "{\n  name: 'pak_prec'\n  version: '2.0.0'\n  entry: 'init.lua'\n  activation: { on_event: { 'startup' } }\n}\n",
        )
        .unwrap();
        std::fs::write(
            dir_plug.join("init.lua"),
            "_G.__PAK_PREC_SRC = 'from_dir'\n",
        )
        .unwrap();

        let vm2 = make_vm();
        let _errs2 = vm2.load_plugins_dir(&root);
        let val2: String = vm2.lua.globals().get("__PAK_PREC_SRC").unwrap();
        assert_eq!(val2, "from_dir");

        unregister(&pak_path);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn make_raw_pak(path: &Path, entries: &[(&str, &[u8])]) {
        let file = File::create(path).unwrap();
        let mut writer = ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for (name, data) in entries {
            writer.start_file(*name, opts).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap();
    }

    #[test]
    fn test_pak_stack_2_and_3_layer_overlay_and_single_regression() {
        let root = std::env::temp_dir().join(format!("pyro_pak_stack_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let p_assets = root.join("game.assets.pak");
        let p_code = root.join("game.code.pak");
        let p_patch = root.join("game.patch.pak");

        make_raw_pak(
            &p_assets,
            &[
                ("art/hero.png", b"assets-hero"),
                ("art/bg.png", b"assets-bg"),
                ("shared.txt", b"from-assets"),
            ],
        );
        make_raw_pak(
            &p_code,
            &[
                ("init.lua", b"return 1"),
                ("shared.txt", b"from-code"),
            ],
        );
        make_raw_pak(
            &p_patch,
            &[
                ("shared.txt", b"from-patch"),
                ("art/hero.png", b"patch-hero"),
            ],
        );

        let a_assets = Arc::new(PakArchive::open(&p_assets).unwrap());
        let a_code = Arc::new(PakArchive::open(&p_code).unwrap());
        let a_patch = Arc::new(PakArchive::open(&p_patch).unwrap());

        // Single-pak regression: 1-layer stack matches direct archive.
        let s1 = PakStack::new("game_single", vec![a_assets.clone()]);
        assert_eq!(s1.layer_count(), 1);
        assert_eq!(s1.read_bytes("shared.txt").unwrap(), b"from-assets");
        assert!(!s1.contains("init.lua"));

        // 2-pak overlay: code overrides assets.
        let s2 = PakStack::new("game", vec![a_assets.clone(), a_code.clone()]);
        assert_eq!(s2.layer_count(), 2);
        assert_eq!(s2.resolve_entry_layer("art/bg.png"), Some(0));
        assert_eq!(s2.resolve_entry_layer("shared.txt"), Some(1));
        assert_eq!(s2.read_bytes("shared.txt").unwrap(), b"from-code");
        assert_eq!(s2.read_bytes("art/bg.png").unwrap(), b"assets-bg");
        assert_eq!(s2.read_bytes("init.lua").unwrap(), b"return 1");

        // 3-pak overlay: patch overrides both code and assets.
        let s3 = Arc::new(PakStack::new("game", vec![a_assets, a_code, a_patch]));
        assert_eq!(s3.layer_count(), 3);
        assert_eq!(s3.resolve_entry_layer("shared.txt"), Some(2));
        assert_eq!(s3.resolve_entry_layer("art/hero.png"), Some(2));
        assert_eq!(s3.read_bytes("shared.txt").unwrap(), b"from-patch");
        assert_eq!(s3.read_bytes("art/hero.png").unwrap(), b"patch-hero");
        assert_eq!(s3.read_bytes("art/bg.png").unwrap(), b"assets-bg");
        assert_eq!(s3.list(), vec!["art/bg.png", "art/hero.png", "init.lua", "shared.txt"]);

        register_stack(s3.clone());
        assert_eq!(get_stack("game").unwrap().layer_count(), 3);
        assert!(get_stack_for_pak_path(&p_assets).is_some());
        assert!(get_stack_for_pak_path(&p_code).is_some());
        assert!(get_stack_for_pak_path(&p_patch).is_some());
        unregister_stack("game");
        assert!(get_stack("game").is_none());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_live_multi_pak_loader_overlay_and_dir_shadow() {
        let root = std::env::temp_dir().join(format!("pyro_live_multipak_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let inst = root.join("installed");
        std::fs::create_dir_all(&inst).unwrap();

        let p_assets = inst.join("livegame.assets.pak");
        let p_code = inst.join("livegame.code.pak");
        let p_patch = inst.join("livegame.patch.pak");

        // assets.pak has NO manifest — only shared data & asset files.
        make_raw_pak(
            &p_assets,
            &[
                ("data/msg.lua", b"return 'from_assets'"),
                ("art/only_asset.txt", b"asset-ok"),
            ],
        );
        // code.pak has manifest + init.lua + overrides data/msg.lua.
        make_raw_pak(
            &p_code,
            &[
                (
                    "pyro-plugin.moon",
                    b"{\n  name: 'livegame'\n  version: '1.0.0'\n  entry: 'init.lua'\n  activation: { on_event: { 'startup' } }\n}\n",
                ),
                ("data/msg.lua", b"return 'from_code'"),
                ("init.lua", b"_G.__LIVE_MP_MSG = require('data.msg')\n"),
            ],
        );

        // 1) 2-pak load: code overrides assets.
        let vm1 = make_vm();
        let _errs1 = vm1.load_plugins_dir(&root);
        let msg1: String = vm1.lua.globals().get("__LIVE_MP_MSG").unwrap();
        assert_eq!(msg1, "from_code");
        let stack = get_stack("livegame").expect("livegame stack registered");
        assert_eq!(stack.layer_count(), 2);
        assert_eq!(stack.read_bytes("art/only_asset.txt").unwrap(), b"asset-ok");

        // 2) Add patch.pak -> 3-pak overlay: patch overrides code.
        make_raw_pak(&p_patch, &[("data/msg.lua", b"return 'from_patch'")]);
        let vm2 = make_vm();
        let _errs2 = vm2.load_plugins_dir(&root);
        let msg2: String = vm2.lua.globals().get("__LIVE_MP_MSG").unwrap();
        assert_eq!(msg2, "from_patch");

        // 3) Dev directory shadows entire multi-pak stack.
        let dev_dir = inst.join("livegame");
        std::fs::create_dir_all(&dev_dir).unwrap();
        std::fs::write(
            dev_dir.join("pyro-plugin.moon"),
            "{\n  name: 'livegame'\n  version: '9.9.9'\n  entry: 'init.lua'\n  activation: { on_event: { 'startup' } }\n}\n",
        )
        .unwrap();
        std::fs::write(dev_dir.join("init.lua"), "_G.__LIVE_MP_MSG = 'from_dir'\n").unwrap();
        let vm3 = make_vm();
        let _errs3 = vm3.load_plugins_dir(&root);
        let msg3: String = vm3.lua.globals().get("__LIVE_MP_MSG").unwrap();
        assert_eq!(msg3, "from_dir");

        unregister_stack("livegame");
        unregister(&p_assets);
        unregister(&p_code);
        unregister(&p_patch);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_pakstack_all_4_loaders_and_patch_override() {
        let root = std::env::temp_dir().join(format!("pyro_ps_4loaders_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let inst = root.join("installed");
        std::fs::create_dir_all(&inst).unwrap();

        let make_png = |rgba: [u8; 4]| -> Vec<u8> {
            let mut out = Vec::new();
            {
                let mut enc = png::Encoder::new(&mut out, 2, 2);
                enc.set_color(png::ColorType::Rgba);
                enc.set_depth(png::BitDepth::Eight);
                let mut w = enc.write_header().unwrap();
                w.write_image_data(&rgba.repeat(4)).unwrap();
            }
            out
        };
        let red_png = make_png([255, 0, 0, 255]);
        let green_png = make_png([0, 255, 0, 255]);
        let font_bytes = include_bytes!("../assets/fonts/FiraCode-Regular.ttf");

        let p_assets = inst.join("game4.assets.pak");
        let p_code = inst.join("game4.code.pak");
        let p_patch = inst.join("game4.patch.pak");

        // assets.pak holds image/sprite, font, and wav data
        make_raw_pak(
            &p_assets,
            &[
                ("art/hero.png", &red_png),
                ("fonts/test.ttf", font_bytes),
                ("sfx/only_asset.txt", b"asset-audio-marker"),
            ],
        );
        // code.pak holds manifest + init.lua using RELATIVE paths for sprite & font
        make_raw_pak(
            &p_code,
            &[
                (
                    "pyro-plugin.moon",
                    b"{\n  name: 'game4'\n  version: '1.0.0'\n  entry: 'init.lua'\n  activation: { on_event: { 'startup' } }\n}\n",
                ),
                (
                    "init.lua",
                    br#"
                    local sh, sw, sht = pyro.game.load_sprite("art/hero.png")
                    assert(sh ~= nil, tostring(sw))
                    local fh, flh = pyro.game.load_font("fonts/test.ttf", 14)
                    assert(fh ~= nil, tostring(flh))
                    _G.__G4_OK = true
                    _G.__G4_W = sw
                    _G.__G4_LH = flh
                    "#,
                ),
            ],
        );

        let vm = make_vm();
        let errs = vm.load_plugins_dir(&root);
        assert!(errs.is_empty(), "unexpected load errors: {errs:?}");
        let ok: bool = vm.lua.globals().get("__G4_OK").unwrap();
        assert!(ok);

        // 1) pixel_layer reads through PakStack from code.pak path -> gets assets.pak image (red)
        let virt_code_hero = format!("{}/art/hero.png", p_code.display());
        let px_img1 = crate::pixel_layer::load_image(&virt_code_hero, &[root.clone()]).unwrap();
        assert_eq!(px_img1.w, 2);

        // 2) SpriteCache reads through PakStack -> red
        let mut sc = crate::game::sprite::SpriteCache::new(8);
        let spr1 = sc.load_png_sandboxed(&virt_code_hero, &[root.clone()]).unwrap();
        assert_eq!(spr1.pixel_at(0), 0xFFFF_0000); // red

        // 3) TTF font loads through PakStack
        let font = crate::game::ttf_font::GameFont::load_sandboxed(
            &format!("{}/fonts/test.ttf", p_code.display()),
            &[root.clone()],
            14.0,
            true,
        )
        .unwrap();
        assert!(font.line_h >= 14);

        // 4) Add patch.pak overriding art/hero.png -> green wins (no LRU cache collision!)
        make_raw_pak(&p_patch, &[("art/hero.png", &green_png)]);
        let a_assets = Arc::new(PakArchive::open(&p_assets).unwrap());
        let a_code = Arc::new(PakArchive::open(&p_code).unwrap());
        let a_patch = Arc::new(PakArchive::open(&p_patch).unwrap());
        register_stack(Arc::new(PakStack::new(
            "game4",
            vec![a_assets, a_code, a_patch],
        )));
        let spr2 = sc.load_png_sandboxed(&virt_code_hero, &[root.clone()]).unwrap();
        assert_eq!(spr2.pixel_at(0), 0xFF00_FF00); // green from patch.pak!

        unregister_stack("game4");
        unregister(&p_assets);
        unregister(&p_code);
        unregister(&p_patch);
        let _ = std::fs::remove_dir_all(&root);
    }
}
