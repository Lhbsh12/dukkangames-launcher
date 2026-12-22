//! Manages the `mods\` folder beside `DukkanGamesEngine.exe`: listing,
//! enabling, disabling, adding, soft-removing, and ordering `.dll`/`.asi` mods.
//! Both the engine (`apps/larp`), the CLI (`DukkanGamesEngine.exe mods` /
//! `DukkanGamesMods.exe`), and the desktop launcher go through this crate so
//! they agree on state, safety boundaries, and load order.
//!
//! Inside `mods\`:
//! - `arabic_data\`, `gta6_arabic_fr.{dll,ini}`, `gta6_arabic_subs.{dll,ini}`:
//!   owned by the launcher's Arabic localization manager (`arabic_mod.rs`).
//!   Exposed read-only in [`list`] as [`ManagedOwner::ArabicLocalization`] and
//!   refused with [`ErrorKind::PermissionDenied`] on every mutating operation.
//! - `*.dll`, `*.asi`: enabled user mods.
//! - `disabled\`: disabled user mods, never loaded.
//! - `removed\`: soft-deleted backups (`<stem> (N).<ext>`), never unlinked.
//! - `load-order.txt`: optional, one user mod file name per line, first loads first.
//! - `all-off.txt`: while it exists, third-party user mods (and `vicehook.dll`)
//!   are skipped on launch while active Arabic localization remains enabled.
//!   (`LARP_NO_MODS=1` turns 100% of mods off, including Arabic.)

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

pub const DISABLED_DIR: &str = "disabled";
pub const REMOVED_DIR: &str = "removed";
pub const ORDER_FILE: &str = "load-order.txt";
pub const OFF_MARKER: &str = "all-off.txt";
/// `LARP_NO_MODS=1` disables 100% of mods (including Arabic localization) for one run.
pub const NO_MODS_ENV: &str = "LARP_NO_MODS";

/// Directory inside `mods\` reserved for Arabic localization payloads; ignored on mod scans.
pub const ARABIC_DATA_DIR: &str = "arabic_data";
/// Hidden directory inside `mods\` storing `.zip` package companion manifests.
pub const MANIFESTS_DIR: &str = ".manifests";
/// Filenames inside `mods\` reserved exclusively for Arabic localization management.
pub const ARABIC_MANAGED_FILES: &[&str] = &[
    "gta6_arabic_fr.dll",
    "gta6_arabic_subs.dll",
    "gta6_arabic_fr.ini",
    "gta6_arabic_subs.ini",
];
/// Active Arabic localization DLLs that may be loaded first by the engine.
pub const ARABIC_MOD_DLLS: &[&str] = &["gta6_arabic_fr.dll", "gta6_arabic_subs.dll"];
/// Plugin host DLLs that own neighboring `.asi` files inside the same folder.
pub const ASI_HOSTS: &[&str] = &["vicehook.dll", "vise.dll"];

/// Game executable and package descriptor used to identify the game install folder.
pub const GAME_EXE: &str = "game_scarlett_master.exe";
pub const GAME_CONFIG: &str = "MicrosoftGame.config";

const OFF_TEXT: &str = "All third-party user mods are off while this file exists (Arabic localization stays active).\r\n\
Delete this file, or run `DukkanGamesEngine.exe mods on`, to turn user mods back on.\r\n";
const ORDER_HEADER: &str = "# Load order: one mod file name per line, the first loads first.";

/// Returns `true` if `name` is reserved exclusively for Arabic localization management.
pub fn is_arabic_managed(name: &str) -> bool {
    let trimmed = name.trim();
    ARABIC_MANAGED_FILES
        .iter()
        .any(|managed| managed.eq_ignore_ascii_case(trimmed))
}

fn is_arabic_data_dir(name: &str) -> bool {
    name.eq_ignore_ascii_case(ARABIC_DATA_DIR)
}

fn is_game_root(folder: &Path) -> bool {
    folder.join(GAME_EXE).is_file() || folder.join(GAME_CONFIG).is_file()
}

/// The game install folder that `dir` is inside of (or equal to), if any.
pub fn game_folder_of(dir: &Path) -> Option<PathBuf> {
    let dir = std::path::absolute(dir).ok()?;
    dir.ancestors()
        .find(|folder| is_game_root(folder))
        .map(Path::to_owned)
}

fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }
    false
}

/// Resolves `path` to where it actually sits on disk: the longest existing
/// prefix canonicalized (following links/junctions, plus dangling `read_link`
/// targets when detectable), with any non-existent suffix re-attached.
fn resolved(path: &Path) -> io::Result<PathBuf> {
    resolved_depth(path, 0)
}

fn resolved_depth(path: &Path, depth: usize) -> io::Result<PathBuf> {
    const MAX_SYMLINK_HOPS: usize = 16;
    let abs = std::path::absolute(path)?;
    let mut rest = Vec::new();
    let mut existing = abs.as_path();
    loop {
        match fs::canonicalize(existing) {
            Ok(real) => {
                return Ok(rest.iter().rev().fold(real, |acc, part| acc.join(part)));
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                if depth < MAX_SYMLINK_HOPS
                    && let Ok(meta) = fs::symlink_metadata(existing)
                    && is_reparse_or_symlink(&meta)
                    && let Ok(target) = fs::read_link(existing)
                {
                    let base_target = if target.is_absolute() {
                        target
                    } else if let Some(parent) = existing.parent() {
                        parent.join(target)
                    } else {
                        target
                    };
                    let joined = rest.iter().rev().fold(base_target, |acc, p| acc.join(p));
                    return resolved_depth(&joined, depth + 1);
                }
                match (existing.parent(), existing.file_name()) {
                    (Some(parent), Some(name)) => {
                        rest.push(name.to_owned());
                        existing = parent;
                    }
                    _ => return Ok(abs),
                }
            }
            Err(error) => return Err(error),
        }
    }
}

