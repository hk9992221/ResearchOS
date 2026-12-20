import { AppErrorCode, appError } from '../../errors'
import type { SearchEngine } from './engine'
import type { SearchTarget } from './filters'
import { isEntityType, type EntityRef, type EntityType, type JumpTarget, type Locator, type SourceType } from './types'

interface TargetInput {
  entityType: EntityType
  entityId: string
  projectId: string
  source: SourceType
  locator: Locator
}

/** Resolves the navigation target of a search hit; read-only, writes no Activity. */
export async function jumpTargetFor(
  engine: SearchEngine,
  target: SearchTarget,
  input: TargetInput
): Promise<JumpTarget> {
  const resolved: JumpTarget = {
    kind: input.entityType,
    projectId: input.projectId,
    entityId: input.entityId,
    locator: input.locator,
    paperId: '',
    pdfPath: '',
    source: input.source
  }
  if (input.entityType === 'paper') {
    if (!resolved.projectId) {
      for (const id of engine.projectIds()) {
        try {
          if (engine.workspace.project(id).db.prepare('SELECT 1 FROM project_papers WHERE paper_id = ?').get(input.entityId)) {
            resolved.projectId = id
            break
          }
        } catch { /* unreadable project */ }
      }
    }
    resolved.paperId = input.entityId
    resolved.pdfPath = paperPdfPath(engine, input.entityId, resolved.projectId, input.locator.revisionId)
    return resolved
  }
  if (input.entityType === 'db_record') {
    const row = target.db.prepare('SELECT database_id FROM db_records WHERE id = ? AND deleted_at IS NULL').get(input.entityId) as { database_id: string } | undefined
    if (row) resolved.locator = { ...resolved.locator, databaseId: row.database_id }
  }
  if (input.entityType === 'note' && input.source === 'paper_note') {
    const note = target.db.prepare(`SELECT paper_id FROM notes WHERE id = ?`).get(input.entityId) as
      | { paper_id: string | null }
      | undefined
    if (note !== undefined && note.paper_id !== null && note.paper_id !== '') {
      resolved.paperId = note.paper_id
      resolved.pdfPath = paperPdfPath(engine, note.paper_id, resolved.projectId)
    }
  }
  return resolved
}

/** Absolute path of one paper's local PDF copy; empty when it has none. */
export function paperPdfPath(engine: SearchEngine, paperId: string, projectId?: string, revisionId?: string): string {
  if (projectId) {
    const db = engine.workspace.project(projectId).db
    if (!db.prepare('SELECT 1 FROM project_papers WHERE paper_id=?').get(paperId)) return ''
    if (db.prepare('SELECT 1 FROM paper_sources WHERE paper_id=?').get(paperId)) {
      const hash = db.prepare("SELECT r.file_hash FROM paper_attachments a JOIN paper_attachment_revisions r ON r.attachment_id=a.id JOIN paper_sources s ON s.paper_id=a.paper_id WHERE a.paper_id=? AND a.kind='pdf' AND " +
        (revisionId ? 'r.id=?' : 's.primary_id=a.id AND r.id=a.current_revision')).pluck().get(paperId,...(revisionId ? [revisionId] : []))
      const paths = engine.workspace.paths
      return typeof hash === 'string' ? paths.abs(paths.paperObject(projectId, hash, 'pdf')) : ''
    }
  }
  if (paperId === '') return ''
  const row = engine.workspace.global.db
    .prepare(`SELECT file_path FROM papers WHERE id = ?`)
    .get(paperId) as { file_path: string | null } | undefined
  if (row === undefined || row.file_path === null || row.file_path === '') return ''
  try {
    return engine.workspace.paths.abs(row.file_path)
  } catch {
    return ''
  }
}

