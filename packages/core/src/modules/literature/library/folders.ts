import { createHash } from 'node:crypto'
import type { FilePapersRequest, PaperFolder } from '@researchos/shared'
import type { Db } from '../../../db/open'
import { appError, AppErrorCode } from '../../../errors'
import { newId } from '../../../ids'
import type { LiteratureContext } from '../context'

export const SUBTREE = `WITH RECURSIVE subtree(id) AS (
  SELECT id FROM paper_folders WHERE id = ?
  UNION SELECT f.id FROM paper_folders f JOIN subtree s ON f.parent_id = s.id
)`

export function requireFolder(db: Db, id: string) {
  const folder = db.prepare('SELECT id, parent_id AS parentId, name FROM paper_folders WHERE id = ?')
    .get(id) as Omit<PaperFolder, 'count'> | undefined
  if (!folder) throw appError(AppErrorCode.NotFound, '文献文件夹不存在')
  return folder
}

function folderName(value: string) {
  const name = value.trim().normalize('NFC')
  if (!name || name === '.' || name === '..' || /[\u0000-\u001f]/u.test(name) || name.length > 255) {
    throw appError(AppErrorCode.InvalidArgument, '请输入有效的文件夹名称（最多 255 个字符）')
  }
  return { name, key: name.toLowerCase() }
}

function sibling(db: Db, parent: string | null, key: string): string | undefined {
  return db.prepare('SELECT id FROM paper_folders WHERE parent_id IS ? AND name_key = ?')
    .pluck().get(parent, key) as string | undefined
}

function duplicate(): never {
  throw appError(AppErrorCode.Conflict, '该位置已有同名文件夹')
}

/** Called inside the project transaction. Imports reuse siblings, manual creation reports a conflict. */
export function ensureFolder(
  ctx: LiteratureContext, db: Db, parentId: string | null, value: string, reuse = true
): string {
  if (parentId !== null) requireFolder(db, parentId)
  const { name, key } = folderName(value)
  const existing = sibling(db, parentId, key)
  if (existing) return reuse ? existing : duplicate()
  const id = newId(ctx.clock)
  db.prepare('INSERT INTO paper_folders(id, parent_id, name, name_key) VALUES (?, ?, ?, ?)').run(id, parentId, name, key)
  return id
}

export function addToFolder(db: Db, projectId: string, folderId: string, paperId: string): boolean {
  return db.prepare(`INSERT INTO paper_folder_items(folder_id, project_id, paper_id)
    VALUES (?, ?, ?) ON CONFLICT(folder_id, paper_id) DO NOTHING`).run(folderId, projectId, paperId).changes > 0
}

export class PaperFolders {
  constructor(private readonly ctx: LiteratureContext) {}

  list(projectId: string): PaperFolder[] {
    const { db } = this.ctx.project(projectId)
    return db.prepare(`WITH RECURSIVE contents(folder_id, paper_id) AS (
      SELECT i.folder_id, COALESCE(v.primary_id, i.paper_id)
      FROM paper_folder_items i LEFT JOIN paper_versions v ON i.paper_id = v.paper_id
      UNION
      SELECT f.parent_id, c.paper_id FROM contents c JOIN paper_folders f ON c.folder_id = f.id
      WHERE f.parent_id IS NOT NULL
    )
    SELECT f.id, f.parent_id AS parentId, f.name, count(c.paper_id) AS count
    FROM paper_folders f LEFT JOIN contents c ON f.id = c.folder_id
    GROUP BY f.id ORDER BY f.name_key, f.id`).all() as PaperFolder[]
  }

  private write<T>(projectId: string, fn: (db: Db) => T): T {
    this.ctx.requireActive(projectId)
    const handle = this.ctx.workspace.project(projectId)
    return this.ctx.inTx(handle, () => fn(handle.db))
  }

  create(projectId: string, parentId: string | null, name: string): PaperFolder {
    return this.write(projectId, (db) => {
      const id = ensureFolder(this.ctx, db, parentId, name, false)
      return { ...requireFolder(db, id), count: 0 }
    })
  }

  update(projectId: string, id: string, patch: { name?: string; parentId?: string | null }): PaperFolder {
    return this.write(projectId, (db) => {
      const old = requireFolder(db, id)
      const parent = patch.parentId === undefined ? old.parentId : patch.parentId
      if (parent !== null && parent !== old.parentId) {
        requireFolder(db, parent)
        if (db.prepare(SUBTREE + ' SELECT 1 FROM subtree WHERE id = ?').get(id, parent)) {
          throw appError(AppErrorCode.InvalidArgument, '无法移入自身或子文件夹')
        }
      }
      const { name, key } = folderName(patch.name ?? old.name)
      const other = sibling(db, parent, key)
      if (other && other !== id) duplicate()
      db.prepare('UPDATE paper_folders SET parent_id = ?, name = ?, name_key = ? WHERE id = ?')
        .run(parent, name, key, id)
      return this.list(projectId).find((entry) => entry.id === id)!
    })
  }

  /** A pending deletion covers exactly the named subtree and its memberships. */
  deletionPreview(projectId: string, id: string) {
    const { db } = this.ctx.project(projectId)
    const folder = requireFolder(db, id)
    const hash = createHash('sha256')
    const entries = db.prepare(SUBTREE + `
      SELECT f.id, f.parent_id, f.name, i.paper_id FROM subtree s
      JOIN paper_folders f ON f.id = s.id
      LEFT JOIN paper_folder_items i ON i.folder_id = f.id
      ORDER BY f.id, i.paper_id`)
    let previous: string | undefined
    let folderCount = 0
    let links = 0
    for (const row of entries.iterate(id) as Iterable<{ id: string; paper_id: string | null }>) {
      hash.update(JSON.stringify(row))
      if (row.id !== previous) folderCount++
      if (row.paper_id !== null) links++
      previous = row.id
    }
    return { name: folder.name, folderCount, links, hash: hash.digest('hex') }
  }

  delete(projectId: string, id: string, expectedHash?: string) {
    return this.write(projectId, (db) => {
      requireFolder(db, id)
      if (expectedHash !== undefined && expectedHash !== this.deletionPreview(projectId, id).hash) {
        throw appError(AppErrorCode.Conflict, '文件夹内容已变化，请重新确认')
      }
      db.prepare('DELETE FROM paper_folders WHERE id = ?').run(id)
      return { deleted: true }
    })
  }

  file({ projectId, folderId, paperIds, action }: FilePapersRequest) {
    return this.write(projectId, (db) => {
      requireFolder(db, folderId)
      const linked = db.prepare('SELECT 1 FROM project_papers WHERE project_id = ? AND paper_id = ?')
      const group = '(paper_id = ? OR paper_id IN (SELECT paper_id FROM paper_versions WHERE primary_id = ?))'
      const clear = db.prepare('DELETE FROM paper_folder_items WHERE ' + group)
      const remove = db.prepare(SUBTREE + ` DELETE FROM paper_folder_items
        WHERE folder_id IN (SELECT id FROM subtree) AND (paper_id = ? OR
          paper_id IN (SELECT paper_id FROM paper_versions WHERE primary_id = ?))`)
      const ids = new Set(paperIds)
      for (const paperId of ids) {
        if (!linked.get(projectId, paperId)) throw appError(AppErrorCode.NotFound, '文献未关联到当前项目')
        if (action === 'remove') remove.run(folderId, paperId, paperId)
        else {
          if (action === 'move') clear.run(paperId, paperId)
          addToFolder(db, projectId, folderId, paperId)
        }
      }
      return { count: ids.size }
    })
  }
}