/// Verifies `dir` (and `disabled\`/`removed\`, links/junctions followed) is outside
/// the game folder, then creates `dir` if missing.
pub fn ensure_writable_dir(dir: &Path) -> io::Result<()> {
    check_writable(dir)?;
    fs::create_dir_all(dir)
}

/// Refuses any write if `mods\`, `mods\disabled\`, or `mods\removed\` sits inside
/// the game folder directly or via a symlink/NTFS junction.
fn check_writable(dir: &Path) -> io::Result<()> {
    for folder in [dir.to_owned(), dir.join(DISABLED_DIR), dir.join(REMOVED_DIR)] {
        let real = resolved(&folder)?;
        if let Some(game) = game_folder_of(&folder).or_else(|| game_folder_of(&real)) {
            return Err(fail(
                ErrorKind::PermissionDenied,
                format!(
                    "{} is inside the game folder ({}), links and junctions followed, \
                     where DukkanGames Port never writes; keep the engine and its mods in a \
                     folder of their own",
                    folder.display(),
                    game.display()
                ),
            ));
        }
    }
    Ok(())
}

/// Refuses to write through a symlink or NTFS junction/reparse point (`0x400`).
fn check_not_link(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if is_reparse_or_symlink(&meta) => Err(fail(
            ErrorKind::PermissionDenied,
            format!(
                "{} is a link or junction; DukkanGames Port does not write through links",
                path.display()
            ),
        )),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModKind {
    Dll,
    Asi,
}

impl ModKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ModKind::Dll => "dll",
            ModKind::Asi => "asi",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagedOwner {
    ArabicLocalization,
}

impl ManagedOwner {
    pub fn as_str(self) -> &'static str {
        match self {
            ManagedOwner::ArabicLocalization => "arabic_localization",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModEntry {
    /// File name, which is also how every operation refers to the mod.
    pub name: String,
    pub path: PathBuf,
    pub kind: ModKind,
    pub size: u64,
    pub enabled: bool,
    /// Load-order position, from 1, among enabled user mods (`None` for disabled or Arabic-managed rows).
    pub position: Option<usize>,
    /// External subsystem that owns this file read-only, if any.
    pub managed_by: Option<ManagedOwner>,
}

/// Returns `true` when `LARP_NO_MODS=1` is set in the environment.
pub fn env_off() -> bool {
    std::env::var(NO_MODS_ENV).is_ok_and(|v| v.trim() == "1")
}

/// The kind of mod `path` names by extension (`.dll` or `.asi`).
pub fn mod_kind(path: &Path) -> Option<ModKind> {
    let ext = path.extension()?;
    if ext.eq_ignore_ascii_case("dll") {
        Some(ModKind::Dll)
    } else if ext.eq_ignore_ascii_case("asi") {
        Some(ModKind::Asi)
    } else {
        None
    }
}

/// Returns user-managed `.dll` and `.asi` files directly in `folder`, excluding
/// `arabic_data` and Arabic localization files (`ARABIC_MANAGED_FILES`), in no
/// particular order. Returns an empty `Vec` when `folder` does not exist.
pub fn mod_files(folder: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    Ok(entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            let Some(name) = path.file_name().and_then(OsStr::to_str) else {
                return false;
            };
            if name.starts_with("._") || is_arabic_data_dir(name) || is_arabic_managed(name) {
                return false;
            }
            path.is_file() && mod_kind(path).is_some()
        })
        .collect())
}

/// Returns active Arabic localization DLLs directly in `dir` (`gta6_arabic_fr.dll` /
/// `gta6_arabic_subs.dll`) in deterministic order, or empty when none are active.
pub fn active_arabic_mods(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            let Some(name) = path.file_name().and_then(OsStr::to_str) else {
                return false;
            };
            ARABIC_MOD_DLLS
                .iter()
                .any(|dll| dll.eq_ignore_ascii_case(name))
                && path.is_file()
        })
        .collect();
    found.sort_by_key(|path| {
        let name = file_name(path);
        ARABIC_MOD_DLLS
            .iter()
            .position(|dll| same_name(dll, &name))
            .unwrap_or(usize::MAX)
    });
    Ok(found)
}

/// Parses `load-order.txt`: strips UTF-8 BOM, skips blank lines and `#` comments,
/// and keeps only the first occurrence of any case-insensitive filename.
pub fn parse_order(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    text.trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter(|line| seen.insert(line.to_ascii_lowercase()))
        .map(str::to_owned)
        .collect()
}

fn order_text(dir: &Path) -> io::Result<String> {
    match fs::read(dir.join(ORDER_FILE)) {
        Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error),
    }
}

/// Reads `load-order.txt` from `dir`; empty when missing or unreadable.
pub fn read_order(dir: &Path) -> Vec<String> {
    order_text(dir)
        .map(|text| parse_order(&text))
        .unwrap_or_default()
}

/// Sorts `files` into load order: listed names first in `order` sequence, then
/// remaining files ASCII-sorted by path. Listed names without matching files are ignored.
pub fn apply_order(order: &[String], files: &mut [PathBuf]) {
    files.sort();
    if order.is_empty() {
        return;
    }
    // Stable sort keeps unlisted files ASCII-sorted by path.
    files.sort_by_key(|path| {
        let name = file_name(path);
        order
            .iter()
            .position(|listed| same_name(listed, &name))
            .unwrap_or(usize::MAX)
    });
}

/// Returns enabled user mods in `dir` ordered by `load-order.txt` then ASCII-sorted.
pub fn resolve_load_order(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut enabled = mod_files(dir)?;
    apply_order(&read_order(dir), &mut enabled);
    Ok(enabled)
}

