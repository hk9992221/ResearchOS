//! Read-only self-check, mirroring `packages/core/src/diag.ts`.
//!
//! Diagnostics never repair, never migrate and never create: a missing project
//! database is reported as a report without a `db` object, exactly like the
//! Electron build.

use std::path::Path;

use rusqlite::Connection;
use serde::Serialize;

use crate::contracts::context::WorkspaceId;

use super::session::{now_timestamp, WorkspaceSession};
use super::workspace::{self, ProjectRow};
use super::{open_read_only, read_history, DatabaseKind, StorageError};

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DbReport {
    pub path: String,
    pub schema_version: i64,
    pub target_version: i64,
    pub integrity_ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub integrity_error: Option<String>,
    pub foreign_key_violations: Vec<String>,
    pub size_bytes: u64,
    pub wal_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectReport {
    pub project_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub db: Option<DbReport>,
    pub dir_exists: bool,
    pub notes_total: i64,
    pub notes_missing: i64,
    pub broken_refs: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigDiagnostics {
    pub path: String,
    pub exists: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub corrupt_backup: Option<String>,
    pub workspace_root: String,
    pub root_reachable: bool,
    pub zotero_data_dir: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IntegrityReport {
    pub generated_at: String,
    pub global: DbReport,
    pub projects: Vec<ProjectReport>,
    pub config: ConfigDiagnostics,
    pub warnings: Vec<String>,
}

/// Runs the self-check against the open workspace.
pub fn run(
    session: &WorkspaceSession,
    id: &WorkspaceId,
    project_ids: Option<Vec<String>>,
    include_file_scan: bool,
) -> Result<IntegrityReport, StorageError> {
    session.ensure_generation(id)?;
    let root = session.root().ok_or_else(|| {
        StorageError::new(super::StorageCode::NotWorkspace, "no workspace is open")
    })?;
    let mut warnings = Vec::new();

    let global_path = workspace::global_db(&root);
    let global = session
        .handle(id, DatabaseKind::Global)?
        .with(|conn| inspect_connection(conn, &global_path, DatabaseKind::Global))?;

    let selected: Vec<ProjectRow> = match project_ids {
        Some(ids) if !ids.is_empty() => ids
            .into_iter()
            .map(|id| ProjectRow {
                id,
                name: String::new(),
                status: String::new(),
                created_at: String::new(),
            })
            .collect(),
        _ => session
            .handle(id, DatabaseKind::Global)?
            .with(|conn| workspace::registered_projects(conn, true))?,
    };

    let mut projects = Vec::new();
    for row in selected {
        workspace::ensure_project_id(&row.id)?;
        let directory = workspace::project_dir(&root, &row.id);
        let db_path = workspace::project_db(&root, &row.id);
        workspace::ensure_database(&root, &db_path)?;
        let dir_exists = directory.is_dir();
        if !db_path.is_file() {
            warnings.push(format!(
                "{}: project database is missing; it was not created",
                row.id
            ));
            projects.push(ProjectReport {
                project_id: row.id,
                db: None,
                dir_exists,
                notes_total: 0,
                notes_missing: 0,
                broken_refs: 0,
            });
            continue;
        }
        let conn = match open_read_only(&db_path, DatabaseKind::Project) {
            Ok(conn) => conn,
            Err(error) => {
                warnings.push(format!("{}: {}", row.id, error.message()));
                projects.push(ProjectReport {
                    project_id: row.id,
                    db: None,
                    dir_exists,
                    notes_total: 0,
                    notes_missing: 0,
                    broken_refs: 0,
                });
                continue;
            }
        };
        let db = inspect_connection(&conn, &db_path, DatabaseKind::Project)?;
        let (notes_total, mut notes_missing, broken_refs) = count_notes(&conn)?;
        if include_file_scan {
            notes_missing += count_missing_files(&conn, &root)?;
        }
        if !db.integrity_ok {
            warnings.push(format!(
                "{}: integrity_check failed: {}",
                row.id,
                db.integrity_error.clone().unwrap_or_default()
            ));
        }
        projects.push(ProjectReport {
            project_id: row.id,
            db: Some(db),
            dir_exists,
            notes_total,
            notes_missing,
            broken_refs,
        });
    }

    let config = workspace::read_config();
    if !config.root_reachable {
        warnings.push(format!(
            "config: workspace root {} is not reachable",
            config.workspace_root
        ));
    }
    if let Some(backup) = &config.corrupt_backup {
        warnings.push(format!("config: quarantined corrupt config at {backup}"));
    }
    warnings.sort();

    Ok(IntegrityReport {
        generated_at: now_timestamp(),
        global,
        projects,
        config: ConfigDiagnostics {
            path: config.path,
            exists: config.exists,
            corrupt_backup: config.corrupt_backup,
            workspace_root: config.workspace_root,
            root_reachable: config.root_reachable,
            zotero_data_dir: config.zotero_data_dir,
        },
        warnings,
    })
}

/// One database report. The connection may be the session's write handle or a
/// throwaway read-only one; nothing here writes.
pub fn inspect_connection(
    conn: &Connection,
    path: &Path,
    kind: DatabaseKind,
) -> Result<DbReport, StorageError> {
    let schema_version = match read_history(conn) {
        Ok((_, rows)) => rows.iter().map(|row| row.version).max().unwrap_or(0),
        Err(_) => 0,
    };
    let mut integrity_ok = true;
    let mut integrity_error = None;
    let mut violations = Vec::new();
    match conn.prepare("PRAGMA integrity_check") {
        Ok(mut statement) => {
            let rows = statement
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|error| {
                    StorageError::internal(format!("cannot run integrity_check: {error}"))
                })?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| {
                    StorageError::internal(format!("cannot run integrity_check: {error}"))
                })?;
            let problems: Vec<String> = rows
                .into_iter()
                .filter(|line| !line.eq_ignore_ascii_case("ok"))
                .collect();
            if !problems.is_empty() {
                integrity_ok = false;
                integrity_error = Some(problems.join("; "));
            }
        }
        Err(error) => {
            integrity_ok = false;
            integrity_error = Some(error.to_string());
        }
    }
    if let Ok(mut statement) = conn.prepare("PRAGMA foreign_key_check") {
        if let Ok(rows) = statement.query_map([], |row| {
            let table: String = row.get(0)?;
            let rowid: Option<i64> = row.get(1)?;
            let parent: String = row.get(2)?;
            let fkid: i64 = row.get(3)?;
            Ok(format!(
                "{table}/{}/{:?}/{}",
                rowid.unwrap_or(-1),
                parent,
                fkid
            ))
        }) {
            if let Ok(collected) = rows.collect::<Result<Vec<_>, _>>() {
                violations = collected;
            }
        }
    }
    let size_bytes = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
    let wal_bytes = std::fs::metadata(format!("{}-wal", path.to_string_lossy()))
        .map(|meta| meta.len())
        .unwrap_or(0);
    Ok(DbReport {
        path: path.to_string_lossy().to_string(),
        schema_version,
        target_version: kind.target(),
        integrity_ok,
        integrity_error,
        foreign_key_violations: violations,
        size_bytes,
        wal_bytes,
    })
}

fn count_notes(conn: &Connection) -> Result<(i64, i64, i64), StorageError> {
    let count = |sql: &str| -> Result<i64, StorageError> {
        conn.query_row(sql, [], |row| row.get(0))
            .map_err(|error| StorageError::internal(format!("cannot count notes: {error}")))
    };
    let total = count("SELECT count(*) FROM notes WHERE deleted_at IS NULL")?;
    let missing =
        count("SELECT count(*) FROM notes WHERE deleted_at IS NULL AND file_state = 'missing'")?;
    let broken = count("SELECT count(*) FROM external_refs WHERE status = 'broken'")?;
    Ok((total, missing, broken))
}

fn count_missing_files(conn: &Connection, root: &Path) -> Result<i64, StorageError> {
    let mut statement = conn
        .prepare("SELECT file_path FROM notes WHERE deleted_at IS NULL AND file_state = 'ok'")
        .map_err(|error| StorageError::internal(format!("cannot read note files: {error}")))?;
    let paths = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|error| StorageError::internal(format!("cannot read note files: {error}")))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| StorageError::internal(format!("cannot read note files: {error}")))?;
    let mut missing = 0;
    for relative in paths {
        if internal_path_escapes(&relative) {
            missing += 1;
            continue;
        }
        let path = root.join(relative.replace('/', std::path::MAIN_SEPARATOR_STR));
        workspace::ensure_inside(root, &path)?;
        if !path.is_file() {
            missing += 1;
        }
    }
    Ok(missing)
}

