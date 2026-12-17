import type { DuplicateGroup, LibraryOrganization, OrganizePatch, PaperFilters, PaperTag, ProjectPaper } from '@researchos/shared'
import type { Db } from '../../../db/open'
import { appError, AppErrorCode } from '../../../errors'
import { newId } from '../../../ids'
import type { LiteratureContext } from '../context'
import { paperMetadataOf } from '../types'
import { extractDoi } from './bibliography'
import { requireFolder } from './folders'
import { matchingPapers, paperView } from './query'

export function requireLinked(db: Db, projectId: string, paperId: string) {
  if (!db.prepare('SELECT 1 FROM project_papers WHERE project_id = ? AND paper_id = ?').get(projectId, paperId)) {
    throw appError(AppErrorCode.NotFound, '文献未关联到当前项目')
  }
}

const key = (s: string) => s.trim().normalize('NFC').toLowerCase()

export class PaperOrganization {
  constructor(protected readonly ctx: LiteratureContext) {}

  protected write<T>(projectId: string, fn: (db: Db) => T): T {
    this.ctx.requireActive(projectId)
    const handle = this.ctx.workspace.project(projectId)
    return this.ctx.inTx(handle, () => fn(handle.db))
  }

  organization(projectId: string): LibraryOrganization {
    const { db } = this.ctx.project(projectId)
    const tags = new Map<string, PaperTag>()
    for (const raw of db.prepare("SELECT tags FROM paper_library WHERE tags <> '[]'").pluck().iterate()) {
      for (const tag of JSON.parse(String(raw)) as PaperTag[]) tags.set(key(tag.name), tag)
    }
    const rows = db.prepare('SELECT id, name, filters FROM smart_folders ORDER BY name_key').all() as
      Array<{ id: string; name: string; filters: string }>
    return {
      tags: [...tags.values()].sort((a, b) => a.name.localeCompare(b.name)),
      smartFolders: rows.map(row => ({ ...row, filters: JSON.parse(row.filters) as PaperFilters }))
    }
  }

  organize(projectId: string, paperIds: string[], patch: OrganizePatch) {
    return this.write(projectId, db => {
      const ids = new Set(paperIds)
      const load = db.prepare(`SELECT COALESCE(l.tags,'[]') AS tags FROM project_papers p
        LEFT JOIN paper_library l USING(project_id,paper_id) WHERE p.project_id = ? AND p.paper_id = ?`).pluck()
      const save = db.prepare(`INSERT INTO paper_library(project_id,paper_id,reading_status,tags)
        VALUES (?, ?, COALESCE(?, 'unread'), ?) ON CONFLICT(project_id,paper_id)
        DO UPDATE SET tags=excluded.tags, reading_status=COALESCE(?,reading_status)`)
      for (const id of ids) {
        const raw = load.get(projectId, id)
        if (typeof raw !== 'string') throw appError(AppErrorCode.NotFound, '文献未关联到当前项目')
        const tags = new Map((JSON.parse(raw) as PaperTag[]).map(t => [key(t.name), t]))
        for (const name of patch.removeTags ?? []) tags.delete(key(name))
        for (const t of patch.addTags ?? []) tags.set(key(t.name), { name: t.name.trim().normalize('NFC'), color: t.color })
        if (tags.size > 100) throw appError(AppErrorCode.InvalidArgument, '每篇文献最多使用 100 个标签')
        save.run(projectId, id, patch.readingStatus ?? null, JSON.stringify([...tags.values()]), patch.readingStatus ?? null)
      }
      return { count: ids.size }
    })
  }

  saveSmart(projectId: string, name: string, filters: PaperFilters) {
    return this.write(projectId, db => {
      if (filters.folderId) requireFolder(db, filters.folderId)
      if (db.prepare('SELECT 1 FROM smart_folders WHERE name_key = ?').get(key(name))) {
        throw appError(AppErrorCode.Conflict, '已有同名智能文件夹')
      }
      const id = newId(this.ctx.clock)
      db.prepare('INSERT INTO smart_folders(id,name,name_key,folder_id,filters) VALUES (?,?,?,?,?)')
        .run(id, name.trim(), key(name), filters.folderId ?? null, JSON.stringify(filters))
      return { id }
    })
  }

  deleteSmart(projectId: string, id: string) {
    return this.write(projectId, db => ({ deleted: db.prepare('DELETE FROM smart_folders WHERE id=?').run(id).changes > 0 }))
  }

  duplicates(projectId: string): DuplicateGroup[] {
    // Report the strongest reason once for each pair. A title is a suggestion, never an automatic merge.
    const groups = new Map<string, { reason: DuplicateGroup['reason']; ids: Set<string> }>()
    const rows = new Map<string, ReturnType<typeof paperView>>()
    for (const { row, linkedAt, noteId } of matchingPapers(this.ctx, { projectId }, true)) {
      const meta = paperMetadataOf(row)
      const candidates = {
        doi: extractDoi(meta.doi),
        hash: row.fileHash,
        title: key(meta.title).normalize('NFKC').replace(/[\p{P}\p{Z}\s]+/gu, '')
      }
      for (const reason of ['doi', 'hash', 'title'] as const) {
        const value = candidates[reason]
        if (!value) continue
        const id = reason + ':' + value
        if (!groups.has(id)) groups.set(id, { reason, ids: new Set() })
        groups.get(id)!.ids.add(row.id)
      }
      rows.set(row.id, paperView(this.ctx, row, { linkedAt, noteId, broken: row.fileState === 'missing' }))
    }
    const result: DuplicateGroup[] = []
    const seen = new Set<string>()
    for (const reason of ['doi', 'hash', 'title'] as const) {
      for (const group of groups.values()) {
        if (group.reason !== reason || group.ids.size < 2) continue
        const signature = [...group.ids].join(',')
        if (seen.has(signature)) continue
        seen.add(signature)
        result.push({ reason, papers: [...group.ids].map(id => rows.get(id)! as ProjectPaper) })
      }
    }
    return result
  }

  /** Keep every source link, note and annotation attached to its own PDF. */
  merge(projectId: string, primaryId: string, otherIds: string[]) {
    return this.write(projectId, db => {
      const ids = new Set(otherIds)
      if (ids.has(primaryId) || !ids.size) throw appError(AppErrorCode.InvalidArgument, '请选择不同版本')
      const version = db.prepare('SELECT 1 FROM paper_versions WHERE paper_id = ?')
      for (const id of [primaryId, ...ids]) {
        requireLinked(db, projectId, id)
        if (version.get(id)) throw appError(AppErrorCode.Conflict, '该文献已合并，请刷新列表')
      }
      const insert = db.prepare('INSERT INTO paper_versions(project_id,paper_id,primary_id) VALUES(?,?,?)')
      const flatten = db.prepare('UPDATE paper_versions SET primary_id=? WHERE primary_id=?')
      for (const id of ids) {
        flatten.run(primaryId, id)
        insert.run(projectId, id, primaryId)
      }
      return { count: ids.size }
    })
  }

  unmerge(projectId: string, paperId: string) {
    return this.write(projectId, db => ({
      count: db.prepare('DELETE FROM paper_versions WHERE project_id=? AND primary_id=?').run(projectId, paperId).changes
    }))
  }
}
