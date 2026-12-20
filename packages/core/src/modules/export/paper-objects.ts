import { readFileSync } from 'node:fs'
import { openConnection, type Db } from '../../db/open'
import type { PlannedFile } from './types'
import { appError, AppErrorCode } from '../../errors'

/** Include active files and ancestors of exact citations, never in-flight job output. */
export function retainedRevisions(db: Db, projectId:string, files:PlannedFile[]) {
  const rows = db.prepare(`SELECT r.id,r.parent_revision parent,
    r.id=a.current_revision AND a.removed_at IS NULL AS live, r.id=s.original_revision AS original
    FROM paper_attachment_revisions r JOIN paper_attachments a ON r.attachment_id=a.id
    JOIN paper_sources s ON s.paper_id=a.paper_id
    JOIN project_papers p ON p.paper_id=a.paper_id WHERE p.project_id=?`)
    .all(projectId) as {id:string; parent:string|null; live:number; original:number}[]
  const kept = new Set<string>()
  if (!rows.length) return kept
  const byId = new Map(rows.map(r=>[r.id,r]))
  function retain(id:string | null) {
    while (id && !kept.has(id)) {
      const row = byId.get(id)
      if (!row) break
      kept.add(id)
      id = row.parent
    }
  }
  // Unversioned links created before attachments refer to the original source.
  for (const row of rows) if (row.live || row.original) retain(row.id)
  for (const id of db.prepare('SELECT revision_id FROM paper_anchors').pluck().all() as string[]) retain(id)
  if (kept.size === rows.length) return kept
  const refs = db.prepare(`SELECT locator FROM paper_annotations WHERE locator IS NOT NULL
    UNION ALL SELECT content FROM literature_matrix_cells
    UNION ALL SELECT provenance FROM evidence WHERE source_type='paper'
    UNION ALL SELECT value FROM project_settings WHERE key='research.sessions'`).pluck().iterate()
  for (const raw of refs) {
    for (const match of String(raw).matchAll(/"(?:revisionId|revision|document|translation)"\s*:\s*"([\w-]+)"/gu))
      retain(match[1]!)
  }
  for (const file of files) {
    if (file.kind !== 'note_md') continue
    const text = readFileSync(file.sourceAbs,'utf8')
    for (const match of text.matchAll(/[#?&](?:revision|document|translation)=([\w-]+)/gu)) retain(match[1]!)
  }
  return kept
}

/** Scrub the copy only. A concurrent edit invalidates the plan instead of publishing dangling links. */
export function prunePaperSnapshot(snapshot:string,projectId:string,files:PlannedFile[],expected:string[]) {
  const {db} = openConnection(snapshot,{loadVector:false,verifyFts:false})
  try {
    const keep = retainedRevisions(db,projectId,files)
    if (expected.length !== keep.size || expected.some(id=>!keep.has(id))) {
      throw appError(AppErrorCode.Conflict,'Paper attachments changed during export')
    }
    db.transaction(()=>{
      db.exec(`CREATE TEMP TABLE exported_revision(id TEXT PRIMARY KEY);
        DELETE FROM paper_reading_jobs;
        DELETE FROM paper_anchors WHERE paper_id NOT IN (SELECT paper_id FROM project_papers);
        DELETE FROM paper_annotations WHERE paper_id NOT IN (SELECT paper_id FROM project_papers);
        DELETE FROM paper_sources WHERE paper_id NOT IN (SELECT paper_id FROM project_papers)`)
      const insert = db.prepare('INSERT INTO exported_revision VALUES(?)')
      for (const id of keep) insert.run(id)
      db.exec(`DELETE FROM paper_attachment_revisions WHERE id NOT IN (SELECT id FROM exported_revision);
        DELETE FROM paper_attachments WHERE id NOT IN (SELECT attachment_id FROM paper_attachment_revisions);
        UPDATE paper_attachments SET current_revision=(
          SELECT r.id FROM paper_attachment_revisions r WHERE r.attachment_id=paper_attachments.id
          ORDER BY r.created_at DESC,r.rowid DESC LIMIT 1)
        WHERE current_revision NOT IN (SELECT id FROM exported_revision);
        DELETE FROM index_chunks_fts WHERE chunk_id IN (
          SELECT c.chunk_id FROM index_chunks c JOIN index_docs d ON d.doc_id=c.doc_id WHERE d.source='paper_fulltext');
        DELETE FROM chunk_embeddings WHERE doc_id IN (SELECT doc_id FROM index_docs WHERE source='paper_fulltext');
        DELETE FROM index_docs WHERE source='paper_fulltext';
        INSERT OR IGNORE INTO search_pending SELECT 'paper',paper_id FROM project_papers`)
    })()
    db.exec('VACUUM')
    db.pragma('wal_checkpoint(TRUNCATE)')
  } finally { db.close() }
}
