use crate::config::PluginIndexChannel;
use crate::plugin_manifest::{
    parse_plugin_manifest_moon, with_sandboxed_moon_table, PluginManifest,
};
use ed25519_compact::{PublicKey, Signature};
use flate2::read::GzDecoder;
use mlua::prelude::*;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

/// Legacy `pyro-plugins/index` URL. Verified HTTP 404 on 2026-12-04: this repository no longer
/// serves the index, so it is **never** a compiled-in default channel. It is retained only so
/// that explicitly user-configured channels pointing at it can still pin the historic key.
pub const OFFICIAL_INDEX_URL: &str =
    "https://raw.githubusercontent.com/pyro-plugins/index/main/index.json";
/// Compiled-in Ed25519 public key (hex) for verifying `pyro-plugins/index` `index.json.minisig`.
/// Only for explicit user-configured legacy channels; not a default trust root anymore.
pub const OFFICIAL_INDEX_PUBKEY_HEX: &str =
    "a4d9f1b2c8e7035a9164d2f8b7c0e5a13f6b8c2d9e4a7150c3f6b9a2d5e8c1f4";
pub const MOVABLECODE_INDEX_URL: &str =
    "https://raw.githubusercontent.com/movablecode/pyro-plugin-index/main/index.json";
/// Compiled-in Ed25519 public key (hex) for verifying `movablecode/pyro-plugin-index` `index.json.minisig`.
pub const MOVABLECODE_INDEX_PUBKEY_HEX: &str =
    "41414666c6b1bc30c8a509f9a2f73175d3f1ed6e6a2187fa8f26769759bb04a2";

/// Per-layer descriptor for multi-pak plugin/game distribution (e.g. `assets`, `code`, `patch`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PakLayerSpec {
    pub name: String,
    pub filename: String,
    pub version: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
    /// Minimum version requirements on other layers (e.g. `code` -> `assets >= "1.2.0"`).
    pub requires: std::collections::BTreeMap<String, String>,
}

