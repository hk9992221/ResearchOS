import type { Db } from '../../../db/open'
import { appError, AppErrorCode } from '../../../errors'

/** Foreign keys alone do not bind a parent, selection or citation to the same paper. */
export function verifyPaperReferences(db: Db): void {
  const checks = [
    `SELECT 1 FROM paper_sources s
      LEFT JOIN paper_attachments a ON a.id=s.primary_id
      LEFT JOIN paper_attachment_revisions r ON r.id=s.original_revision
      LEFT JOIN paper_attachments o ON o.id=r.attachment_id
      WHERE (s.primary_id IS NOT NULL AND (a.paper_id IS NOT s.paper_id OR a.kind!='pdf' OR a.removed_at IS NOT NULL))
         OR (s.original_revision IS NOT NULL AND (o.paper_id IS NOT s.paper_id OR o.kind!='pdf'))`,
    `SELECT 1 FROM paper_attachments a
      LEFT JOIN paper_attachment_revisions r ON r.id=a.current_revision
      LEFT JOIN paper_sources s ON s.paper_id=a.paper_id
      WHERE s.paper_id IS NULL OR r.attachment_id IS NOT a.id`,
    `SELECT 1 FROM paper_attachment_revisions r
      LEFT JOIN paper_attachments a ON a.id=r.attachment_id
      LEFT JOIN paper_attachment_revisions p ON p.id=r.parent_revision
      LEFT JOIN paper_attachments owner ON owner.id=p.attachment_id
      WHERE a.id IS NULL OR (a.kind IN ('pdf','file') AND r.parent_revision IS NOT NULL)
        OR (a.kind IN ('document','translation') AND
          (owner.paper_id IS NOT a.paper_id OR owner.kind != CASE a.kind WHEN 'document' THEN 'pdf' ELSE 'document' END))`,
    `SELECT 1 FROM paper_anchors c
      LEFT JOIN paper_attachment_revisions r ON r.id=c.revision_id
      LEFT JOIN paper_attachments a ON a.id=r.attachment_id
      WHERE a.paper_id IS NOT c.paper_id OR a.kind NOT IN ('document','translation')
        OR json_extract(c.locator,'$.documentId') IS NOT CASE a.kind WHEN 'document' THEN r.id ELSE r.parent_revision END
        OR json_extract(c.locator,'$.translationId') IS NOT CASE a.kind WHEN 'translation' THEN r.id END`
  ]
  for (const sql of checks) {
    if (db.prepare(sql + ' LIMIT 1').get()) throw appError(AppErrorCode.Integrity, 'Invalid paper attachment reference')
  }
}
