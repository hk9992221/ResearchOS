//! Workspace layout on disk: the marker file, the project registry, internal
//! paths, and the structural scan.
//!
//! Mirrors `packages/core/src/workspace/{marker,index,scan}.ts` and
//! `packages/core/src/paths.ts`. Everything here is either a pure read or a
//! validation; only [`write_marker`] writes, and only an explicit workspace
//! creation may call it.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde_json::{Map, Value};

use super::clock;
use super::{DatabaseKind, StorageCode, StorageError};

pub const MARKER_NAME: &str = ".researchos";
pub const MARKER_APP: &str = "researchos";
pub const MARKER_SCHEMA_VERSION: i64 = 1;
pub const GLOBAL_DB_NAME: &str = "global.db";
pub const PROJECT_DB_NAME: &str = "project.db";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkerState {
    Present,
    Missing,
    Invalid,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Marker {
    pub app: String,
    pub schema_version: i64,
    pub created_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarkerRead {
    pub state: MarkerState,
    pub marker: Option<Marker>,
}

pub fn marker_path(root: &Path) -> PathBuf {
    root.join(MARKER_NAME)
}

/// Reads the marker without touching it.
///
/// `Missing` and `Invalid` are answers, not errors: the caller decides whether
/// the state blocks. An unreadable marker (permissions, a directory in its
/// place) is the one failure, because it cannot be classified at all.
pub fn read_marker(root: &Path) -> Result<MarkerRead, StorageError> {
    let path = marker_path(root);
    ensure_inside(root, &path)?;
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok(MarkerRead {
                state: MarkerState::Missing,
                marker: None,
            })
        }
        Err(error) => {
            return Err(StorageError::new(
                StorageCode::WorkspaceCorrupt,
                format!("cannot read workspace marker: {error}"),
            ))
        }
    };
    Ok(match parse_marker(&bytes) {
        Some(marker) => MarkerRead {
            state: MarkerState::Present,
            marker: Some(marker),
        },
        None => MarkerRead {
            state: MarkerState::Invalid,
            marker: None,
        },
    })
}

fn parse_marker(bytes: &[u8]) -> Option<Marker> {
    let value: Value = serde_json::from_slice(bytes).ok()?;
    let object = value.as_object()?;
    let app = object.get("app")?.as_str()?;
    if app != MARKER_APP {
        return None;
    }
    let schema_version = object.get("schema_version")?.as_i64()?;
    if schema_version != MARKER_SCHEMA_VERSION {
        return None;
    }
    let created_at = object.get("created_at")?.as_str()?;
    clock::parse_timestamp(created_at)?;
    Some(Marker {
        app: app.to_string(),
        schema_version,
        created_at: created_at.to_string(),
    })
}

/// Writes the marker for a workspace this build is creating. Opening an
/// existing workspace never calls this.
pub fn write_marker(root: &Path) -> Result<Marker, StorageError> {
    let marker = Marker {
        app: MARKER_APP.to_string(),
        schema_version: MARKER_SCHEMA_VERSION,
        created_at: clock::format_timestamp(clock::now_ms()),
    };
    fs::create_dir_all(root).map_err(|error| {
        StorageError::new(
            StorageCode::Internal,
            format!("cannot create workspace root: {error}"),
        )
    })?;
    let body = format!(
        "{{\n  \"app\": \"{}\",\n  \"schema_version\": {},\n  \"created_at\": \"{}\"\n}}\n",
        marker.app, marker.schema_version, marker.created_at
    );
    let path = marker_path(root);
    fs::write(&path, body).map_err(|error| {
        StorageError::new(
            StorageCode::Internal,
            format!("cannot write workspace marker {}: {error}", path.display()),
        )
    })?;
    Ok(marker)
}

/// True when the directory holds nothing but OS droppings, the condition an
/// explicit create requires.
pub fn is_dir_empty(root: &Path) -> Result<bool, StorageError> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(true),
        Err(error) => {
            return Err(StorageError::new(
                StorageCode::Internal,
                format!("cannot list {}: {error}", root.display()),
            ))
        }
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name == ".DS_Store" || name == "desktop.ini" {
            continue;
        }
        return Ok(false);
    }
    Ok(true)
}