/// Lists active Arabic localization mods (read-only pinned entries), followed by
/// enabled user mods in load order, followed by disabled user mods sorted by name.
pub fn list(dir: &Path) -> io::Result<Vec<ModEntry>> {
    let arabic = active_arabic_mods(dir)?;
    let enabled = resolve_load_order(dir)?;
    let mut disabled = mod_files(&dir.join(DISABLED_DIR))?;
    disabled.sort();

    let make_entry = |path: PathBuf,
                      enabled: bool,
                      position: Option<usize>,
                      managed_by: Option<ManagedOwner>| {
        mod_kind(&path).map(|kind| ModEntry {
            name: file_name(&path),
            kind,
            size: fs::metadata(&path).map_or(0, |m| m.len()),
            enabled,
            position,
            managed_by,
            path,
        })
    };

    Ok(arabic
        .into_iter()
        .filter_map(|path| make_entry(path, true, None, Some(ManagedOwner::ArabicLocalization)))
        .chain(
            enabled
                .into_iter()
                .enumerate()
                .filter_map(|(index, path)| make_entry(path, true, Some(index + 1), None)),
        )
        .chain(
            disabled
                .into_iter()
                .filter_map(|path| make_entry(path, false, None, None)),
        )
        .collect())
}

/// Moves a user mod between `mods\` and `mods\disabled\`. Refuses Arabic-managed
/// files with [`ErrorKind::PermissionDenied`].
pub fn set_enabled(dir: &Path, name: &str, enabled: bool) -> io::Result<()> {
    check_writable(dir)?;
    check_editable_name(name)?;
    let disabled = dir.join(DISABLED_DIR);
    let (from, to) = if enabled {
        (disabled.as_path(), dir)
    } else {
        (dir, disabled.as_path())
    };
    match (find(from, name)?, find(to, name)?) {
        (Some(_), Some(_)) => Err(fail(
            ErrorKind::AlreadyExists,
            format!("{name} is both enabled and disabled; remove it, then add the copy you want"),
        )),
        (Some(source), None) => {
            fs::create_dir_all(to)?;
            let dest = to.join(file_name(&source));
            check_not_link(&dest)?;
            fs::rename(&source, dest)
        }
        (None, Some(_)) => Ok(()),
        (None, None) => Err(not_found(name)),
    }
}

/// Enables a disabled user mod by moving it from `mods\disabled\` to `mods\`.
pub fn enable(dir: &Path, name: &str) -> io::Result<()> {
    set_enabled(dir, name, true)
}

/// Disables an enabled user mod by moving it from `mods\` to `mods\disabled\`.
pub fn disable(dir: &Path, name: &str) -> io::Result<()> {
    set_enabled(dir, name, false)
}

/// Copies a `.dll` or `.asi` file into `mods\`, enabled, using `.part` atomic
/// staging. Refuses Arabic-managed filenames with [`ErrorKind::PermissionDenied`].
/// Existing copies (enabled or disabled) require `overwrite = true` and are
/// moved non-destructively to `mods\removed\`.
pub fn add(dir: &Path, source: &Path, overwrite: bool) -> io::Result<PathBuf> {
    check_writable(dir)?;
    let name = source.file_name().and_then(OsStr::to_str).ok_or_else(|| {
        fail(
            ErrorKind::InvalidInput,
            format!("{} is not a mod file", source.display()),
        )
    })?;
    check_editable_name(name)?;
    if !source.is_file() {
        return Err(fail(
            ErrorKind::NotFound,
            format!("{} is not a file", source.display()),
        ));
    }
    let disabled = dir.join(DISABLED_DIR);
    let existing: Vec<PathBuf> = [find(dir, name)?, find(&disabled, name)?]
        .into_iter()
        .flatten()
        .collect();
    if existing
        .iter()
        .any(|installed| same_file(installed, source))
    {
        return Err(fail(
            ErrorKind::InvalidInput,
            format!("{name} is that file already; use enable or disable"),
        ));
    }
    if !existing.is_empty() && !overwrite {
        return Err(fail(
            ErrorKind::AlreadyExists,
            format!("{name} is already installed"),
        ));
    }
    fs::create_dir_all(dir)?;
    let part = dir.join(format!("{name}.part"));
    let target = dir.join(name);
    check_not_link(&part)?;
    check_not_link(&target)?;
    let copied = fs::copy(source, &part)
        .and_then(|_| {
            existing
                .iter()
                .try_for_each(|old| move_to_removed(dir, old))
        })
        .and_then(|()| fs::rename(&part, &target));
    if let Err(error) = copied {
        let _ = fs::remove_file(&part);
        return Err(error);
    }
    Ok(target)
}

/// Removes a user mod by moving all active/disabled copies to `mods\removed\`.
/// Refuses Arabic-managed filenames with [`ErrorKind::PermissionDenied`].
pub fn remove(dir: &Path, name: &str) -> io::Result<()> {
    check_writable(dir)?;
    check_editable_name(name)?;
    let found: Vec<PathBuf> = [find(dir, name)?, find(&dir.join(DISABLED_DIR), name)?]
        .into_iter()
        .flatten()
        .collect();
    if found.is_empty() {
        return Err(not_found(name));
    }
    found.iter().try_for_each(|path| move_to_removed(dir, path))?;
    remove_package_companions(dir, name);
    Ok(())
}

