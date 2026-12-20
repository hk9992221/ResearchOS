import type { ResearchPosition } from '@researchos/shared'
import { setImmediate as yieldTurn } from 'node:timers/promises'
import { closeSync, copyFileSync, existsSync, fsyncSync, linkSync, lstatSync, mkdirSync, openSync,
  readFileSync, readSync, realpathSync, renameSync, unlinkSync, writeFileSync } from 'node:fs'
import { basename, dirname, extname, resolve } from 'node:path'
import type Database from 'better-sqlite3'
import type { PaperAttachment } from '@researchos/shared'
import { newId } from '../../../ids'
import { appError, AppErrorCode } from '../../../errors'
import type { Paths } from '../../../paths'
import type { LiteratureContext } from '../context'
import type { PaperRow } from '../types'
import { hashFile } from './files'
import { requireLinked } from './organization'

type Kind = PaperAttachment['kind']
type RecordRow = Omit<PaperAttachment, 'path' | 'missing' | 'primary' | 'original' | 'current' | 'removed'> &
  Record<'primary' | 'original' | 'current' | 'removed', number>
const select = `SELECT a.id, a.paper_id paperId, a.name, a.kind, r.id revisionId, r.file_hash hash,
  r.file_size size, r.parent_revision parentRevision, r.created_at createdAt,
  a.id=s.primary_id AND a.current_revision=r.id AS "primary", r.id=s.original_revision AS original,
  a.current_revision=r.id AS "current", a.removed_at IS NOT NULL AS removed
  FROM paper_attachments a JOIN paper_attachment_revisions r ON r.attachment_id=a.id
  JOIN paper_sources s ON s.paper_id=a.paper_id WHERE a.paper_id=?`

function invalid(message: string): never {
  throw appError(AppErrorCode.InvalidArgument, message)
}