/// Absolute, canonical root with the Windows verbatim prefix removed, so the
/// paths are the ones the user sees and the ones `project.db` stores.
pub fn normalize_root(root: &Path) -> Result<PathBuf, StorageError> {
    let canonical = fs::canonicalize(root).map_err(|error| {
        StorageError::new(
            StorageCode::WorkspaceCorrupt,
            format!("workspace root {} is not usable: {error}", root.display()),
        )
    })?;
    let text = canonical.to_string_lossy();
    let stripped = if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        text.to_string()
    };
    Ok(PathBuf::from(stripped))
}

pub fn global_db(root: &Path) -> PathBuf {
    root.join(GLOBAL_DB_NAME)
}

pub fn project_dir(root: &Path, project_id: &str) -> PathBuf {
    root.join("projects").join(project_id)
}

pub fn project_db(root: &Path, project_id: &str) -> PathBuf {
    project_dir(root, project_id).join(PROJECT_DB_NAME)
}

pub fn note_path(root: &Path, project_id: &str, note_id: &str) -> PathBuf {
    project_dir(root, project_id)
        .join("notes")
        .join(format!("{note_id}.md"))
}

/// Lowercase UUIDv7, the only id shape `packages/core/src/ids.ts` accepts.
pub fn is_valid_id(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (index, byte) in bytes.iter().enumerate() {
        match index {
            8 | 13 | 18 | 23 => {
                if *byte != b'-' {
                    return false;
                }
            }
            14 => {
                if *byte != b'7' {
                    return false;
                }
            }
            19 => {
                if !matches!(*byte, b'8' | b'9' | b'a' | b'b') {
                    return false;
                }
            }
            _ => {
                if !byte.is_ascii_digit() && !(b'a'..=b'f').contains(byte) {
                    return false;
                }
            }
        }
    }
    true
}

/// One `projects` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectRow {
    pub id: String,
    pub name: String,
    pub status: String,
    pub created_at: String,
}

/// Registered projects in the order the desktop list uses:
/// `created_at DESC, id`, active only unless asked otherwise.
pub fn registered_projects(
    conn: &Connection,
    include_archived: bool,
) -> Result<Vec<ProjectRow>, StorageError> {
    let sql = if include_archived {
        "SELECT id, name, status, created_at FROM projects ORDER BY created_at DESC, id"
    } else {
        "SELECT id, name, status, created_at FROM projects WHERE status = 'active' ORDER BY created_at DESC, id"
    };
    let mut statement = conn.prepare(sql).map_err(|error| {
        StorageError::new(
            StorageCode::WorkspaceCorrupt,
            format!("cannot read the project registry: {error}"),
        )
    })?;
    let rows = statement
        .query_map([], |row| {
            Ok(ProjectRow {
                id: row.get(0)?,
                name: row.get(1)?,
                status: row.get(2)?,
                created_at: row.get(3)?,
            })
        })
        .map_err(|error| {
            StorageError::new(
                StorageCode::WorkspaceCorrupt,
                format!("cannot read the project registry: {error}"),
            )
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            StorageError::new(
                StorageCode::WorkspaceCorrupt,
                format!("cannot read the project registry: {error}"),
            )
        })?;
    Ok(rows)
}

pub fn project_count(conn: &Connection) -> Result<u32, StorageError> {
    let count: i64 = conn
        .query_row("SELECT count(*) FROM projects", [], |row| row.get(0))
        .map_err(|error| {
            StorageError::new(
                StorageCode::WorkspaceCorrupt,
                format!("cannot count projects: {error}"),
            )
        })?;
    Ok(count.max(0) as u32)
}

