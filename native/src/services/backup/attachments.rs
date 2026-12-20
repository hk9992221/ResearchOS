use super::{backup_error, managed, storage, table_exists, AppError, Path, Value};
use crate::library::{
    literature::object_path,
    reading::{validate_document, validate_translation},
};
use rusqlite::Connection;

/// A project owns its original and current PDFs and the entire parent chain
/// of every reading attachment. Foreign keys alone cannot enforce ownership.
pub(in crate::services) fn verify_paper_references(
    project: &str,
    conn: &Connection,
) -> Result<(), AppError> {
    let bad = |error: rusqlite::Error| {
        backup_error(format!("Invalid project attachment references: {error}"))
    };
    if !table_exists(conn, "paper_sources").map_err(bad)? {
        return Ok(());
    }
    let invalid = conn.query_row(
        "SELECT EXISTS (
           SELECT 1 FROM project_papers WHERE project_id<>?1
           UNION ALL
           SELECT 1 FROM paper_annotations x
           LEFT JOIN paper_attachment_revisions r ON r.id=json_extract(x.locator,'$.revisionId')
           LEFT JOIN paper_attachments a ON a.id=r.attachment_id
           WHERE x.project_id<>?1 OR (json_extract(x.locator,'$.revisionId') IS NOT NULL
             AND (a.paper_id IS NOT x.paper_id OR a.kind<>'pdf'))
           UNION ALL
           SELECT 1 FROM paper_sources s
           WHERE (s.primary_id IS NOT NULL AND NOT EXISTS
              (SELECT 1 FROM paper_attachments a WHERE a.id=s.primary_id
                AND a.paper_id=s.paper_id AND a.kind='pdf' AND a.removed_at IS NULL))
              OR (s.original_revision IS NOT NULL AND NOT EXISTS
              (SELECT 1 FROM paper_attachment_revisions r JOIN paper_attachments a ON a.id=r.attachment_id
                WHERE r.id=s.original_revision AND a.paper_id=s.paper_id AND a.kind='pdf'))
           UNION ALL
           SELECT 1 FROM paper_attachments a
           LEFT JOIN paper_sources s ON s.paper_id=a.paper_id
           LEFT JOIN paper_attachment_revisions r ON r.id=a.current_revision AND r.attachment_id=a.id
           WHERE s.paper_id IS NULL OR r.id IS NULL
           UNION ALL
           SELECT 1 FROM paper_attachment_revisions r
           LEFT JOIN paper_attachments a ON a.id=r.attachment_id
           LEFT JOIN paper_attachment_revisions parent ON parent.id=r.parent_revision
           LEFT JOIN paper_attachments source ON source.id=parent.attachment_id
           WHERE a.id IS NULL OR (a.kind IN ('document','translation') AND
             (source.id IS NULL OR source.paper_id<>a.paper_id OR
              source.kind<>CASE a.kind WHEN 'document' THEN 'pdf' ELSE 'document' END))
             OR (a.kind IN ('pdf','file') AND r.parent_revision IS NOT NULL)
           UNION ALL
           SELECT 1 FROM paper_anchors h LEFT JOIN paper_attachment_revisions r ON r.id=h.revision_id
           LEFT JOIN paper_attachments a ON a.id=r.attachment_id
           WHERE a.paper_id IS NOT h.paper_id OR a.kind NOT IN ('translation','document')
             OR json_extract(h.locator,'$.documentId') IS NOT
                CASE a.kind WHEN 'document' THEN r.id ELSE r.parent_revision END
             OR json_extract(h.locator,'$.translationId') IS NOT
                CASE a.kind WHEN 'translation' THEN r.id END
         )", [project], |row|row.get::<_,bool>(0)).map_err(bad)?;
    if invalid {
        return Err(backup_error("Invalid project attachment references"));
    }
    Ok(())
}

/// Always derive paths from the owning project and the recorded digest.
pub(in crate::services) fn verify_attachments(
    root: &Path,
    project: &str,
    conn: &Connection,
    mut digest: impl FnMut(&str, &Path) -> Result<(u64, String), AppError>,
) -> Result<(), AppError> {
    verify_paper_references(project, conn)?;
    let bad =
        |error: rusqlite::Error| backup_error(format!("Invalid project attachments: {error}"));
    if !table_exists(conn, "paper_sources").map_err(bad)? {
        return Ok(());
    }
    let mut statement = conn
        .prepare(
            "SELECT DISTINCT a.kind,r.file_hash,r.file_size
        FROM paper_attachment_revisions r JOIN paper_attachments a ON a.id=r.attachment_id",
        )
        .map_err(bad)?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, u64>(2)?,
            ))
        })
        .map_err(bad)?;
    for row in rows {
        let (kind, hash, size) = row.map_err(bad)?;
        // Match the reader's size limit before parsing untrusted archive data.
        if matches!(kind.as_str(), "document" | "translation") && size > 192 * 1024 * 1024 {
            return Err(backup_error("Reading attachment is too large"));
        }
        let logical = object_path(project, &hash, &kind)?;
        managed(&logical)?;
        let file = root.join(&logical);
        storage::workspace::ensure_inside(root, &file)
            .map_err(|_| backup_error("Unsafe managed attachment"))?;
        if !file.is_file() || digest(&logical, &file)? != (size, hash) {
            return Err(backup_error(format!(
                "Missing or changed managed content: {logical}"
            )));
        }
    }
    verify_reading(root, project, conn)
}

/// A valid digest alone does not bind a translation's block ids to a document.
/// Check the actual offline data against the declared parents before publication.
fn verify_reading(root: &Path, project: &str, conn: &Connection) -> Result<(), AppError> {
    let bad =
        |error: rusqlite::Error| backup_error(format!("Invalid reading attachments: {error}"));
    let read = |hash: &str| -> Result<Value, AppError> {
        let path = root.join(object_path(project, hash, "document")?);
        let file = std::fs::File::open(path).map_err(super::engine::io_error)?;
        serde_json::from_reader(std::io::BufReader::new(file))
            .map_err(|_| backup_error("Invalid reading attachment"))
    };
    let mut query = conn
        .prepare(
            "SELECT d.id,d.parent_revision,d.file_hash,t.file_hash
         FROM paper_attachment_revisions d
         JOIN paper_attachments a ON a.id=d.attachment_id AND a.kind='document'
         LEFT JOIN paper_attachment_revisions t ON t.parent_revision=d.id
         ORDER BY d.id",
        )
        .map_err(bad)?;
    let mut rows = query.query([]).map_err(bad)?;
    let mut current = None;
    let mut document = Value::Null;
    while let Some(row) = rows.next().map_err(bad)? {
        let id: String = row.get(0).map_err(bad)?;
        if current.as_ref() != Some(&id) {
            let parent: String = row.get(1).map_err(bad)?;
            document = read(&row.get::<_, String>(2).map_err(bad)?)?;
            validate_document(&document, &parent)?;
            current = Some(id.clone());
        }
        if let Some(hash) = row.get::<_, Option<String>>(3).map_err(bad)? {
            validate_translation(&read(&hash)?, &id, &document)?;
        }
    }
    Ok(())
}