/// Recorded state of an installed `.pak` layer for delta updates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledPakState {
    pub name: String,
    pub filename: String,
    pub version: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexPackage {
    pub name: String,
    pub version: String,
    pub description: String,
    pub author: String,
    pub repo: String,
    pub tag: String,
    pub tarball_url: String,
    pub sha256: String,
    pub pak_url: Option<String>,
    pub pak_sha256: Option<String>,
    /// Ordered multi-pak layers (later overrides earlier). Empty for legacy single-pak entries.
    pub paks: Vec<PakLayerSpec>,
    pub min_pyro: Option<String>,
    pub max_pyro: Option<String>,
    pub vm: String,
    pub permissions: Vec<String>,
    pub tags: Vec<String>,
    pub channel: String,
    pub dependencies: std::collections::BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PluginIndex {
    pub schema_version: u32,
    pub updated_at: String,
    pub packages: Vec<IndexPackage>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IndexCacheMeta {
    pub last_checked_epoch: u64,
    pub etags: HashMap<String, String>,
    /// Genuine all-offline: no channel got an online-verified response (200+valid signature or
    /// 304) on the last refresh. A mixed run (some channel online, some serving cache) is NOT
    /// offline; those channels are listed in `stale_channels` instead.
    pub offline: bool,
    /// Channels that were not online-verified on the last refresh (served from per-channel cache
    /// after fetch/signature/parse failure, or were entirely unavailable).
    pub stale_channels: Vec<String>,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LockEntry {
    pub name: String,
    pub version: String,
    pub repo: String,
    pub tag: String,
    pub sha256: String,
    pub source: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdatablePackage {
    pub package: IndexPackage,
    pub current_version: String,
    pub is_builtin_hotfix: bool,
}

#[derive(Clone, Debug)]
pub enum HttpFetchOutcome {
    NotModified,
    Ok { body: Vec<u8>, etag: Option<String> },
}

pub trait IndexHttpClient {
    fn fetch_with_etag(&self, url: &str, etag: Option<&str>) -> Result<HttpFetchOutcome, String>;
    fn download_bytes(&self, url: &str) -> Result<Vec<u8>, String>;
}

pub struct CurlHttpClient;

fn hidden_curl_command() -> std::process::Command {
    #[allow(unused_mut)]
    let mut cmd = std::process::Command::new("curl");
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

impl IndexHttpClient for CurlHttpClient {
    fn fetch_with_etag(&self, url: &str, etag: Option<&str>) -> Result<HttpFetchOutcome, String> {
        let tmp_dir = std::env::temp_dir().join(format!(
            "pyro_pkg_http_{}_{}",
            std::process::id(),
            now_epoch_secs()
        ));
        let _ = std::fs::create_dir_all(&tmp_dir);
        let hdr_path = tmp_dir.join("headers.txt");
        let body_path = tmp_dir.join("body.bin");

        let mut cmd = hidden_curl_command();
        cmd.args([
            "-sSL",
            "--max-time",
            "15",
            "-D",
            &hdr_path.to_string_lossy(),
            "-o",
            &body_path.to_string_lossy(),
            "-w",
            "%{http_code}",
        ]);
        if let Some(tag) = etag {
            cmd.args(["-H", &format!("If-None-Match: {tag}")]);
        }
        cmd.arg(url);

        let out = cmd.output();
        let res = match out {
            Ok(o) if o.status.success() => {
                let code_str = String::from_utf8_lossy(&o.stdout).trim().to_string();
                let status: u16 = code_str.parse().unwrap_or(0);
                if status == 304 {
                    Ok(HttpFetchOutcome::NotModified)
                } else if (200..300).contains(&status) {
                    let body = std::fs::read(&body_path).map_err(|e| e.to_string())?;
                    let hdrs = std::fs::read_to_string(&hdr_path).unwrap_or_default();
                    let new_etag = extract_etag_from_headers(&hdrs);
                    Ok(HttpFetchOutcome::Ok {
                        body,
                        etag: new_etag,
                    })
                } else {
                    Err(format!("HTTP {status} from {url}"))
                }
            }
            Ok(o) => Err(format!(
                "curl failed ({}): {}",
                o.status,
                String::from_utf8_lossy(&o.stderr).trim()
            )),
            Err(e) => Err(format!("Failed to launch curl: {e}")),
        };
        let _ = std::fs::remove_dir_all(&tmp_dir);
        res
    }

    fn download_bytes(&self, url: &str) -> Result<Vec<u8>, String> {
        let tmp_dir = std::env::temp_dir().join(format!(
            "pyro_pkg_dl_{}_{}",
            std::process::id(),
            now_epoch_secs()
        ));
        let _ = std::fs::create_dir_all(&tmp_dir);
        let body_path = tmp_dir.join("archive.bin");

        let mut cmd = hidden_curl_command();
        cmd.args([
            "-sSL",
            "--fail",
            "--max-time",
            "120",
            "-o",
            &body_path.to_string_lossy(),
            url,
        ]);
        let res = match cmd.output() {
            Ok(o) if o.status.success() => std::fs::read(&body_path).map_err(|e| e.to_string()),
            Ok(o) => Err(format!(
                "download failed ({}): {}",
                o.status,
                String::from_utf8_lossy(&o.stderr).trim()
            )),
            Err(e) => Err(format!("Failed to launch curl: {e}")),
        };
        let _ = std::fs::remove_dir_all(&tmp_dir);
        res
    }
}

pub fn now_epoch_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn extract_etag_from_headers(headers: &str) -> Option<String> {
    let mut last = None;
    for line in headers.lines() {
        let trimmed = line.trim();
        if let Some((k, v)) = trimmed.split_once(':') {
            if k.trim().eq_ignore_ascii_case("etag") {
                let val = v.trim();
                if !val.is_empty() {
                    last = Some(val.to_string());
                }
            }
        }
    }
    last
}

pub fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

pub fn verify_sha256(data: &[u8], expected_hex: &str) -> Result<(), String> {
    let actual = sha256_hex(data);
    let expected_norm = expected_hex.trim().to_ascii_lowercase();
    if actual == expected_norm {
        Ok(())
    } else {
        Err(format!(
            "SHA-256 mismatch: expected {expected_norm}, got {actual}"
        ))
    }
}

fn decode_hex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if s.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    let bytes = s.as_bytes();
    for i in (0..bytes.len()).step_by(2) {
        let hi = (bytes[i] as char).to_digit(16)?;
        let lo = (bytes[i + 1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let clean: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if clean.len() % 4 != 0 {
        return None;
    }
    let val = |b: u8| -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    for chunk in clean.chunks_exact(4) {
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        let c_pad = chunk[2] == b'=';
        let d_pad = chunk[3] == b'=';
        let c = if c_pad { 0 } else { val(chunk[2])? };
        let d = if d_pad { 0 } else { val(chunk[3])? };
        out.push((a << 2) | (b >> 4));
        if !c_pad {
            out.push((b << 4) | (c >> 2));
        }
        if !d_pad {
            out.push((c << 6) | d);
        }
    }
    Some(out)
}

fn decode_pubkey_bytes(spec: &str) -> Result<[u8; 32], String> {
    let s = spec.trim();
    if let Some(raw) = decode_hex(s) {
        if raw.len() == 32 {
            let mut arr = [0u8; 32];
            arr.copy_from_slice(&raw);
            return Ok(arr);
        }
    }
    if let Some(raw) = decode_base64(s) {
        if raw.len() == 32 {
            let mut arr = [0u8; 32];
            arr.copy_from_slice(&raw);
            return Ok(arr);
        }
        // Minisign public key format: 2B alg ("Ed") + 8B keyid + 32B pubkey = 42 bytes
        if raw.len() == 42 && &raw[0..2] == b"Ed" {
            let mut arr = [0u8; 32];
            arr.copy_from_slice(&raw[10..42]);
            return Ok(arr);
        }
    }
    Err("Invalid Ed25519 public key format".into())
}

fn decode_signature_bytes(sig_text: &str) -> Result<[u8; 64], String> {
    let mut candidate = sig_text.trim();
    // Minisign format: line 1 = "untrusted comment: ...", line 2 = base64(2B alg + 8B keyid + 64B sig)
    if candidate.starts_with("untrusted comment:") {
        let lines: Vec<&str> = candidate.lines().collect();
        if lines.len() >= 2 {
            candidate = lines[1].trim();
        }
    }
    if let Some(raw) = decode_hex(candidate) {
        if raw.len() == 64 {
            let mut arr = [0u8; 64];
            arr.copy_from_slice(&raw);
            return Ok(arr);
        }
    }
    if let Some(raw) = decode_base64(candidate) {
        if raw.len() == 64 {
            let mut arr = [0u8; 64];
            arr.copy_from_slice(&raw);
            return Ok(arr);
        }
        if raw.len() == 74 && (&raw[0..2] == b"Ed" || &raw[0..2] == b"ED") {
            let mut arr = [0u8; 64];
            arr.copy_from_slice(&raw[10..74]);
            return Ok(arr);
        }
    }
    Err("Invalid Ed25519 signature format".into())
}

pub fn verify_ed25519_signature(
    pubkey_spec: &str,
    payload: &[u8],
    sig_text: &str,
) -> Result<(), String> {
    let pk_bytes = decode_pubkey_bytes(pubkey_spec)?;
    let sig_bytes = decode_signature_bytes(sig_text)?;
    let pk = PublicKey::from_slice(&pk_bytes).map_err(|e| format!("Bad Ed25519 pubkey: {e}"))?;
    let sig = Signature::from_slice(&sig_bytes).map_err(|e| format!("Bad Ed25519 sig: {e}"))?;
    pk.verify(payload, &sig)
        .map_err(|_| "Ed25519 signature verification failed".to_string())
}

pub fn parse_plugin_index_json(raw: &str, default_channel: &str) -> Result<PluginIndex, String> {
    let v: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| format!("Invalid index JSON: {e}"))?;
    let schema_version = v.get("schema_version").and_then(|x| x.as_u64()).unwrap_or(1) as u32;
    let updated_at = v
        .get("updated_at")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let arr = v
        .get("packages")
        .and_then(|x| x.as_array())
        .ok_or_else(|| "Index JSON missing 'packages' array".to_string())?;
    let mut packages = Vec::with_capacity(arr.len());
    for item in arr {
        let name = item
            .get("name")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let version = item
            .get("version")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let tarball_url = item
            .get("tarball_url")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let sha256 = item
            .get("sha256")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let pak_url = item
            .get("pak_url")
            .and_then(|x| x.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let pak_sha256 = item
            .get("pak_sha256")
            .and_then(|x| x.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let paks: Vec<PakLayerSpec> = item
            .get("paks")
            .and_then(|x| x.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|p| {
                        let lname = p.get("name")?.as_str()?.trim().to_string();
                        let lver = p.get("version")?.as_str()?.trim().to_string();
                        let lurl = p.get("url")?.as_str()?.trim().to_string();
                        let lsha = p.get("sha256")?.as_str()?.trim().to_string();
                        if lname.is_empty() || lver.is_empty() || lurl.is_empty() || lsha.is_empty()
                        {
                            return None;
                        }
                        let filename = p
                            .get("filename")
                            .and_then(|x| x.as_str())
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| format!("{name}.{lname}.pak"));
                        let size = p.get("size").and_then(|x| x.as_u64()).unwrap_or(0);
                        let mut requires: std::collections::BTreeMap<String, String> = p
                            .get("requires")
                            .and_then(|x| x.as_object())
                            .map(|m| {
                                m.iter()
                                    .filter_map(|(k, v)| {
                                        v.as_str().map(|s| (k.clone(), s.to_string()))
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        // Shorthand: `min_assets_version` on a layer maps to requires["assets"].
                        if let Some(mav) = p.get("min_assets_version").and_then(|x| x.as_str()) {
                            let mav = mav.trim();
                            if !mav.is_empty() {
                                requires
                                    .entry("assets".to_string())
                                    .or_insert_with(|| mav.to_string());
                            }
                        }
                        Some(PakLayerSpec {
                            name: lname,
                            filename,
                            version: lver,
                            url: lurl,
                            sha256: lsha,
                            size,
                            requires,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let has_tarball = !tarball_url.is_empty() && !sha256.is_empty();
        let has_pak = pak_url.is_some() && (pak_sha256.is_some() || !sha256.is_empty());
        let has_multi_pak = !paks.is_empty();
        if name.is_empty() || version.is_empty() || (!has_tarball && !has_pak && !has_multi_pak) {
            continue;
        }
        let eff_sha = if !sha256.is_empty() {
            sha256
        } else if let Some(ps) = &pak_sha256 {
            ps.clone()
        } else {
            paks.last().map(|l| l.sha256.clone()).unwrap_or_default()
        };
        let str_list = |key: &str| -> Vec<String> {
            item.get(key)
                .and_then(|x| x.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|e| e.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default()
        };
        let channel = item
            .get("channel")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(default_channel)
            .to_string();
        packages.push(IndexPackage {
            name,
            version,
            description: item
                .get("description")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
            author: item
                .get("author")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
            repo: item
                .get("repo")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
            tag: item
                .get("tag")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
            tarball_url,
            sha256: eff_sha,
            pak_url,
            pak_sha256,
            paks,
            min_pyro: item
                .get("min_pyro")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string()),
            max_pyro: item
                .get("max_pyro")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string()),
            vm: item
                .get("vm")
                .and_then(|x| x.as_str())
                .unwrap_or("main")
                .to_string(),
            permissions: str_list("permissions"),
            tags: str_list("tags"),
            channel,
            dependencies: item
                .get("dependencies")
                .and_then(|x| x.as_object())
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                        .collect()
                })
                .unwrap_or_default(),
        });
    }
    Ok(PluginIndex {
        schema_version,
        updated_at,
        packages,
    })
}

fn serialize_plugin_index_json(idx: &PluginIndex) -> String {
    let pkgs: Vec<serde_json::Value> = idx
        .packages
        .iter()
        .map(|p| {
            serde_json::json!({
                "name": p.name,
                "version": p.version,
                "description": p.description,
                "author": p.author,
                "repo": p.repo,
                "tag": p.tag,
                "tarball_url": p.tarball_url,
                "sha256": p.sha256,
                "pak_url": p.pak_url,
                "pak_sha256": p.pak_sha256,
                "paks": p.paks.iter().map(|l| serde_json::json!({
                    "name": l.name,
                    "filename": l.filename,
                    "version": l.version,
                    "url": l.url,
                    "sha256": l.sha256,
                    "size": l.size,
                    "requires": l.requires,
                })).collect::<Vec<_>>(),
                "min_pyro": p.min_pyro,
                "max_pyro": p.max_pyro,
                "vm": p.vm,
                "permissions": p.permissions,
                "tags": p.tags,
                "channel": p.channel,
                "dependencies": p.dependencies,
            })
        })
        .collect();
    serde_json::to_string_pretty(&serde_json::json!({
        "schema_version": idx.schema_version,
        "updated_at": idx.updated_at,
        "packages": pkgs,
    }))
    .unwrap_or_else(|_| "{}".into())
}

pub fn plugin_index_cache_path(cache_dir: &Path) -> PathBuf {
    cache_dir.join("plugin_index.json")
}

pub fn plugin_index_meta_path(cache_dir: &Path) -> PathBuf {
    cache_dir.join("plugin_index_meta.json")
}

pub fn load_cached_index(cache_dir: &Path) -> Option<(PluginIndex, IndexCacheMeta)> {
    let raw = std::fs::read_to_string(plugin_index_cache_path(cache_dir)).ok()?;
    let idx = parse_plugin_index_json(&raw, "official").ok()?;
    let meta = std::fs::read_to_string(plugin_index_meta_path(cache_dir))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .map(|v| {
            let last_checked_epoch = v
                .get("last_checked_epoch")
                .and_then(|x| x.as_u64())
                .unwrap_or(0);
            let offline = v.get("offline").and_then(|x| x.as_bool()).unwrap_or(false);
            let stale_channels = v
                .get("stale_channels")
                .and_then(|x| x.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let last_error = v
                .get("last_error")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string());
            let mut etags = HashMap::new();
            if let Some(obj) = v.get("etags").and_then(|x| x.as_object()) {
                for (k, val) in obj {
                    if let Some(s) = val.as_str() {
                        etags.insert(k.clone(), s.to_string());
                    }
                }
            }
            IndexCacheMeta {
                last_checked_epoch,
                etags,
                offline,
                stale_channels,
                last_error,
            }
        })
        .unwrap_or_default();
    Some((idx, meta))
}

fn save_cache_meta(cache_dir: &Path, meta: &IndexCacheMeta) -> Result<(), String> {
    std::fs::create_dir_all(cache_dir).map_err(|e| e.to_string())?;
    let json = serde_json::to_string_pretty(&serde_json::json!({
        "last_checked_epoch": meta.last_checked_epoch,
        "etags": meta.etags,
        "offline": meta.offline,
        "stale_channels": meta.stale_channels,
        "last_error": meta.last_error,
    }))
    .map_err(|e| e.to_string())?;
    std::fs::write(plugin_index_meta_path(cache_dir), json).map_err(|e| e.to_string())
}

pub fn is_cache_stale(meta: &IndexCacheMeta, ttl_hours: u64, now_epoch: u64) -> bool {
    if meta.last_checked_epoch == 0 {
        return true;
    }
    now_epoch.saturating_sub(meta.last_checked_epoch) >= ttl_hours.saturating_mul(3600)
}

pub fn format_epoch_utc(epoch: u64) -> String {
    if epoch == 0 {
        return "never".to_string();
    }
    // Simple civil date conversion from Unix epoch seconds (UTC)
    let secs = epoch % 86_400;
    let hour = secs / 3600;
    let min = (secs % 3600) / 60;
    let z = (epoch / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}-{m:02}-{d:02} {hour:02}:{min:02} UTC")
}

#[derive(Clone, Debug)]
pub struct RefreshReport {
    pub index: PluginIndex,
    pub meta: IndexCacheMeta,
    pub not_modified: bool,
    /// Channels whose packages in `index` were NOT re-verified online this refresh (served from
    /// per-channel cache, or entirely missing). Empty means every effective channel was online-
    /// verified (fresh or 304): no mixed freshness. Only meaningful when `meta.offline` is false
    /// (a genuine all-offline refresh marks every channel stale).
    pub stale_channels: Vec<String>,
    pub warnings: Vec<String>,
}

/// Builds the effective channel list for an index refresh.
///
/// User-configured channels keep the existing precedence (they are listed first, and package
/// merge is first-wins) and their trust pins are used exactly as configured. The only compiled-in
/// default is the signed `movablecode` index: the legacy `pyro-plugins/index` channel is dead
/// (HTTP 404 since 2026-12-04) and must never be fetched as a default, which previously produced
/// misleading offline/error noise. An explicit user entry with the builtin movablecode name or
/// URL wins and suppresses the builtin, so nothing is fetched or merged twice.
pub fn effective_channels(custom_channels: &[PluginIndexChannel]) -> Vec<PluginIndexChannel> {
    let builtin = PluginIndexChannel {
        name: "movablecode".to_string(),
        url: MOVABLECODE_INDEX_URL.to_string(),
        pubkey: Some(MOVABLECODE_INDEX_PUBKEY_HEX.to_string()),
        allow_unsigned: false,
    };
    let mut channels: Vec<PluginIndexChannel> = custom_channels.to_vec();
    let already_configured = channels
        .iter()
        .any(|c| c.url.trim() == builtin.url || c.name.trim() == builtin.name);
    if !already_configured {
        channels.push(builtin);
    }
    channels
}

pub fn refresh_indexes(
    cache_dir: &Path,
    custom_channels: &[PluginIndexChannel],
    client: &dyn IndexHttpClient,
    now_epoch: u64,
) -> Result<RefreshReport, String> {
    std::fs::create_dir_all(cache_dir).map_err(|e| e.to_string())?;
    let channels_cache_dir = cache_dir.join("channels");
    let _ = std::fs::create_dir_all(&channels_cache_dir);

    let prev = load_cached_index(cache_dir);
    let mut meta = prev.as_ref().map(|(_, m)| m.clone()).unwrap_or_default();
    let all_channels = effective_channels(custom_channels);

    let mut warnings = Vec::new();
    let mut merged_packages = Vec::new();
    let mut seen_names = HashSet::new();
    let mut any_updated = false;
    let mut all_not_modified = true;
    let mut any_success = false;
    let mut stale_channels: Vec<String> = Vec::new();
    let mut latest_updated_at = String::new();

    for ch in &all_channels {
        let ch_cache_file = channels_cache_dir.join(format!("{}.json", ch.name));
        let prev_etag = meta.etags.get(&ch.url).map(|s| s.as_str());
        let mut ch_idx_opt: Option<PluginIndex> = None;
        // Fresh means verified ONLINE this refresh (200 + valid signature, or 304 against a
        // stored etag). Anything served from disk after a failure is stale, never "online".
        let mut fresh_online = false;

        match client.fetch_with_etag(&ch.url, prev_etag) {
            Ok(HttpFetchOutcome::NotModified) => {
                any_success = true;
                fresh_online = true;
                if let Ok(raw) = std::fs::read_to_string(&ch_cache_file) {
                    ch_idx_opt = parse_plugin_index_json(&raw, &ch.name).ok();
                }
            }
            Ok(HttpFetchOutcome::Ok { body, etag }) => {
                all_not_modified = false;
                let sig_ok = match &ch.pubkey {
                    Some(pk) => {
                        let sig_url = format!("{}.minisig", ch.url);
                        match client.download_bytes(&sig_url) {
                            Ok(sig_bytes) => {
                                let sig_str = String::from_utf8_lossy(&sig_bytes);
                                verify_ed25519_signature(pk, &body, &sig_str)
                            }
                            Err(e) => Err(format!("Failed to download signature {sig_url}: {e}")),
                        }
                    }
                    None if ch.allow_unsigned => Ok(()),
                    None => Err(format!(
                        "Channel '{}' has no pubkey and allow_unsigned is false",
                        ch.name
                    )),
                };
                if let Err(e) = sig_ok {
                    warnings.push(format!(
                        "Channel '{}' signature verification failed ({e}); keeping cached index",
                        ch.name
                    ));
                    if let Ok(raw) = std::fs::read_to_string(&ch_cache_file) {
                        ch_idx_opt = parse_plugin_index_json(&raw, &ch.name).ok();
                    }
                } else {
                    let body_str = String::from_utf8_lossy(&body);
                    match parse_plugin_index_json(&body_str, &ch.name) {
                        Ok(parsed) => {
                            any_success = true;
                            any_updated = true;
                            fresh_online = true;
                            let _ = std::fs::write(&ch_cache_file, &body);
                            if let Some(t) = etag {
                                meta.etags.insert(ch.url.clone(), t);
                            }
                            ch_idx_opt = Some(parsed);
                        }
                        Err(e) => {
                            warnings.push(format!("Channel '{}' invalid JSON: {e}", ch.name));
                            if let Ok(raw) = std::fs::read_to_string(&ch_cache_file) {
                                ch_idx_opt = parse_plugin_index_json(&raw, &ch.name).ok();
                            }
                        }
                    }
                }
            }
            Err(e) => {
                all_not_modified = false;
                warnings.push(format!("Channel '{}' offline/error: {e}", ch.name));
                if let Ok(raw) = std::fs::read_to_string(&ch_cache_file) {
                    ch_idx_opt = parse_plugin_index_json(&raw, &ch.name).ok();
                }
            }
        }

        if !fresh_online {
            stale_channels.push(ch.name.clone());
        }
        if let Some(ch_idx) = ch_idx_opt {
            if latest_updated_at.is_empty() && !ch_idx.updated_at.is_empty() {
                latest_updated_at = ch_idx.updated_at;
            }
            for mut pkg in ch_idx.packages {
                pkg.channel = ch.name.clone();
                if seen_names.insert(pkg.name.clone()) {
                    merged_packages.push(pkg);
                }
            }
        }
    }

    if !any_success {
        // Genuine all-offline: no channel was reachable-and-verified online this refresh.
        if let Some((cached_idx, mut cached_meta)) = prev {
            cached_meta.offline = true;
            cached_meta.stale_channels =
                all_channels.iter().map(|c| c.name.clone()).collect();
            cached_meta.last_error = warnings.first().cloned();
            let _ = save_cache_meta(cache_dir, &cached_meta);
            let stale_channels = cached_meta.stale_channels.clone();
            return Ok(RefreshReport {
                index: cached_idx,
                meta: cached_meta,
                not_modified: false,
                stale_channels,
                warnings,
            });
        }
        return Err(warnings.join("; "));
    }

    meta.last_checked_epoch = now_epoch;
    // At least one channel was verified online: never present the whole index as offline.
    // Channels that failed and fell back to cache are reported individually instead.
    meta.offline = false;
    meta.stale_channels = stale_channels.clone();
    meta.last_error = warnings.first().cloned();

    let final_index = if all_not_modified && !any_updated {
        if let Some((cached_idx, _)) = prev {
            cached_idx
        } else {
            let idx = PluginIndex {
                schema_version: 1,
                updated_at: latest_updated_at,
                packages: merged_packages,
            };
            std::fs::write(
                plugin_index_cache_path(cache_dir),
                serialize_plugin_index_json(&idx),
            )
            .map_err(|e| e.to_string())?;
            idx
        }
    } else if !warnings.is_empty() && !any_updated {
        // Signature failure or parse error without a valid replacement: keep verified cache intact!
        if let Some((cached_idx, _)) = prev {
            cached_idx
        } else {
            return Err(warnings.join("; "));
        }
    } else {
        let idx = PluginIndex {
            schema_version: 1,
            updated_at: latest_updated_at,
            packages: merged_packages,
        };
        std::fs::write(
            plugin_index_cache_path(cache_dir),
            serialize_plugin_index_json(&idx),
        )
        .map_err(|e| e.to_string())?;
        idx
    };

    save_cache_meta(cache_dir, &meta)?;
    Ok(RefreshReport {
        index: final_index,
        meta,
        not_modified: all_not_modified && !any_updated,
        stale_channels,
        warnings,
    })
}

pub fn parse_semver_tuple(v: &str) -> (u64, u64, u64) {
    let clean = v.trim().trim_start_matches(['v', 'V']);
    let core = clean.split(['-', '+']).next().unwrap_or(clean);
    let mut parts = core.split('.').map(|p| p.parse::<u64>().unwrap_or(0));
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

pub fn compare_semver(a: &str, b: &str) -> std::cmp::Ordering {
    parse_semver_tuple(a).cmp(&parse_semver_tuple(b))
}

fn eval_single_version_req(version: &str, token: &str) -> bool {
    let t = token.trim();
    if t.is_empty() || t == "*" {
        return true;
    }
    let v = parse_semver_tuple(version);
    if let Some(rest) = t.strip_prefix(">=") {
        return v >= parse_semver_tuple(rest);
    }
    if let Some(rest) = t.strip_prefix("<=") {
        return v <= parse_semver_tuple(rest);
    }
    if let Some(rest) = t.strip_prefix('>') {
        return v > parse_semver_tuple(rest);
    }
    if let Some(rest) = t.strip_prefix('<') {
        return v < parse_semver_tuple(rest);
    }
    if let Some(rest) = t.strip_prefix('=') {
        return v == parse_semver_tuple(rest);
    }
    if let Some(rest) = t.strip_prefix('^') {
        let r = parse_semver_tuple(rest);
        if r.0 == 0 {
            return v.0 == 0 && v.1 == r.1 && v >= r;
        }
        return v.0 == r.0 && v >= r;
    }
    if let Some(rest) = t.strip_prefix('~') {
        let r = parse_semver_tuple(rest);
        return v.0 == r.0 && v.1 == r.1 && v >= r;
    }
    // Bare X.Y.Z is treated as >=X.Y.Z
    v >= parse_semver_tuple(t)
}

pub fn version_satisfies(version: &str, req: &str) -> bool {
    let trimmed = req.trim();
    if trimmed.is_empty() || trimmed == "*" {
        return true;
    }
    let tokens: Vec<&str> = trimmed
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .collect();
    if tokens.is_empty() {
        return true;
    }
    tokens.iter().all(|tok| eval_single_version_req(version, tok))
}

pub fn check_pyro_compat(
    min_pyro: Option<&str>,
    max_pyro: Option<&str>,
    current_pyro: &str,
) -> Result<(), String> {
    if let Some(min_v) = min_pyro {
        if !min_v.trim().is_empty()
            && compare_semver(current_pyro, min_v) == std::cmp::Ordering::Less
        {
            return Err(format!("Requires pyro >= {min_v}"));
        }
    }
    if let Some(max_v) = max_pyro {
        if !max_v.trim().is_empty()
            && compare_semver(current_pyro, max_v) == std::cmp::Ordering::Greater
        {
            return Err(format!("Requires pyro <= {max_v}"));
        }
    }
    Ok(())
}

pub fn plugins_lock_path(plugins_dir: &Path) -> PathBuf {
    plugins_dir.join("installed").join("plugins.lock")
}

pub fn load_plugins_lock(compiler_lua: &Lua, plugins_dir: &Path) -> Vec<LockEntry> {
    let path = plugins_lock_path(plugins_dir);
    let Ok(src) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    with_sandboxed_moon_table(compiler_lua, "@plugins.lock", &src, |tbl| {
        let mut out = Vec::new();
        let Ok(pkgs) = tbl.get::<LuaTable>("packages") else {
            return Ok(out);
        };
        for item in pkgs.sequence_values::<LuaTable>() {
            if let Ok(pt) = item {
                let name = pt.get::<String>("name").unwrap_or_default();
                let version = pt.get::<String>("version").unwrap_or_default();
                if name.is_empty() || version.is_empty() {
                    continue;
                }
                out.push(LockEntry {
                    name,
                    version,
                    repo: pt.get::<String>("repo").unwrap_or_default(),
                    tag: pt.get::<String>("tag").unwrap_or_default(),
                    sha256: pt.get::<String>("sha256").unwrap_or_default(),
                    source: pt
                        .get::<String>("source")
                        .unwrap_or_else(|_| "official".into()),
                });
            }
        }
        Ok(out)
    })
    .unwrap_or_default()
}

pub fn save_plugins_lock(plugins_dir: &Path, entries: &[LockEntry]) -> Result<(), String> {
    let path = plugins_lock_path(plugins_dir);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let mut out = String::from("-- Managed by pyro package manager\n{\n  packages: {\n");
    for e in entries {
        out.push_str(&format!(
            "    {{ name: \"{}\", version: \"{}\", repo: \"{}\", tag: \"{}\", sha256: \"{}\", source: \"{}\" }}\n",
            esc(&e.name),
            esc(&e.version),
            esc(&e.repo),
            esc(&e.tag),
            esc(&e.sha256),
            esc(&e.source)
        ));
    }
    out.push_str("  }\n}\n");
    std::fs::write(&path, out).map_err(|e| e.to_string())
}

fn sanitize_rel_path(rel: &Path) -> Result<PathBuf, String> {
    let mut clean = PathBuf::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(p) => clean.push(p),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("Unsafe archive entry path: {}", rel.display()));
            }
        }
    }
    Ok(clean)
}

pub fn extract_archive_to_dir(archive_path: &Path, dest_dir: &Path) -> Result<(), String> {
    let raw_stage = dest_dir.with_extension("raw_extract");
    let _ = std::fs::remove_dir_all(&raw_stage);
    std::fs::create_dir_all(&raw_stage).map_err(|e| e.to_string())?;

    let lower = archive_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let extract_res: Result<(), String> = if lower.ends_with(".zip") {
        let file = std::fs::File::open(archive_path).map_err(|e| e.to_string())?;
        let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("Invalid zip: {e}"))?;
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
            let Some(enclosed) = entry.enclosed_name() else {
                return Err("Unsafe zip entry path".into());
            };
            let rel = sanitize_rel_path(&enclosed)?;
            if rel.as_os_str().is_empty() {
                continue;
            }
            let out_path = raw_stage.join(&rel);
            if entry.is_dir() {
                std::fs::create_dir_all(&out_path).map_err(|e| e.to_string())?;
            } else {
                if let Some(p) = out_path.parent() {
                    std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
                }
                let mut buf = Vec::new();
                entry.read_to_end(&mut buf).map_err(|e| e.to_string())?;
                std::fs::write(&out_path, &buf).map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    } else if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        let file = std::fs::File::open(archive_path).map_err(|e| e.to_string())?;
        let gz = GzDecoder::new(file);
        let mut archive = tar::Archive::new(gz);
        let entries = archive.entries().map_err(|e| format!("Invalid tar.gz: {e}"))?;
        for item in entries {
            let mut entry = item.map_err(|e| e.to_string())?;
            let path = entry.path().map_err(|e| e.to_string())?.into_owned();
            let rel = sanitize_rel_path(&path)?;
            if rel.as_os_str().is_empty() {
                continue;
            }
            let out_path = raw_stage.join(&rel);
            if entry.header().entry_type().is_dir() {
                std::fs::create_dir_all(&out_path).map_err(|e| e.to_string())?;
            } else if entry.header().entry_type().is_file() {
                if let Some(p) = out_path.parent() {
                    std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
                }
                let mut buf = Vec::new();
                entry.read_to_end(&mut buf).map_err(|e| e.to_string())?;
                std::fs::write(&out_path, &buf).map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    } else {
        Err("Unsupported archive format (expected .tar.gz, .tgz, or .zip)".into())
    };

    if let Err(e) = extract_res {
        let _ = std::fs::remove_dir_all(&raw_stage);
        return Err(e);
    }

    // If archive has a single wrapper folder (e.g. GitHub tag tarball) containing pyro-plugin.moon,
    // promote that folder directly as dest_dir.
    let mut source_root = raw_stage.clone();
    if !raw_stage.join("pyro-plugin.moon").exists() {
        if let Ok(rd) = std::fs::read_dir(&raw_stage) {
            let dirs: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            if dirs.len() == 1 && dirs[0].join("pyro-plugin.moon").exists() {
                source_root = dirs[0].clone();
            }
        }
    }

    let _ = std::fs::remove_dir_all(dest_dir);
    if source_root == raw_stage {
        std::fs::rename(&raw_stage, dest_dir).map_err(|e| e.to_string())?;
    } else {
        std::fs::rename(&source_root, dest_dir).map_err(|e| e.to_string())?;
        let _ = std::fs::remove_dir_all(&raw_stage);
    }
    Ok(())
}

pub fn install_from_archive(
    compiler_lua: &Lua,
    plugins_dir: &Path,
    archive_path: &Path,
    source: &str,
    repo: &str,
    tag: &str,
    expected_sha256: Option<&str>,
    expected_name: Option<&str>,
    current_pyro: &str,
) -> Result<PluginManifest, String> {
    let bytes = std::fs::read(archive_path).map_err(|e| e.to_string())?;
    let actual_sha = sha256_hex(&bytes);
    if let Some(exp) = expected_sha256 {
        verify_sha256(&bytes, exp)?;
    }

    let installed_root = plugins_dir.join("installed");
    std::fs::create_dir_all(&installed_root).map_err(|e| e.to_string())?;
    let staging = installed_root.join(format!(".staging_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);

    if let Err(e) = extract_archive_to_dir(archive_path, &staging) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }

    let manifest_path = staging.join("pyro-plugin.moon");
    if !manifest_path.exists() {
        let _ = std::fs::remove_dir_all(&staging);
        return Err("Archive missing pyro-plugin.moon at package root".into());
    }
    let manifest = match parse_plugin_manifest_moon(compiler_lua, &manifest_path) {
        Ok(m) => m,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e);
        }
    };
    if let Some(exp_name) = expected_name {
        if manifest.name != exp_name {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(format!(
                "Manifest name '{}' does not match expected package '{}'",
                manifest.name, exp_name
            ));
        }
    }
    if let Err(e) = check_pyro_compat(
        manifest.min_pyro.as_deref(),
        manifest.max_pyro.as_deref(),
        current_pyro,
    ) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }

    let target_dir = installed_root.join(&manifest.name);
    let _ = std::fs::remove_dir_all(&target_dir);
    std::fs::rename(&staging, &target_dir).map_err(|e| {
        let _ = std::fs::remove_dir_all(&staging);
        e.to_string()
    })?;

    let mut lock = load_plugins_lock(compiler_lua, plugins_dir);
    lock.retain(|e| e.name != manifest.name);
    lock.push(LockEntry {
        name: manifest.name.clone(),
        version: manifest.version.clone(),
        repo: repo.to_string(),
        tag: tag.to_string(),
        sha256: actual_sha,
        source: source.to_string(),
    });
    lock.sort_by(|a, b| a.name.cmp(&b.name));
    save_plugins_lock(plugins_dir, &lock)?;
    Ok(manifest)
}

impl IndexPackage {
    /// Returns `Some((url, expected_sha256))` when this package should be installed directly
    /// as a single `.pak` file without extracting to disk.
    pub fn effective_pak_target(&self) -> Option<(&str, &str)> {
        if let Some(ref url) = self.pak_url {
            if !url.is_empty() {
                let sha = self.pak_sha256.as_deref().unwrap_or(self.sha256.as_str());
                return Some((url.as_str(), sha));
            }
        }
        if self.tarball_url.to_ascii_lowercase().ends_with(".pak") {
            return Some((self.tarball_url.as_str(), self.sha256.as_str()));
        }
        None
    }
}

/// Install a verified `.pak` archive directly into `plugins/installed/<name>.pak` (no extraction).
/// Keeps a single rollback backup at `plugins/installed/<name>.pak.bak` on version updates.
pub fn install_pak_from_bytes(
    compiler_lua: &Lua,
    plugins_dir: &Path,
    bytes: &[u8],
    expected_sha256: &str,
    channel: &str,
    repo: &str,
    tag: &str,
    expected_name: Option<&str>,
    current_pyro: &str,
) -> Result<PluginManifest, String> {
    verify_sha256(bytes, expected_sha256)?;
    let installed_dir = plugins_dir.join("installed");
    std::fs::create_dir_all(&installed_dir).map_err(|e| e.to_string())?;

    let stage_name = expected_name.unwrap_or("plugin");
    let stage_pak = installed_dir.join(format!(".staging_{stage_name}_{}.pak", std::process::id()));
    std::fs::write(&stage_pak, bytes).map_err(|e| e.to_string())?;

    let manifest = (|| -> Result<PluginManifest, String> {
        let archive = crate::pak::PakArchive::open(&stage_pak)?;
        let manifest_src = archive.read_string("pyro-plugin.moon")?;
        let m = crate::plugin_manifest::parse_plugin_manifest_str(compiler_lua, &manifest_src)?;
        if let Some(exp) = expected_name {
            if m.name != exp {
                return Err(format!(
                    "pak manifest name mismatch: expected '{exp}', got '{}'",
                    m.name
                ));
            }
        }
        check_pyro_compat(m.min_pyro.as_deref(), m.max_pyro.as_deref(), current_pyro)?;
        Ok(m)
    })();

    let manifest = match manifest {
        Ok(m) => m,
        Err(e) => {
            let _ = std::fs::remove_file(&stage_pak);
            return Err(e);
        }
    };

    let dest_pak = installed_dir.join(format!("{}.pak", manifest.name));
    let bak_pak = installed_dir.join(format!("{}.pak.bak", manifest.name));
    let had_old = dest_pak.is_file();
    if had_old {
        let _ = std::fs::remove_file(&bak_pak);
        std::fs::rename(&dest_pak, &bak_pak).map_err(|e| {
            let _ = std::fs::remove_file(&stage_pak);
            format!("failed creating rollback backup: {e}")
        })?;
    }
    if let Err(e) = std::fs::rename(&stage_pak, &dest_pak) {
        if had_old {
            let _ = std::fs::rename(&bak_pak, &dest_pak);
        }
        let _ = std::fs::remove_file(&stage_pak);
        return Err(format!("failed installing pak: {e}"));
    }

    let mut lock = load_plugins_lock(compiler_lua, plugins_dir);
    lock.retain(|e| e.name != manifest.name);
    lock.push(LockEntry {
        name: manifest.name.clone(),
        version: manifest.version.clone(),
        repo: repo.to_string(),
        tag: tag.to_string(),
        sha256: expected_sha256.to_ascii_lowercase(),
        source: channel.to_string(),
    });
    save_plugins_lock(plugins_dir, &lock)?;
    Ok(manifest)
}

fn pak_state_path(plugins_dir: &Path, pkg_name: &str) -> PathBuf {
    plugins_dir
        .join("installed")
        .join(".pak-states")
        .join(format!("{pkg_name}.json"))
}

fn load_pak_states(plugins_dir: &Path, pkg_name: &str) -> HashMap<String, InstalledPakState> {
    let path = pak_state_path(plugins_dir, pkg_name);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return HashMap::new();
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return HashMap::new();
    };
    let mut map = HashMap::new();
    if let Some(arr) = val.as_array() {
        for item in arr {
            let (Some(name), Some(filename), Some(version), Some(sha256)) = (
                item.get("name").and_then(|v| v.as_str()),
                item.get("filename").and_then(|v| v.as_str()),
                item.get("version").and_then(|v| v.as_str()),
                item.get("sha256").and_then(|v| v.as_str()),
            ) else {
                continue;
            };
            let size = item.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
            map.insert(
                name.to_string(),
                InstalledPakState {
                    name: name.to_string(),
                    filename: filename.to_string(),
                    version: version.to_string(),
                    sha256: sha256.to_string(),
                    size,
                },
            );
        }
    }
    map
}

fn save_pak_states(
    plugins_dir: &Path,
    pkg_name: &str,
    states: &[InstalledPakState],
) -> Result<(), String> {
    let path = pak_state_path(plugins_dir, pkg_name);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let arr: Vec<serde_json::Value> = states
        .iter()
        .map(|s| {
            serde_json::json!({
                "name": s.name,
                "filename": s.filename,
                "version": s.version,
                "sha256": s.sha256,
                "size": s.size,
            })
        })
        .collect();
    let json = serde_json::to_string_pretty(&arr).map_err(|e| e.to_string())?;
    std::fs::write(&path, json).map_err(|e| e.to_string())
}

/// Live multi-pak installer/updater called by `install_from_index_package`.
/// Downloads only layers whose SHA-256 changed, validates `requires` / `min_assets_version`,
/// verifies integrity before atomic rename, rolls back on failure, and persists per-pak state.
pub fn install_multi_pak_from_index(
    compiler_lua: &Lua,
    plugins_dir: &Path,
    pkg: &IndexPackage,
    client: &dyn IndexHttpClient,
    current_pyro: &str,
) -> Result<PluginManifest, String> {
    let installed_dir = plugins_dir.join("installed");
    let existing = load_pak_states(plugins_dir, &pkg.name);
    let (new_states, _updated) = apply_pak_updates(client, &installed_dir, &pkg.paks, &existing)?;

    let mut ordered: Vec<(u8, String, std::sync::Arc<crate::pak::PakArchive>)> = Vec::new();
    for spec in &pkg.paks {
        let p = installed_dir.join(&spec.filename);
        let arc = std::sync::Arc::new(crate::pak::PakArchive::open(&p)?);
        ordered.push((
            crate::pak::pak_layer_rank(&spec.name),
            spec.name.clone(),
            arc,
        ));
    }
    ordered.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let stack = crate::pak::PakStack::new(
        pkg.name.clone(),
        ordered.into_iter().map(|(_, _, a)| a).collect(),
    );
    let manifest_src = stack.read_string("pyro-plugin.moon")?;
    let manifest = crate::plugin_manifest::parse_plugin_manifest_str(compiler_lua, &manifest_src)?;
    check_pyro_compat(
        manifest.min_pyro.as_deref(),
        manifest.max_pyro.as_deref(),
        current_pyro,
    )?;
    save_pak_states(plugins_dir, &pkg.name, &new_states)?;
    Ok(manifest)
}

pub fn install_from_index_package(
    compiler_lua: &Lua,
    plugins_dir: &Path,
    pkg: &IndexPackage,
    client: &dyn IndexHttpClient,
    current_pyro: &str,
) -> Result<PluginManifest, String> {
    check_pyro_compat(
        pkg.min_pyro.as_deref(),
        pkg.max_pyro.as_deref(),
        current_pyro,
    )?;
    if !pkg.paks.is_empty() {
        return install_multi_pak_from_index(
            compiler_lua,
            plugins_dir,
            pkg,
            client,
            current_pyro,
        );
    }
    if let Some((pak_url, pak_sha)) = pkg.effective_pak_target() {
        let bytes = client.download_bytes(pak_url)?;
        return install_pak_from_bytes(
            compiler_lua,
            plugins_dir,
            &bytes,
            pak_sha,
            &pkg.channel,
            &pkg.repo,
            &pkg.tag,
            Some(&pkg.name),
            current_pyro,
        );
    }
    let bytes = client.download_bytes(&pkg.tarball_url)?;
    verify_sha256(&bytes, &pkg.sha256)?;

    let ext = if pkg.tarball_url.to_ascii_lowercase().ends_with(".zip") {
        "zip"
    } else {
        "tar.gz"
    };
    let tmp_archive = std::env::temp_dir().join(format!(
        "pyro_pkg_install_{}_{}.{ext}",
        pkg.name,
        std::process::id()
    ));
    std::fs::write(&tmp_archive, &bytes).map_err(|e| e.to_string())?;
    let res = install_from_archive(
        compiler_lua,
        plugins_dir,
        &tmp_archive,
        &pkg.channel,
        &pkg.repo,
        &pkg.tag,
        Some(&pkg.sha256),
        Some(&pkg.name),
        current_pyro,
    );
    let _ = std::fs::remove_file(&tmp_archive);
    res
}

/// Parses `Content-Length` from raw HTTP response headers (case-insensitive).
pub fn parse_content_length(headers: &str) -> Option<u64> {
    headers
        .lines()
        .filter_map(|line| {
            let (k, v) = line.split_once(':')?;
            if k.trim().eq_ignore_ascii_case("content-length") {
                v.trim().parse::<u64>().ok()
            } else {
                None
            }
        })
        .last()
}

/// Downloads a URL to a temp file using `curl` while invoking `on_progress(downloaded, total)`.
pub fn download_bytes_with_progress<F>(url: &str, mut on_progress: F) -> Result<Vec<u8>, String>
where
    F: FnMut(u64, Option<u64>),
{
    let mut head_cmd = crate::hidden_command("curl");
    head_cmd.args(["-sIL", "--max-time", "10", url]);
    let total_bytes = head_cmd
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| parse_content_length(&String::from_utf8_lossy(&o.stdout)));

    let tmp_path = std::env::temp_dir().join(format!(
        "pyro_pkg_dl_{}_{}.tmp",
        std::process::id(),
        now_epoch_secs()
    ));
    let mut dl_cmd = crate::hidden_command("curl");
    dl_cmd.args([
        "-sSL",
        "--fail",
        "--max-time",
        "180",
        "-o",
        &tmp_path.to_string_lossy(),
        url,
    ]);
    let mut child = dl_cmd
        .spawn()
        .map_err(|e| format!("failed to launch curl: {e}"))?;

    loop {
        let dl = std::fs::metadata(&tmp_path).map(|m| m.len()).unwrap_or(0);
        on_progress(dl, total_bytes);
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    let _ = std::fs::remove_file(&tmp_path);
                    return Err(format!("download failed (exit code {:?})", status.code()));
                }
                break;
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(60)),
            Err(e) => {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(format!("curl wait error: {e}"));
            }
        }
    }

    let bytes = std::fs::read(&tmp_path).map_err(|e| format!("read downloaded file failed: {e}"))?;
    on_progress(bytes.len() as u64, total_bytes.or(Some(bytes.len() as u64)));
    let _ = std::fs::remove_file(&tmp_path);
    Ok(bytes)
}

/// Same contract as `install_from_index_package`, reporting download byte progress.
pub fn install_from_index_package_with_progress<F>(
    compiler_lua: &Lua,
    plugins_dir: &Path,
    pkg: &IndexPackage,
    current_pyro: &str,
    on_progress: F,
) -> Result<PluginManifest, String>
where
    F: FnMut(u64, Option<u64>),
{
    check_pyro_compat(
        pkg.min_pyro.as_deref(),
        pkg.max_pyro.as_deref(),
        current_pyro,
    )?;
    if let Some((pak_url, pak_sha)) = pkg.effective_pak_target() {
        let bytes = download_bytes_with_progress(pak_url, on_progress)?;
        return install_pak_from_bytes(
            compiler_lua,
            plugins_dir,
            &bytes,
            pak_sha,
            &pkg.channel,
            &pkg.repo,
            &pkg.tag,
            Some(&pkg.name),
            current_pyro,
        );
    }
    let bytes = download_bytes_with_progress(&pkg.tarball_url, on_progress)?;
    verify_sha256(&bytes, &pkg.sha256)?;

    let ext = if pkg.tarball_url.to_ascii_lowercase().ends_with(".zip") {
        "zip"
    } else {
        "tar.gz"
    };
    let tmp_archive = std::env::temp_dir().join(format!(
        "pyro_pkg_install_{}_{}.{ext}",
        pkg.name,
        std::process::id()
    ));
    std::fs::write(&tmp_archive, &bytes).map_err(|e| e.to_string())?;
    let res = install_from_archive(
        compiler_lua,
        plugins_dir,
        &tmp_archive,
        &pkg.channel,
        &pkg.repo,
        &pkg.tag,
        Some(&pkg.sha256),
        Some(&pkg.name),
        current_pyro,
    );
    let _ = std::fs::remove_file(&tmp_archive);
    res
}

/// Formats the completion modal `(title, body)` for "Update All Plugins".
pub fn format_plugin_update_all_summary(
    updated: &[(String, String, String)],
    failed: &[(String, String)],
) -> (String, String) {
    if updated.is_empty() && failed.is_empty() {
        return (
            "Update All Plugins".to_string(),
            "All plugins up to date.".to_string(),
        );
    }
    let title = if failed.is_empty() {
        format!("Updated {} plugin(s)", updated.len())
    } else {
        format!("Updated {} plugin(s) ({} failed)", updated.len(), failed.len())
    };
    let mut lines = Vec::new();
    if !updated.is_empty() {
        lines.push("Updated:".to_string());
        for (name, from_v, to_v) in updated {
            lines.push(format!("  - {name}: {from_v} -> {to_v}"));
        }
    }
    if !failed.is_empty() {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.push("Failed:".to_string());
        for (name, err) in failed {
            lines.push(format!("  - {name}: {err}"));
        }
    }
    (title, lines.join("\n"))
}

const MAX_DEP_DEPTH: usize = 8;

fn install_with_dependencies_inner(
    compiler_lua: &Lua,
    plugins_dir: &Path,
    pkg: &IndexPackage,
    index: &PluginIndex,
    client: &dyn IndexHttpClient,
    current_pyro: &str,
    visited: &mut std::collections::BTreeSet<String>,
    depth: usize,
    installed: &mut Vec<PluginManifest>,
) -> Result<(), String> {
    if depth > MAX_DEP_DEPTH {
        return Err(format!(
            "dependency depth limit ({MAX_DEP_DEPTH}) exceeded while installing '{}'",
            pkg.name
        ));
    }
    if !visited.insert(pkg.name.clone()) {
        return Err(format!("circular dependency detected involving '{}'", pkg.name));
    }

    let lock = load_plugins_lock(compiler_lua, plugins_dir);
    for (dep_name, req) in &pkg.dependencies {
        if let Some(entry) = lock.iter().find(|e| e.name == *dep_name) {
            if version_satisfies(&entry.version, req) {
                continue;
            }
        }
        let dep_pkg = index
            .packages
            .iter()
            .filter(|p| p.name == *dep_name && version_satisfies(&p.version, req))
            .max_by(|a, b| compare_semver(&a.version, &b.version));
        let Some(dep_pkg) = dep_pkg else {
            let exists_any = index.packages.iter().any(|p| p.name == *dep_name);
            if exists_any {
                return Err(format!(
                    "dependency '{dep_name}' matching '{req}' not found in index"
                ));
            }
            return Err(format!(
                "missing dependency '{dep_name}' ({req}) not in index"
            ));
        };
        install_with_dependencies_inner(
            compiler_lua,
            plugins_dir,
            dep_pkg,
            index,
            client,
            current_pyro,
            visited,
            depth + 1,
            installed,
        )?;
    }

    let manifest =
        install_from_index_package(compiler_lua, plugins_dir, pkg, client, current_pyro)?;
    installed.push(manifest);
    visited.remove(&pkg.name);
    Ok(())
}

pub fn install_with_dependencies(
    compiler_lua: &Lua,
    plugins_dir: &Path,
    pkg: &IndexPackage,
    index: &PluginIndex,
    client: &dyn IndexHttpClient,
    current_pyro: &str,
) -> Result<Vec<PluginManifest>, String> {
    let mut visited = std::collections::BTreeSet::new();
    let mut installed = Vec::new();
    install_with_dependencies_inner(
        compiler_lua,
        plugins_dir,
        pkg,
        index,
        client,
        current_pyro,
        &mut visited,
        0,
        &mut installed,
    )?;
    Ok(installed)
}

pub fn find_updatable_packages(
    compiler_lua: &Lua,
    plugins_dir: &Path,
    index: &PluginIndex,
    current_pyro: &str,
) -> Vec<UpdatablePackage> {
    let lock = load_plugins_lock(compiler_lua, plugins_dir);
    let mut installed_versions: HashMap<String, String> = lock
        .into_iter()
        .map(|e| (e.name, e.version))
        .collect();

    let mut builtin_versions: HashMap<String, String> = HashMap::new();
    let builtin_dir = plugins_dir.join("builtin");
    if let Ok(rd) = std::fs::read_dir(&builtin_dir) {
        for entry in rd.flatten() {
            let mp = entry.path().join("pyro-plugin.moon");
            if mp.exists() {
                if let Ok(m) = parse_plugin_manifest_moon(compiler_lua, &mp) {
                    builtin_versions.insert(m.name, m.version);
                }
            }
        }
    }

    let mut out = Vec::new();
    for pkg in &index.packages {
        if check_pyro_compat(
            pkg.min_pyro.as_deref(),
            pkg.max_pyro.as_deref(),
            current_pyro,
        )
        .is_err()
        {
            continue;
        }
        if let Some(cur) = installed_versions.remove(&pkg.name) {
            if compare_semver(&pkg.version, &cur) == std::cmp::Ordering::Greater {
                out.push(UpdatablePackage {
                    package: pkg.clone(),
                    current_version: cur,
                    is_builtin_hotfix: builtin_versions.contains_key(&pkg.name),
                });
            }
        } else if let Some(b_ver) = builtin_versions.get(&pkg.name) {
            if compare_semver(&pkg.version, b_ver) == std::cmp::Ordering::Greater {
                out.push(UpdatablePackage {
                    package: pkg.clone(),
                    current_version: b_ver.clone(),
                    is_builtin_hotfix: true,
                });
            }
        }
    }
    out
}

pub fn remove_installed_plugin(
    compiler_lua: &Lua,
    plugins_dir: &Path,
    name: &str,
) -> Result<bool, String> {
    let installed_dir = plugins_dir.join("installed");
    let target_dir = installed_dir.join(name);
    let target_pak = installed_dir.join(format!("{name}.pak"));
    let target_bak = installed_dir.join(format!("{name}.pak.bak"));
    let mut existed = false;
    if target_dir.exists() {
        std::fs::remove_dir_all(&target_dir).map_err(|e| e.to_string())?;
        existed = true;
    }
    if target_pak.is_file() {
        crate::pak::unregister(&target_pak);
        std::fs::remove_file(&target_pak).map_err(|e| e.to_string())?;
        existed = true;
    }
    if target_bak.is_file() {
        std::fs::remove_file(&target_bak).map_err(|e| e.to_string())?;
        existed = true;
    }
    let mut lock = load_plugins_lock(compiler_lua, plugins_dir);
    let before = lock.len();
    lock.retain(|e| e.name != name);
    if lock.len() != before {
        save_plugins_lock(plugins_dir, &lock)?;
    }
    Ok(existed || lock.len() != before)
}

/// Check every layer's `requires` minimum-version constraints against the
/// resulting layer versions (`available`: layer name -> version).
#[allow(dead_code)]
pub fn check_pak_layer_requirements(
    layers: &[PakLayerSpec],
    available: &HashMap<String, String>,
) -> Result<(), String> {
    for layer in layers {
        for (dep, min_ver) in &layer.requires {
            let Some(got_ver) = available.get(dep) else {
                return Err(format!(
                    "pak '{}' requires '{}' >= {min_ver}, but '{}' is not installed",
                    layer.name, dep, dep
                ));
            };
            if compare_semver(got_ver, min_ver) == std::cmp::Ordering::Less {
                return Err(format!(
                    "pak '{}' requires '{}' >= {min_ver}, but installed '{}' is {got_ver}",
                    layer.name, dep, dep
                ));
            }
        }
    }
    Ok(())
}

/// Return only the layers that need downloading (SHA-256 differs or file missing on disk).
/// Unchanged layers (e.g. a 30 MB `assets.pak` with matching SHA-256) are skipped.
#[allow(dead_code)]
pub fn plan_pak_updates(
    target_layers: &[PakLayerSpec],
    installed: &HashMap<String, InstalledPakState>,
    paks_dir: &Path,
) -> Vec<PakLayerSpec> {
    target_layers
        .iter()
        .filter(|spec| {
            let path = paks_dir.join(&spec.filename);
            if !path.is_file() {
                return true;
            }
            match installed.get(&spec.name) {
                Some(cur) => !cur.sha256.eq_ignore_ascii_case(&spec.sha256),
                None => true,
            }
        })
        .cloned()
        .collect()
}

/// Atomically download, SHA-256 verify, ZIP-validate, and swap only changed `.pak` layers.
///
/// If **any** layer fails version validation, download, SHA-256 verification, or ZIP parsing,
/// all temporary files are removed and **no** existing `.pak` file is modified (no half-updated state).
/// Save files outside `.pak` (e.g. `saves/`, `save/`, `settings.lua`) are never touched.
#[allow(dead_code)]
pub fn apply_pak_updates(
    http: &dyn IndexHttpClient,
    paks_dir: &Path,
    target_layers: &[PakLayerSpec],
    installed: &HashMap<String, InstalledPakState>,
) -> Result<(Vec<InstalledPakState>, Vec<String>), String> {
    let mut target_versions = HashMap::new();
    for l in target_layers {
        target_versions.insert(l.name.clone(), l.version.clone());
    }
    check_pak_layer_requirements(target_layers, &target_versions)?;

    std::fs::create_dir_all(paks_dir)
        .map_err(|e| format!("failed to create paks dir '{}': {e}", paks_dir.display()))?;

    let to_download = plan_pak_updates(target_layers, installed, paks_dir);
    let mut staged: Vec<(PakLayerSpec, PathBuf, PathBuf)> = Vec::with_capacity(to_download.len());

    // Phase 1: Download + verify SHA-256 + verify ZIP into temp files.
    for spec in &to_download {
        let final_path = paks_dir.join(&spec.filename);
        let tmp_path = paks_dir.join(format!("{}.tmp", spec.filename));
        let bytes = match http.download_bytes(&spec.url) {
            Ok(b) => b,
            Err(e) => {
                for (_, tp, _) in &staged {
                    let _ = std::fs::remove_file(tp);
                }
                return Err(format!("failed downloading pak '{}': {e}", spec.name));
            }
        };
        if let Err(e) = verify_sha256(&bytes, &spec.sha256) {
            for (_, tp, _) in &staged {
                let _ = std::fs::remove_file(tp);
            }
            return Err(format!("sha256 mismatch for pak '{}': {e}", spec.name));
        }
        if let Err(e) = std::fs::write(&tmp_path, &bytes) {
            for (_, tp, _) in &staged {
                let _ = std::fs::remove_file(tp);
            }
            return Err(format!("failed writing temp pak '{}': {e}", tmp_path.display()));
        }
        if let Err(e) = crate::pak::PakArchive::open(&tmp_path) {
            let _ = std::fs::remove_file(&tmp_path);
            for (_, tp, _) in &staged {
                let _ = std::fs::remove_file(tp);
            }
            return Err(format!("invalid pak archive '{}': {e}", spec.name));
        }
        staged.push((spec.clone(), tmp_path, final_path));
    }

    // Phase 2: Atomic rename with backup rollback if any rename fails.
    let mut backups: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut swapped: Vec<PathBuf> = Vec::new();
    let mut updated_names = Vec::new();
    for (spec, tmp_path, final_path) in staged {
        let bak_path = paks_dir.join(format!("{}.bak", spec.filename));
        if final_path.is_file() {
            let _ = std::fs::remove_file(&bak_path);
            if let Err(e) = std::fs::rename(&final_path, &bak_path) {
                for (orig, bk) in backups.into_iter().rev() {
                    let _ = std::fs::rename(&bk, &orig);
                }
                let _ = std::fs::remove_file(&tmp_path);
                return Err(format!("failed backing up pak '{}': {e}", spec.name));
            }
            backups.push((final_path.clone(), bak_path));
        }
        if let Err(e) = std::fs::rename(&tmp_path, &final_path) {
            for sw in swapped.into_iter().rev() {
                let _ = std::fs::remove_file(&sw);
            }
            for (orig, bk) in backups.into_iter().rev() {
                let _ = std::fs::rename(&bk, &orig);
            }
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!("failed activating pak '{}': {e}", spec.name));
        }
        swapped.push(final_path);
        updated_names.push(spec.name);
    }
    for (_, bk) in backups {
        let _ = std::fs::remove_file(bk);
    }

    let final_states = target_layers
        .iter()
        .map(|spec| InstalledPakState {
            name: spec.name.clone(),
            filename: spec.filename.clone(),
            version: spec.version.clone(),
            sha256: spec.sha256.clone(),
            size: spec.size,
        })
        .collect();

    Ok((final_states, updated_names))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lua_vm::{register_moonscript_on, LuaVm};
    use crate::config::PyroConfig;
    use crate::editor::workspace::Workspace;
    use crate::tui::PopupTui;
    use ed25519_compact::{KeyPair, Seed};
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::sync::Mutex;

    fn make_compiler_lua() -> Lua {
        let lua = unsafe { Lua::unsafe_new() };
        register_moonscript_on(&lua).unwrap();
        lua
    }

    fn to_hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn build_targz(files: &[(&str, &str)]) -> Vec<u8> {
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        {
            let mut ar = tar::Builder::new(&mut enc);
            for (name, content) in files {
                let data = content.as_bytes();
                let mut hdr = tar::Header::new_gnu();
                hdr.set_size(data.len() as u64);
                hdr.set_mode(0o644);
                hdr.set_cksum();
                ar.append_data(&mut hdr, name, data).unwrap();
            }
            ar.finish().unwrap();
        }
        enc.finish().unwrap()
    }

    fn build_zip(files: &[(&str, &str)]) -> Vec<u8> {
        let buf = std::io::Cursor::new(Vec::new());
        let mut zw = zip::ZipWriter::new(buf);
        let opts = zip::write::SimpleFileOptions::default();
        for (name, content) in files {
            zw.start_file(*name, opts).unwrap();
            std::io::Write::write_all(&mut zw, content.as_bytes()).unwrap();
        }
        zw.finish().unwrap().into_inner()
    }

    struct MockHttpClient {
        responses: Mutex<HashMap<String, Result<HttpFetchOutcome, String>>>,
        blobs: Mutex<HashMap<String, Result<Vec<u8>, String>>>,
        seen_etags: Mutex<Vec<(String, Option<String>)>>,
    }

    impl MockHttpClient {
        fn new() -> Self {
            Self {
                responses: Mutex::new(HashMap::new()),
                blobs: Mutex::new(HashMap::new()),
                seen_etags: Mutex::new(Vec::new()),
            }
        }
    }

    impl IndexHttpClient for MockHttpClient {
        fn fetch_with_etag(
            &self,
            url: &str,
            etag: Option<&str>,
        ) -> Result<HttpFetchOutcome, String> {
            self.seen_etags
                .lock()
                .unwrap()
                .push((url.to_string(), etag.map(|s| s.to_string())));
            self.responses
                .lock()
                .unwrap()
                .get(url)
                .cloned()
                .unwrap_or_else(|| Err(format!("no mock response for {url}")))
        }

        fn download_bytes(&self, url: &str) -> Result<Vec<u8>, String> {
            self.blobs
                .lock()
                .unwrap()
                .get(url)
                .cloned()
                .unwrap_or_else(|| Err(format!("no mock blob for {url}")))
        }
    }

    fn mock_channel(
        client: &MockHttpClient,
        url: &str,
        outcome: Result<HttpFetchOutcome, String>,
    ) {
        client
            .responses
            .lock()
            .unwrap()
            .insert(url.to_string(), outcome);
    }

    fn fetch_count_for(client: &MockHttpClient, url: &str) -> usize {
        client
            .seen_etags
            .lock()
            .unwrap()
            .iter()
            .filter(|(u, _)| u == url)
            .count()
    }

    fn last_etag_for(client: &MockHttpClient, url: &str) -> Option<String> {
        client
            .seen_etags
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|(u, _)| u == url)
            .and_then(|(_, e)| e.clone())
    }

    #[test]
    fn test_ed25519_signature_verification_and_tamper_keeps_cache() {
        let tmp = std::env::temp_dir().join(format!("pyro_pkg_sig_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let kp = KeyPair::from_seed(Seed::new([7u8; 32]));
        let pub_hex = to_hex(kp.pk.as_ref());

        let index_v1 = br#"{"schema_version":1,"updated_at":"2026-12-02T00:00:00Z","packages":[{"name":"alpha","version":"1.0.0","description":"Alpha","tarball_url":"https://mock/alpha.tar.gz","sha256":"0000"}]}"#;
        let sig_v1 = kp.sk.sign(index_v1, None);
        let sig_v1_hex = to_hex(sig_v1.as_ref());

        let url = "https://mock/index.json";
        let sig_url = "https://mock/index.json.minisig";
        let client = MockHttpClient::new();
        client.responses.lock().unwrap().insert(
            url.into(),
            Ok(HttpFetchOutcome::Ok {
                body: index_v1.to_vec(),
                etag: Some("\"v1\"".into()),
            }),
        );
        client
            .blobs
            .lock()
            .unwrap()
            .insert(sig_url.into(), Ok(sig_v1_hex.into_bytes()));
        mock_channel(&client, MOVABLECODE_INDEX_URL, Ok(HttpFetchOutcome::NotModified));

        let chans = [PluginIndexChannel {
            name: "mock".to_string(),
            url: url.to_string(),
            pubkey: Some(pub_hex.clone()),
            allow_unsigned: false,
        }];
        let rep1 = refresh_indexes(&tmp, &chans, &client, 1000).unwrap();
        assert_eq!(rep1.index.packages.len(), 1);
        assert_eq!(rep1.index.packages[0].version, "1.0.0");

        // Now tamper index body without updating signature
        let index_tampered = br#"{"schema_version":1,"updated_at":"2026-12-02T01:00:00Z","packages":[{"name":"evil","version":"9.9.9","description":"Evil","tarball_url":"https://mock/evil.tar.gz","sha256":"1111"}]}"#;
        client.responses.lock().unwrap().insert(
            url.into(),
            Ok(HttpFetchOutcome::Ok {
                body: index_tampered.to_vec(),
                etag: Some("\"v2\"".into()),
            }),
        );

        let rep2 = refresh_indexes(&tmp, &chans, &client, 2000).unwrap();
        assert!(
            !rep2.warnings.is_empty(),
            "tampered signature must emit warning"
        );
        assert_eq!(rep2.index.packages.len(), 1);
        assert_eq!(
            rep2.index.packages[0].name, "alpha",
            "existing verified cache must be preserved"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_etag_304_not_modified_and_offline_fallback() {
        let tmp = std::env::temp_dir().join(format!("pyro_pkg_etag_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let kp = KeyPair::from_seed(Seed::new([9u8; 32]));
        let pub_hex = to_hex(kp.pk.as_ref());
        let index_v1 = br#"{"schema_version":1,"updated_at":"2026-12-02T00:00:00Z","packages":[{"name":"beta","version":"0.2.0","description":"Beta","tarball_url":"https://mock/beta.tar.gz","sha256":"abcd"}]}"#;
        let sig_hex = to_hex(kp.sk.sign(index_v1, None).as_ref());

        let url = "https://mock/index.json";
        let sig_url = "https://mock/index.json.minisig";
        let client = MockHttpClient::new();
        client.responses.lock().unwrap().insert(
            url.into(),
            Ok(HttpFetchOutcome::Ok {
                body: index_v1.to_vec(),
                etag: Some("\"etag-beta\"".into()),
            }),
        );
        client
            .blobs
            .lock()
            .unwrap()
            .insert(sig_url.into(), Ok(sig_hex.into_bytes()));
        mock_channel(&client, MOVABLECODE_INDEX_URL, Ok(HttpFetchOutcome::NotModified));

        let chans = [PluginIndexChannel {
            name: "mock".to_string(),
            url: url.to_string(),
            pubkey: Some(pub_hex.clone()),
            allow_unsigned: false,
        }];
        let rep1 = refresh_indexes(&tmp, &chans, &client, 1000).unwrap();
        assert!(!rep1.not_modified);
        assert_eq!(rep1.meta.etags.get(url).map(String::as_str), Some("\"etag-beta\""));

        // 2. 304 Not Modified
        client
            .responses
            .lock()
            .unwrap()
            .insert(url.into(), Ok(HttpFetchOutcome::NotModified));
        let rep2 = refresh_indexes(&tmp, &chans, &client, 5000).unwrap();
        assert!(rep2.not_modified);
        assert!(rep2.stale_channels.is_empty(), "304 online check is fresh: {:?}", rep2.stale_channels);
        assert_eq!(rep2.meta.last_checked_epoch, 5000);
        assert_eq!(rep2.index.packages[0].name, "beta");
        assert_eq!(
            last_etag_for(&client, url).as_deref(),
            Some("\"etag-beta\"")
        );

        // 3. Offline fallback
        client
            .responses
            .lock()
            .unwrap()
            .insert(url.into(), Err("network unreachable".into()));
        mock_channel(
            &client,
            MOVABLECODE_INDEX_URL,
            Err("network unreachable".into()),
        );
        let rep3 = refresh_indexes(&tmp, &chans, &client, 9000).unwrap();
        assert!(rep3.meta.offline, "no online verification at all must be offline");
        assert_eq!(rep3.meta.stale_channels, vec!["mock", "movablecode"]);
        assert_eq!(rep3.index.packages[0].name, "beta");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_tarball_sha256_mismatch_and_min_pyro_compat() {
        let tmp = std::env::temp_dir().join(format!("pyro_pkg_hash_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let compiler = make_compiler_lua();

        let tgz = build_targz(&[
            (
                "gamma-1.0.0/pyro-plugin.moon",
                "{ name: 'gamma', version: '1.0.0', min_pyro: '99.0.0', entry: 'init.lua' }",
            ),
            ("gamma-1.0.0/init.lua", "return {}"),
        ]);
        let real_sha = sha256_hex(&tgz);

        let client = MockHttpClient::new();
        client
            .blobs
            .lock()
            .unwrap()
            .insert("https://mock/gamma.tar.gz".into(), Ok(tgz));

        // 1. Wrong sha256 rejected
        let bad_pkg = IndexPackage {
            name: "gamma".into(),
            version: "1.0.0".into(),
            description: "Gamma".into(),
            author: "me".into(),
            repo: "https://mock/gamma".into(),
            tag: "v1.0.0".into(),
            tarball_url: "https://mock/gamma.tar.gz".into(),
            sha256: "deadbeef".repeat(8),
            pak_url: None,
            pak_sha256: None,
            paks: vec![],
            min_pyro: None,
            max_pyro: None,
            vm: "main".into(),
            permissions: vec![],
            tags: vec![],
            channel: "official".into(),
            dependencies: std::collections::BTreeMap::new(),
        };
        let err = install_from_index_package(&compiler, &tmp, &bad_pkg, &client, "0.5.81").unwrap_err();
        assert!(err.contains("SHA-256 mismatch"));
        assert!(!tmp.join("installed").join("gamma").exists());

        // 2. Correct sha256, but min_pyro = 99.0.0 rejected
        let mut incompat_pkg = bad_pkg;
        incompat_pkg.sha256 = real_sha;
        incompat_pkg.min_pyro = Some("99.0.0".into());
        let err2 =
            install_from_index_package(&compiler, &tmp, &incompat_pkg, &client, "0.5.81").unwrap_err();
        assert!(err2.contains("Requires pyro >= 99.0.0"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_install_lock_builtin_hotfix_zip_and_remove_zero_residue() {
        let tmp = std::env::temp_dir().join(format!("pyro_pkg_e2e_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("builtin").join("demo_pkg")).unwrap();
        std::fs::write(
            tmp.join("builtin").join("demo_pkg").join("pyro-plugin.moon"),
            "{ name: 'demo_pkg', version: '0.1.0', entry: 'init.lua', activation: { on_command: {'demo:ping'} }, commands: { { id: 'demo:ping', desc: 'Ping' } } }",
        )
        .unwrap();
        std::fs::write(
            tmp.join("builtin").join("demo_pkg").join("init.lua"),
            "pyro.command('demo:ping', function() _G.__demo_ver = '0.1.0' end, 'Ping')",
        )
        .unwrap();

        let compiler = make_compiler_lua();

        // Build hotfix v0.2.0 .tar.gz for demo_pkg
        let hotfix_tgz = build_targz(&[
            (
                "demo_pkg-0.2.0/pyro-plugin.moon",
                "{ name: 'demo_pkg', version: '0.2.0', entry: 'init.lua', activation: { on_command: {'demo:ping'} }, commands: { { id: 'demo:ping', desc: 'Ping' } } }",
            ),
            (
                "demo_pkg-0.2.0/init.lua",
                "pyro.bus.subscribe('demo.topic', function() end)\npyro.command('demo:ping', function() _G.__demo_ver = '0.2.0' end, 'Ping')",
            ),
        ]);
        let hotfix_sha = sha256_hex(&hotfix_tgz);

        let idx = PluginIndex {
            schema_version: 1,
            updated_at: "2026-12-02".into(),
            packages: vec![IndexPackage {
                name: "demo_pkg".into(),
                version: "0.2.0".into(),
                description: "Hotfix".into(),
                author: "core".into(),
                repo: "https://mock/demo".into(),
                tag: "v0.2.0".into(),
                tarball_url: "https://mock/demo-0.2.0.tar.gz".into(),
                sha256: hotfix_sha,
                pak_url: None,
                pak_sha256: None,
                paks: vec![],
                min_pyro: Some("0.5.0".into()),
                max_pyro: None,
                vm: "main".into(),
                permissions: vec![],
                tags: vec![],
                channel: "official".into(),
                dependencies: std::collections::BTreeMap::new(),
            }],
        };

        let updatable = find_updatable_packages(&compiler, &tmp, &idx, "0.5.81");
        assert_eq!(updatable.len(), 1);
        assert!(updatable[0].is_builtin_hotfix);

        let client = MockHttpClient::new();
        client
            .blobs
            .lock()
            .unwrap()
            .insert("https://mock/demo-0.2.0.tar.gz".into(), Ok(hotfix_tgz));

        let installed =
            install_from_index_package(&compiler, &tmp, &idx.packages[0], &client, "0.5.81")
                .unwrap();
        assert_eq!(installed.version, "0.2.0");

        let lock = load_plugins_lock(&compiler, &tmp);
        assert_eq!(lock.len(), 1);
        assert_eq!(lock[0].name, "demo_pkg");
        assert_eq!(lock[0].version, "0.2.0");

        // Load into LuaVm: installed > builtin priority must run 0.2.0
        let ws = Rc::new(RefCell::new(Workspace::new(None)));
        let cfg = Rc::new(RefCell::new(PyroConfig::default()));
        let reload_flag = Rc::new(Cell::new(false));
        let tui = Rc::new(RefCell::new(PopupTui::new()));
        let vm = LuaVm::new(ws, cfg, reload_flag, tui).unwrap();
        assert!(vm.load_plugins_dir(&tmp).is_empty());
        assert!(vm.run_command("demo:ping").unwrap());
        assert_eq!(vm.lua.globals().get::<String>("__demo_ver").unwrap(), "0.2.0");

        // Deactivate & remove -> zero files, zero lock entry, zero bus_subs / ledger
        vm.deactivate_plugin("demo_pkg");
        assert!(remove_installed_plugin(&compiler, &tmp, "demo_pkg").unwrap());
        assert!(!tmp.join("installed").join("demo_pkg").exists());
        assert!(load_plugins_lock(&compiler, &tmp).is_empty());
        let (bus_cnt, pnt_stats) = vm.audit_pnt_and_bus_counts();
        assert_eq!(bus_cnt, 0);
        assert_eq!(pnt_stats.ledger_plugins, 0);

        // Also verify .zip local archive install
        let zip_bytes = build_zip(&[
            (
                "zip_plug/pyro-plugin.moon",
                "{ name: 'zip_plug', version: '0.1.0', entry: 'init.lua' }",
            ),
            ("zip_plug/init.lua", "return {}"),
        ]);
        let zip_path = tmp.join("zip_plug.zip");
        std::fs::write(&zip_path, zip_bytes).unwrap();
        let zm = install_from_archive(
            &compiler,
            &tmp,
            &zip_path,
            "local_archive",
            "",
            "",
            None,
            None,
            "0.5.81",
        )
        .unwrap();
        assert_eq!(zm.name, "zip_plug");
        assert!(tmp.join("installed").join("zip_plug").join("init.lua").exists());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_defaults_use_only_signed_movablecode_and_preserve_user_pins() {
        // Blank settings: the dead legacy pyro-plugins/index (HTTP 404, verified 2026-12-04)
        // must NOT be a default. Only the signed movablecode channel is.
        let chans = effective_channels(&[]);
        assert_eq!(chans.len(), 1, "blank settings must carry only signed movablecode: {chans:?}");
        assert!(chans.iter().all(|c| c.url != OFFICIAL_INDEX_URL),
            "dead legacy official must never be a default channel");
        let mc = &chans[0];
        assert_eq!(mc.name, "movablecode");
        assert_eq!(
            mc.url,
            "https://raw.githubusercontent.com/movablecode/pyro-plugin-index/main/index.json"
        );
        assert_eq!(
            mc.pubkey.as_deref(),
            Some(MOVABLECODE_INDEX_PUBKEY_HEX),
            "movablecode channel must pin the official Ed25519 signing key"
        );
        assert_eq!(MOVABLECODE_INDEX_PUBKEY_HEX, "41414666c6b1bc30c8a509f9a2f73175d3f1ed6e6a2187fa8f26769759bb04a2");
        assert!(!mc.allow_unsigned, "builtin channels must never allow unsigned indexes");

        // An explicit user-configured legacy official channel is preserved untouched, with its
        // historic trust pin intact (users who opted in keep working; nothing is dropped).
        let user_legacy = PluginIndexChannel {
            name: "official".to_string(),
            url: OFFICIAL_INDEX_URL.to_string(),
            pubkey: Some(OFFICIAL_INDEX_PUBKEY_HEX.to_string()),
            allow_unsigned: false,
        };
        let chans = effective_channels(&[user_legacy.clone()]);
        assert_eq!(chans.len(), 2, "user official + builtin movablecode: {chans:?}");
        assert_eq!(chans[0], user_legacy);
        assert_eq!(chans[0].pubkey.as_deref(), Some(OFFICIAL_INDEX_PUBKEY_HEX));
        assert_eq!(chans[1].name, "movablecode");
    }

    #[test]
    fn test_existing_movablecode_user_entry_not_duplicated_unrelated_preserved() {
        let official_test = "https://official.test/index.json";
        // README-style user entry (exactly what existing users added by hand).
        let user_mc = PluginIndexChannel {
            name: "movablecode".to_string(),
            url: MOVABLECODE_INDEX_URL.to_string(),
            pubkey: Some(MOVABLECODE_INDEX_PUBKEY_HEX.to_string()),
            allow_unsigned: false,
        };
        let user_other = PluginIndexChannel {
            name: "community".to_string(),
            url: "https://community.test/index.json".to_string(),
            pubkey: Some("aa55".to_string()),
            allow_unsigned: false,
        };
        let chans = effective_channels(&[user_other.clone(), user_mc.clone()]);
        // User channels first (unchanged precedence), unrelated channel preserved in order,
        // builtin movablecode not duplicated.
        assert_eq!(chans[0], user_other);
        assert_eq!(chans[1], user_mc);
        assert_eq!(chans.len(), 2, "movablecode builtin must be skipped: {chans:?}");
        assert_eq!(
            chans.iter().filter(|c| c.url == MOVABLECODE_INDEX_URL).count(),
            1,
            "official movablecode URL must appear exactly once"
        );

        // Same URL under a different user-chosen name still dedupes and the user entry wins.
        let mirror = PluginIndexChannel {
            name: "my-mc-mirror".to_string(),
            url: MOVABLECODE_INDEX_URL.to_string(),
            pubkey: Some(MOVABLECODE_INDEX_PUBKEY_HEX.to_string()),
            allow_unsigned: false,
        };
        let chans = effective_channels(&[mirror]);
        assert_eq!(chans[0].name, "my-mc-mirror");
        assert_eq!(chans.len(), 1, "same-URL user entry must not gain a builtin copy: {chans:?}");
        assert_eq!(
            chans.iter().filter(|c| c.url == MOVABLECODE_INDEX_URL).count(),
            1,
            "same-URL user entry must win without a second copy"
        );

        // A user channel named "movablecode" pointing elsewhere (own fork) also suppresses
        // the builtin so their override — and their pubkey — is fully preserved.
        let fork = PluginIndexChannel {
            name: "movablecode".to_string(),
            url: "https://fork.example/index.json".to_string(),
            pubkey: Some("cafe".to_string()),
            allow_unsigned: false,
        };
        let chans = effective_channels(&[fork.clone()]);
        assert_eq!(chans[0], fork);
        assert_eq!(chans.len(), 1, "fork override must stand alone: {chans:?}");
        assert_eq!(
            chans.iter().filter(|c| c.name == "movablecode").count(),
            1,
            "user override named movablecode must not be duplicated"
        );

        // A user-configured `official` channel (any URL) is preserved and movablecode is still
        // appended as the signed default.
        let user_official = PluginIndexChannel {
            name: "official".to_string(),
            url: official_test.to_string(),
            pubkey: Some("beef".to_string()),
            allow_unsigned: false,
        };
        let chans = effective_channels(&[user_official]);
        assert_eq!(chans.len(), 2, "official user entry + builtin movablecode only: {chans:?}");
        assert_eq!(chans[0].url, official_test);
        assert!(chans.iter().any(|c| c.name == "movablecode"));
    }

    #[test]
    fn test_refresh_blank_settings_fetches_builtin_movablecode_once() {
        let tmp = std::env::temp_dir().join(format!("pyro_pkg_mc_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let client = MockHttpClient::new();
        mock_channel(&client, MOVABLECODE_INDEX_URL, Ok(HttpFetchOutcome::NotModified));

        // Blank settings (empty user channels) must consult exactly the builtin movablecode
        // channel online — and must NOT fetch the dead legacy official URL at all.
        let rep = refresh_indexes(&tmp, &[], &client, 1000).unwrap();
        assert_eq!(
            fetch_count_for(&client, MOVABLECODE_INDEX_URL),
            1,
            "builtin movablecode channel must be fetched exactly once per refresh"
        );
        assert_eq!(
            fetch_count_for(&client, OFFICIAL_INDEX_URL),
            0,
            "dead legacy official must never be fetched by default"
        );
        assert!(rep.warnings.is_empty(), "clean run must be warning-free: {:?}", rep.warnings);
        assert!(!rep.meta.offline, "304-verified online is not offline");
        assert!(rep.stale_channels.is_empty());
        assert_eq!(rep.index.packages.len(), 0);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_refresh_with_user_movablecode_entry_fetches_url_once() {
        let tmp = std::env::temp_dir().join(format!("pyro_pkg_mcdup_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let user_mc = PluginIndexChannel {
            name: "movablecode".to_string(),
            url: MOVABLECODE_INDEX_URL.to_string(),
            pubkey: Some(MOVABLECODE_INDEX_PUBKEY_HEX.to_string()),
            allow_unsigned: false,
        };
        let client = MockHttpClient::new();
        mock_channel(&client, MOVABLECODE_INDEX_URL, Ok(HttpFetchOutcome::NotModified));

        let rep = refresh_indexes(&tmp, &[user_mc], &client, 1000).unwrap();
        assert!(rep.warnings.is_empty(), "clean run must be warning-free: {:?}", rep.warnings);
        assert_eq!(
            fetch_count_for(&client, MOVABLECODE_INDEX_URL),
            1,
            "existing movablecode user entry must not cause a duplicate fetch"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_builtin_movablecode_channel_rejects_forged_signature() {
        let tmp = std::env::temp_dir().join(format!("pyro_pkg_mcforged_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let kp = KeyPair::from_seed(Seed::new([13u8; 32]));
        let pub_hex = to_hex(kp.pk.as_ref());
        let index_body = br#"{"schema_version":1,"updated_at":"2026-12-04T00:00:00Z","packages":[{"name":"widget","version":"1.0.0","description":"Widget","tarball_url":"https://mock/widget.tar.gz","sha256":"aaaa"}]}"#;
        let sig_hex = to_hex(kp.sk.sign(index_body, None).as_ref());
        let url = "https://mock/index.json";

        // Attacker body for the movablecode URL, signed with an arbitrary wrong key.
        let evil_body = br#"{"schema_version":1,"updated_at":"2026-12-04T01:00:00Z","packages":[{"name":"evil","version":"9.9.9","description":"Evil","tarball_url":"https://mock/evil.tar.gz","sha256":"dead"}]}"#;
        let attacker_kp = KeyPair::from_seed(Seed::new([66u8; 32]));
        let forged_sig = to_hex(attacker_kp.sk.sign(evil_body, None).as_ref());

        let client = MockHttpClient::new();
        client.responses.lock().unwrap().insert(
            url.into(),
            Ok(HttpFetchOutcome::Ok {
                body: index_body.to_vec(),
                etag: Some("\"w1\"".into()),
            }),
        );
        client
            .blobs
            .lock()
            .unwrap()
            .insert(format!("{url}.minisig"), Ok(sig_hex.into_bytes()));
        mock_channel(
            &client,
            MOVABLECODE_INDEX_URL,
            Ok(HttpFetchOutcome::Ok {
                body: evil_body.to_vec(),
                etag: None,
            }),
        );
        client
            .blobs
            .lock()
            .unwrap()
            .insert(format!("{MOVABLECODE_INDEX_URL}.minisig"), Ok(forged_sig.into_bytes()));

        let chans = [PluginIndexChannel {
            name: "test-priv".to_string(),
            url: url.to_string(),
            pubkey: Some(pub_hex.clone()),
            allow_unsigned: false,
        }];
        let rep = refresh_indexes(&tmp, &chans, &client, 1000).unwrap();
        assert!(
            rep.warnings.iter().any(|w| w.contains("movablecode")
                && w.contains("signature verification failed")),
            "pinned-key mismatch on builtin movablecode must warn: {:?}",
            rep.warnings
        );
        assert!(
            !rep.index.packages.iter().any(|p| p.name == "evil"),
            "forged movablecode index must never contribute packages"
        );
        assert!(!tmp.join("channels").join("movablecode.json").exists());
        assert_eq!(rep.index.packages.len(), 1);
        assert_eq!(rep.index.packages[0].name, "widget");
        // Signature failure is per-channel: with another channel verified online this is a
        // partial refresh, never a global Offline.
        assert!(!rep.meta.offline, "forged channel must not flip the whole index offline");
        assert_eq!(rep.stale_channels, vec!["movablecode"].to_vec());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    fn mc_online(client: &MockHttpClient) {
        mock_channel(client, MOVABLECODE_INDEX_URL, Ok(HttpFetchOutcome::NotModified));
    }

    fn signed_ok(kp: &KeyPair, body: &'static [u8], etag: &str) -> (Vec<u8>, HttpFetchOutcome, Vec<u8>) {
        let sig = to_hex(kp.sk.sign(body, None).as_ref()).into_bytes();
        (
            body.to_vec(),
            HttpFetchOutcome::Ok { body: body.to_vec(), etag: Some(etag.to_string()) },
            sig,
        )
    }

    #[test]
    fn test_verified_channel_online_with_failing_other_is_partial_not_offline() {
        // Live repro (2026-12-04): legacy official URL answers 404 while another configured
        // channel verifies online. Must report partial freshness, never a global Offline.
        let tmp = std::env::temp_dir().join(format!("pyro_pkg_partial404_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let kp = KeyPair::from_seed(Seed::new([21u8; 32]));
        let body = br#"{"schema_version":1,"updated_at":"2026-12-04T00:00:00Z","packages":[{"name":"widget","version":"1.0.0","description":"Widget","tarball_url":"https://mock/widget.tar.gz","sha256":"aaaa"}]}"#;
        let (_, outcome, sig) = signed_ok(&kp, body, "\"p1\"");
        let url = "https://mock/primary/index.json";

        let chans = [
            PluginIndexChannel {
                name: "official".to_string(),
                url: OFFICIAL_INDEX_URL.to_string(),
                pubkey: Some(OFFICIAL_INDEX_PUBKEY_HEX.to_string()),
                allow_unsigned: false,
            },
            PluginIndexChannel {
                name: "primary".to_string(),
                url: url.to_string(),
                pubkey: Some(to_hex(kp.pk.as_ref())),
                allow_unsigned: false,
            },
        ];
        let client = MockHttpClient::new();
        mock_channel(&client, OFFICIAL_INDEX_URL, Err("HTTP 404 from https://raw.githubusercontent.com/pyro-plugins/index/main/index.json".into()));
        client.responses.lock().unwrap().insert(url.into(), Ok(outcome));
        client.blobs.lock().unwrap().insert(format!("{url}.minisig"), Ok(sig));
        mc_online(&client);

        let rep = refresh_indexes(&tmp, &chans, &client, 1000).unwrap();
        assert!(!rep.meta.offline, "one verified-online channel means the index is NOT offline");
        assert_eq!(rep.stale_channels, vec!["official"], "only the 404 channel is stale: {:?}", rep.stale_channels);
        assert!(rep.warnings.iter().any(|w| w.contains("official") && w.contains("offline/error")));
        assert_eq!(rep.index.packages.len(), 1);
        assert_eq!(rep.index.packages[0].name, "widget");

        // Persisted meta carries the same distinction for palette-open status lines.
        let (_, disk) = load_cached_index(&tmp).unwrap();
        assert!(!disk.offline);
        assert_eq!(disk.stale_channels, vec!["official"]);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_sigfailed_channel_cache_is_mixed_freshness_not_offline() {
        // One channel's signature breaks (keeps its per-channel cache) while another verifies a
        // new revision online: report mixed freshness per channel, keep signature strict.
        let tmp = std::env::temp_dir().join(format!("pyro_pkg_mixed_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let kp_a = KeyPair::from_seed(Seed::new([31u8; 32]));
        let kp_b = KeyPair::from_seed(Seed::new([32u8; 32]));
        let url_a = "https://mock/a/index.json";
        let url_b = "https://mock/b/index.json";
        let a_v1: &'static [u8] = br#"{"schema_version":1,"updated_at":"2026-12-04T00:00:00Z","packages":[{"name":"a-pkg","version":"1.0.0","description":"A","tarball_url":"https://mock/a.tar.gz","sha256":"aa"}]}"#;
        let b_v1: &'static [u8] = br#"{"schema_version":1,"updated_at":"2026-12-04T00:00:00Z","packages":[{"name":"b-pkg","version":"1.0.0","description":"B","tarball_url":"https://mock/b.tar.gz","sha256":"bb"}]}"#;
        let b_v2: &'static [u8] = br#"{"schema_version":1,"updated_at":"2026-12-04T06:00:00Z","packages":[{"name":"b-pkg","version":"2.0.0","description":"B2","tarball_url":"https://mock/b2.tar.gz","sha256":"b2"}]}"#;

        let chans = [
            PluginIndexChannel { name: "chan-a".into(), url: url_a.into(), pubkey: Some(to_hex(kp_a.pk.as_ref())), allow_unsigned: false },
            PluginIndexChannel { name: "chan-b".into(), url: url_b.into(), pubkey: Some(to_hex(kp_b.pk.as_ref())), allow_unsigned: false },
        ];
        let client = MockHttpClient::new();
        let (_, oc_a1, sig_a1) = signed_ok(&kp_a, a_v1, "\"a1\"");
        let (_, oc_b1, sig_b1) = signed_ok(&kp_b, b_v1, "\"b1\"");
        client.responses.lock().unwrap().insert(url_a.into(), Ok(oc_a1));
        client.responses.lock().unwrap().insert(url_b.into(), Ok(oc_b1));
        client.blobs.lock().unwrap().insert(format!("{url_a}.minisig"), Ok(sig_a1));
        client.blobs.lock().unwrap().insert(format!("{url_b}.minisig"), Ok(sig_b1));
        mc_online(&client);

        let rep1 = refresh_indexes(&tmp, &chans, &client, 1000).unwrap();
        assert!(rep1.stale_channels.is_empty());

        // Round 2: chan-a serves tampered bytes against its old signature; chan-b serves a
        // legitimately signed v2.
        let (_, oc_b2, sig_b2) = signed_ok(&kp_b, b_v2, "\"b2\"");
        client.responses.lock().unwrap().insert(
            url_a.into(),
            Ok(HttpFetchOutcome::Ok { body: b"tampered".to_vec(), etag: None }),
        );
        client.responses.lock().unwrap().insert(url_b.into(), Ok(oc_b2));
        client.blobs.lock().unwrap().insert(format!("{url_b}.minisig"), Ok(sig_b2));

        let rep2 = refresh_indexes(&tmp, &chans, &client, 2000).unwrap();
        assert!(!rep2.meta.offline, "chan-b verified online: never a global Offline");
        assert_eq!(rep2.stale_channels, vec!["chan-a"], "only the signature-failed channel is stale: {:?}", rep2.stale_channels);
        assert!(rep2.warnings.iter().any(|w| w.contains("chan-a") && w.contains("signature verification failed")));
        let a_pkg = rep2.index.packages.iter().find(|p| p.name == "a-pkg").expect("cached chan-a package kept");
        let b_pkg = rep2.index.packages.iter().find(|p| p.name == "b-pkg").expect("fresh chan-b package");
        assert_eq!(a_pkg.version, "1.0.0", "chan-a must keep its last verified cache revision");
        assert_eq!(b_pkg.version, "2.0.0", "chan-b must serve the freshly verified revision");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_genuine_all_offline_marks_offline_and_all_channels_stale() {
        let tmp = std::env::temp_dir().join(format!("pyro_pkg_alloff_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let kp = KeyPair::from_seed(Seed::new([41u8; 32]));
        let body: &'static [u8] = br#"{"schema_version":1,"updated_at":"2026-12-04T00:00:00Z","packages":[{"name":"a-pkg","version":"1.0.0","description":"A","tarball_url":"https://mock/a.tar.gz","sha256":"aa"}]}"#;
        let (_, outcome, sig) = signed_ok(&kp, body, "\"a1\"");
        let url = "https://mock/a/index.json";
        let chans = [PluginIndexChannel { name: "chan-a".into(), url: url.into(), pubkey: Some(to_hex(kp.pk.as_ref())), allow_unsigned: false }];
        let client = MockHttpClient::new();
        client.responses.lock().unwrap().insert(url.into(), Ok(outcome));
        client.blobs.lock().unwrap().insert(format!("{url}.minisig"), Ok(sig));
        mc_online(&client);
        refresh_indexes(&tmp, &chans, &client, 1000).unwrap();

        mock_channel(&client, url, Err("network unreachable".into()));
        mock_channel(&client, MOVABLECODE_INDEX_URL, Err("network unreachable".into()));
        let rep = refresh_indexes(&tmp, &chans, &client, 9000).unwrap();
        assert!(rep.meta.offline, "no channel verified online: genuine all-offline");
        assert_eq!(rep.meta.stale_channels, vec!["chan-a", "movablecode"]);
        assert_eq!(rep.index.packages[0].name, "a-pkg", "cache must still serve packages");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_unsigned_channel_requires_explicit_allow_unsigned() {
        let tmp = std::env::temp_dir().join(format!("pyro_pkg_nosig_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let body = br#"{"schema_version":1,"updated_at":"2026-12-04T00:00:00Z","packages":[{"name":"widget","version":"1.0.0","description":"Widget","tarball_url":"https://mock/widget.tar.gz","sha256":"aaaa"}]}"#;
        let url = "https://mock/nosig/index.json";
        let client = MockHttpClient::new();
        client.responses.lock().unwrap().insert(
            url.into(),
            Ok(HttpFetchOutcome::Ok { body: body.to_vec(), etag: None }),
        );
        mock_channel(&client, MOVABLECODE_INDEX_URL, Err("network unreachable".into()));

        // No pubkey configured must NEVER silently bypass signature verification.
        let chans = [PluginIndexChannel { name: "nosig".into(), url: url.into(), pubkey: None, allow_unsigned: false }];
        let err = refresh_indexes(&tmp, &chans, &client, 1000).unwrap_err();
        assert!(err.contains("no pubkey") && err.contains("allow_unsigned"), "got: {err}");

        // The same channel explicitly opted into allow_unsigned by the user is accepted.
        let chans = [PluginIndexChannel { name: "open".into(), url: url.into(), pubkey: None, allow_unsigned: true }];
        let rep = refresh_indexes(&tmp, &chans, &client, 2000).unwrap();
        assert_eq!(rep.index.packages.len(), 1);
        assert!(!rep.meta.offline);
        assert_eq!(rep.stale_channels, vec!["movablecode"]);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    fn index_pkg(name: &str, version: &str, url: &str, sha256: String) -> IndexPackage {
        IndexPackage {
            name: name.to_string(),
            version: version.to_string(),
            description: format!("{name} fixture"),
            author: "core".to_string(),
            repo: format!("https://mock/{name}"),
            tag: format!("v{version}"),
            tarball_url: url.to_string(),
            sha256,
            pak_url: None,
            pak_sha256: None,
            paks: vec![],
            min_pyro: Some("0.5.0".to_string()),
            max_pyro: None,
            vm: "main".to_string(),
            permissions: vec![],
            tags: vec![],
            channel: "official".to_string(),
            dependencies: std::collections::BTreeMap::new(),
        }
    }

    fn staging_residue(dir: &Path) -> usize {
        std::fs::read_dir(dir)
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .filter(|e| {
                        e.file_name().to_string_lossy().starts_with(".staging_")
                    })
                    .count()
            })
            .unwrap_or(0)
    }

    fn tmp_install_archives(name: &str) -> usize {
        std::fs::read_dir(std::env::temp_dir())
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .filter(|e| {
                        e.file_name().to_string_lossy().starts_with(&format!("pyro_pkg_install_{name}_"))
                    })
                    .count()
            })
            .unwrap_or(0)
    }

    #[test]
    fn test_valid_plugin_update_replaces_files_and_lock() {
        let tmp = std::env::temp_dir().join(format!("pyro_pkg_upd_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let compiler = make_compiler_lua();

        // v1 baseline install.
        let v1 = build_targz(&[
            ("upd-1.0.0/pyro-plugin.moon", "{ name: 'upd', version: '1.0.0', entry: 'init.lua' }"),
            ("upd-1.0.0/init.lua", "return 'v1'"),
        ]);
        let v1_sha = sha256_hex(&v1);
        let v1_url = "https://mock/upd-1.0.0.tar.gz";
        let client = MockHttpClient::new();
        client
            .blobs
            .lock()
            .unwrap()
            .insert(v1_url.into(), Ok(v1.clone()));
        let pkg1 = index_pkg("upd", "1.0.0", v1_url, v1_sha.clone());
        let m1 = install_from_index_package(&compiler, &tmp, &pkg1, &client, "0.5.81").unwrap();
        assert_eq!(m1.version, "1.0.0");
        assert_eq!(
            std::fs::read_to_string(tmp.join("installed").join("upd").join("init.lua")).unwrap(),
            "return 'v1'"
        );

        // v2 update: valid download, valid checksum -> files and lock replaced exactly once.
        let v2 = build_targz(&[
            ("upd-2.0.0/pyro-plugin.moon", "{ name: 'upd', version: '2.0.0', entry: 'init.lua' }"),
            ("upd-2.0.0/init.lua", "return 'v2'"),
        ]);
        let v2_sha = sha256_hex(&v2);
        let v2_url = "https://mock/upd-2.0.0.tar.gz";
        client
            .blobs
            .lock()
            .unwrap()
            .insert(v2_url.into(), Ok(v2.clone()));
        let pkg2 = index_pkg("upd", "2.0.0", v2_url, v2_sha.clone());
        let m2 = install_from_index_package(&compiler, &tmp, &pkg2, &client, "0.5.81").unwrap();
        assert_eq!(m2.version, "2.0.0");

        let plug = tmp.join("installed").join("upd");
        assert_eq!(
            std::fs::read_to_string(plug.join("init.lua")).unwrap(),
            "return 'v2'",
            "update must replace incumbent files"
        );
        assert!(plug.join("pyro-plugin.moon").exists());
        assert_eq!(std::fs::read_dir(&plug).map(|rd| rd.count()).unwrap_or(0), 2);

        let lock = load_plugins_lock(&compiler, &tmp);
        assert_eq!(lock.len(), 1, "update must leave exactly one lock entry: {lock:?}");
        assert_eq!(lock[0].name, "upd");
        assert_eq!(lock[0].version, "2.0.0");
        assert_eq!(lock[0].sha256, v2_sha);
        assert_eq!(lock[0].tag, "v2.0.0");
        assert_eq!(lock[0].source, "official");

        // Zero residue: no staging dirs under installed/, temp archive cleaned up.
        assert_eq!(staging_residue(&tmp.join("installed")), 0);
        assert_eq!(tmp_install_archives("upd"), 0);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_update_download_checksum_mismatch_preserves_incumbent() {
        let tmp = std::env::temp_dir().join(format!("pyro_pkg_updsum_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let compiler = make_compiler_lua();

        // v1 incumbent install.
        let v1 = build_targz(&[
            ("upd2-1.0.0/pyro-plugin.moon", "{ name: 'upd2', version: '1.0.0', entry: 'init.lua' }"),
            ("upd2-1.0.0/init.lua", "return 'v1'"),
        ]);
        let v1_sha = sha256_hex(&v1);
        let v1_url = "https://mock/upd2-1.0.0.tar.gz";
        let client = MockHttpClient::new();
        client
            .blobs
            .lock()
            .unwrap()
            .insert(v1_url.into(), Ok(v1.clone()));
        let pkg1 = index_pkg("upd2", "1.0.0", v1_url, v1_sha.clone());
        install_from_index_package(&compiler, &tmp, &pkg1, &client, "0.5.81").unwrap();

        // v2 update attempt: download succeeds but archive does not match the index sha256.
        let v2 = build_targz(&[
            ("upd2-2.0.0/pyro-plugin.moon", "{ name: 'upd2', version: '2.0.0', entry: 'init.lua' }"),
            ("upd2-2.0.0/init.lua", "return 'v2'"),
        ]);
        let bogus_sha = sha256_hex(b"not-the-real-archive");
        let v2_url = "https://mock/upd2-2.0.0.tar.gz";
        client
            .blobs
            .lock()
            .unwrap()
            .insert(v2_url.into(), Ok(v2.clone()));
        let pkg2 = index_pkg("upd2", "2.0.0", v2_url, bogus_sha.clone());
        let err = install_from_index_package(&compiler, &tmp, &pkg2, &client, "0.5.81")
            .expect_err("checksum mismatch must fail the update");
        assert!(
            err.contains("SHA-256 mismatch") && err.contains(&bogus_sha),
            "error must report the strict checksum failure: {err}"
        );

        // Incumbent files untouched.
        let plug = tmp.join("installed").join("upd2");
        assert_eq!(
            std::fs::read_to_string(plug.join("init.lua")).unwrap(),
            "return 'v1'",
            "failed update must never replace incumbent files"
        );
        assert!(std::fs::read_to_string(plug.join("pyro-plugin.moon"))
            .unwrap()
            .contains("1.0.0"));

        // Incumbent lock entry preserved exactly.
        let lock = load_plugins_lock(&compiler, &tmp);
        assert_eq!(lock.len(), 1, "lock must stay intact: {lock:?}");
        assert_eq!(lock[0].name, "upd2");
        assert_eq!(lock[0].version, "1.0.0");
        assert_eq!(lock[0].sha256, v1_sha);
        assert_eq!(lock[0].tag, "v1.0.0");

        // Zero residue: no staging dirs, no partial temp archive left behind.
        assert_eq!(staging_residue(&tmp.join("installed")), 0);
        assert_eq!(tmp_install_archives("upd2"), 0);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn version_satisfies_operators() {
        assert!(version_satisfies("0.2.0", ">=0.2.0"));
        assert!(!version_satisfies("0.1.9", ">=0.2.0"));
        assert!(version_satisfies("0.2.1", ">0.2.0"));
        assert!(!version_satisfies("0.2.0", ">0.2.0"));
        assert!(version_satisfies("0.2.0", "<=0.2.0"));
        assert!(!version_satisfies("0.2.1", "<=0.2.0"));
        assert!(version_satisfies("0.1.9", "<0.2.0"));
        assert!(version_satisfies("1.5.0", "^1.2.3"));
        assert!(!version_satisfies("2.0.0", "^1.2.3"));
        assert!(version_satisfies("0.2.5", "^0.2.0"));
        assert!(!version_satisfies("0.3.0", "^0.2.0"));
        assert!(version_satisfies("1.2.9", "~1.2.3"));
        assert!(!version_satisfies("1.3.0", "~1.2.3"));
        assert!(version_satisfies("0.2.0", "=0.2.0"));
        assert!(!version_satisfies("0.2.1", "=0.2.0"));
        assert!(version_satisfies("0.3.0", "0.2.0"));
        assert!(version_satisfies("9.9.9", "*"));
        assert!(version_satisfies("0.2.3", ">=0.2.0 <0.3.0"));
        assert!(version_satisfies("0.2.3", ">=0.2.0, <0.3.0"));
        assert!(!version_satisfies("0.3.0", ">=0.2.0, <0.3.0"));
    }

    #[test]
    fn index_dependencies_parse_and_serialize() {
        let raw = r#"{
            "schema_version": 1,
            "updated_at": "2026-12-28T00:00:00Z",
            "packages": [{
                "name": "adventure-pack-kq4",
                "version": "0.1.0",
                "tarball_url": "https://mock/kq4.tar.gz",
                "sha256": "0000000000000000000000000000000000000000000000000000000000000000",
                "dependencies": { "adventure": ">=0.2.0" }
            }]
        }"#;
        let idx = parse_plugin_index_json(raw, "official").unwrap();
        assert_eq!(idx.packages.len(), 1);
        assert_eq!(
            idx.packages[0].dependencies.get("adventure").map(|s| s.as_str()),
            Some(">=0.2.0")
        );
        let ser = serialize_plugin_index_json(&idx);
        let rt = parse_plugin_index_json(&ser, "official").unwrap();
        assert_eq!(rt.packages[0].dependencies, idx.packages[0].dependencies);
    }

    #[test]
    fn install_with_dependencies_transitive_skip_missing_and_cycle() {
        let tmp = std::env::temp_dir().join(format!("pyro_test_install_deps_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let compiler = make_compiler_lua();

        let dep_tar = build_targz(&[
            ("adventure/pyro-plugin.moon", "{ name: \"adventure\", version: \"0.2.0\", entry: \"init.lua\" }"),
            ("adventure/init.lua", "return {}"),
        ]);
        let dep_sha = sha256_hex(&dep_tar);
        let pack_tar = build_targz(&[
            ("kq4_pack/pyro-plugin.moon", "{ name: \"kq4_pack\", version: \"0.1.0\", entry: \"init.lua\" }"),
            ("kq4_pack/init.lua", "return {}"),
        ]);
        let pack_sha = sha256_hex(&pack_tar);

        let mut dep_pkg = index_pkg("adventure", "0.2.0", "https://mock/adventure.tar.gz", dep_sha);
        let mut pack_pkg = index_pkg("kq4_pack", "0.1.0", "https://mock/kq4_pack.tar.gz", pack_sha);
        pack_pkg.dependencies.insert("adventure".into(), ">=0.2.0".into());

        let client = MockHttpClient::new();
        client.blobs.lock().unwrap().insert("https://mock/adventure.tar.gz".to_string(), Ok(dep_tar.clone()));
        client.blobs.lock().unwrap().insert("https://mock/kq4_pack.tar.gz".to_string(), Ok(pack_tar.clone()));

        let idx = PluginIndex {
            schema_version: 1,
            updated_at: "2026-12-28".into(),
            packages: vec![dep_pkg.clone(), pack_pkg.clone()],
        };

        // 1. Installs dependency first, then pack
        let installed =
            install_with_dependencies(&compiler, &tmp, &pack_pkg, &idx, &client, "0.8.11").unwrap();
        let names: Vec<&str> = installed.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, vec!["adventure", "kq4_pack"]);

        // 2. Re-installing skips already-satisfied dependency
        let installed2 =
            install_with_dependencies(&compiler, &tmp, &pack_pkg, &idx, &client, "0.8.11").unwrap();
        let names2: Vec<&str> = installed2.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names2, vec!["kq4_pack"]);

        // 3. Missing dependency returns clear error
        let mut miss_pkg = pack_pkg.clone();
        miss_pkg.dependencies.insert("ghost_lib".into(), ">=1.0.0".into());
        let err = install_with_dependencies(&compiler, &tmp, &miss_pkg, &idx, &client, "0.8.11")
            .unwrap_err();
        assert!(err.contains("missing dependency 'ghost_lib'"), "got: {err}");

        // 4. Cycle guard detects circular dependency
        let mut cyc_a = index_pkg("cyc_a", "1.0.0", "https://mock/a.tar.gz", "0".repeat(64));
        cyc_a.dependencies.insert("cyc_b".into(), ">=1.0.0".into());
        let mut cyc_b = index_pkg("cyc_b", "1.0.0", "https://mock/b.tar.gz", "0".repeat(64));
        cyc_b.dependencies.insert("cyc_a".into(), ">=1.0.0".into());
        let cyc_idx = PluginIndex {
            schema_version: 1,
            updated_at: "2026-12-28".into(),
            packages: vec![cyc_a.clone(), cyc_b],
        };
        let cerr = install_with_dependencies(&compiler, &tmp, &cyc_a, &cyc_idx, &client, "0.8.11")
            .unwrap_err();
        assert!(cerr.contains("circular dependency"), "got: {cerr}");

        dep_pkg.dependencies.clear();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn pak_install_verify_update_rollback_and_remove() {
        let compiler = make_compiler_lua();
        let tmp = std::env::temp_dir().join(format!("pyro_pak_inst_flow_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let src_v1 = tmp.join("src_v1");
        let src_v2 = tmp.join("src_v2");
        std::fs::create_dir_all(&src_v1).unwrap();
        std::fs::create_dir_all(&src_v2).unwrap();
        std::fs::write(
            src_v1.join("pyro-plugin.moon"),
            "{ name: 'pakgame', version: '1.0.0', entry: 'init.lua' }\n",
        )
        .unwrap();
        std::fs::write(src_v1.join("init.lua"), "_G.__PKG_VER = '1.0.0'\n").unwrap();
        std::fs::write(
            src_v2.join("pyro-plugin.moon"),
            "{ name: 'pakgame', version: '2.0.0', entry: 'init.lua' }\n",
        )
        .unwrap();
        std::fs::write(src_v2.join("init.lua"), "_G.__PKG_VER = '2.0.0'\n").unwrap();

        let p1 = tmp.join("pakgame-1.0.0.pak");
        let p2 = tmp.join("pakgame-2.0.0.pak");
        crate::pak::pack_dir(&src_v1, &p1).unwrap();
        crate::pak::pack_dir(&src_v2, &p2).unwrap();
        let b1 = std::fs::read(&p1).unwrap();
        let b2 = std::fs::read(&p2).unwrap();
        let sha1 = to_hex(&Sha256::digest(&b1));
        let sha2 = to_hex(&Sha256::digest(&b2));

        let client = MockHttpClient::new();
        client
            .blobs
            .lock()
            .unwrap()
            .insert("https://mock/pakgame-1.0.0.pak".into(), Ok(b1.clone()));
        client
            .blobs
            .lock()
            .unwrap()
            .insert("https://mock/pakgame-2.0.0.pak".into(), Ok(b2.clone()));

        // 1) Parse index.json with pak_url + pak_sha256 (no tarball_url required)
        let idx_json = format!(
            r#"{{"schema_version":1,"updated_at":"2026-12-29T00:00:00Z","packages":[{{"name":"pakgame","version":"1.0.0","description":"Pak Game","pak_url":"https://mock/pakgame-1.0.0.pak","pak_sha256":"{sha1}"}}]}}"#
        );
        let idx = parse_plugin_index_json(&idx_json, "official").unwrap();
        assert_eq!(idx.packages.len(), 1);
        assert_eq!(
            idx.packages[0].effective_pak_target(),
            Some(("https://mock/pakgame-1.0.0.pak", sha1.as_str()))
        );

        // 2) Bad sha256 fails cleanly without installing
        let mut bad = idx.packages[0].clone();
        bad.pak_sha256 = Some("0".repeat(64));
        bad.sha256 = "0".repeat(64);
        assert!(install_from_index_package(&compiler, &tmp, &bad, &client, "0.9.3")
            .unwrap_err()
            .contains("SHA-256 mismatch"));
        assert!(!tmp.join("installed/pakgame.pak").exists());
        assert!(!tmp.join("installed/pakgame").exists());

        // 3) Valid v1 install writes ONLY <name>.pak (no extracted folder) + updates lock
        let m1 = install_from_index_package(&compiler, &tmp, &idx.packages[0], &client, "0.9.3").unwrap();
        assert_eq!(m1.version, "1.0.0");
        assert!(tmp.join("installed/pakgame.pak").is_file());
        assert!(!tmp.join("installed/pakgame").exists());
        let lock = load_plugins_lock(&compiler, &tmp);
        assert_eq!(lock.iter().find(|e| e.name == "pakgame").map(|e| e.version.as_str()), Some("1.0.0"));

        // 4) Update detection & install v2 -> keeps v1 rollback at pakgame.pak.bak
        let idx2_json = format!(
            r#"{{"schema_version":1,"updated_at":"2026-12-29T01:00:00Z","packages":[{{"name":"pakgame","version":"2.0.0","description":"Pak Game 2","tarball_url":"https://mock/pakgame-2.0.0.pak","sha256":"{sha2}"}}]}}"#
        );
        let idx2 = parse_plugin_index_json(&idx2_json, "official").unwrap();
        let updates = find_updatable_packages(&compiler, &tmp, &idx2, "0.9.3");
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].current_version, "1.0.0");
        let m2 = install_from_index_package(&compiler, &tmp, &idx2.packages[0], &client, "0.9.3").unwrap();
        assert_eq!(m2.version, "2.0.0");
        assert!(tmp.join("installed/pakgame.pak").is_file());
        assert!(tmp.join("installed/pakgame.pak.bak").is_file());
        assert_eq!(std::fs::read(tmp.join("installed/pakgame.pak.bak")).unwrap(), b1);

        // 5) Uninstall removes .pak, .pak.bak, and lock entry
        assert!(remove_installed_plugin(&compiler, &tmp, "pakgame").unwrap());
        assert!(!tmp.join("installed/pakgame.pak").exists());
        assert!(!tmp.join("installed/pakgame.pak.bak").exists());
        assert!(load_plugins_lock(&compiler, &tmp).iter().all(|e| e.name != "pakgame"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn format_update_all_summary_and_content_length() {
        let (t0, b0) = format_plugin_update_all_summary(&[], &[]);
        assert_eq!(t0, "Update All Plugins");
        assert!(b0.contains("up to date"));

        let updated = vec![
            ("acm".into(), "0.1.3".into(), "0.1.4".into()),
            ("danmaku".into(), "0.1.4".into(), "0.1.5".into()),
        ];
        let (t1, b1) = format_plugin_update_all_summary(&updated, &[]);
        assert_eq!(t1, "Updated 2 plugin(s)");
        assert!(b1.contains("acm: 0.1.3 -> 0.1.4"));
        assert!(b1.contains("danmaku: 0.1.4 -> 0.1.5"));

        let failed = vec![("bad".into(), "sha256 mismatch".into())];
        let (t2, b2) = format_plugin_update_all_summary(&updated, &failed);
        assert_eq!(t2, "Updated 2 plugin(s) (1 failed)");
        assert!(b2.contains("bad: sha256 mismatch"));

        let headers = "HTTP/1.1 302 Found\r\nContent-Length: 0\r\n\r\nHTTP/1.1 200 OK\r\ncontent-length: 27923\r\n";
        assert_eq!(parse_content_length(headers), Some(27923));
        assert_eq!(parse_content_length("HTTP/1.1 200 OK\r\n"), None);
    }

    fn make_test_pak_bytes(entry_name: &str, content: &[u8]) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut out);
            let opts =
                zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
            z.start_file(entry_name, opts).unwrap();
            std::io::Write::write_all(&mut z, content).unwrap();
            z.finish().unwrap();
        }
        out.into_inner()
    }

    struct MockPakHttp {
        files: HashMap<String, Result<Vec<u8>, String>>,
        calls: std::sync::Mutex<Vec<String>>,
    }

    impl IndexHttpClient for MockPakHttp {
        fn fetch_with_etag(&self, _url: &str, _etag: Option<&str>) -> Result<HttpFetchOutcome, String> {
            Err("unused".into())
        }

        fn download_bytes(&self, url: &str) -> Result<Vec<u8>, String> {
            self.calls.lock().unwrap().push(url.to_string());
            self.files
                .get(url)
                .cloned()
                .unwrap_or_else(|| Err(format!("404 {url}")))
        }
    }

    #[test]
    fn test_multi_pak_index_schema_and_legacy_compat() {
        let raw = r#"{
            "schema_version": 2,
            "updated_at": "2027-01-01T00:00:00Z",
            "packages": [
                {
                    "name": "legacy",
                    "version": "1.0.0",
                    "tarball_url": "https://example.com/legacy.tar.gz",
                    "sha256": "abc123"
                },
                {
                    "name": "mygame",
                    "version": "2.0.0",
                    "paks": [
                        {
                            "name": "assets",
                            "version": "1.2.0",
                            "url": "https://example.com/mygame.assets.pak",
                            "sha256": "aaa111",
                            "size": 30000000
                        },
                        {
                            "name": "code",
                            "version": "2.0.0",
                            "url": "https://example.com/mygame.code.pak",
                            "sha256": "bbb222",
                            "size": 120000,
                            "min_assets_version": "1.2.0"
                        }
                    ]
                }
            ]
        }"#;
        let idx = parse_plugin_index_json(raw, "stable").unwrap();
        assert_eq!(idx.packages.len(), 2);
        assert!(idx.packages[0].paks.is_empty());
        assert_eq!(idx.packages[1].paks.len(), 2);
        assert_eq!(idx.packages[1].paks[0].filename, "mygame.assets.pak");
        assert_eq!(
            idx.packages[1].paks[1].requires.get("assets").map(|s| s.as_str()),
            Some("1.2.0")
        );
    }

    #[test]
    fn test_pak_min_version_check_and_delta_atomic_update() {
        let dir = std::env::temp_dir().join(format!("pyro_multipak_upd_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let saves_dir = dir.join("mygame").join("saves");
        std::fs::create_dir_all(&saves_dir).unwrap();
        let save_file = saves_dir.join("slot1.sav");
        std::fs::write(&save_file, b"keep-my-save").unwrap();

        let assets_v1 = make_test_pak_bytes("art/hero.png", b"assets-v1");
        let code_v1 = make_test_pak_bytes("init.lua", b"return 1");
        let code_v2 = make_test_pak_bytes("init.lua", b"return 2");

        let sha_a1 = sha256_hex(&assets_v1);
        let sha_c1 = sha256_hex(&code_v1);
        let sha_c2 = sha256_hex(&code_v2);

        std::fs::write(dir.join("mygame.assets.pak"), &assets_v1).unwrap();
        std::fs::write(dir.join("mygame.code.pak"), &code_v1).unwrap();

        let mut installed = HashMap::new();
        installed.insert(
            "assets".to_string(),
            InstalledPakState {
                name: "assets".into(),
                filename: "mygame.assets.pak".into(),
                version: "1.0.0".into(),
                sha256: sha_a1.clone(),
                size: assets_v1.len() as u64,
            },
        );
        installed.insert(
            "code".to_string(),
            InstalledPakState {
                name: "code".into(),
                filename: "mygame.code.pak".into(),
                version: "1.0.0".into(),
                sha256: sha_c1.clone(),
                size: code_v1.len() as u64,
            },
        );

        let mut req_ok = std::collections::BTreeMap::new();
        req_ok.insert("assets".into(), "1.0.0".into());

        // 1) Delta update: only code changed -> assets MUST NOT be downloaded.
        let target_v2 = vec![
            PakLayerSpec {
                name: "assets".into(),
                filename: "mygame.assets.pak".into(),
                version: "1.0.0".into(),
                url: "https://ex/assets1".into(),
                sha256: sha_a1.clone(),
                size: assets_v1.len() as u64,
                requires: Default::default(),
            },
            PakLayerSpec {
                name: "code".into(),
                filename: "mygame.code.pak".into(),
                version: "1.1.0".into(),
                url: "https://ex/code2".into(),
                sha256: sha_c2.clone(),
                size: code_v2.len() as u64,
                requires: req_ok.clone(),
            },
        ];

        // 2) Failed/corrupt download MUST keep previous code.pak untouched.
        let bad_http = MockPakHttp {
            files: HashMap::from([("https://ex/code2".into(), Ok(b"corrupt-data".to_vec()))]),
            calls: Default::default(),
        };
        assert!(apply_pak_updates(&bad_http, &dir, &target_v2, &installed).is_err());
        assert_eq!(std::fs::read(dir.join("mygame.code.pak")).unwrap(), code_v1);
        assert_eq!(bad_http.calls.lock().unwrap().as_slice(), &["https://ex/code2"]);

        // 3) Good download updates ONLY code.pak; assets.pak untouched & save untouched.
        let good_http = MockPakHttp {
            files: HashMap::from([("https://ex/code2".into(), Ok(code_v2.clone()))]),
            calls: Default::default(),
        };
        let (states, updated) = apply_pak_updates(&good_http, &dir, &target_v2, &installed).unwrap();
        assert_eq!(updated, vec!["code"]);
        assert_eq!(good_http.calls.lock().unwrap().as_slice(), &["https://ex/code2"]);
        assert_eq!(states.len(), 2);
        assert_eq!(std::fs::read(dir.join("mygame.code.pak")).unwrap(), code_v2);
        assert_eq!(std::fs::read(dir.join("mygame.assets.pak")).unwrap(), assets_v1);
        assert_eq!(std::fs::read(&save_file).unwrap(), b"keep-my-save");

        // 4) Minimum version mismatch returns clear error message.
        let mut req_hi = std::collections::BTreeMap::new();
        req_hi.insert("assets".into(), "2.0.0".into());
        let bad_ver = vec![
            target_v2[0].clone(),
            PakLayerSpec {
                requires: req_hi,
                ..target_v2[1].clone()
            },
        ];
        let err = apply_pak_updates(&good_http, &dir, &bad_ver, &installed).unwrap_err();
        assert!(err.contains("requires 'assets' >= 2.0.0"), "err={err}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_live_install_from_index_package_multi_pak_delta_and_rollback() {
        let dir = std::env::temp_dir().join(format!("pyro_live_idx_mp_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("installed")).unwrap();

        let lua = make_compiler_lua();
        let lua = &lua;
        let make_code_pak = |ver: &str| {
            let manifest = format!(
                "{{\n  name: 'mpgame'\n  version: '{ver}'\n  entry: 'init.lua'\n}}\n"
            );
            let mut out = std::io::Cursor::new(Vec::new());
            {
                let mut z = zip::ZipWriter::new(&mut out);
                let opts = zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored);
                z.start_file("pyro-plugin.moon", opts).unwrap();
                std::io::Write::write_all(&mut z, manifest.as_bytes()).unwrap();
                z.start_file("init.lua", opts).unwrap();
                std::io::Write::write_all(&mut z, b"return true").unwrap();
                z.finish().unwrap();
            }
            out.into_inner()
        };
        let assets_v1 = make_test_pak_bytes("art/bg.png", b"bg-v1");
        let code_v1 = make_code_pak("1.0.0");
        let code_v2 = make_code_pak("1.1.0");
        let sha_a1 = sha256_hex(&assets_v1);
        let sha_c1 = sha256_hex(&code_v1);
        let sha_c2 = sha256_hex(&code_v2);

        let make_pkg = |c_ver: &str, c_sha: &str, c_url: &str, min_assets: &str| IndexPackage {
            name: "mpgame".into(),
            version: c_ver.into(),
            description: "Multi-pak game".into(),
            author: "t".into(),
            repo: "ex/mp".into(),
            tag: format!("v{c_ver}"),
            tarball_url: String::new(),
            sha256: c_sha.into(),
            pak_url: None,
            pak_sha256: None,
            paks: vec![
                PakLayerSpec {
                    name: "assets".into(),
                    filename: "mpgame.assets.pak".into(),
                    version: "1.0.0".into(),
                    url: "https://ex/assets1".into(),
                    sha256: sha_a1.clone(),
                    size: assets_v1.len() as u64,
                    requires: Default::default(),
                },
                PakLayerSpec {
                    name: "code".into(),
                    filename: "mpgame.code.pak".into(),
                    version: c_ver.into(),
                    url: c_url.into(),
                    sha256: c_sha.into(),
                    size: 100,
                    requires: std::collections::BTreeMap::from([(
                        "assets".into(),
                        min_assets.into(),
                    )]),
                },
            ],
            min_pyro: None,
            max_pyro: None,
            vm: "main".into(),
            permissions: vec![],
            tags: vec![],
            channel: "official".into(),
            dependencies: Default::default(),
        };

        // 1) Initial install downloads both layers.
        let http1 = MockPakHttp {
            files: HashMap::from([
                ("https://ex/assets1".into(), Ok(assets_v1.clone())),
                ("https://ex/code1".into(), Ok(code_v1.clone())),
            ]),
            calls: Default::default(),
        };
        let pkg1 = make_pkg("1.0.0", &sha_c1, "https://ex/code1", "1.0.0");
        let m1 = install_from_index_package(&lua, &dir, &pkg1, &http1, "0.9.32").unwrap();
        assert_eq!(m1.version, "1.0.0");
        assert_eq!(http1.calls.lock().unwrap().len(), 2);

        // 2) Update only code -> live path downloads ONLY code, skipping unchanged assets!
        let http2 = MockPakHttp {
            files: HashMap::from([("https://ex/code2".into(), Ok(code_v2.clone()))]),
            calls: Default::default(),
        };
        let pkg2 = make_pkg("1.1.0", &sha_c2, "https://ex/code2", "1.0.0");
        let m2 = install_from_index_package(&lua, &dir, &pkg2, &http2, "0.9.32").unwrap();
        assert_eq!(m2.version, "1.1.0");
        assert_eq!(http2.calls.lock().unwrap().as_slice(), &["https://ex/code2"]);

        // 3) Bad download fails and keeps code_v2 intact!
        let http3 = MockPakHttp {
            files: HashMap::from([("https://ex/code3".into(), Ok(b"broken".to_vec()))]),
            calls: Default::default(),
        };
        let pkg3 = make_pkg("1.2.0", "deadbeef", "https://ex/code3", "1.0.0");
        assert!(install_from_index_package(&lua, &dir, &pkg3, &http3, "0.9.32").is_err());
        assert_eq!(
            std::fs::read(dir.join("installed/mpgame.code.pak")).unwrap(),
            code_v2
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
