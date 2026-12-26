use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tauri::State;

use crate::config::Config;

/// Hard per-file tail read cap so oversized logs can never exhaust launcher memory.
pub const MAX_LOG_TAIL_BYTES: u64 = 2 * 1024 * 1024;

/// Maximum number of lines kept inside a single grouped Luau traceback issue.
const MAX_TRACEBACK_LINES: usize = 24;

/// Maximum number of characters kept in a single issue's `line` field.
const MAX_ISSUE_LINE_CHARS: usize = 2048;

/// Expected `vise-bundle.json` version for the bundled host.
const EXPECTED_VISE_VERSION: &str = "0.9.1";

/// Static Luau `require(...)` modules generated at runtime and absent on disk.
const RUNTIME_REQUIRE_WHITELIST: &[&str] = &[
    "dukkan_locale",
    "vicelife/wallet_addr",
    "vicelife/pointer_addr",
];

/// Plugin ASIs that must live under `mods/plugins/`, never directly at `mods/`.
const PLUGINS_ONLY_ASIS: &[&str] = &[
    "vicelife_wallet.asi",
    "vl_pointer.asi",
    "vise-luau.asi",
    "vise-menu.asi",
    "vise-mnk.asi",
    "vise-textures.asi",
    "vise-vfs.asi",
];