/// Project id → display name, `None` when the id is not registered.
pub fn project_name(conn: &Connection, project_id: &str) -> Result<Option<String>, StorageError> {
    let mut statement = conn
        .prepare("SELECT name FROM projects WHERE id = ?1")
        .map_err(|error| {
            StorageError::new(
                StorageCode::WorkspaceCorrupt,
                format!("cannot read the project registry: {error}"),
            )
        })?;
    let mut rows = statement.query([project_id]).map_err(|error| {
        StorageError::new(
            StorageCode::WorkspaceCorrupt,
            format!("cannot read the project registry: {error}"),
        )
    })?;
    match rows.next().map_err(|error| {
        StorageError::new(
            StorageCode::WorkspaceCorrupt,
            format!("cannot read the project registry: {error}"),
        )
    })? {
        Some(row) => Ok(Some(row.get(0).map_err(|error| {
            StorageError::new(
                StorageCode::WorkspaceCorrupt,
                format!("cannot read the project registry: {error}"),
            )
        })?)),
        None => Ok(None),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanEntry {
    pub relative_path: String,
    pub kind: &'static str,
    pub bytes: u64,
    pub modified_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanReport {
    pub root: String,
    pub entries: Vec<ScanEntry>,
    pub total_bytes: u64,
    pub free_bytes: Option<u64>,
    pub db_bytes: u64,
    pub library_bytes: u64,
    pub warnings: Vec<String>,
}

/// Walks the workspace without following symlinks and without writing.
pub fn scan_workspace(root: &Path) -> Result<ScanReport, StorageError> {
    let root = normalize_root(root)?;
    let mut entries = Vec::new();
    let mut warnings = Vec::new();
    let mut total_bytes = 0u64;
    let mut library_bytes = 0u64;
    let mut stack = vec![root.clone()];
    while let Some(directory) = stack.pop() {
        let listing = match fs::read_dir(&directory) {
            Ok(listing) => listing,
            Err(error) => {
                warnings.push(format!(
                    "{}: {error}",
                    relative(&root, &directory).unwrap_or_default()
                ));
                continue;
            }
        };
        let mut children: Vec<PathBuf> = listing.flatten().map(|entry| entry.path()).collect();
        children.sort();
        for child in children {
            let metadata = match fs::symlink_metadata(&child) {
                Ok(metadata) => metadata,
                Err(error) => {
                    warnings.push(format!(
                        "{}: {error}",
                        relative(&root, &child).unwrap_or_default()
                    ));
                    continue;
                }
            };
            let relative_path = relative(&root, &child).unwrap_or_default();
            let file_type = metadata.file_type();
            if is_link(&metadata) {
                warnings.push(format!("symlink not followed: {relative_path}"));
                entries.push(ScanEntry {
                    relative_path,
                    kind: "symlink",
                    bytes: 0,
                    modified_at: None,
                });
            } else if file_type.is_dir() {
                entries.push(ScanEntry {
                    relative_path,
                    kind: "directory",
                    bytes: 0,
                    modified_at: modified_at(&metadata),
                });
                stack.push(child);
            } else {
                let bytes = metadata.len();
                total_bytes += bytes;
                if relative_path == "library" || relative_path.starts_with("library/") {
                    library_bytes += bytes;
                }
                entries.push(ScanEntry {
                    relative_path,
                    kind: "file",
                    bytes,
                    modified_at: modified_at(&metadata),
                });
            }
        }
    }
    entries.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    let db_bytes = sidecar_bytes(&global_db(&root));
    Ok(ScanReport {
        root: root.to_string_lossy().to_string(),
        entries,
        total_bytes,
        // The contract allows null when the volume cannot be queried without a
        // platform-specific call; space exhaustion is still caught when the
        // snapshot write itself fails.
        free_bytes: None,
        db_bytes,
        library_bytes,
        warnings,
    })
}

fn relative(root: &Path, path: &Path) -> Option<String> {
    path.strip_prefix(root)
        .ok()
        .map(|rest| rest.to_string_lossy().replace('\\', "/"))
}

fn modified_at(metadata: &fs::Metadata) -> Option<String> {
    let modified = metadata.modified().ok()?;
    let since_epoch = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(clock::format_timestamp(since_epoch.as_millis() as i64))
}

/// Size of a database plus whichever sidecars exist.
pub fn sidecar_bytes(db: &Path) -> u64 {
    let mut bytes = fs::metadata(db).map(|meta| meta.len()).unwrap_or(0);
    for suffix in ["-wal", "-shm"] {
        let sidecar = PathBuf::from(format!("{}{suffix}", db.to_string_lossy()));
        bytes += fs::metadata(sidecar).map(|meta| meta.len()).unwrap_or(0);
    }
    bytes
}

/// `%AppData%\ResearchOS` on Windows, `~/Library/Application Support/ResearchOS`
/// on macOS, `$XDG_CONFIG_HOME/researchos` elsewhere.
pub fn config_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        return std::env::var_os("APPDATA").map(|base| PathBuf::from(base).join("ResearchOS"));
    }
    if cfg!(target_os = "macos") {
        return std::env::var_os("HOME")
            .map(|home| PathBuf::from(home).join("Library/Application Support/ResearchOS"));
    }
    if let Some(base) = std::env::var_os("XDG_CONFIG_HOME") {
        return Some(PathBuf::from(base).join("researchos"));
    }
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config/researchos"))
}

/// Where rollback points live unless the caller names a directory:
/// `%LocalAppData%\ResearchOS\backups`, `~/Library/Caches/ResearchOS/backups`,
/// `$XDG_CACHE_HOME/researchos/backups`.
pub fn default_snapshot_root() -> Option<PathBuf> {
    if cfg!(windows) {
        return std::env::var_os("LOCALAPPDATA")
            .map(|base| PathBuf::from(base).join("ResearchOS").join("backups"));
    }
    if cfg!(target_os = "macos") {
        return std::env::var_os("HOME")
            .map(|home| PathBuf::from(home).join("Library/Caches/ResearchOS/backups"));
    }
    if let Some(base) = std::env::var_os("XDG_CACHE_HOME") {
        return Some(PathBuf::from(base).join("researchos").join("backups"));
    }
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache/researchos/backups"))
}

/// Rollback points for one workspace: `base/workspaces/<16 hex>`, keyed by the
/// canonical root. The platform cache is machine-wide, so without this split
/// two workspaces would write same-version rollback points into the same
/// `global/` directory and a restore could pick the wrong one.
pub fn workspace_snapshot_dir(base: &Path, root: &Path) -> PathBuf {
    let digest = super::sha256::hex_digest(root.to_string_lossy().as_bytes());
    base.join("workspaces").join(&digest[..16])
}

/// Reads the legacy `config.json` for diagnostics. Missing is a value, corrupt
/// JSON is reported with the quarantined copy when one exists.
pub struct ConfigReport {
    pub path: String,
    pub exists: bool,
    pub corrupt_backup: Option<String>,
    pub workspace_root: String,
    pub root_reachable: bool,
    pub zotero_data_dir: String,
}

pub fn read_config() -> ConfigReport {
    let directory = config_dir();
    let path = directory
        .as_ref()
        .map(|dir| dir.join("config.json"))
        .unwrap_or_else(|| PathBuf::from("config.json"));
    let mut report = ConfigReport {
        path: path.to_string_lossy().to_string(),
        exists: path.is_file(),
        corrupt_backup: None,
        workspace_root: String::new(),
        root_reachable: false,
        zotero_data_dir: String::new(),
    };
    if !report.exists {
        return report;
    }
    match fs::read(&path).ok().and_then(|bytes| {
        serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|value| value.as_object().cloned())
    }) {
        Some(object) => {
            report.workspace_root = string_field(&object, "workspace_root");
            report.zotero_data_dir = string_field(&object, "zotero_data_dir");
            report.root_reachable =
                !report.workspace_root.is_empty() && Path::new(&report.workspace_root).is_dir();
        }
        None => {
            report.corrupt_backup = latest_corrupt_backup(directory.as_deref());
        }
    }
    report
}

