/**
 * Zotero import. Preview is strictly
 * read-only. Import is serial: one Zotero item at a time, each with its own
 * outcome; a failure never rolls back earlier successes. De-duplication is
 * `(zotero_library_id, zotero_key)`, the copy is hashed while it is written,
 * `paper.imported` is emitted in the project transaction and the index hook is
 * notified after commit.
 */
import type { ImportOutcome, ImportPreview, ImportPreviewEntry, ImportReport } from '@researchos/shared'

import { appError, AppErrorCode } from '../../../errors'
import { newId } from '../../../ids'
import type { LiteratureContext } from '../context'
import type { Actor } from '../../../schema'
import {
  type ZoteroAttachmentRecord,
  type ZoteroItemRecord,
  type ZoteroReader
} from '../types'
import { authorsOf, yearOf } from '../types'
import { metadataJson, toPaperMetadata } from '../zotero/metadata'
import { PaperAttachments } from './attachments'
import { hashFile } from './files'
import { findPaperByZotero, projectRow } from './query'
import { addToFolder, ensureFolder, requireFolder } from './folders'

const PAGE_LIMIT = 100
const TITLE_LIMIT = 80

interface SourceFolder {
  key: string
  parentKey: string | null
  name: string
  items: Set<string>
}

export interface ImportSelectionInternal {
  folderId?: string
  preserveFolders?: boolean
  libraryId: string
  collectionKeys: string[]
  includeSubcollections: boolean
  itemKeys: string[]
  attachmentChoices: Record<string, string>
}

export function normalizeSelection(selection: ImportSelectionInternal): ImportSelectionInternal {
  return {
    libraryId: selection.libraryId.trim() === '' ? '0' : selection.libraryId.trim(),
    folderId: selection.folderId,
    preserveFolders: selection.preserveFolders,
    collectionKeys: selection.collectionKeys.filter((key) => key.trim() !== ''),
    includeSubcollections: selection.includeSubcollections,
    itemKeys: selection.itemKeys.filter((key) => key.trim() !== ''),
    attachmentChoices: { ...selection.attachmentChoices }
  }
}

function isPdfAttachment(attachment: ZoteroAttachmentRecord): boolean {
  if (attachment.contentType.toLowerCase() === 'application/pdf') return true
  return attachment.filename.toLowerCase().endsWith('.pdf')
}

function pdfAttachments(attachments: ZoteroAttachmentRecord[]): ZoteroAttachmentRecord[] {
  return attachments.filter(isPdfAttachment)
}

function chooseAttachment(
  attachments: ZoteroAttachmentRecord[],
  choiceKey: string
): { attachment: ZoteroAttachmentRecord | null; status: 'ok' | 'no_pdf' | 'needs_choice' } {
  if (choiceKey !== '') {
    const chosen = attachments.find((attachment) => attachment.key === choiceKey)
    if (chosen === undefined) {
      throw appError(AppErrorCode.NotFound, `Zotero 附件 ${choiceKey} 不存在`, {
        details: { attachment_key: choiceKey }
      })
    }
    if (!isPdfAttachment(chosen)) {
      throw appError(AppErrorCode.InvalidArgument, `附件 ${choiceKey} 不是 PDF`, {
        details: { attachment_key: choiceKey }
      })
    }
    return { attachment: chosen, status: 'ok' }
  }
  const pdfs = pdfAttachments(attachments)
  if (pdfs.length === 0) return { attachment: null, status: 'no_pdf' }
  if (pdfs.length === 1) return { attachment: pdfs[0] ?? null, status: 'ok' }
  return { attachment: null, status: 'needs_choice' }
}

function truncate(text: string, limit: number): string {
  const characters = Array.from(text)
  return characters.length <= limit ? text : characters.slice(0, limit).join('')
}