fn internal_path_escapes(relative: &str) -> bool {
    relative.is_empty()
        || relative.starts_with('/')
        || relative.contains('\\')
        || relative.contains(':')
        || relative
            .split('/')
            .any(|segment| segment.is_empty() || segment == "." || segment == "..")
}

/// Project file sizes include attachments and hidden files. The total is
/// measured once, so concurrent changes cannot double-count a subtree.
pub(super) fn storage(
    session: &WorkspaceSession,
    id: &WorkspaceId,
) -> Result<serde_json::Value, StorageError> {
    use serde_json::json;
    let global = session.handle(id, DatabaseKind::Global)?;
    let root = global.path().parent().ok_or_else(|| {
        StorageError::new(super::StorageCode::NotWorkspace, "missing workspace root")
    })?;
    let mut projects = global.with(|conn| workspace::registered_projects(conn, true))?;
    projects.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
    let scan = workspace::scan_workspace(root)?;
    let mut bytes = std::collections::HashMap::<&str, (u64, u64)>::new();
    let mut exports = 0;
    for entry in &scan.entries {
        if entry.kind != "file" {
            continue;
        }
        let relative = &entry.relative_path;
        if relative.starts_with("exports/") {
            exports += entry.bytes;
        }
        if let Some((project, path)) = relative
            .strip_prefix("projects/")
            .and_then(|v| v.split_once('/'))
        {
            let counts = bytes.entry(project).or_default();
            counts.0 += entry.bytes;
            if path.starts_with("attachments/") {
                counts.1 += entry.bytes
            }
        }
    }
    let mut total = scan.db_bytes + scan.library_bytes + exports;
    let mut archived = 0usize;
    let mut rows = Vec::new();
    for project in &projects {
        let (size, attachments) = bytes.get(project.id.as_str()).copied().unwrap_or_default();
        total += size;
        let count = (|| -> Result<i64, StorageError> {
            workspace::ensure_project_id(&project.id)?;
            let path = workspace::project_db(root, &project.id);
            workspace::ensure_database(root, &path)?;
            let conn = open_read_only(&path, DatabaseKind::Project)?;
            conn.query_row(
                "SELECT count(*) FROM notes WHERE deleted_at IS NULL",
                [],
                |r| r.get(0),
            )
            .map_err(sql_error)
        })()
        .unwrap_or(0);
        if project.status == "archived" {
            archived += 1
        }
        rows.push(
            json!({"id":project.id,"name":project.name,"bytes":size,"attachmentBytes":attachments,
            "noteCount":count,"archived":project.status=="archived"}),
        );
    }
    session.ensure_generation(id)?;
    Ok(json!({
        "info":{"root":scan.root,"freeBytes":scan.free_bytes.unwrap_or_default(),"totalBytes":fs2::total_space(root).unwrap_or_default(),
            "dbBytes":scan.db_bytes,"libraryBytes":scan.library_bytes,"exportsBytes":exports,"projectCount":projects.len(),"archivedCount":archived},
        "footprint":{"projects":rows,"libraryBytes":scan.library_bytes,"exportsBytes":exports,"totalBytes":total}
    }))
}