fn string_field(object: &Map<String, Value>, key: &str) -> String {
    object
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn latest_corrupt_backup(directory: Option<&Path>) -> Option<String> {
    let directory = directory?;
    let mut best: Option<(String, String)> = None;
    for entry in fs::read_dir(directory).ok()?.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with("config.json.corrupt-") {
            continue;
        }
        let stamp = name.trim_start_matches("config.json.corrupt-").to_string();
        if best
            .as_ref()
            .map(|(current, _)| stamp > *current)
            .unwrap_or(true)
        {
            best = Some((stamp, entry.path().to_string_lossy().to_string()));
        }
    }
    best.map(|(_, path)| path)
}

/// Junctions and other Windows reparse points must be treated like symlinks.
pub(super) fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

pub(super) fn reject_link(path: &Path) -> Result<(), StorageError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if is_link(&meta) => Err(StorageError::new(
            StorageCode::WorkspaceCorrupt,
            format!(
                "refusing to follow a link or reparse point at {}",
                path.display()
            ),
        )),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(StorageError::new(
            StorageCode::Conflict,
            format!("cannot check path {}: {error}", path.display()),
        )),
    }
}

/// Reject traversal before touching the filesystem, then check each component
/// from the trusted root outward. Canonicalising the leaf would follow a link.
pub fn ensure_inside(root: &Path, path: &Path) -> Result<(), StorageError> {
    let escaped = || {
        StorageError::new(
            StorageCode::WorkspaceCorrupt,
            format!(
                "{} escapes the workspace root {}",
                path.display(),
                root.display()
            ),
        )
    };
    let relative = path.strip_prefix(root).map_err(|_| escaped())?;
    if relative
        .components()
        .any(|part| !matches!(part, std::path::Component::Normal(_)))
    {
        return Err(escaped());
    }
    let mut current = root.to_path_buf();
    reject_link(&current)?;
    for component in relative.components() {
        current.push(component);
        reject_link(&current)?;
    }
    Ok(())
}

