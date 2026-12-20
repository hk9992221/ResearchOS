//! Only project-owned live files and cited history belong in a project bundle.
//! Keep revision ids stable: reading documents and citations embed those ids.
use super::{
    bundle::{self, Check, Contents},
    *,
};
use crate::library::literature::object_path;

struct Revision {
    parent: Option<String>,
    kind: String,
    hash: String,
    size: u64,
}

#[derive(Default)]
pub(super) struct Selection {
    pub sources: HashSet<String>,
    pub objects: BTreeMap<String, (u64, String)>,
    pub notes: BTreeMap<String, String>,
    kept: HashSet<String>,
}

impl Selection {
    pub fn collect(
        db: &Connection,
        root: &Path,
        pid: &str,
        files: &BTreeMap<String, u64>,
        check: Check,
    ) -> Result<Self> {
        backup::verify_paper_references(pid, db).map_err(|_| integrity())?;
        let mut selection = Self::default();
        let mut sources = db
            .prepare("SELECT paper_id FROM paper_sources")
            .map_err(sql)?;
        selection.sources = sources
            .query_map([], |r| r.get(0))
            .map_err(sql)?
            .collect::<rusqlite::Result<_>>()
            .map_err(sql)?;
        let mut stmt = db.prepare(
            "SELECT r.id,r.parent_revision,a.kind,r.file_hash,r.file_size,
                    (a.removed_at IS NULL AND a.current_revision=r.id) OR s.original_revision IS r.id
             FROM paper_attachment_revisions r JOIN paper_attachments a ON a.id=r.attachment_id
             JOIN paper_sources s ON s.paper_id=a.paper_id
             JOIN project_papers p ON p.paper_id=a.paper_id WHERE p.project_id=?"
        ).map_err(sql)?;
        let mut rows = stmt.query([pid]).map_err(sql)?;
        let mut revisions = BTreeMap::new();
        let mut wanted = Vec::new();
        while let Some(row) = rows.next().map_err(sql)? {
            check()?;
            let id: String = row.get(0).map_err(sql)?;
            if row.get::<_, bool>(5).map_err(sql)? {
                wanted.push(id.clone());
            }
            revisions.insert(
                id,
                Revision {
                    parent: row.get(1).map_err(sql)?,
                    kind: row.get(2).map_err(sql)?,
                    hash: row.get(3).map_err(sql)?,
                    size: row.get(4).map_err(sql)?,
                },
            );
        }
        if wanted.len() != revisions.len() {
            let mut anchors = db
                .prepare("SELECT revision_id FROM paper_anchors")
                .map_err(sql)?;
            for id in anchors
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(sql)?
            {
                wanted.push(id.map_err(sql)?);
            }
            // Both JSON positions and ros://paper/... links can point to older revisions.
            let reference = regex::Regex::new(
                r#"(?:["](?:revision|document|translation)(?:Id)?["]\s*:\s*["]|[#?&](?:revision|document|translation)=)([a-zA-Z0-9_-]+)"#,
            ).map_err(io)?;
            let mut add = |raw: &str| {
                for hit in reference.captures_iter(raw) {
                    if revisions.contains_key(&hit[1]) {
                        wanted.push(hit[1].to_owned());
                    }
                }
            };
            let mut refs = db
                .prepare(
                    "SELECT locator FROM paper_annotations WHERE locator IS NOT NULL
                 UNION ALL SELECT content FROM literature_matrix_cells
                 UNION ALL SELECT provenance FROM evidence WHERE source_type='paper'
                 UNION ALL SELECT value FROM project_settings WHERE key='research.sessions'
                 UNION ALL SELECT markdown FROM note_versions",
                )
                .map_err(sql)?;
            for raw in refs.query_map([], |r| r.get::<_, String>(0)).map_err(sql)? {
                check()?;
                add(&raw.map_err(sql)?);
            }
            let prefix = format!("workspace/projects/{pid}/notes/");
            for name in files.keys().filter(|path| path.starts_with(&prefix)) {
                check()?;
                let path = root.join(name.strip_prefix("workspace/").ok_or_else(integrity)?);
                ensure(root, &path)?;
                let raw = fs::read_to_string(path).map_err(io)?;
                add(&raw);
                selection
                    .notes
                    .insert(name.clone(), hex_digest(raw.as_bytes()));
            }
        }
        while let Some(id) = wanted.pop() {
            // References to an unlinked paper must not reintroduce it.
            let Some(revision) = revisions.get(&id) else {
                continue;
            };
            if !selection.kept.insert(id) {
                continue;
            }
            if let Some(parent) = &revision.parent {
                wanted.push(parent.clone());
            }
            let logical = object_path(pid, &revision.hash, &revision.kind)?;
            let path = format!("workspace/{logical}");
            bundle::portable(&path)?;
            let entry = (revision.size, revision.hash.clone());
            if selection
                .objects
                .insert(path, entry.clone())
                .is_some_and(|prior| prior != entry)
            {
                return Err(integrity());
            }
        }
        Ok(selection)
    }