fn sql_error(error: rusqlite::Error) -> StorageError {
    StorageError::new(super::StorageCode::WorkspaceCorrupt, error.to_string())
}

/// Read only the registered paths. Git worktrees may have a .git file
/// instead of a directory. An availability check never runs Git or writes
/// the result back to external_refs.
fn probe(kind: &str, path: &Path) -> Option<String> {
    if !path.is_absolute() {
        return Some("路径必须为绝对路径".into());
    }
    let metadata = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) => {
            return Some(match e.kind() {
                std::io::ErrorKind::NotFound => "不存在".into(),
                std::io::ErrorKind::PermissionDenied => "权限拒绝".into(),
                _ => e.to_string(),
            })
        }
    };
    match kind {
        "directory" | "git_repository" if !metadata.is_dir() => Some("不是目录".into()),
        "git_repository" if !path.join(".git").exists() => Some("不是 git 仓库".into()),
        "file" if !metadata.is_file() => Some("不是文件".into()),
        "directory" | "git_repository" | "file" => None,
        _ => Some("未知引用类型".into()),
    }
}
pub(super) fn external_refs(
    session: &WorkspaceSession,
    id: &WorkspaceId,
    project: &str,
    refs: &[String],
) -> Result<serde_json::Value, StorageError> {
    use serde_json::json;
    let global = session.handle(id, DatabaseKind::Global)?;
    let root = global.path().parent().ok_or_else(|| {
        StorageError::new(super::StorageCode::NotWorkspace, "missing workspace root")
    })?;
    workspace::ensure_project_id(project)?;
    if global
        .with(|conn| workspace::project_name(conn, project))?
        .is_none()
    {
        return Err(StorageError::new(
            super::StorageCode::NotFound,
            "项目不存在",
        ));
    }
    let file = workspace::project_db(root, project);
    workspace::ensure_database(root, &file)?;
    let conn = open_read_only(&file, DatabaseKind::Project)?;
    let query = "SELECT id,owner_type,owner_id,field,ref_kind,path FROM external_refs
        WHERE ?1='[]' OR id IN(SELECT value FROM json_each(?1)) ORDER BY created_at,id";
    let mut stmt = conn.prepare(query).map_err(sql_error)?;
    let mut rows = stmt.query([json!(refs).to_string()]).map_err(sql_error)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(sql_error)? {
        let get = |col: usize| row.get::<_, String>(col).map_err(sql_error);
        let kind = get(4)?;
        let path = get(5)?;
        let detail = probe(&kind, Path::new(&path));
        out.push(json!({"id":get(0)?,"ownerType":get(1)?,"ownerId":get(2)?,"field":get(3)?,"kind":kind,"path":path,
            "status":if detail.is_some(){"broken"}else{"ok"},"detail":detail}));
    }
    session.ensure_generation(id)?;
    Ok(serde_json::Value::Array(out))
}