/// Moves an enabled user mod to `position` (1-based; clamped to the end) and
/// atomically updates `load-order.txt`. Refuses Arabic-managed filenames with
/// [`ErrorKind::PermissionDenied`].
pub fn set_position(dir: &Path, name: &str, position: usize) -> io::Result<()> {
    check_writable(dir)?;
    check_editable_name(name)?;
    if position == 0 {
        return Err(fail(ErrorKind::InvalidInput, "positions start at 1".into()));
    }
    let text = order_text(dir)?;
    let old_order: Vec<String> = parse_order(&text)
        .into_iter()
        .filter(|item| !is_arabic_managed(item))
        .collect();
    let mut files = mod_files(dir)?;
    apply_order(&old_order, &mut files);
    let mut names: Vec<String> = files.iter().map(|path| file_name(path)).collect();
    let from = names
        .iter()
        .position(|n| same_name(n, name))
        .ok_or_else(|| fail(ErrorKind::NotFound, format!("{name} is not an enabled mod")))?;
    let moved = names.remove(from);
    if moved.starts_with('#') || moved != moved.trim() {
        return Err(fail(
            ErrorKind::InvalidInput,
            format!("{moved}: a name starting with # or a space cannot be listed; rename it"),
        ));
    }
    names.insert((position - 1).min(names.len()), moved);

    let mut previous: Option<usize> = None;
    for old in old_order {
        match names.iter().position(|n| same_name(n, &old)) {
            Some(index) => previous = Some(index),
            None => {
                let index = previous.map_or(0, |i| i + 1);
                names.insert(index, old);
                previous = Some(index);
            }
        }
    }

    let mut lines: Vec<&str> = text
        .trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with('#'))
        .collect();
    if lines.is_empty() {
        lines.push(ORDER_HEADER);
    }
    lines.extend(names.iter().map(String::as_str));

    let order_path = dir.join(ORDER_FILE);
    let part = dir.join(format!("{ORDER_FILE}.part"));
    check_not_link(&order_path)?;
    check_not_link(&part)?;
    if let Err(error) = fs::write(&part, lines.join("\r\n") + "\r\n")
        .and_then(|()| fs::rename(&part, &order_path))
    {
        let _ = fs::remove_file(&part);
        return Err(error);
    }
    Ok(())
}

/// Alias for [`set_position`].
pub fn set_order(dir: &Path, name: &str, position: usize) -> io::Result<()> {
    set_position(dir, name, position)
}