function checkName(input: string): string {
  const name = input.trim()
  if (!name || name.length > 240 || /[\\/:*?"<>|\u0000-\u001f]/u.test(name) || name === '.' || name === '..') {
    invalid('Invalid filename')
  }
  return name
}

function describe(paths: Paths, projectId: string, row: RecordRow): PaperAttachment {
  const path = paths.paperObject(projectId, row.hash, row.kind)
  let missing = true
  try {
    const full = paths.abs(path)
    const info = lstatSync(full)
    missing = full !== resolve(paths.root, path) || !info.isFile() || info.size !== row.size
  } catch { /* A missing file must not hide the record. */ }
  return { ...row, primary: !!row.primary, original: !!row.original, current: !!row.current,
    removed: !!row.removed, missing, path }
}

/** No source row means a legacy paper. An explicit null primary must stay empty. */
export function projectSource(db: Database.Database, paths: Paths, projectId: string, row: PaperRow): PaperRow {
  const source = db.prepare('SELECT primary_id,original_revision,synced_at,attachment_key FROM paper_sources WHERE paper_id=?')
    .get(row.id) as { primary_id: string | null; original_revision: string | null; synced_at: string | null; attachment_key: string | null } | undefined
  if (!source) return row
  const record = source.primary_id && db.prepare(select +
    " AND a.id=? AND r.id=a.current_revision AND a.kind='pdf' AND a.removed_at IS NULL")
    .get(row.id, source.primary_id) as RecordRow | undefined
  const pdf = record ? describe(paths, projectId, record) : null
  return { ...row, filePath: pdf?.path ?? null, fileHash: pdf?.hash ?? null, fileSize: pdf?.size ?? null,
    fileState: pdf?.missing ? 'missing' : 'ok', lastSyncedAt: source.synced_at,
    attachmentKey: source.attachment_key ?? (source.original_revision ? row.attachmentKey : null),
    originalRevision: source.original_revision, ...(pdf ? { revisionId: pdf.revisionId } : {}) }
}

function ensurePdf(path: string) {
  const fd = openSync(path, 'r')
  try {
    const header = Buffer.alloc(1024)
    readSync(fd, header)
    if (!header.includes('%PDF-')) invalid('Invalid PDF')
  } finally { closeSync(fd) }
}

/** Only paths selected in the host are accepted. No client-supplied storage locations. */
export class PaperAttachments {
  constructor(private readonly ctx: LiteratureContext) {}

  private publish(projectId: string, kind: Kind, input: string | Buffer, legacy = false) {
    const paths = this.ctx.workspace.paths
    const dir = paths.abs(paths.projectDir(projectId) + '/attachments/papers')
    if (dir !== resolve(paths.root, paths.projectDir(projectId), 'attachments/papers')) invalid('Invalid attachment directory')
    mkdirSync(dir, { recursive: true })
    const tmp = resolve(dir, newId() + '.tmp')
    try {
      if (typeof input === 'string') {
        if (!lstatSync(input).isFile()) invalid('Expected a regular file')
        if (legacy) {
          // The existing library store publishes replacements by rename, never in place.
          try { linkSync(input, tmp) } catch { copyFileSync(input, tmp) }
        } else copyFileSync(input, tmp)
      } else writeFileSync(tmp, input, { flag: 'wx' })
      if (kind === 'pdf' && !legacy) ensurePdf(tmp)
      const hash = hashFile(tmp)
      const size = lstatSync(tmp).size
      const dest = paths.abs(paths.paperObject(projectId, hash, kind))
      if (dirname(dest) !== dir) invalid('Invalid object path')
      if (!existsSync(dest)) {
        if (!legacy) {
          const fd = openSync(tmp, 'r+')
          try { fsyncSync(fd) } finally { closeSync(fd) }
        }
        renameSync(tmp, dest)
      } else if (realpathSync(dest) !== dest || !lstatSync(dest).isFile() || hashFile(dest) !== hash) {
        throw appError(AppErrorCode.Conflict, 'Stored attachment is damaged')
      }
      return { hash, size }
    } finally { if (existsSync(tmp)) unlinkSync(tmp) }
  }

  private linked(projectId: string, paperId: string, write = false) {
    if (write) this.ctx.requireActive(projectId)
    const db = this.ctx.project(projectId).db
    requireLinked(db, projectId, paperId)
    return db
  }

  private closed = false
  close() { this.closed = true }

  /** Give the event loop a turn between files. Restarting skips every completed row. */
  async migrate() {
    for (const projectId of this.ctx.listProjectIds()) {
      await yieldTurn()
      if (this.closed) return
      try {
        if (this.ctx.projectInfo(projectId).status !== 'active') continue
        const ids = this.ctx.project(projectId).db.prepare(
          'SELECT paper_id FROM project_papers WHERE project_id=? AND paper_id NOT IN (SELECT paper_id FROM paper_sources)'
        ).pluck().all(projectId) as string[]
        for (const id of ids) {
          if (this.closed) return
          try { this.pin(projectId,id) } catch {
            this.ctx.logger?.warn('Could not migrate the original PDF',{projectId,paperId:id})
          }
          await yieldTurn()
        }
      } catch { this.ctx.logger?.warn('Could not migrate project papers',{projectId}) }
    }
  }

  /** Pin an existing managed source exactly once. Missing sources stay repairable. */
  pin(projectId: string, paperId: string, importing = false) {
    const db = this.linked(projectId, paperId)
    if (this.ctx.projectInfo(projectId).status === 'archived') return
    if (db.prepare('SELECT 1 FROM paper_sources WHERE paper_id=?').get(paperId) &&
        (!importing || db.prepare("SELECT 1 FROM paper_attachments WHERE paper_id=? AND kind='pdf'").get(paperId))) return
    const source = this.ctx.global().db.prepare('SELECT file_path,file_hash FROM papers WHERE id=?')
      .get(paperId) as { file_path: string | null; file_hash: string | null } | undefined
    if (!source?.file_path || source.file_path !== this.ctx.workspace.paths.paperPdf(paperId)) return
    const absolute = this.ctx.workspace.paths.abs(source.file_path)
    if (!existsSync(absolute)) return
    const obj = this.publish(projectId, 'pdf', absolute, true)
    if (source.file_hash && obj.hash !== source.file_hash) throw appError(AppErrorCode.Conflict, 'Original PDF changed')
    db.transaction(() => {
      db.prepare('INSERT INTO paper_sources(paper_id,primary_id,original_revision) VALUES(?,?,?) ' +
        'ON CONFLICT(paper_id) DO UPDATE SET primary_id=excluded.primary_id,original_revision=excluded.original_revision').run(paperId, paperId, paperId)
      this.record(db, paperId, paperId, paperId, 'source.pdf', 'pdf', obj, null)
    })()
  }

  private record(db: Database.Database, paperId: string, id: string, revision: string, name: string, kind: Kind,
    obj: { hash: string; size: number }, parent: string | null) {
    const now = this.ctx.now()
    db.prepare(`INSERT INTO paper_attachments(id,paper_id,name,kind,current_revision,created_at)
      VALUES(?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET current_revision=excluded.current_revision`)
      .run(id, paperId, name, kind, revision, now)
    db.prepare(`INSERT INTO paper_attachment_revisions(id,attachment_id,file_hash,file_size,parent_revision,created_at)
      VALUES(?,?,?,?,?,?)`).run(revision, id, obj.hash, obj.size, parent, now)
  }

  list(projectId: string, paperId: string, history = false): PaperAttachment[] {
    this.pin(projectId, paperId)
    const db = this.linked(projectId, paperId)
    const rows = db.prepare(select + (history ? '' : ' AND a.removed_at IS NULL AND a.current_revision=r.id') +
      ' ORDER BY r.created_at DESC,r.rowid DESC').all(paperId) as RecordRow[]
    return rows.map(row => describe(this.ctx.workspace.paths, projectId, row))
  }

  get(projectId: string, paperId: string, revisionId: string): PaperAttachment {
    const db = this.linked(projectId, paperId)
    const row = db.prepare(select + ' AND r.id=?').get(paperId, revisionId) as RecordRow | undefined
    if (!row) throw appError(AppErrorCode.NotFound, 'Attachment not found in this paper')
    return describe(this.ctx.workspace.paths, projectId, row)
  }

  absolute(projectId: string, paperId: string, revisionId: string): string {
    const item = this.get(projectId, paperId, revisionId)
    const full = this.ctx.workspace.paths.abs(item.path)
    if (item.missing || hashFile(full) !== item.hash) throw appError(AppErrorCode.Conflict, 'Attachment missing or damaged')
    return full
  }

  add(projectId: string, paperId: string, path: string, replace?: string) {
    const name = checkName(basename(path))
    return this.store(projectId, paperId, name, extname(name).toLowerCase() === '.pdf' ? 'pdf' : 'file', path, null, replace)
  }

  derive(projectId: string, paperId: string, kind: 'document' | 'translation', input: unknown, parent: string, replace?: string) {
    const source = this.get(projectId, paperId, parent)
    if (source.removed || source.kind !== (kind === 'document' ? 'pdf' : 'document')) invalid('Invalid parent revision')
    return this.store(projectId, paperId, kind === 'document' ? 'document.json' : 'translation.zh-CN.json',
      kind, Buffer.from(JSON.stringify(input)), parent, replace)
  }

  read(projectId: string, paperId: string, revision: string): unknown {
    const item = this.get(projectId, paperId, revision)
    if (item.kind !== 'document' && item.kind !== 'translation') invalid('Expected a reading attachment')
    return JSON.parse(readFileSync(this.absolute(projectId, paperId, revision), 'utf8'))
  }

  private store(projectId: string, paperId: string, name: string, kind: Kind, input: string | Buffer,
    parent: string | null, replace?: string) {
    const db = this.linked(projectId, paperId, true)
    this.pin(projectId, paperId)
    if (replace && !db.prepare('SELECT 1 FROM paper_attachments WHERE paper_id=? AND id=? AND kind=? AND removed_at IS NULL')
      .get(paperId, replace, kind)) invalid('Attachment cannot be replaced')
    const obj = this.publish(projectId, kind, input)
    const id = replace ?? newId()
    const revision = newId()
    db.transaction(() => {
      db.prepare('INSERT OR IGNORE INTO paper_sources(paper_id) VALUES(?)').run(paperId)
      this.record(db, paperId, id, revision, name, kind, obj, parent)
      if (kind === 'pdf') db.prepare('UPDATE paper_sources SET primary_id=COALESCE(primary_id,?) WHERE paper_id=?').run(id, paperId)
    })()
    this.changed(paperId)
    return this.get(projectId, paperId, revision)
  }

  private changed(paperId: string) {
    this.ctx.notifyIndex(paperId, 'paper.updated', '文献附件更新')
  }

  primary(projectId: string, paperId: string, id: string) {
    const db = this.linked(projectId, paperId, true)
    if (!db.prepare("SELECT 1 FROM paper_attachments WHERE paper_id=? AND id=? AND kind='pdf' AND removed_at IS NULL")
      .get(paperId, id)) invalid('Expected an available PDF')
    db.prepare('UPDATE paper_sources SET primary_id=? WHERE paper_id=?').run(id, paperId)
    this.changed(paperId)
  }

  rename(projectId: string, paperId: string, id: string, name: string) {
    const db = this.linked(projectId, paperId, true)
    if (!db.prepare('UPDATE paper_attachments SET name=? WHERE paper_id=? AND id=? AND removed_at IS NULL')
      .run(checkName(name), paperId, id).changes) invalid('Unknown attachment')
  }

  remove(projectId: string, paperId: string, id: string) {
    const db = this.linked(projectId, paperId, true)
    db.transaction(() => {
      if (!db.prepare('UPDATE paper_attachments SET removed_at=? WHERE paper_id=? AND id=? AND removed_at IS NULL')
        .run(this.ctx.now(), paperId, id).changes) invalid('Unknown attachment')
      db.prepare('UPDATE paper_sources SET primary_id=NULL WHERE paper_id=? AND primary_id=?').run(paperId, id)
    })()
    this.changed(paperId)
  }
}

/** Resources and history must check the requested edition, including a non-primary PDF. */
export function hasPaperCopy(db:Database.Database,paths:Paths,paperId:string,legacy:boolean,
  point?:ResearchPosition['reading']) {
  const projectId = db.prepare('SELECT project_id FROM project_papers WHERE paper_id=?').pluck().get(paperId)
  if (typeof projectId !== 'string') return false
  if (!db.prepare('SELECT 1 FROM paper_sources WHERE paper_id=?').get(paperId)) {
    return !point?.document && !point?.translation && (!point?.revision || point.revision === paperId) && legacy
  }
  const row = (id?:string) => db.prepare(select + (id ? ' AND r.id=?' :
    ' AND a.id=s.primary_id AND r.id=a.current_revision AND a.removed_at IS NULL'))
    .get(paperId,...(id ? [id] : [])) as RecordRow|undefined
  const pdf = row(point?.revision)
  if (!pdf || pdf.kind !== 'pdf') return false
  if (!point?.document) return !point?.translation && !describe(paths,projectId,pdf).missing
  const document = row(point.document)
  if (!document || document.kind !== 'document' || document.parentRevision !== pdf.revisionId ||
      describe(paths,projectId,document).missing) return false
  if (!point.translation || point.mode === 'original') return true
  const translation = row(point.translation)
  return !!translation && translation.kind === 'translation' && translation.parentRevision === document.revisionId &&
    !describe(paths,projectId,translation).missing
}