async function expandItems(
  reader: ZoteroReader,
  selection: ImportSelectionInternal
) {
  const folders: SourceFolder[] = []
  const items: ZoteroItemRecord[] = []
  const errors: Array<{ key: string; message: string }> = []
  const seen = new Set<string>()
  const append = (item: ZoteroItemRecord): void => {
    if (item.itemType.toLowerCase() === 'note' || item.itemType.toLowerCase() === 'attachment') return
    if (seen.has(item.key)) return
    seen.add(item.key)
    items.push(item)
  }

  if (selection.collectionKeys.length > 0) {
    const collections = await reader.listCollections(selection.libraryId)
    const byKey = new Map(collections.map((collection) => [collection.key, collection]))
    const children = new Map<string, typeof collections>()
    for (const collection of collections) {
      const bucket = children.get(collection.parentKey) ?? []
      bucket.push(collection)
      children.set(collection.parentKey, bucket)
    }
    const visited = new Set<string>()
    const selected = new Set(selection.collectionKeys)
    const visit = async (key: string, parentKey: string | null): Promise<void> => {
      if (visited.has(key)) return
      visited.add(key)
      const folder = { key, parentKey, name: byKey.get(key)!.name, items: new Set<string>() }
      if (selection.preserveFolders) folders.push(folder)
      let offset = 0
      for (;;) {
        const page = await reader.listItems(selection.libraryId, key, {
          offset,
          limit: PAGE_LIMIT,
          query: ''
        })
        for (const item of page.items) {
          append(item)
          if (selection.preserveFolders) folder.items.add(item.key)
        }
        if (page.items.length === 0) break
        offset += page.items.length
        if (page.total > 0 && offset >= page.total) break
      }
      for (const child of children.get(key) ?? []) {
        if (selection.includeSubcollections || (selection.preserveFolders && selected.has(child.key))) {
          await visit(child.key, key)
        }
      }
    }
    // When a request names both an ancestor and a descendant, expand the ancestor first.
    const hasSelectedParent = (key: string): boolean => {
      const seen = new Set<string>()
      let parent = byKey.get(key)?.parentKey
      while (parent && !seen.has(parent)) {
        if (selected.has(parent)) return true
        if (!selection.includeSubcollections) break
        seen.add(parent)
        parent = byKey.get(parent)?.parentKey
      }
      return false
    }
    for (const key of selected) {
      if (!byKey.has(key)) {
        throw appError(AppErrorCode.NotFound, `Zotero 分类 ${key} 不存在`, {
          details: { collection_key: key }
        })
      }
      if (!selection.preserveFolders || !hasSelectedParent(key)) await visit(key, null)
    }
    // A cycle in upstream data may have left a component without a root.
    for (const key of selected) if (!visited.has(key)) await visit(key, null)
  }

  for (const key of selection.itemKeys) {
    try {
      append(await reader.getItem(selection.libraryId, key))
    } catch (error) {
      errors.push({ key, message: error instanceof Error ? error.message : String(error) })
    }
  }
  return { items, errors, folders }
}

async function previewEntry(
  ctx: LiteratureContext,
  projectId:string,
  reader: ZoteroReader,
  item: ZoteroItemRecord,
  attachments: ZoteroAttachmentRecord[],
  choice: string
): Promise<ImportPreviewEntry> {
  const meta = toPaperMetadata(item)
  const chosen = chooseAttachment(attachments, choice)
  const existing = findPaperByZotero(ctx, item.libraryId, item.key)
  const warnings: string[] = []
  if (existing !== null) {
    const local = projectRow(ctx,projectId,existing.id)
    try {
      ctx.files.stat(existing.id,local.filePath)
    } catch {
      warnings.push('local_file_missing')
    }
    if (chosen.attachment !== null) {
      try {
        const resolved = await reader.resolveAttachment(chosen.attachment)
        const sourceHash = hashFile(resolved.path)
        if (local.fileHash !== null && local.fileHash !== sourceHash) {
          warnings.push('source_hash_differs')
        }
      } catch {
        warnings.push('attachment_unresolved')
      }
    }
  }
  return {
    libraryId: item.libraryId,
    key: item.key,
    title: meta.title,
    creators: meta.creators.map((creator) => authorsOf([creator])),
    year: yearOf(item.date) === 0 ? null : yearOf(item.date),
    alreadyImported: existing !== null,
    pdfFound: chosen.status !== 'no_pdf' || (existing !== null && !warnings.includes('local_file_missing')),
    attachmentKey: chosen.attachment?.key ?? null,
    warnings
  }
}

export async function previewImport(
  ctx: LiteratureContext,
  projectId: string,
  raw: ImportSelectionInternal
): Promise<ImportPreview> {
  return (await prepareImport(ctx, projectId, raw)).preview
}