/** Resolves an arbitrary entity reference plus locator into a jump target. */
export async function resolveJumpTarget(
  engine: SearchEngine,
  ref: EntityRef,
  locator: Locator
): Promise<JumpTarget> {
  if (!isEntityType(ref.entityType)) {
    throw appError(AppErrorCode.InvalidArgument, `unknown entity type ${JSON.stringify(ref.entityType)}`)
  }
  if (ref.entityId === '') throw appError(AppErrorCode.InvalidArgument, 'entity id is required')

  if (ref.entityType === 'paper') {
    const exists = engine.workspace.global.db
      .prepare(`SELECT 1 AS one FROM papers WHERE id = ?`)
      .get(ref.entityId)
    if (exists === undefined) {
      throw appError(AppErrorCode.NotFound, 'paper does not exist', { details: { entityId: ref.entityId } })
    }
    return {
      kind: 'paper',
      projectId: ref.projectId,
      entityId: ref.entityId,
      locator,
      paperId: ref.entityId,
      pdfPath: paperPdfPath(engine, ref.entityId, ref.projectId, locator.revisionId),
      source: 'paper_metadata'
    }
  }

  if (ref.projectId === '') {
    throw appError(AppErrorCode.InvalidArgument, 'project entities require projectId')
  }
  const db = engine.workspace.project(ref.projectId).db
  let paperId = ''
  if (ref.entityType === 'note') {
    const row = db.prepare(`SELECT paper_id FROM notes WHERE id = ? AND deleted_at IS NULL`).get(ref.entityId) as
      | { paper_id: string | null }
      | undefined
    if (row === undefined) throw targetNotFound('note', ref.entityId)
    paperId = row.paper_id ?? ''
  } else {
    const table =
      ref.entityType === 'db_record' ? 'db_records' : ref.entityType === 'idea' ? 'ideas' : 'experiments'
    const row = db.prepare(`SELECT 1 AS one FROM ${table} WHERE id = ? AND deleted_at IS NULL`).get(ref.entityId)
    if (row === undefined) throw targetNotFound(ref.entityType, ref.entityId)
  }
  return {
    kind: ref.entityType,
    projectId: ref.projectId,
    entityId: ref.entityId,
    locator,
    paperId,
    pdfPath: paperId === '' ? '' : paperPdfPath(engine, paperId,ref.projectId,locator.revisionId),
    source: ''
  }
}

function targetNotFound(entityType: string, entityId: string): Error {
  return appError(AppErrorCode.NotFound, `${entityType} does not exist`, { details: { entityId } })
}

/**
 * Performs the navigation side effect: a PDF opens through the injected
 * opener (the desktop shell may deep-link to a page); everything else needs an
 * in-app navigator. Never writes Activity and never changes data.
 */
export async function openJumpTarget(engine: SearchEngine, target: JumpTarget): Promise<void> {
  if (target.kind === 'paper' || target.kind === 'note') {
    if (target.pdfPath !== '') {
      if (engine.cfg.opener === undefined) {
        throw appError(AppErrorCode.Unsupported, 'no PDF opener is configured', {
          details: { reason: 'open_unsupported', pdfPath: target.pdfPath }
        })
      }
      try {
        await engine.cfg.opener(target.pdfPath)
        return
      } catch (cause) {
        throw appError(AppErrorCode.ExternalUnavailable, 'opening the PDF failed', { cause })
      }
    }
    if (target.kind === 'paper') {
      throw appError(AppErrorCode.Unsupported, 'no PDF copy exists for this paper', {
        details: { reason: 'open_unsupported', entityId: target.entityId }
      })
    }
  }
  if (engine.cfg.navigator !== undefined) {
    try {
      await engine.cfg.navigator(target)
      return
    } catch (cause) {
      throw appError(AppErrorCode.Internal, 'in-app navigation failed', { cause })
    }
  }
  throw appError(
    AppErrorCode.Unsupported,
    `navigation to ${target.kind} is not available in this environment`,
    { details: { reason: 'open_unsupported', locator: target.locator } }
  )
}