    /// Modify only the staged database. Removed attachments may retain an older
    /// revision for citations, but must remain marked as removed.
    pub fn prune(&self, db: &Connection, pid: &str) -> Result<()> {
        let tx = db.unchecked_transaction().map_err(sql)?;
        tx.execute_batch(
            "CREATE TEMP TABLE retained_revision(id TEXT PRIMARY KEY);
             DELETE FROM paper_reading_jobs;
             DELETE FROM paper_anchors WHERE paper_id NOT IN (SELECT paper_id FROM project_papers);
             DELETE FROM paper_annotations WHERE paper_id NOT IN (SELECT paper_id FROM project_papers);
             DELETE FROM paper_sources WHERE paper_id NOT IN (SELECT paper_id FROM project_papers);"
        ).map_err(sql)?;
        {
            let mut insert = tx
                .prepare("INSERT INTO retained_revision VALUES(?)")
                .map_err(sql)?;
            for revision in &self.kept {
                insert.execute([revision]).map_err(sql)?;
            }
        }
        tx.execute_batch(
            "DELETE FROM paper_attachment_revisions WHERE id NOT IN (SELECT id FROM retained_revision);
             DELETE FROM paper_attachments WHERE id NOT IN (SELECT attachment_id FROM paper_attachment_revisions);
             UPDATE paper_attachments SET current_revision=(
               SELECT r.id FROM paper_attachment_revisions r WHERE r.attachment_id=paper_attachments.id
               ORDER BY r.created_at DESC, r.rowid DESC LIMIT 1)
             WHERE current_revision NOT IN (SELECT id FROM retained_revision);
             DROP TABLE retained_revision;"
        ).map_err(sql)?;
        clear_fulltext(&tx)?;
        backup::verify_paper_references(pid, &tx).map_err(|_| integrity())?;
        tx.commit().map_err(sql)?;
        db.execute_batch("VACUUM; PRAGMA journal_mode=DELETE")
            .map_err(sql)?;
        Ok(())
    }
}

/// Do not retain stale text or embeddings from removed revisions. The ordinary
/// indexing pipeline will repopulate this project's current files.
pub(super) fn clear_fulltext(db: &Connection) -> Result<()> {
    db.execute_batch(
        "DELETE FROM index_chunks_fts WHERE chunk_id IN (
           SELECT c.chunk_id FROM index_chunks c JOIN index_docs d ON d.doc_id=c.doc_id WHERE d.source='paper_fulltext');
         DELETE FROM chunk_embeddings WHERE doc_id IN (SELECT doc_id FROM index_docs WHERE source='paper_fulltext');
         DELETE FROM index_docs WHERE source='paper_fulltext';
         DELETE FROM index_dirty WHERE entity_type='paper';
         DELETE FROM search_pending WHERE entity_type='paper';
         INSERT OR IGNORE INTO search_pending SELECT 'paper',paper_id FROM project_papers;"
    ).map_err(sql)
}