async function prepareImport(ctx: LiteratureContext, projectId: string, raw: ImportSelectionInternal) {
  ctx.requireActive(projectId)
  if (raw.folderId) requireFolder(ctx.project(projectId).db, raw.folderId)
  const selection = normalizeSelection(raw)
  if (selection.libraryId !== '0') {
    throw appError(AppErrorCode.InvalidArgument, 'v1 仅支持个人库（library_id="0"）', {
      details: { field: 'library_id' }
    })
  }
  if (selection.collectionKeys.length === 0 && selection.itemKeys.length === 0) {
    throw appError(AppErrorCode.InvalidArgument, '导入选择为空：请选择条目或分类')
  }
  const reader = await ctx.requireZotero().reader()
  const expanded = await expandItems(reader, selection)
  const entries: ImportPreviewEntry[] = []
  for (const item of expanded.items) {
    try {
      const attachments = await reader.listAttachments(selection.libraryId, item.key)
      entries.push(
        await previewEntry(
          ctx,projectId,
          reader,
          item,
          attachments,
          selection.attachmentChoices[item.key] ?? ''
        )
      )
    } catch (error) {
      expanded.errors.push({
        key: item.key,
        message: error instanceof Error ? error.message : String(error)
      })
    }
  }
  const preview: ImportPreview = {
    ...(selection.preserveFolders ? { folderCount: expanded.folders.length } : {}),
    entries,
    importable: entries.filter((entry) => entry.pdfFound && !entry.alreadyImported).length,
    alreadyPresent: entries.filter((entry) => entry.alreadyImported).length,
    missingPdf: entries.filter((entry) => !entry.pdfFound).length,
    errors: expanded.errors
  }
  return { preview, folders: expanded.folders, reader, selection }
}

function importSummary(title: string): string {
  const trimmed = title.trim()
  return trimmed === '' ? '导入文献' : `导入文献《${truncate(trimmed, TITLE_LIMIT)}》`
}

/** The project link and all memberships must either commit together or leave no new links. */
export function linkImported(
  ctx: LiteratureContext,
  projectId: string,
  item: { libraryId: string; key: string; title: string },
  paperId: string,
  fileHash: string | null,
  actor: Actor,
  folderIds: readonly string[],
  created: boolean,
  sourcePath?: string,
  attachmentKey?: string
): ImportOutcome {
  ctx.requireActive(projectId)
  const handle = ctx.workspace.project(projectId)
  const changed = ctx.inTx(handle, () => {
    const linked = handle.db.prepare(
      `INSERT INTO project_papers(project_id, paper_id, linked_at, linked_by)
       VALUES (?, ?, ?, ?) ON CONFLICT(project_id, paper_id) DO NOTHING`
    ).run(projectId, paperId, ctx.now(), actor === 'mcp' ? 'mcp' : 'user').changes
    const db = handle.db
    const legacy = ctx.global().db.prepare('SELECT file_path,file_hash FROM papers WHERE id=?')
      .get(paperId) as {file_path:string|null;file_hash:string|null}
    // Preserve a pre-migration selection until the user explicitly accepts a Zotero replacement.
    if (!linked && legacy.file_path) new PaperAttachments(ctx).pin(projectId, paperId)
    const empty = !db.prepare("SELECT 1 FROM paper_attachments WHERE paper_id=? AND kind='pdf'").get(paperId)
    let attached = false
    if (fileHash && empty) {
      const attachments = new PaperAttachments(ctx)
      if (fileHash === legacy.file_hash && !ctx.files.missing(paperId)) {
        attachments.pin(projectId, paperId, true)
        attached = true
      } else if (sourcePath) {
        db.prepare('INSERT OR IGNORE INTO paper_sources(paper_id) VALUES(?)').run(paperId)
        const stored = attachments.add(projectId, paperId, sourcePath)
        if (stored.hash !== fileHash || stored.kind !== 'pdf') throw appError(AppErrorCode.Conflict, 'Zotero PDF changed during import')
        attached = true
      }
    }
    if (attached && attachmentKey) {
      db.prepare('UPDATE paper_sources SET attachment_key=? WHERE paper_id=?').run(attachmentKey, paperId)
    }
    if (linked && !attached && legacy.file_path) {
      db.prepare('INSERT OR IGNORE INTO paper_sources(paper_id) VALUES(?)').run(paperId)
    }
    let filed = false
    for (const folderId of folderIds) {
      requireFolder(handle.db, folderId)
      if (addToFolder(handle.db, projectId, folderId, paperId)) filed = true
    }
    if (linked) {
      ctx.events.emit(handle, {
        type: 'paper.imported', entityType: 'paper', entityId: paperId,
        new: {
          zotero_library_id: item.libraryId, zotero_key: item.key, file_hash: fileHash,
          project_id: projectId, reused: !created
        },
        summary: importSummary(item.title),
        actor
      })
    }
    return !!linked || filed || attached
  })
  ctx.notifyIndex(paperId, 'paper.imported', '导入文献')
  return {
    libraryId: item.libraryId, key: item.key, paperId,
    status: created ? 'imported' : changed ? 'reused' : 'skipped',
    warnings: [], error: null
  }
}