/// Turns all third-party user mods off or back on via `mods\all-off.txt`.
/// Does not affect active Arabic localization.
pub fn set_all_off(dir: &Path, off: bool) -> io::Result<()> {
    check_writable(dir)?;
    let marker = dir.join(OFF_MARKER);
    check_not_link(&marker)?;
    if off {
        fs::create_dir_all(dir)?;
        let part = dir.join(format!("{OFF_MARKER}.part"));
        check_not_link(&part)?;
        if let Err(error) =
            fs::write(&part, OFF_TEXT).and_then(|()| fs::rename(&part, &marker))
        {
            let _ = fs::remove_file(&part);
            return Err(error);
        }
        Ok(())
    } else {
        match fs::remove_file(marker) {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }
}

pub fn is_all_off(dir: &Path) -> bool {
    dir.join(OFF_MARKER).exists()
}

fn fail(kind: ErrorKind, message: String) -> io::Error {
    io::Error::new(kind, message)
}

fn not_found(name: &str) -> io::Error {
    fail(ErrorKind::NotFound, format!("there is no mod named {name}"))
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn same_name(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// Validates a normalized relative path inside a `.zip` mod package against Zip-Slip,
/// Windows reserved device names, Arabic localization files, and mod-manager directories.
pub fn validate_archive_rel_path(rel: &str) -> io::Result<PathBuf> {
    if rel.is_empty() || rel.contains('\0') || rel.starts_with(['/', '\\']) {
        return Err(fail(ErrorKind::InvalidInput, format!("unsafe archive entry: {rel}")));
    }
    let mut out = PathBuf::new();
    for (idx, part) in rel.split(['/', '\\']).enumerate() {
        if part.is_empty() || part == "." || part == ".." || part.contains(':') {
            return Err(fail(
                ErrorKind::InvalidInput,
                format!("unsafe archive path component: {rel}"),
            ));
        }
        if part.ends_with([' ', '.'])
            || part
                .chars()
                .any(|c| c < ' ' || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'))
            || windows_reserved(part)
        {
            return Err(fail(
                ErrorKind::InvalidInput,
                format!("invalid Windows name in archive: {rel}"),
            ));
        }
        if idx == 0 {
            let reserved_top = is_arabic_data_dir(part)
                || is_arabic_managed(part)
                || part.eq_ignore_ascii_case(DISABLED_DIR)
                || part.eq_ignore_ascii_case(REMOVED_DIR)
                || part.eq_ignore_ascii_case(MANIFESTS_DIR)
                || part.eq_ignore_ascii_case(ORDER_FILE)
                || part.eq_ignore_ascii_case(OFF_MARKER);
            if reserved_top {
                return Err(fail(
                    ErrorKind::PermissionDenied,
                    format!("{part} is reserved and cannot be overwritten by a mod archive"),
                ));
            }
        }
        out.push(part);
    }
    Ok(out)
}

fn remove_package_companions(dir: &Path, mod_name: &str) {
    let manifest = dir
        .join(MANIFESTS_DIR)
        .join(format!("{}.txt", mod_name.to_ascii_lowercase()));
    let Ok(raw) = fs::read_to_string(&manifest) else {
        return;
    };
    for rel in raw.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Ok(clean) = validate_archive_rel_path(rel) {
            let target = dir.join(&clean);
            if target.is_file() && check_not_link(&target).is_ok() {
                let _ = move_to_removed(dir, &target);
            }
        }
    }
    let _ = fs::remove_file(&manifest);
}

/// Validates that `name` is a bare `.dll`/`.asi` filename, not a Windows DOS
/// reserved device name, and not reserved for Arabic localization.
fn check_editable_name(name: &str) -> io::Result<()> {
    let path = Path::new(name);
    let has_bad_chars = name.chars().any(|c| {
        c < ' ' || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
    });
    let bare = !has_bad_chars && path.file_name() == Some(OsStr::new(name));
    if !bare || windows_reserved(name) {
        return Err(fail(
            ErrorKind::InvalidInput,
            format!("{name} is not a mod file name (a .dll or .asi file, without folders)"),
        ));
    }
    if is_arabic_managed(name) {
        return Err(fail(
            ErrorKind::PermissionDenied,
            format!(
                "{name} is managed by Arabic localization and cannot be modified by the mod manager"
            ),
        ));
    }
    if mod_kind(path).is_some() {
        Ok(())
    } else {
        Err(fail(
            ErrorKind::InvalidInput,
            format!("{name} is not a mod file name (a .dll or .asi file, without folders)"),
        ))
    }
}

/// Returns `true` for names Windows reserves for devices (`CON`, `PRN`, `AUX`,
/// `NUL`, `CONIN$`, `CONOUT$`, `COM0`–`COM9`, `LPT0`–`LPT9`, superscripts `¹²³`,
/// or names ending in a dot or space).
fn windows_reserved(name: &str) -> bool {
    if name.ends_with(['.', ' ']) {
        return true;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    let numbered = |prefix: &str| {
        stem.strip_prefix(prefix).is_some_and(|digit| {
            let mut chars = digit.chars();
            matches!(
                (chars.next(), chars.next()),
                (Some('0'..='9' | '\u{b9}' | '\u{b2}' | '\u{b3}'), None)
            )
        })
    };
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || numbered("COM")
        || numbered("LPT")
}

/// Finds the user mod file in `folder` matching `name` case-insensitively.
fn find(folder: &Path, name: &str) -> io::Result<Option<PathBuf>> {
    Ok(mod_files(folder)?
        .into_iter()
        .find(|path| same_name(&file_name(path), name)))
}

fn same_file(a: &Path, b: &Path) -> bool {
    matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}

/// Moves `file` into `mods\removed\` without overwriting earlier removals,
/// numbering duplicates as `<stem> (2).<ext>`, `<stem> (3).<ext>`, etc.
fn move_to_removed(dir: &Path, file: &Path) -> io::Result<()> {
    let removed = dir.join(REMOVED_DIR);
    fs::create_dir_all(&removed)?;
    let stem = file.file_stem().unwrap_or_default().to_string_lossy();
    let ext = file.extension().unwrap_or_default().to_string_lossy();
    let mut target = removed.join(file_name(file));
    let mut number = 2;
    while target.symlink_metadata().is_ok() {
        target = removed.join(format!("{stem} ({number}).{ext}"));
        number += 1;
    }
    check_not_link(&target)?;
    fs::rename(file, target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Temp(PathBuf);

    impl Temp {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("larp-modman-{}-{id}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Temp(path)
        }

        fn mods(&self) -> PathBuf {
            self.0.join("mods")
        }

        fn file(&self, relative: &str, text: &str) -> PathBuf {
            let path = self.0.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            path
        }

        fn read(&self, relative: &str) -> String {
            fs::read_to_string(self.0.join(relative)).unwrap()
        }

        fn has(&self, relative: &str) -> bool {
            self.0.join(relative).exists()
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn names(dir: &Path) -> Vec<(String, Option<usize>, Option<ManagedOwner>)> {
        list(dir)
            .unwrap()
            .into_iter()
            .map(|m| (m.name, m.position, m.managed_by))
            .collect()
    }

    fn on(name: &str, position: usize) -> (String, Option<usize>, Option<ManagedOwner>) {
        (name.into(), Some(position), None)
    }

    fn off(name: &str) -> (String, Option<usize>, Option<ManagedOwner>) {
        (name.into(), None, None)
    }

    fn arabic(name: &str) -> (String, Option<usize>, Option<ManagedOwner>) {
        (name.into(), None, Some(ManagedOwner::ArabicLocalization))
    }

    fn kind<T: std::fmt::Debug>(result: io::Result<T>) -> ErrorKind {
        result.unwrap_err().kind()
    }

    #[test]
    fn no_mods_folder_is_empty_and_stays_absent() {
        let temp = Temp::new();
        let dir = temp.mods();

        assert_eq!(list(&dir).unwrap(), Vec::new());
        assert!(mod_files(&dir).unwrap().is_empty());
        assert!(read_order(&dir).is_empty());
        assert!(!is_all_off(&dir));
        set_all_off(&dir, false).unwrap();
        assert_eq!(kind(disable(&dir, "a.dll")), ErrorKind::NotFound);
        assert_eq!(kind(remove(&dir, "a.dll")), ErrorKind::NotFound);
        assert_eq!(kind(set_order(&dir, "a.dll", 1)), ErrorKind::NotFound);
        assert!(!dir.exists());
    }

    #[test]
    fn lists_only_mods_with_kind_size_and_position() {
        let temp = Temp::new();
        temp.file("mods/b.asi", "12345");
        temp.file("mods/a.DLL", "1");
        temp.file("mods/readme.txt", "no");
        temp.file("mods/removed/old.dll", "no");
        temp.file("mods/sub/deep.dll", "no");
        temp.file("mods/arabic_data/ar_strings_packed.bin", "ar");
        temp.file("mods/arabic_data/nested.dll", "ignore");
        temp.file("mods/disabled/c.dll", "123");
        let mods = list(&temp.mods()).unwrap();
        let summary: Vec<_> = mods
            .iter()
            .map(|m| (m.name.as_str(), m.kind, m.size, m.enabled, m.position, m.managed_by))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("a.DLL", ModKind::Dll, 1, true, Some(1), None),
                ("b.asi", ModKind::Asi, 5, true, Some(2), None),
                ("c.dll", ModKind::Dll, 3, false, None, None),
            ]
        );
        assert_eq!(mods[2].path, temp.mods().join("disabled").join("c.dll"));
        assert_eq!(mod_files(&temp.mods()).unwrap().len(), 2);
    }

    #[test]
    fn arabic_managed_files_are_readonly_and_protected() {
        let temp = Temp::new();
        let dir = temp.mods();
        temp.file("mods/arabic_data/gta6_arabic.dll.bin", "payload");
        temp.file("mods/gta6_arabic_fr.dll", "arabic-dll");
        temp.file("mods/gta6_arabic_fr.ini", "[arabic]\nfont=ibm_plex\n");
        temp.file("mods/b.dll", "user-b");
        temp.file("mods/a.asi", "user-a");

        assert_eq!(
            names(&dir),
            vec![arabic("gta6_arabic_fr.dll"), on("a.asi", 1), on("b.dll", 2)]
        );
        assert_eq!(resolve_load_order(&dir).unwrap().len(), 2);

        for protected in [
            "gta6_arabic_fr.dll",
            "GTA6_ARABIC_FR.DLL",
            "gta6_arabic_subs.dll",
            "gta6_arabic_fr.ini",
            "GTA6_ARABIC_SUBS.INI",
        ] {
            assert!(is_arabic_managed(protected), "{protected}");
            assert_eq!(kind(enable(&dir, protected)), ErrorKind::PermissionDenied, "enable {protected}");
            assert_eq!(kind(disable(&dir, protected)), ErrorKind::PermissionDenied, "disable {protected}");
            assert_eq!(kind(remove(&dir, protected)), ErrorKind::PermissionDenied, "remove {protected}");
            assert_eq!(kind(set_order(&dir, protected, 1)), ErrorKind::PermissionDenied, "order {protected}");
            let fake_source = temp.file(&format!("downloads/{protected}"), "spoof");
            assert_eq!(kind(add(&dir, &fake_source, true)), ErrorKind::PermissionDenied, "add {protected}");
        }

        // Verify Arabic files remained completely intact.
        assert_eq!(temp.read("mods/gta6_arabic_fr.dll"), "arabic-dll");
        assert_eq!(temp.read("mods/gta6_arabic_fr.ini"), "[arabic]\nfont=ibm_plex\n");
        assert_eq!(temp.read("mods/arabic_data/gta6_arabic.dll.bin"), "payload");
        assert!(!temp.has("mods/disabled/gta6_arabic_fr.dll"));
        assert!(!temp.has("mods/removed/gta6_arabic_fr.dll"));
    }

    #[test]
    fn parses_load_order_edge_cases() {
        let text = "\u{feff}# comment\r\n\r\n  b.dll  \r\n\t\nA.asi\n  # indented comment\nB.DLL\n\
                    name # not a comment.dll\nmissing.dll";
        assert_eq!(
            parse_order(text),
            ["b.dll", "A.asi", "name # not a comment.dll", "missing.dll"]
        );
        assert!(parse_order("").is_empty());
        assert!(parse_order("\n# only\n\n").is_empty());
    }

    #[test]
    fn orders_listed_first_then_the_rest_by_name() {
        let mut files: Vec<PathBuf> = ["m/d.dll", "m/a.dll", "m/C.dll", "m/b.dll"]
            .map(Into::into)
            .into();
        let mut today = files.clone();
        today.sort();
        apply_order(&[], &mut files);
        assert_eq!(files, today);
        apply_order(
            &parse_order("ghost.dll\nD.DLL\n#a.dll\nb.dll\nd.dll\n"),
            &mut files,
        );
        let expected: Vec<PathBuf> = ["m/d.dll", "m/b.dll", "m/C.dll", "m/a.dll"]
            .map(Into::into)
            .into();
        assert_eq!(files, expected);
    }

    #[test]
    fn disables_and_enables_by_moving() {
        let temp = Temp::new();
        let dir = temp.mods();
        temp.file("mods/Menu.dll", "menu");
        disable(&dir, "menu.DLL").unwrap();
        assert!(!temp.has("mods/Menu.dll"));
        assert_eq!(temp.read("mods/disabled/Menu.dll"), "menu");
        assert_eq!(names(&dir), [off("Menu.dll")]);
        disable(&dir, "menu.dll").unwrap();
        enable(&dir, "menu.dll").unwrap();
        enable(&dir, "menu.dll").unwrap();
        assert_eq!(temp.read("mods/Menu.dll"), "menu");
        assert_eq!(kind(enable(&dir, "other.dll")), ErrorKind::NotFound);
    }

    #[test]
    fn never_overwrites_the_other_copy_when_toggling() {
        let temp = Temp::new();
        let dir = temp.mods();
        temp.file("mods/a.dll", "new");
        temp.file("mods/disabled/a.dll", "old");
        assert_eq!(kind(disable(&dir, "a.dll")), ErrorKind::AlreadyExists);
        assert_eq!(kind(enable(&dir, "a.dll")), ErrorKind::AlreadyExists);
        assert_eq!(temp.read("mods/a.dll"), "new");
        assert_eq!(temp.read("mods/disabled/a.dll"), "old");
    }

    #[test]
    fn refuses_names_that_leave_the_mods_folder_or_hit_dos_devices() {
        let temp = Temp::new();
        let dir = temp.mods();
        temp.file("mods/a.dll", "a");
        temp.file("outside.dll", "keep");
        for name in [
            "../outside.dll",
            "..\\outside.dll",
            "disabled/a.dll",
            "C:a.dll",
            "a.txt",
            "..",
            "",
            "CON.dll",
            "nul.dll",
            "aux.asi",
            "Prn.dll",
            "com0.dll",
            "com1.dll",
            "LPT0.asi",
            "LPT9.asi",
            "com\u{b9}.dll",
            "lpt\u{b2}.dll",
            "com\u{b3}.asi",
            "con.foo.dll",
            "conin$.dll",
            "conout$.asi",
            "a.dll.",
            "a.dll ",
        ] {
            assert_eq!(kind(remove(&dir, name)), ErrorKind::InvalidInput, "{name}");
            assert_eq!(kind(disable(&dir, name)), ErrorKind::InvalidInput, "{name}");
            assert_eq!(kind(set_order(&dir, name, 1)), ErrorKind::InvalidInput, "{name}");
        }
        let outside = temp.0.join("outside.dll");
        assert_eq!(kind(remove(&dir, outside.to_str().unwrap())), ErrorKind::InvalidInput);
        assert_eq!(temp.read("outside.dll"), "keep");
    }

    #[test]
    fn adds_a_copy_and_creates_the_folder() {
        let temp = Temp::new();
        let dir = temp.mods();
        let source = temp.file("downloads/new.asi", "one");
        assert_eq!(add(&dir, &source, false).unwrap(), dir.join("new.asi"));
        assert_eq!(temp.read("mods/new.asi"), "one");
        assert_eq!(temp.read("downloads/new.asi"), "one");
        assert!(!temp.has("mods/new.asi.part"));
    }

    #[test]
    fn add_refuses_other_files() {
        let temp = Temp::new();
        let dir = temp.mods();
        let text = temp.file("downloads/readme.txt", "x");
        assert_eq!(kind(add(&dir, &text, true)), ErrorKind::InvalidInput);
        assert_eq!(kind(add(&dir, &temp.0.join("downloads/gone.dll"), true)), ErrorKind::NotFound);
        fs::create_dir_all(temp.0.join("downloads/folder.dll")).unwrap();
        assert_eq!(kind(add(&dir, &temp.0.join("downloads/folder.dll"), true)), ErrorKind::NotFound);
        assert!(!dir.exists());
    }

    #[test]
    fn add_replaces_only_when_asked_and_keeps_the_old_file() {
        let temp = Temp::new();
        let dir = temp.mods();
        temp.file("mods/disabled/x.dll", "old");
        let source = temp.file("downloads/X.dll", "new");
        assert_eq!(kind(add(&dir, &source, false)), ErrorKind::AlreadyExists);
        assert_eq!(temp.read("mods/disabled/x.dll"), "old");
        add(&dir, &source, true).unwrap();
        assert_eq!(temp.read("mods/X.dll"), "new");
        assert!(!temp.has("mods/disabled/x.dll"));
        assert_eq!(temp.read("mods/removed/x.dll"), "old");
    }

    #[test]
    fn add_refuses_the_installed_file_itself() {
        let temp = Temp::new();
        let dir = temp.mods();
        let installed = temp.file("mods/a.dll", "a");
        assert_eq!(kind(add(&dir, &installed, true)), ErrorKind::InvalidInput);
        assert_eq!(temp.read("mods/a.dll"), "a");
    }

    #[test]
    fn removes_into_removed_without_replacing_earlier_removals() {
        let temp = Temp::new();
        let dir = temp.mods();
        temp.file("mods/a.dll", "first");
        remove(&dir, "a.dll").unwrap();
        temp.file("mods/a.dll", "second");
        temp.file("mods/disabled/a.dll", "third");
        remove(&dir, "A.dll").unwrap();
        assert!(list(&dir).unwrap().is_empty());
        assert_eq!(temp.read("mods/removed/a.dll"), "first");
        assert_eq!(temp.read("mods/removed/a (2).dll"), "second");
        assert_eq!(temp.read("mods/removed/a (3).dll"), "third");
        assert_eq!(kind(remove(&dir, "a.dll")), ErrorKind::NotFound);
    }

    #[test]
    fn moves_a_mod_in_the_load_order() {
        let temp = Temp::new();
        let dir = temp.mods();
        for name in ["a.dll", "b.dll", "c.asi"] {
            temp.file(&format!("mods/{name}"), name);
        }
        set_order(&dir, "c.asi", 1).unwrap();
        assert_eq!(names(&dir), [on("c.asi", 1), on("a.dll", 2), on("b.dll", 3)]);
        set_order(&dir, "C.ASI", 99).unwrap();
        assert_eq!(names(&dir), [on("a.dll", 1), on("b.dll", 2), on("c.asi", 3)]);
        set_order(&dir, "b.dll", 1).unwrap();
        assert_eq!(names(&dir), [on("b.dll", 1), on("a.dll", 2), on("c.asi", 3)]);
        assert_eq!(
            temp.read("mods/load-order.txt"),
            format!("{ORDER_HEADER}\r\nb.dll\r\na.dll\r\nc.asi\r\n")
        );
        assert!(!temp.has("mods/load-order.txt.part"));
        assert_eq!(kind(set_order(&dir, "b.dll", 0)), ErrorKind::InvalidInput);
        assert_eq!(kind(set_order(&dir, "z.dll", 1)), ErrorKind::NotFound);
    }

    #[test]
    fn reordering_keeps_comments_and_names_of_absent_mods() {
        let temp = Temp::new();
        let dir = temp.mods();
        temp.file("mods/a.dll", "a");
        temp.file("mods/b.dll", "b");
        temp.file("mods/disabled/off.dll", "off");
        temp.file(
            "mods/load-order.txt",
            "first-gone.dll\n# mine\na.dll\noff.dll\nb.dll\n",
        );
        set_order(&dir, "b.dll", 1).unwrap();
        assert_eq!(
            temp.read("mods/load-order.txt"),
            "# mine\r\nfirst-gone.dll\r\nb.dll\r\na.dll\r\noff.dll\r\n"
        );
        enable(&dir, "off.dll").unwrap();
        assert_eq!(names(&dir), [on("b.dll", 1), on("a.dll", 2), on("off.dll", 3)]);
    }

    #[test]
    fn all_off_is_a_marker_beside_the_disabled_folder() {
        let temp = Temp::new();
        let dir = temp.mods();
        set_all_off(&dir, true).unwrap();
        assert!(is_all_off(&dir));
        assert!(!temp.has("mods/all-off.txt.part"));
        temp.file("mods/a.dll", "a");
        disable(&dir, "a.dll").unwrap();
        assert!(dir.join(DISABLED_DIR).is_dir());
        set_all_off(&dir, true).unwrap();
        set_all_off(&dir, false).unwrap();
        set_all_off(&dir, false).unwrap();
        assert!(!is_all_off(&dir));
        assert_eq!(names(&dir), [off("a.dll")]);
    }

    #[test]
    fn nothing_is_written_inside_the_game_folder_exe_or_microsoft_config() {
        for marker in [GAME_EXE, GAME_CONFIG] {
            let temp = Temp::new();
            let dir = temp.mods();
            temp.file("mods/a.dll", "a");
            let source = temp.file("downloads/b.dll", "b");
            temp.file(marker, "");
            assert_eq!(game_folder_of(&dir), Some(temp.0.clone()), "{marker}");
            let refused = [
                disable(&dir, "a.dll"),
                add(&dir, &source, false).map(|_| ()),
                remove(&dir, "a.dll"),
                set_order(&dir, "a.dll", 1),
                set_all_off(&dir, true),
            ];
            for result in refused {
                assert_eq!(result.unwrap_err().kind(), ErrorKind::PermissionDenied, "{marker}");
            }
            assert_eq!(list(&dir).unwrap().len(), 1);
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        }
    }

    #[test]
    fn ordinary_names_close_to_devices_are_accepted() {
        for name in ["console.dll", "com10.dll", "lpt.asi", "nullify.dll", "a.con.dll"] {
            assert!(check_editable_name(name).is_ok(), "{name}");
        }
    }

    fn junction(link: &Path, target: &Path) -> bool {
        fs::create_dir_all(target).unwrap();
        if let Some(parent) = link.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        std::process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(link)
            .arg(target)
            .output()
            .is_ok_and(|out| out.status.success())
            && link.is_dir()
    }

    fn assert_all_refused(dir: &Path, source: &Path) {
        let refused = [
            disable(dir, "a.dll"),
            add(dir, source, false).map(|_| ()),
            remove(dir, "a.dll"),
            set_order(dir, "a.dll", 1),
            set_all_off(dir, true),
        ];
        for result in refused {
            assert_eq!(result.unwrap_err().kind(), ErrorKind::PermissionDenied);
        }
    }

    #[test]
    fn a_junction_into_the_game_folder_is_refused() {
        let temp = Temp::new();
        let game = temp.0.join("game");
        temp.file("game/MicrosoftGame.config", "<Game/>");
        let dir = temp.mods();
        if !junction(&dir, &game.join("mods")) {
            eprintln!("junctions unavailable: test skipped");
            return;
        }
        temp.file("mods/a.dll", "a");
        let source = temp.file("downloads/b.dll", "b");
        assert_eq!(game_folder_of(&dir), None);
        assert_all_refused(&dir, &source);
        assert_eq!(fs::read_dir(game.join("mods")).unwrap().count(), 1);
    }

    #[test]
    fn junctioned_disabled_or_removed_folders_into_the_game_folder_are_refused() {
        for sub in [DISABLED_DIR, REMOVED_DIR] {
            let temp = Temp::new();
            let game = temp.0.join("game");
            temp.file("game/game_scarlett_master.exe", "");
            let dir = temp.mods();
            temp.file("mods/a.dll", "a");
            if !junction(&dir.join(sub), &game.join("inner")) {
                eprintln!("junctions unavailable: test skipped");
                return;
            }
            let source = temp.file("downloads/b.dll", "b");
            assert_all_refused(&dir, &source);
            assert!(temp.has("mods/a.dll"), "{sub}");
            assert_eq!(fs::read_dir(game.join("inner")).unwrap().count(), 0, "{sub}");
        }
    }

    #[test]
    fn a_junction_elsewhere_is_still_allowed() {
        let temp = Temp::new();
        let dir = temp.mods();
        if !junction(&dir, &temp.0.join("elsewhere")) {
            eprintln!("junctions unavailable: test skipped");
            return;
        }
        temp.file("mods/a.dll", "a");
        disable(&dir, "a.dll").unwrap();
        assert!(temp.has("elsewhere/disabled/a.dll"));
    }

    #[test]
    fn file_junction_or_reparse_target_refuses_writes() {
        let temp = Temp::new();
        let dir = temp.mods();
        let outside = temp.0.join("outside_target");
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(&dir).unwrap();
        let part_link = dir.join("b.dll.part");
        if !junction(&part_link, &outside) {
            eprintln!("junctions unavailable: test skipped");
            return;
        }
        let source = temp.file("downloads/b.dll", "b");
        assert_eq!(kind(add(&dir, &source, false)), ErrorKind::PermissionDenied);
    }

    #[test]
    fn validate_archive_rel_path_rejects_traversal_and_reserved_paths() {
        for bad in [
            "",
            "/abs.dll",
            "../evil.dll",
            "sub/../../evil.dll",
            "C:evil.dll",
            "CON.dll",
            "arabic_data/ar_strings_packed.bin",
            "gta6_arabic_fr.dll",
            "disabled/x.dll",
            "removed/x.dll",
            ".manifests/x.txt",
            "load-order.txt",
            "all-off.txt",
            ".manifests /x.txt",
            "disabled /x.dll",
            "arabic_data /x.bin",
            "load-order.txt ",
            "foo.dll.",
        ] {
            assert!(validate_archive_rel_path(bad).is_err(), "expected err for {bad}");
        }
        assert_eq!(
            validate_archive_rel_path("catalog/vehicles/car.png").unwrap(),
            Path::new("catalog").join("vehicles").join("car.png")
        );
    }

    #[test]
    fn remove_cleans_up_tracked_zip_companions() {
        let temp = Temp::new();
        let dir = temp.mods();
        temp.file("mods/phonemod-v6.dll", "dll");
        temp.file("mods/pandamart.ini", "[pm]");
        temp.file("mods/catalog/vehicles/car.png", "png");
        temp.file("mods/.manifests/phonemod-v6.dll.txt", "pandamart.ini\r\ncatalog/vehicles/car.png\r\n");

        remove(&dir, "phonemod-v6.dll").unwrap();
        assert!(!temp.has("mods/phonemod-v6.dll"));
        assert!(!temp.has("mods/pandamart.ini"));
        assert!(!temp.has("mods/catalog/vehicles/car.png"));
        assert!(temp.has("mods/removed/phonemod-v6.dll"));
        assert!(temp.has("mods/removed/pandamart.ini"));
        assert!(temp.has("mods/removed/car.png"));
    }
}