/// Core engine / built-in host identifiers mapped from lowercase substring needles.
/// Installed mods are attributed dynamically from `.catalog-state.json` and `.manifests/*.txt`.
const CORE_HOST_NEEDLES: &[(&str, &str)] = &[
    ("mangomenu", "mango-menu"),
    ("mango-menu", "mango-menu"),
    ("vise-luau", "vise-luau"),
    ("vise-menu", "vise-menu"),
    ("vise-mnk", "vise-mnk"),
    ("vise-textures", "vise-textures"),
    ("vise-vfs", "vise-vfs"),
    ("vicehook", "vicehook"),
    ("vise", "vise"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HealthStatus {
    Ok,
    Degraded,
    Failed,
    Pending,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModHealthIssue {
    pub severity: String,
    pub source: String,
    pub line: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModHealthEntry {
    pub id: String,
    pub status: HealthStatus,
    pub launch_session_id: String,
    pub issues: Vec<ModHealthIssue>,
    pub last_checked_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthReport {
    pub launch_session_id: String,
    pub preflight_ok: bool,
    pub preflight_issues: Vec<ModHealthIssue>,
    pub mods: Vec<ModHealthEntry>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogTailState {
    pub offsets: BTreeMap<String, u64>,
}

impl LogTailState {
    pub fn new() -> Self {
        Self::default()
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BuiltinMenusManifest {
    files: BTreeMap<String, BuiltinMenuFile>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BuiltinMenuFile {
    sha256: String,
    size_bytes: u64,
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn make_issue(severity: &str, source: &str, line: &str) -> ModHealthIssue {
    ModHealthIssue {
        severity: severity.to_string(),
        source: source.to_string(),
        line: truncate_chars(line.trim(), MAX_ISSUE_LINE_CHARS),
    }
}

fn is_safe_relative_path(raw: &str) -> bool {
    if raw.is_empty() || raw.contains('\\') || raw.starts_with('/') {
        return false;
    }
    let path = Path::new(raw);
    !path.components().any(|c| {
        matches!(
            c,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    })
}

fn is_whitelisted_require(module_name: &str) -> bool {
    let normalized = module_name.trim().replace('\\', "/");
    let normalized = normalized.strip_prefix("./").unwrap_or(&normalized);
    if RUNTIME_REQUIRE_WHITELIST.contains(&normalized) {
        return true;
    }
    normalized.ends_with("_addr")
}

/// Phase 1: Static pre-flight checks before launching the game.
pub fn run_static_preflight(mods_dir: &Path, preset_dir: &Path) -> Vec<ModHealthIssue> {
    let effective_mods_dir =
        crate::mods::authoritative_mods_dir(&crate::mods::port_root_from_mods_dir(mods_dir));
    let mut issues = Vec::new();
    check_builtin_menus_manifest(preset_dir, &mut issues);
    check_vise_bundle(&effective_mods_dir, &mut issues);
    check_vise_ini(&effective_mods_dir, &mut issues);
    check_flat_layout_mistakes(&effective_mods_dir, &mut issues);
    check_luau_requires(&effective_mods_dir, &mut issues);
    issues
}

fn check_builtin_menus_manifest(preset_dir: &Path, issues: &mut Vec<ModHealthIssue>) {
    let manifest_path = preset_dir.join("builtin-menus").join("manifest.json");
    let source = "builtin-menus/manifest.json";
    let raw = match fs::read_to_string(&manifest_path) {
        Ok(content) => content,
        Err(err) => {
            issues.push(make_issue(
                "failed",
                source,
                &format!("Missing or unreadable manifest: {err}"),
            ));
            return;
        }
    };

    let manifest: BuiltinMenusManifest = match serde_json::from_str(&raw) {
        Ok(parsed) => parsed,
        Err(err) => {
            issues.push(make_issue(
                "failed",
                source,
                &format!("Invalid manifest JSON: {err}"),
            ));
            return;
        }
    };

    if manifest.files.is_empty() {
        issues.push(make_issue(
            "failed",
            source,
            "Manifest contains an empty `files` map",
        ));
        return;
    }

    for (rel, entry) in &manifest.files {
        if !is_safe_relative_path(rel) {
            issues.push(make_issue(
                "failed",
                source,
                &format!("Unsafe manifest path rejected: {rel}"),
            ));
            continue;
        }

        let target = preset_dir.join(rel);
        let meta = match fs::metadata(&target) {
            Ok(meta) if meta.is_file() => meta,
            _ => {
                issues.push(make_issue(
                    "failed",
                    rel,
                    "Preset file listed in builtin-menus/manifest.json is missing",
                ));
                continue;
            }
        };

        if meta.len() != entry.size_bytes {
            issues.push(make_issue(
                "failed",
                rel,
                &format!(
                    "Size mismatch: expected {} bytes, found {} bytes",
                    entry.size_bytes,
                    meta.len()
                ),
            ));
            continue;
        }

        if !crate::arabic_mod::file_matches_sha256(&target, &entry.sha256) {
            issues.push(make_issue(
                "failed",
                rel,
                &format!("SHA-256 mismatch (expected {})", entry.sha256),
            ));
        }
    }
}

fn check_vise_bundle(mods_dir: &Path, issues: &mut Vec<ModHealthIssue>) {
    let path = mods_dir.join("vise-bundle.json");
    if !path.exists() {
        if mods_dir.join("vise_core.dll").exists() {
            issues.push(make_issue(
                "failed",
                "vise-bundle.json",
                "Missing vise-bundle.json while vise_core.dll is installed",
            ));
        }
        return;
    }
    let raw = match fs::read_to_string(&path) {
        Ok(content) => content,
        Err(err) => {
            issues.push(make_issue(
                "failed",
                "vise-bundle.json",
                &format!("Failed to read vise-bundle.json: {err}"),
            ));
            return;
        }
    };
    let parsed: serde_json::Value = match serde_json::from_str(&raw) {
        Ok(val) => val,
        Err(err) => {
            issues.push(make_issue(
                "failed",
                "vise-bundle.json",
                &format!("Invalid vise-bundle.json: {err}"),
            ));
            return;
        }
    };
    let version = parsed.get("version").and_then(|v| v.as_str()).unwrap_or("");
    if version != EXPECTED_VISE_VERSION {
        issues.push(make_issue(
            "failed",
            "vise-bundle.json",
            &format!("Unexpected vise version `{version}` (expected `{EXPECTED_VISE_VERSION}`)"),
        ));
    }
}

fn strip_inline_ini_comment(value: &str) -> &str {
    let mut end = value.len();
    for (idx, ch) in value.char_indices() {
        if ch == ';' || ch == '#' {
            end = idx;
            break;
        }
    }
    value[..end].trim()
}

fn check_vise_ini(mods_dir: &Path, issues: &mut Vec<ModHealthIssue>) {
    let has_vise_core = mods_dir.join("vise_core.dll").is_file();
    let has_vise_luau = mods_dir.join("plugins").join("vise-luau.asi").is_file();
    if !has_vise_core && !has_vise_luau {
        return;
    }

    let path = mods_dir.join("vise.ini");
    if !path.exists() {
        let owner = if has_vise_core {
            "vise_core.dll"
        } else {
            "plugins/vise-luau.asi"
        };
        issues.push(make_issue(
            "degraded",
            "vise.ini",
            &format!("Missing vise.ini while {owner} is installed"),
        ));
        return;
    }
    let raw = match fs::read_to_string(&path) {
        Ok(content) => content,
        Err(err) => {
            issues.push(make_issue(
                "degraded",
                "vise.ini",
                &format!("Failed to read vise.ini: {err}"),
            ));
            return;
        }
    };

    let mut enable_luau_watch: Option<String> = None;
    let mut plugins_dir: Option<String> = None;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with(';')
            || trimmed.starts_with('#')
            || trimmed.starts_with('[')
        {
            continue;
        }
        let Some((key, val)) = trimmed.split_once('=') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let val = strip_inline_ini_comment(val);
        match key.as_str() {
            "enable_luau_watch" => enable_luau_watch = Some(val.to_ascii_lowercase()),
            "plugins_dir" => plugins_dir = Some(val.to_string()),
            _ => {}
        }
    }

    // Owner: vise_core.dll
    if has_vise_core {
        match plugins_dir.as_deref() {
            Some(val) if val.eq_ignore_ascii_case("plugins") => {}
            Some(other) => issues.push(make_issue(
                "degraded",
                "vise.ini",
                &format!("plugins_dir is `{other}` (expected `plugins`)"),
            )),
            None => issues.push(make_issue(
                "degraded",
                "vise.ini",
                "plugins_dir is missing (expected `plugins`)",
            )),
        }
    }

    // Owner: plugins/vise-luau.asi
    if has_vise_luau {
        match enable_luau_watch.as_deref() {
            Some("true") | Some("1") => {}
            Some(other) => issues.push(make_issue(
                "degraded",
                "vise.ini",
                &format!("enable_luau_watch is `{other}` (expected `true`)"),
            )),
            None => issues.push(make_issue(
                "degraded",
                "vise.ini",
                "enable_luau_watch is missing (expected `true`)",
            )),
        }
    }
}

fn check_flat_layout_mistakes(mods_dir: &Path, issues: &mut Vec<ModHealthIssue>) {
    let Ok(entries) = fs::read_dir(mods_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if PLUGINS_ONLY_ASIS.iter().any(|expected| *expected == lower) {
            issues.push(make_issue(
                "failed",
                name,
                &format!("Flat layout mistake: `{name}` is in mods/ instead of mods/plugins/{name}"),
            ));
        }
    }
}

fn collect_luau_files(dir: &Path, recursive: bool, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if recursive {
                collect_luau_files(&path, true, out);
            }
        } else if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("luau"))
        {
            out.push(path);
        }
    }
}

fn check_luau_requires(mods_dir: &Path, issues: &mut Vec<ModHealthIssue>) {
    let scripts_dir = mods_dir.join("scripts");
    if !scripts_dir.is_dir() {
        return;
    }

    let mut files = Vec::new();
    collect_luau_files(&scripts_dir, false, &mut files);
    let lib_dir = scripts_dir.join("lib");
    if lib_dir.is_dir() {
        collect_luau_files(&lib_dir, true, &mut files);
    }
    files.sort();

    for file in files {
        let Ok(content) = fs::read_to_string(&file) else {
            continue;
        };
        let source = file
            .strip_prefix(mods_dir)
            .unwrap_or(&file)
            .to_string_lossy()
            .replace('\\', "/");

        for req in extract_luau_requires(&content) {
            if is_whitelisted_require(&req) {
                continue;
            }
            if !luau_require_exists(&scripts_dir, &req) {
                issues.push(make_issue(
                    "failed",
                    &source,
                    &format!("Missing static Luau module in require(\"{req}\")"),
                ));
            }
        }
    }
}

fn luau_require_exists(scripts_dir: &Path, module_name: &str) -> bool {
    let normalized = module_name.trim().replace('\\', "/");
    let normalized = normalized.strip_prefix("./").unwrap_or(&normalized);
    if !is_safe_relative_path(normalized) {
        return false;
    }
    let rel = normalized.strip_suffix(".luau").unwrap_or(normalized);
    let candidates = [
        scripts_dir.join("lib").join(format!("{rel}.luau")),
        scripts_dir.join(format!("{rel}.luau")),
        scripts_dir.join("lib").join(rel).join("init.luau"),
        scripts_dir.join(rel).join("init.luau"),
    ];
    candidates.iter().any(|p| p.is_file())
}

/// Extracts string literals passed to `require("...")` or `require('...')`,
/// ignoring single-line (`--`) and long-bracket (`--[[ ... ]]`, `--[=[ ... ]=]`) comments.
fn extract_luau_requires(src: &str) -> Vec<String> {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut found = Vec::new();

    while i < len {
        // Comments: `-- ...` or `--[=*[ ... ]=*]`
        if bytes[i] == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            i += 2;
            if let Some(eq_count) = match_long_bracket_open(bytes, i) {
                i += 2 + eq_count;
                while i < len {
                    if match_long_bracket_close(bytes, i, eq_count) {
                        i += 2 + eq_count;
                        break;
                    }
                    i += 1;
                }
            } else {
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            continue;
        }

        // Skip ordinary string literals so `local s = 'require("x")'` isn't matched.
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            let quote = bytes[i];
            i += 1;
            while i < len {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(len);
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }

        // Skip long-bracket string literals.
        if let Some(eq_count) = match_long_bracket_open(bytes, i) {
            i += 2 + eq_count;
            while i < len {
                if match_long_bracket_close(bytes, i, eq_count) {
                    i += 2 + eq_count;
                    break;
                }
                i += 1;
            }
            continue;
        }

        // Identifier boundary check for `require`
        if bytes[i..].starts_with(b"require") {
            let prev_is_ident = i > 0 && is_ident_char(bytes[i - 1]);
            let after = i + "require".len();
            let next_is_ident = after < len && is_ident_char(bytes[after]);
            if !prev_is_ident && !next_is_ident {
                let mut j = after;
                while j < len && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < len && bytes[j] == b'(' {
                    j += 1;
                    while j < len && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < len && (bytes[j] == b'"' || bytes[j] == b'\'') {
                        let quote = bytes[j];
                        j += 1;
                        let start = j;
                        let mut valid = true;
                        while j < len && bytes[j] != quote {
                            if bytes[j] == b'\n' || bytes[j] == b'\r' {
                                valid = false;
                                break;
                            }
                            if bytes[j] == b'\\' {
                                j = (j + 2).min(len);
                                continue;
                            }
                            j += 1;
                        }
                        if valid && j < len && bytes[j] == quote {
                            let end = j;
                            j += 1;
                            while j < len && bytes[j].is_ascii_whitespace() {
                                j += 1;
                            }
                            if j < len && bytes[j] == b')' {
                                if let Ok(mod_name) = std::str::from_utf8(&bytes[start..end]) {
                                    if !mod_name.is_empty() {
                                        found.push(mod_name.to_string());
                                    }
                                }
                                i = j + 1;
                                continue;
                            }
                        }
                    }
                }
            }
        }

        i += 1;
    }

    found
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn match_long_bracket_open(bytes: &[u8], pos: usize) -> Option<usize> {
    if pos >= bytes.len() || bytes[pos] != b'[' {
        return None;
    }
    let mut j = pos + 1;
    while j < bytes.len() && bytes[j] == b'=' {
        j += 1;
    }
    if j < bytes.len() && bytes[j] == b'[' {
        Some(j - (pos + 1))
    } else {
        None
    }
}

fn match_long_bracket_close(bytes: &[u8], pos: usize, eq_count: usize) -> bool {
    if pos + 1 + eq_count >= bytes.len() || bytes[pos] != b']' {
        return false;
    }
    for k in 0..eq_count {
        if bytes[pos + 1 + k] != b'=' {
            return false;
        }
    }
    bytes[pos + 1 + eq_count] == b']'
}

/// Reads new bytes from a log file with:
/// - `O_TRUNC` reset when `file_len < prev_offset`
/// - Hard 2 MiB tail cap (`MAX_LOG_TAIL_BYTES`)
/// - UTF-16 LE BOM detection (even-byte boundary aligned) and lossy UTF-8 decoding
pub fn read_log_tail_safe(path: &Path, prev_offset: u64) -> io::Result<(String, u64)> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();

    let mut offset = if len < prev_offset { 0 } else { prev_offset };
    if offset >= len {
        return Ok((String::new(), len));
    }

    let is_utf16_le = if len >= 2 {
        let mut bom = [0u8; 2];
        file.read_exact(&mut bom)?;
        bom == [0xFF, 0xFE]
    } else {
        false
    };

    if len - offset > MAX_LOG_TAIL_BYTES {
        offset = len - MAX_LOG_TAIL_BYTES;
    }

    if is_utf16_le {
        if offset < 2 {
            offset = 2;
        } else if offset % 2 != 0 {
            offset += 1;
        }
        if offset >= len {
            return Ok((String::new(), len));
        }
    }

    file.seek(SeekFrom::Start(offset))?;
    let to_read = (len - offset).min(MAX_LOG_TAIL_BYTES) as usize;
    let mut buf = Vec::with_capacity(to_read);
    file.take(to_read as u64).read_to_end(&mut buf)?;

    let (decoded, new_offset) = if is_utf16_le {
        let units: Vec<u16> = buf
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let aligned_end = offset + (buf.len() / 2 * 2) as u64;
        (String::from_utf16_lossy(&units), aligned_end)
    } else {
        (String::from_utf8_lossy(&buf).into_owned(), len)
    };

    Ok((decoded, new_offset))
}

/// Phase 2: Parses fresh log tails written on or after `launch_start`.
pub fn parse_session_logs(
    mods_dir: &Path,
    port_root: &Path,
    launch_session_id: &str,
    launch_start: SystemTime,
    prev_offsets: &mut BTreeMap<String, u64>,
) -> HealthReport {
    let checked_ms = now_unix_ms();
    let dynamic_needles = build_dynamic_attribution_needles(mods_dir);
    let log_paths = discover_log_files(mods_dir, port_root);
    let mut by_mod: BTreeMap<String, Vec<ModHealthIssue>> = BTreeMap::new();

    for path in log_paths {
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        // Stale mtime guard: ignore logs untouched since before this launch session.
        match meta.modified() {
            Ok(modified) => {
                if modified < launch_start {
                    continue;
                }
            }
            Err(_) => {
                if launch_start > UNIX_EPOCH {
                    continue;
                }
            }
        }

        let key = path.to_string_lossy().replace('\\', "/");
        let prev_offset = prev_offsets.get(&key).copied().unwrap_or(0);
        let Ok((content, new_offset)) = read_log_tail_safe(&path, prev_offset) else {
            continue;
        };
        prev_offsets.insert(key, new_offset);

        if content.is_empty() {
            continue;
        }

        let source = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown.log");

        for (mod_id, issue) in classify_log_text(source, &content, &dynamic_needles) {
            by_mod.entry(mod_id).or_default().push(issue);
        }
    }

    let mods = by_mod
        .into_iter()
        .map(|(id, issues)| {
            let status = if issues.iter().any(|i| i.severity == "failed") {
                HealthStatus::Failed
            } else if issues.iter().any(|i| i.severity == "degraded") {
                HealthStatus::Degraded
            } else {
                HealthStatus::Ok
            };
            ModHealthEntry {
                id,
                status,
                launch_session_id: launch_session_id.to_string(),
                issues,
                last_checked_unix_ms: checked_ms,
            }
        })
        .collect();

    HealthReport {
        launch_session_id: launch_session_id.to_string(),
        preflight_ok: true,
        preflight_issues: Vec::new(),
        mods,
    }
}

fn discover_log_files(mods_dir: &Path, port_root: &Path) -> Vec<PathBuf> {
    let effective_mods_dir =
        crate::mods::authoritative_mods_dir(&crate::mods::port_root_from_mods_dir(mods_dir));
    let search_dirs = [
        effective_mods_dir.clone(),
        effective_mods_dir.join("plugins"),
        effective_mods_dir.join("logs"),
        port_root.to_path_buf(),
        port_root.join("logs"),
        port_root.join("arabic"),
    ];
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();

    for dir in search_dirs {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let is_log = path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("log"));
            if !is_log || !path.is_file() {
                continue;
            }
            let dedup_key = fs::canonicalize(&path)
                .unwrap_or_else(|_| path.clone())
                .to_string_lossy()
                .to_ascii_lowercase();
            if seen.insert(dedup_key) {
                out.push(path);
            }
        }
    }

    out.sort();
    out
}

fn build_dynamic_attribution_needles(mods_dir: &Path) -> Vec<(String, String)> {
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    let mut needles: Vec<(String, String)> = Vec::new();

    let mut push_needle = |raw_needle: &str, mod_id: &str| {
        let needle = raw_needle.trim().to_ascii_lowercase();
        let id = mod_id.trim().to_ascii_lowercase();
        if needle.len() < 3 || id.is_empty() {
            return;
        }
        if seen.insert((needle.clone(), id.clone())) {
            needles.push((needle, id));
        }
    };

    // 1. Installed catalog mods from `.catalog-state.json`
    let state_path = mods_dir.join(".catalog-state.json");
    if let Ok(raw) = fs::read_to_string(&state_path) {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
            if let Some(installed) = val.get("installed").and_then(|v| v.as_object()) {
                for (id, rec) in installed {
                    push_needle(id, id);
                    if let Some(files) = rec.get("files").and_then(|v| v.as_array()) {
                        for file in files {
                            if let Some(rel) = file.as_str() {
                                if let Some(stem) = Path::new(rel).file_stem().and_then(|s| s.to_str()) {
                                    push_needle(stem, id);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // 2. Installed manifests from `.manifests/*.txt`
    let manifests_dir = mods_dir.join(larp_modman::MANIFESTS_DIR);
    if let Ok(entries) = fs::read_dir(&manifests_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file()
                || !path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("txt"))
            {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let mod_id = stem.strip_prefix("catalog-").unwrap_or(stem);
            push_needle(mod_id, mod_id);
            if let Ok(content) = fs::read_to_string(&path) {
                for line in content.lines() {
                    let rel = line.trim();
                    if rel.is_empty() {
                        continue;
                    }
                    if let Some(fstem) = Path::new(rel).file_stem().and_then(|s| s.to_str()) {
                        push_needle(fstem, mod_id);
                    }
                }
            }
        }
    }

    // Match more specific needles before shorter prefixes.
    needles.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));
    needles
}

fn classify_log_text(
    source: &str,
    text: &str,
    dynamic_needles: &[(String, String)],
) -> Vec<(String, ModHealthIssue)> {
    let lines: Vec<&str> = text.lines().collect();
    let mut issues: Vec<(String, ModHealthIssue)> = Vec::new();
    let mut hitch_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut single_spike_reported: BTreeSet<String> = BTreeSet::new();
    let mut repeated_hitch_reported: BTreeSet<String> = BTreeSet::new();

    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim_end();
        let lower = line.to_ascii_lowercase();

        // Multi-line Luau stack traceback grouping.
        if lower.contains("stack traceback:") {
            let mut block = Vec::with_capacity(8);
            if i > 0 {
                let prev = lines[i - 1].trim_end();
                if !prev.trim().is_empty()
                    && !issues
                        .last()
                        .is_some_and(|(_, iss)| iss.line.contains(prev.trim()))
                {
                    block.push(prev.trim());
                }
            }
            block.push(line.trim());
            let mut j = i + 1;
            while j < lines.len() && block.len() < MAX_TRACEBACK_LINES {
                let next_raw = lines[j];
                let next_trimmed = next_raw.trim();
                if next_trimmed.is_empty() {
                    break;
                }
                let is_indented = next_raw.starts_with(' ') || next_raw.starts_with('\t');
                let is_frame = next_trimmed.starts_with("[C]")
                    || next_trimmed.contains(".luau:")
                    || next_trimmed.contains(".lua:")
                    || next_trimmed.starts_with("in function");
                if is_indented || is_frame {
                    block.push(next_trimmed);
                    j += 1;
                } else {
                    break;
                }
            }
            let combined = block.join("\n");
            let mod_id = attribute_mod_id(source, &combined, dynamic_needles);
            issues.push((mod_id, make_issue("failed", source, &combined)));
            i = j;
            continue;
        }

        // Fatal/error/crash classification.
        if is_failed_log_line(&lower) {
            let mod_id = attribute_mod_id(source, line, dynamic_needles);
            issues.push((mod_id, make_issue("failed", source, line)));
            i += 1;
            continue;
        }

        // Hitch detection attributed to a named plugin.
        if let Some(ms) = extract_hitch_ms(&lower) {
            if let Some(mod_id) = attribute_known_mod_id(source, line, dynamic_needles) {
                if ms > 50.0 {
                    if single_spike_reported.insert(mod_id.clone()) {
                        issues.push((
                            mod_id,
                            make_issue(
                                "degraded",
                                source,
                                &format!("Plugin hitch spike ({ms:.1} ms): {}", line.trim()),
                            ),
                        ));
                    }
                } else if ms > 15.0 {
                    let count = hitch_counts.entry(mod_id.clone()).or_insert(0);
                    *count += 1;
                    if *count >= 3 && repeated_hitch_reported.insert(mod_id.clone()) {
                        issues.push((
                            mod_id,
                            make_issue(
                                "degraded",
                                source,
                                &format!(
                                    "Repeated plugin hitches ({count} spikes >15 ms; latest {ms:.1} ms): {}",
                                    line.trim()
                                ),
                            ),
                        ));
                    }
                }
            }
        }

        i += 1;
    }

    issues
}

fn is_failed_log_line(lower: &str) -> bool {
    lower.contains("0xc0000005")
        || lower.contains("access_violation")
        || lower.contains("exception")
        || lower.contains("fatal")
        || lower.contains("panic")
        || lower.contains("crash")
        || lower.contains("require() rejected invalid or missing module")
        || lower.contains("unavailable")
        || lower.contains("selftest fail")
}

/// Extracts a floating-point millisecond duration from hitch/frame-spike log lines.
fn extract_hitch_ms(lower: &str) -> Option<f64> {
    let has_hitch_context = lower.contains("hitch")
        || lower.contains("stall")
        || lower.contains("spike")
        || lower.contains("slow")
        || lower.contains("frame")
        || lower.contains("tick")
        || lower.contains("took");
    if !has_hitch_context {
        return None;
    }

    let bytes = lower.as_bytes();
    let mut best: Option<f64> = None;
    let mut idx = 0;

    while let Some(rel) = lower[idx..].find("ms") {
        let ms_pos = idx + rel;
        let after = ms_pos + 2;
        let after_ok = after >= bytes.len() || !bytes[after].is_ascii_alphanumeric();
        if after_ok {
            let mut end = ms_pos;
            while end > 0 && bytes[end - 1].is_ascii_whitespace() {
                end -= 1;
            }
            let mut start = end;
            let mut seen_dot = false;
            while start > 0 {
                let b = bytes[start - 1];
                if b.is_ascii_digit() {
                    start -= 1;
                } else if b == b'.' && !seen_dot {
                    seen_dot = true;
                    start -= 1;
                } else {
                    break;
                }
            }
            if start < end {
                if let Ok(val) = lower[start..end].parse::<f64>() {
                    if val.is_finite() && val >= 0.0 {
                        best = Some(best.map_or(val, |cur| cur.max(val)));
                    }
                }
            }
        }
        idx = after;
    }

    best
}

fn attribute_known_mod_id(
    source: &str,
    text: &str,
    dynamic_needles: &[(String, String)],
) -> Option<String> {
    let text_lower = text.to_ascii_lowercase();
    for (needle, mod_id) in dynamic_needles {
        if text_lower.contains(needle.as_str()) {
            return Some(mod_id.clone());
        }
    }
    for (needle, mod_id) in CORE_HOST_NEEDLES {
        if text_lower.contains(needle) {
            return Some((*mod_id).to_string());
        }
    }
    let source_lower = source.to_ascii_lowercase();
    for (needle, mod_id) in dynamic_needles {
        if source_lower.contains(needle.as_str()) {
            return Some(mod_id.clone());
        }
    }
    for (needle, mod_id) in CORE_HOST_NEEDLES {
        if source_lower.contains(needle) {
            return Some((*mod_id).to_string());
        }
    }
    None
}

fn attribute_mod_id(
    source: &str,
    text: &str,
    dynamic_needles: &[(String, String)],
) -> String {
    if let Some(id) = attribute_known_mod_id(source, text, dynamic_needles) {
        return id;
    }
    Path::new(source)
        .file_stem()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

/// Cross-poll incremental log tail offset cache keyed by `launch_session_id`.
static TAIL_CACHE: std::sync::OnceLock<std::sync::Mutex<(String, BTreeMap<String, u64>)>> =
    std::sync::OnceLock::new();

pub(crate) fn resolve_health_mods_and_root(config: &Config) -> anyhow::Result<(PathBuf, PathBuf)> {
    let mods_dir = crate::mods::mods_dir(config)?;
    let port_root = crate::mods::resolve_mods_runtime_root(config)
        .ok()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| crate::mods::port_root_from_mods_dir(&mods_dir));
    Ok((mods_dir, port_root))
}

/// Read-only IPC returning Phase 1 static pre-flight + Phase 2 post-launch log health.
#[tauri::command]
pub fn mod_catalog_health(
    app: tauri::AppHandle,
    _state: State<'_, crate::Launcher>,
    config: Config,
    launch_session_id: String,
    launch_start_unix_ms: Option<u64>,
) -> crate::Reply<HealthReport> {
    crate::reply((|| {
        let (mods_dir, port_root) = resolve_health_mods_and_root(&config)?;
        let presets_dir =
            crate::mods::resolve_standard_mods_dir_for_app(&app, &config).unwrap_or_default();

        let preflight_issues = run_static_preflight(&mods_dir, &presets_dir);
        let preflight_ok = !preflight_issues.iter().any(|i| i.severity == "failed");

        let launch_start = launch_start_unix_ms
            .map(|ms| UNIX_EPOCH + Duration::from_millis(ms))
            .unwrap_or(UNIX_EPOCH);

        let cache =
            TAIL_CACHE.get_or_init(|| std::sync::Mutex::new((String::new(), BTreeMap::new())));
        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if guard.0 != launch_session_id {
            guard.0 = launch_session_id.clone();
            guard.1.clear();
        }
        let mut report = parse_session_logs(
            &mods_dir,
            &port_root,
            &launch_session_id,
            launch_start,
            &mut guard.1,
        );
        report.preflight_ok = preflight_ok;
        report.preflight_issues = preflight_issues;
        Ok(report)
    })())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::io::Write;
    use tempfile::TempDir;

    fn sha256_hex(bytes: &[u8]) -> String {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        let digest = hasher.finalize();
        let mut out = String::with_capacity(digest.len() * 2);
        for b in digest {
            out.push_str(&format!("{b:02x}"));
        }
        out
    }

    #[test]
    fn o_trunc_resets_offset_to_zero() {
        let dir = TempDir::new().unwrap();
        let log = dir.path().join("vise.log");
        fs::write(&log, b"first long log content line\n").unwrap();

        let (initial, offset1) = read_log_tail_safe(&log, 0).unwrap();
        assert!(initial.contains("first long"));
        assert!(offset1 > 10);

        // Simulate O_TRUNC with a shorter fresh file.
        fs::write(&log, b"short\n").unwrap();
        let (after_trunc, offset2) = read_log_tail_safe(&log, offset1).unwrap();
        assert_eq!(after_trunc, "short\n");
        assert_eq!(offset2, 6);
    }

    #[test]
    fn oversized_50mb_log_is_capped_at_2mb_tail() {
        let dir = TempDir::new().unwrap();
        let log = dir.path().join("huge.log");
        let total_size: u64 = 50 * 1024 * 1024;
        let tail_marker = b"\nFATAL: crash at end of 50mb log\n";
        {
            let mut f = File::create(&log).unwrap();
            f.write_all(b"START_MARKER_SHOULD_NOT_BE_READ\n").unwrap();
            f.seek(SeekFrom::Start(total_size - tail_marker.len() as u64))
                .unwrap();
            f.write_all(tail_marker).unwrap();
        }

        let (text, offset) = read_log_tail_safe(&log, 0).unwrap();
        assert_eq!(offset, total_size);
        assert!(text.len() <= MAX_LOG_TAIL_BYTES as usize);
        assert!(!text.contains("START_MARKER_SHOULD_NOT_BE_READ"));
        assert!(text.contains("FATAL: crash at end of 50mb log"));
    }

    #[test]
    fn utf16_le_bom_and_malformed_utf8_decode_safely() {
        let dir = TempDir::new().unwrap();

        // UTF-16 LE with BOM
        let utf16_path = dir.path().join("utf16.log");
        let mut utf16_bytes = vec![0xFF, 0xFE];
        for unit in "Hello UTF16 FATAL\n".encode_utf16() {
            utf16_bytes.extend_from_slice(&unit.to_le_bytes());
        }
        fs::write(&utf16_path, &utf16_bytes).unwrap();
        let (decoded16, off16) = read_log_tail_safe(&utf16_path, 0).unwrap();
        assert_eq!(off16, utf16_bytes.len() as u64);
        assert!(decoded16.contains("Hello UTF16 FATAL"));

        // Malformed UTF-8 bytes
        let bad_utf8_path = dir.path().join("bad.log");
        let raw = b"ok \xFF\xFE\x80 crash\n";
        fs::write(&bad_utf8_path, raw).unwrap();
        let (decoded8, off8) = read_log_tail_safe(&bad_utf8_path, 0).unwrap();
        assert_eq!(off8, raw.len() as u64);
        assert!(decoded8.contains("crash"));
        assert!(decoded8.contains('\u{FFFD}'));
    }

    #[test]
    fn stale_mtime_before_launch_start_is_ignored() {
        let dir = TempDir::new().unwrap();
        let mods_dir = dir.path().join("mods");
        let port_root = dir.path().join("port");
        fs::create_dir_all(&mods_dir).unwrap();
        fs::create_dir_all(&port_root).unwrap();

        let log = mods_dir.join("vise.log");
        fs::write(&log, "FATAL: yesterday crash\n").unwrap();

        // Launch start far in the future so existing log mtime is strictly older.
        let future_start = SystemTime::now() + Duration::from_secs(3600);
        let mut offsets = BTreeMap::new();
        let report = parse_session_logs(&mods_dir, &port_root, "sess-1", future_start, &mut offsets);
        assert!(report.mods.is_empty());
        assert!(offsets.is_empty());
    }

    #[test]
    fn multiline_luau_stack_traceback_grouped_into_single_issue() {
        let sample = "\
[vise-luau] scripts/demo_hud.luau:12: attempt to index nil with 'value'
stack traceback:
    scripts/demo_hud.luau:12: in function 'update'
    scripts/demo_hud.luau:40: in function <scripts/demo_hud.luau:35>
[vise] resuming normal tick
";
        let needles = vec![("demo_hud".to_string(), "demo-hud".to_string())];
        let issues = classify_log_text("vise.log", sample, &needles);
        assert_eq!(issues.len(), 1);
        let (mod_id, issue) = &issues[0];
        assert_eq!(mod_id, "demo-hud");
        assert_eq!(issue.severity, "failed");
        assert!(issue.line.contains("attempt to index nil"));
        assert!(issue.line.contains("stack traceback:"));
        assert!(issue.line.contains("in function 'update'"));
    }

    #[test]
    fn hitch_threshold_ignores_single_20ms_flags_repeated_and_single_60ms() {
        let single_20 = "[mangomenu] frame hitch took 20.0 ms\n";
        assert!(classify_log_text("vise.log", single_20, &[]).is_empty());

        let repeated_18 = "\
[mangomenu] frame hitch took 18.0 ms
[mangomenu] frame hitch took 19.5 ms
[mangomenu] frame hitch took 21.0 ms
";
        let rep_issues = classify_log_text("vise.log", repeated_18, &[]);
        assert_eq!(rep_issues.len(), 1);
        assert_eq!(rep_issues[0].0, "mango-menu");
        assert_eq!(rep_issues[0].1.severity, "degraded");

        let needles = vec![("custom_mod".to_string(), "custom-mod".to_string())];
        let single_60 = "[custom_mod] frame spike 60.0 ms\n";
        let spike_issues = classify_log_text("vise.log", single_60, &needles);
        assert_eq!(spike_issues.len(), 1);
        assert_eq!(spike_issues[0].0, "custom-mod");
        assert_eq!(spike_issues[0].1.severity, "degraded");
    }

    #[test]
    fn static_preflight_whitelists_dukkan_locale_and_addr_and_flags_missing_require() {
        let dir = TempDir::new().unwrap();
        let mods_dir = dir.path().join("mods");
        let preset_dir = dir.path().join("presets");
        let scripts_dir = mods_dir.join("scripts");
        let lib_dir = scripts_dir.join("lib");
        fs::create_dir_all(&lib_dir).unwrap();
        fs::create_dir_all(preset_dir.join("builtin-menus")).unwrap();

        // Valid preset manifest with one matching file.
        let preset_file = preset_dir.join("xinput1_4.dll");
        let bytes = b"proxy-bytes";
        fs::write(&preset_file, bytes).unwrap();
        let manifest = serde_json::json!({
            "schemaVersion": 1,
            "viseVersion": "0.9.1",
            "files": {
                "xinput1_4.dll": {
                    "sha256": sha256_hex(bytes),
                    "sizeBytes": bytes.len()
                }
            }
        });
        fs::write(
            preset_dir.join("builtin-menus").join("manifest.json"),
            manifest.to_string(),
        )
        .unwrap();

        // Valid vise-bundle.json and vise.ini
        fs::write(
            mods_dir.join("vise-bundle.json"),
            r#"{"version":"0.9.1"}"#,
        )
        .unwrap();
        fs::write(
            mods_dir.join("vise.ini"),
            "[vise]\nplugins_dir = plugins\nenable_luau_watch = true\n",
        )
        .unwrap();

        // Real lib module present
        fs::write(lib_dir.join("real_helper.luau"), "return {}\n").unwrap();

        // Script using whitelisted runtime modules, commented require, real lib, and one missing module.
        fs::write(
            scripts_dir.join("main.luau"),
            r#"
-- require("commented_out_missing")
--[[
require("block_comment_missing")
]]
local locale = require("dukkan_locale")
local w = require("vicelife/wallet_addr")
local p = require("vicelife/pointer_addr")
local c = require("custom_thing_addr")
local ok = require("real_helper")
local bad = require("definitely_missing_mod")
"#,
        )
        .unwrap();

        let issues = run_static_preflight(&mods_dir, &preset_dir);
        assert_eq!(issues.len(), 1, "unexpected issues: {issues:?}");
        assert_eq!(issues[0].severity, "failed");
        assert!(issues[0].source.ends_with("scripts/main.luau"));
        assert!(issues[0].line.contains("definitely_missing_mod"));
    }

    #[test]
    fn mangomenu_log_line_attributes_to_canonical_mango_menu_id() {
        assert_eq!(
            attribute_mod_id("vise.log", "[MangoMenu] failed to load preset\n", &[]),
            "mango-menu"
        );
        assert_eq!(
            attribute_mod_id("MangoMenu.log", "fatal error initializing\n", &[]),
            "mango-menu"
        );
    }

    #[test]
    fn check_vise_ini_splits_ownership_between_core_and_luau() {
        let dir = TempDir::new().unwrap();
        let mods_dir = dir.path().join("mods");
        fs::create_dir_all(mods_dir.join("plugins")).unwrap();

        // Clean Mode: neither vise_core.dll nor vise-luau.asi -> no vise.ini errors.
        let mut issues = Vec::new();
        check_vise_ini(&mods_dir, &mut issues);
        assert!(issues.is_empty(), "clean mode should have no vise.ini issues: {issues:?}");

        // MangoMenu-only: vise_core.dll present, vise-luau.asi absent -> enable_luau_watch=false is OK.
        fs::write(mods_dir.join("vise_core.dll"), b"core").unwrap();
        fs::write(
            mods_dir.join("vise.ini"),
            "[vise]\nplugins_dir = plugins\nenable_luau_watch = false\n",
        )
        .unwrap();
        let mut issues = Vec::new();
        check_vise_ini(&mods_dir, &mut issues);
        assert!(
            issues.is_empty(),
            "vise_core-only should not emit luau watch errors: {issues:?}"
        );

        // With vise-luau.asi active -> enable_luau_watch=false IS flagged.
        fs::write(mods_dir.join("plugins/vise-luau.asi"), b"luau").unwrap();
        let mut issues = Vec::new();
        check_vise_ini(&mods_dir, &mut issues);
        assert_eq!(issues.len(), 1);
        assert!(issues[0].line.contains("enable_luau_watch"));
    }

    #[test]
    fn dynamic_attribution_reads_catalog_state_and_manifests() {
        let dir = TempDir::new().unwrap();
        let mods_dir = dir.path().join("mods");
        fs::create_dir_all(mods_dir.join(larp_modman::MANIFESTS_DIR)).unwrap();
        fs::write(
            mods_dir.join(".catalog-state.json"),
            r#"{"installed":{"my-widget":{"version":"1.0","enabled":true,"files":["scripts/widget_core.luau"]}}}"#,
        )
        .unwrap();
        fs::write(
            mods_dir.join(larp_modman::MANIFESTS_DIR).join("catalog-radar-pack.txt"),
            "plugins/radar_plugin.asi\n",
        )
        .unwrap();

        let needles = build_dynamic_attribution_needles(&mods_dir);
        assert_eq!(
            attribute_mod_id("vise.log", "[widget_core] fatal crash", &needles),
            "my-widget"
        );
        assert_eq!(
            attribute_mod_id("vise.log", "[radar_plugin] exception", &needles),
            "radar-pack"
        );
    }

    #[test]
    fn extract_luau_requires_handles_multibyte_arabic_utf8() {
        let src = "local title = \"مرحبا بالعالم\"\nlocal m = require(\"missing_mod\")\n";
        assert_eq!(extract_luau_requires(src), vec!["missing_mod".to_string()]);
    }
}