/** Only used for a fresh global row when the project transaction failed. */
export function discardNewCopy(ctx: LiteratureContext, projectId: string, paperId: string) {
  const linked = ctx.project(projectId).db.prepare('SELECT 1 FROM project_papers WHERE paper_id = ?').get(paperId)
  if (linked) return
  ctx.global().db.prepare('DELETE FROM papers WHERE id = ?').run(paperId)
  ctx.files.remove(paperId)
}

async function importOne(
  ctx: LiteratureContext,
  reader: ZoteroReader,
  projectId: string,
  selection: ImportSelectionInternal,
  item: ZoteroItemRecord,
  folderIds: readonly string[],
  actor: Actor
): Promise<ImportOutcome> {
  const outcome: ImportOutcome = {
    libraryId: item.libraryId,
    key: item.key,
    paperId: null,
    status: 'failed',
    warnings: [],
    error: null
  }
  try {
    const attachments = await reader.listAttachments(selection.libraryId, item.key)
    const chosen = chooseAttachment(attachments, selection.attachmentChoices[item.key] ?? '')
    const existing = findPaperByZotero(ctx, item.libraryId, item.key)
    if (chosen.status === 'no_pdf') {
      outcome.status = 'skipped'
      outcome.warnings.push('no_pdf_attachment')
      return outcome
    }
    if (chosen.status === 'needs_choice') {
      outcome.status = 'needs_attachment'
      outcome.warnings.push('multiple_pdf_attachments')
      return outcome
    }
    const attachment = chosen.attachment
    if (attachment === null) {
      outcome.status = 'skipped'
      return outcome
    }

    if (existing !== null) {
      let sourceHash: string | null = null
      let sourcePath: string | undefined
      try {
        sourcePath = (await reader.resolveAttachment(attachment)).path
        sourceHash = hashFile(sourcePath)
      } catch {
        // The local copy is authoritative; a missing source is only a warning.
      }
      const linked = linkImported(ctx, projectId, item, existing.id, sourceHash, actor, folderIds, false, sourcePath, attachment.key)
      const selected = projectRow(ctx,projectId,existing.id)
      if (sourceHash !== null && selected.fileHash !== null && sourceHash !== selected.fileHash) {
        linked.warnings.push('source_hash_differs')
      }
      try {
        ctx.files.stat(existing.id,selected.filePath)
      } catch {
        linked.warnings.push('local_file_missing')
      }
      return linked
    }

    const resolved = await reader.resolveAttachment(attachment)
    if (!resolved.path.toLowerCase().endsWith('.pdf')) {
      throw appError(AppErrorCode.InvalidArgument, '附件不是 PDF')
    }
    const tempId = newId(ctx.clock)
    const stored = ctx.files.store(tempId, resolved.path, resolved.size)
    const metadata = metadataJson(item)
    const now = ctx.now()
    let result: { created: boolean; id: string }
    try {
      result = ctx.inTx(ctx.global(), () => {
        const inserted = ctx
          .global()
          .db.prepare(
            `INSERT INTO papers(id, zotero_library_id, zotero_key, attachment_key, metadata,
               file_path, file_hash, file_size, file_state, source_state, imported_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'ok', 'ok', ?, ?)
             ON CONFLICT(zotero_library_id, zotero_key) DO NOTHING`
          )
          .run(
            tempId,
            item.libraryId,
            item.key,
            attachment.key,
            metadata,
            stored.relativePath,
            stored.hash,
            stored.size,
            now,
            now
          )
        if (inserted.changes === 1) return { created: true, id: tempId }
        const row = ctx
          .global()
          .db.prepare(`SELECT id FROM papers WHERE zotero_library_id = ? AND zotero_key = ?`)
          .get(item.libraryId, item.key) as { id: string } | undefined
        if (row === undefined) throw new Error('papers upsert conflict without an existing row')
        return { created: false, id: row.id }
      })
    } catch (error) {
      ctx.files.remove(tempId)
      throw error
    }

    if (!result.created) {
      ctx.files.remove(tempId)
      return linkImported(ctx, projectId, item, result.id, stored.hash, actor, folderIds, false, resolved.path, attachment.key)
    }

    try {
      return linkImported(ctx, projectId, item, tempId, stored.hash, actor, folderIds, true, resolved.path, attachment.key)
    } catch (error) {
      discardNewCopy(ctx, projectId, tempId)
      throw error
    }
  } catch (error) {
    outcome.status = 'failed'
    outcome.error = error instanceof Error ? error.message : String(error)
    return outcome
  }
}