/// Use the digests already computed while extracting. A forged manifest must
/// not override the immutable revision's hash or smuggle in unowned objects.
pub(super) fn validate_bundle(
    db: &Connection,
    pid: &str,
    contents: &Contents,
    papers: &[Value],
) -> Result<()> {
    let mut links = db
        .prepare("SELECT project_id,paper_id FROM project_papers")
        .map_err(sql)?;
    let mut rows = links.query([]).map_err(sql)?;
    let ids = papers.iter().map(|p| text(p, "id")).collect::<HashSet<_>>();
    while let Some(row) = rows.next().map_err(sql)? {
        if row.get::<_, String>(0).map_err(sql)? != pid
            || !ids.contains(row.get::<_, String>(1).map_err(sql)?.as_str())
        {
            return Err(integrity());
        }
    }
    let prefix = format!("workspace/projects/{pid}/attachments/papers/");
    let mut unclaimed = contents
        .files
        .keys()
        .filter(|p| {
            p.get(..prefix.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(&prefix))
        })
        .map(String::as_str)
        .collect::<HashSet<_>>();
    backup::verify_attachments(&contents.root.join("workspace"), pid, db, |logical, _| {
        let name = format!("workspace/{logical}");
        unclaimed.remove(name.as_str());
        contents.files.get(&name).cloned().ok_or_else(integrity)
    })
    .map_err(|_| integrity())?;
    if !unclaimed.is_empty() {
        return Err(integrity());
    }
    let has_sources: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='paper_sources')",
        [], |r| r.get(0),
    ).map_err(sql)?;
    if has_sources {
        let mut sources = db.prepare(
            "SELECT s.paper_id,p.project_id FROM paper_sources s LEFT JOIN project_papers p ON p.paper_id=s.paper_id"
        ).map_err(sql)?;
        let mut rows = sources.query([]).map_err(sql)?;
        while let Some(row) = rows.next().map_err(sql)? {
            let paper: String = row.get(0).map_err(sql)?;
            if row.get::<_, Option<String>>(1).map_err(sql)?.as_deref() != Some(pid)
                || contents
                    .files
                    .contains_key(&format!("workspace/library/papers/{paper}/source.pdf"))
            {
                return Err(integrity());
            }
        }
    }
    Ok(())
}

/// Zotero records can already exist under a different id. Rebind links in both
/// current and historical notes without changing the embedded revision or anchor.
pub(super) fn remap_links(
    db: &Connection,
    dir: &Path,
    pid: &str,
    changed: &BTreeMap<String, String>,
    check: Check,
) -> Result<()> {
    if changed.is_empty() {
        return Ok(());
    }
    let link = regex::Regex::new(r"(?i)ros://paper/([a-z0-9_-]+)").map_err(io)?;
    let rewrite = |raw: &str| {
        link.replace_all(raw, |capture: &regex::Captures| {
            changed
                .get(&capture[1])
                .map(|id| format!("ros://paper/{id}"))
                .unwrap_or_else(|| capture[0].to_owned())
        })
        .into_owned()
    };
    let mut notes = db.prepare("SELECT id,file_path FROM notes").map_err(sql)?;
    let mut rows = notes.query([]).map_err(sql)?;
    let prefix = format!("projects/{pid}/");
    while let Some(row) = rows.next().map_err(sql)? {
        check()?;
        let note: String = row.get(0).map_err(sql)?;
        let name: String = row.get(1).map_err(sql)?;
        let relative = name.strip_prefix(&prefix).ok_or_else(integrity)?;
        bundle::portable(relative)?;
        if !relative.starts_with("notes/") || !relative.ends_with(".md") {
            return Err(integrity());
        }
        let path = dir.join(relative);
        ensure(dir, &path)?;
        if !path.is_file() {
            continue;
        }
        let raw = fs::read_to_string(&path).map_err(io)?;
        let rewritten = rewrite(&raw);
        if raw != rewritten {
            fs::write(path, &rewritten).map_err(io)?;
            db.execute(
                "UPDATE notes SET file_hash=?,file_mtime=NULL WHERE id=?",
                params![hex_digest(rewritten.as_bytes()), note],
            )
            .map_err(sql)?;
        }
    }
    let mut versions = db
        .prepare("SELECT id,markdown FROM note_versions")
        .map_err(sql)?;
    let mut rows = versions.query([]).map_err(sql)?;
    while let Some(row) = rows.next().map_err(sql)? {
        check()?;
        let id: i64 = row.get(0).map_err(sql)?;
        let raw: String = row.get(1).map_err(sql)?;
        let updated = rewrite(&raw);
        if updated != raw {
            db.execute(
                "UPDATE note_versions SET markdown=? WHERE id=?",
                params![updated, id],
            )
            .map_err(sql)?;
        }
    }
    let history: Option<String> = db
        .query_row(
            "SELECT value FROM project_settings WHERE key='research.sessions'",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql)?;
    if let Some(mut value) = history.and_then(|s| serde_json::from_str::<Value>(&s).ok()) {
        let mut updated = false;
        for session in value.as_array_mut().into_iter().flatten() {
            let Some(positions) = session.get_mut("positions").and_then(Value::as_array_mut) else {
                continue;
            };
            for position in positions {
                if position["kind"] == "pdf" {
                    if let Some(replacement) = changed.get(text(position, "entityId")) {
                        position["entityId"] = json!(replacement);
                        updated = true;
                    }
                }
            }
        }
        if updated {
            db.execute(
                "UPDATE project_settings SET value=? WHERE key='research.sessions'",
                [value.to_string()],
            )
            .map_err(sql)?;
        }
    }
    Ok(())
}