pub(super) fn ensure_database(root: &Path, db: &Path) -> Result<(), StorageError> {
    ensure_inside(root, db)?;
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut name = db.as_os_str().to_os_string();
        name.push(suffix);
        reject_link(Path::new(&name))?;
    }
    Ok(())
}

pub(super) fn ensure_project_id(project_id: &str) -> Result<(), StorageError> {
    if is_valid_id(project_id) {
        return Ok(());
    }
    Err(StorageError::new(
        StorageCode::WorkspaceCorrupt,
        "invalid project id; refusing to resolve a path outside the workspace",
    )
    .detail("projectId", project_id))
}

/// These columns refer to internal files only. External library references
/// live in separate fields and are never opened while handing over a workspace.
pub(super) fn check_file_paths(
    root: &Path,
    path: &Path,
    kind: DatabaseKind,
) -> Result<(), StorageError> {
    let sql = match kind {
        DatabaseKind::Global => {
            "SELECT file_path FROM papers WHERE file_path IS NOT NULL AND file_path <> ''"
        }
        DatabaseKind::Project => "SELECT file_path FROM notes",
    };
    let bad_path = |reason: &str| {
        StorageError::new(
            StorageCode::WorkspaceCorrupt,
            format!(
                "unsafe or unreadable internal file_path in {}: {reason}",
                path.display()
            ),
        )
        .at(kind, path)
    };
    let conn = super::open_read_only(path, kind)?;
    let mut statement = conn
        .prepare(sql)
        .map_err(|error| bad_path(&error.to_string()))?;
    let paths = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|error| bad_path(&error.to_string()))?;
    for relative in paths {
        let relative = relative.map_err(|error| bad_path(&error.to_string()))?;
        if relative.contains([':', '\\', '\0'])
            || relative.split('/').any(|part| {
                part.is_empty() || part == ".." || part == "." || part.ends_with([' ', '.'])
            })
        {
            return Err(bad_path("path escapes the workspace"));
        }
        ensure_inside(root, &root.join(relative)).map_err(|error| error.at(kind, path))?;
    }
    Ok(())
}