export async function runImport(
  ctx: LiteratureContext,
  projectId: string,
  raw: ImportSelectionInternal,
  actor: Actor,
  progress?: (percent: number, stage: string) => void,
  signal?: AbortSignal
): Promise<ImportReport> {
  ctx.requireActive(projectId)
  if (actor === 'ai') {
    throw appError(AppErrorCode.InvalidArgument, '导入不支持 AI 操作者')
  }
  const { preview, selection, folders, reader } = await prepareImport(ctx, projectId, raw)
  signal?.throwIfAborted()
  const memberships = new Map<string, string[]>()
  const created = new Map<string, string>()
  ctx.requireActive(projectId)
  const handle = ctx.project(projectId)
  ctx.inTx(handle, () => {
    if (selection.folderId) requireFolder(handle.db, selection.folderId)
    for (const folder of folders) {
      const parent = folder.parentKey === null ? selection.folderId ?? null : created.get(folder.parentKey)!
      const id = ensureFolder(ctx, handle.db, parent, folder.name)
      created.set(folder.key, id)
      for (const key of folder.items) {
        const ids = memberships.get(key) ?? []
        ids.push(id)
        memberships.set(key, ids)
      }
    }
  })
  const outcomes: ImportOutcome[] = preview.errors.map((entry) => ({
    libraryId: selection.libraryId,
    key: entry.key,
    paperId: null,
    status: 'failed',
    warnings: [],
    error: entry.message
  }))
  const total = preview.entries.length
  for (let index = 0; index < preview.entries.length; index += 1) {
    signal?.throwIfAborted()
    const entry = preview.entries[index]
    if (entry === undefined) continue
    let item: ZoteroItemRecord
    try {
      item = await reader.getItem(selection.libraryId, entry.key)
    } catch (error) {
      outcomes.push({
        libraryId: selection.libraryId,
        key: entry.key,
        paperId: null,
        status: 'failed',
        warnings: [],
        error: error instanceof Error ? error.message : String(error)
      })
      progress?.(Math.round(((index + 1) / Math.max(total, 1)) * 100), entry.key)
      continue
    }
    signal?.throwIfAborted()
    const ids = memberships.get(entry.key) ?? (selection.folderId ? [selection.folderId] : [])
    outcomes.push(await importOne(ctx, reader, projectId, selection, item, ids, actor))
    progress?.(Math.round(((index + 1) / Math.max(total, 1)) * 100), entry.key)
  }
  const rootFolderId = folders[0] && created.get(folders[0].key)
  return {
    ...importReport(outcomes),
    ...(rootFolderId ? { rootFolderId, folderCount: created.size } : {})
  }
}

export function importReport(outcomes: ImportOutcome[]): ImportReport {
  return {
    state: 'succeeded',
    progress: 100,
    outcomes,
    imported: outcomes.filter((outcome) => outcome.status === 'imported').length,
    reused: outcomes.filter((outcome) => outcome.status === 'reused').length,
    skipped: outcomes.filter((outcome) => outcome.status === 'skipped' || outcome.status === 'needs_attachment').length,
    failed: outcomes.filter((outcome) => outcome.status === 'failed').length,
    warnings: [],
    error: null
  }
}

export function importPreviewSummary(preview: ImportPreview): string {
  return `${preview.importable} 个可导入，${preview.alreadyPresent} 个已存在，${preview.missingPdf} 个缺少 PDF`
}