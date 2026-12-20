/**
 * Literature service facade: Zotero browsing, import, project papers, Paper
 * Notes, Literature Overview, manual sync and PDF annotations. IPC and MCP both
 * call this class; neither reaches into the libraries directly.
 */
import type {
  BibTeXRequest,
  ImportPreview,
  ImportReport,
  ImportSelection,
  LiteratureOverview,
  OverviewComparisonRow,
  PaperAnnotation,
  PaperNoteFields,
  PaperNoteView,
  PaperPage,
  PaperListQuery,
  PaperView,
  ReferenceResolution,
  SyncApplyResult,
  SyncDecision,
  SyncReport,
  ZoteroCollection,
  ZoteroItem,
  ZoteroItemPage,
  ZoteroLibrary,
  ZoteroStatus
} from '@researchos/shared'

import type { Actor } from '../../schema'
import { appError, AppErrorCode } from '../../errors'
import type { LiteratureContextOptions, ProjectInfo } from './context'
import { LiteratureContext } from './context'
import {
  createAnnotation,
  deleteAnnotation,
  listAnnotations,
  updateAnnotation,
  type AnnotationPatch,
  type CreateAnnotationInput
} from './annotations'
import {
  findPaperNoteRow,
  findPaperNoteRowById,
  getPaperNote,
  createPaperNote,
  savePaperNoteBody,
  updatePaperNote,
  type PaperNotePatch
} from './library/papernote'
import {
  comparison,
  getOverview,
  resolveReferences,
  saveOverview
} from './library/overview'
import {
  getPaper,
  getPaperRow,
  linkPaper,
  listGlobalPapers,
  listPaperProjects,
  projectPapers,
  reconcilePaper,
  unlinkPaper
} from './library/query'
import {
  previewImport,
  runImport,
  type ImportSelectionInternal
} from './library/import'
import { refreshMetadata, syncApply, syncCheck, type MetadataRefreshReport } from './library/sync'
import { LiteraturePdfService } from './pdf-reader'
import { LiteratureMatrixService, type MatrixAi } from './matrix'
import { LiteratureJobStore } from './jobs'
import { ReadingGeneration, type GenerationOptions } from './generation'
import { PaperReading } from './reading'
import { PaperAttachments } from './library/attachments'
import { PaperFolders, requireFolder } from './library/folders'
import { exportBibTeX } from './library/bibtex'
import { importDirectory } from './library/directory'
import { LibraryService, type LibraryOptions } from './library/automation'
import { authorsOf, type ZoteroAttachmentRecord, type ZoteroItemRecord, type ZoteroReader } from './types'
import { toPaperMetadata } from './zotero/metadata'
import type { ZoteroConnection } from './zotero/connection'

export interface LiteratureModuleOptions extends LiteratureContextOptions {
  library?: LibraryOptions
  generation?: GenerationOptions
  matrixAi?: MatrixAi
  connection?: ZoteroConnection
  jobs?: LiteratureJobStore
}

function unavailableStatus(message: string): ZoteroStatus {
  return {
    available: false,
    mode: 'unavailable',
    dataDir: null,
    localApiUrl: 'http://127.0.0.1:23119',
    profileDir: null,
    databasePath: null,
    storageDir: null,
    lastError: message,
    diagnostics: [message]
  }
}

function toPublicSelection(selection: ImportSelection): ImportSelectionInternal {
  if (selection.kind === 'items') {
    return {
      libraryId: selection.libraryId,
      folderId: selection.folderId,
      collectionKeys: [],
      includeSubcollections: false,
      itemKeys: [...selection.itemKeys],
      attachmentChoices: {}
    }
  }
  return {
    libraryId: selection.libraryId,
    folderId: selection.folderId,
    preserveFolders: true,
    collectionKeys: [selection.collectionKey],
    includeSubcollections: selection.includeSubcollections === true,
    itemKeys: [],
    attachmentChoices: {}
  }
}

function itemView(
  item: ZoteroItemRecord,
  attachments: readonly ZoteroAttachmentRecord[]
): ZoteroItem {
  const meta = toPaperMetadata(item)
  return {
    libraryId: item.libraryId,
    key: item.key,
    itemType: item.itemType,
    title: item.title,
    creators: item.creators.map((creator) => authorsOf([creator])),
    year: meta.year === 0 ? null : String(meta.year),
    doi: item.doi === '' ? null : item.doi,
    collections: [...item.collections],
    attachments: attachments.map((attachment) => ({
      key: attachment.key,
      title: attachment.filename,
      contentType: attachment.contentType === '' ? null : attachment.contentType,
      filename: attachment.filename === '' ? null : attachment.filename,
      resolvable: attachment.size > 0
    })),
    metadata: item.raw
  }
}

export class LiteratureModule {
  readonly generation: ReadingGeneration
  readonly reading: PaperReading
  readonly attachments: PaperAttachments
  readonly ctx: LiteratureContext
  readonly jobs: LiteratureJobStore
  readonly folders: PaperFolders
  readonly library: LibraryService
  readonly matrix: LiteratureMatrixService
  readonly pdf: LiteraturePdfService
  private readonly connection: ZoteroConnection | undefined

  constructor(options: LiteratureModuleOptions) {
    this.ctx = new LiteratureContext(options)
    this.attachments = new PaperAttachments(this.ctx)
    this.reading = new PaperReading(this.ctx, this.attachments)
    this.folders = new PaperFolders(this.ctx)
    this.library = new LibraryService(this.ctx, options.library ?? {})
    this.pdf = new LiteraturePdfService(this.ctx, options.library?.parser)
    this.matrix = new LiteratureMatrixService(this.ctx, options.library?.parser, options.matrixAi)
    this.connection = options.connection
    this.jobs = options.jobs ?? new LiteratureJobStore(this.ctx.clock)
    this.generation = new ReadingGeneration(this.ctx, this.attachments, this.reading, this.jobs, options.generation)
  }

  context(): LiteratureContext {
    return this.ctx
  }

  /* ------------------------------------------------------------- Zotero */

  async zoteroStatus(): Promise<ZoteroStatus> {
    if (this.connection === undefined) {
      return unavailableStatus('Zotero 未配置')
    }
    return this.connection.status()
  }

  private async reader(): Promise<ZoteroReader> {
    return this.ctx.requireZotero().reader()
  }

  async zoteroLibraries(): Promise<ZoteroLibrary[]> {
    const reader = await this.reader()
    const libraries = await reader.listLibraries()
    return libraries.map((library) => ({
      id: library.id,
      name: library.name,
      type: 'user' as const,
      itemCount: null
    }))
  }

  async zoteroCollections(libraryId: string): Promise<ZoteroCollection[]> {
    const reader = await this.reader()
    const collections = await reader.listCollections(libraryId)
    return collections.map((collection) => ({
      libraryId: libraryId === '' ? '0' : libraryId,
      key: collection.key,
      name: collection.name,
      parentKey: collection.parentKey === '' ? null : collection.parentKey,
      itemCount: collection.itemCount
    }))
  }

  async zoteroItems(input: {
    libraryId: string
    collectionKey?: string
    query?: string
    limit?: number
    offset?: number
  }): Promise<ZoteroItemPage> {
    const reader = await this.reader()
    const limit = Math.min(Math.max(1, Math.trunc(input.limit ?? 50)), 100)
    const offset = Math.max(0, Math.trunc(input.offset ?? 0))
    const page = await reader.listItems(input.libraryId, input.collectionKey ?? '', {
      offset,
      limit,
      query: input.query ?? ''
    })
    const items: ZoteroItem[] = []
    for (const item of page.items) {
      const attachments = await reader.listAttachments(input.libraryId, item.key)
      items.push(itemView(item, attachments))
    }
    const next = offset + page.items.length
    return {
      items,
      total: page.total,
      nextCursor: page.total > next ? String(next) : null
    }
  }

  /* ------------------------------------------------------------- import */

  private async pickImportFolder(projectId: string, folderId: string | undefined, pick: (projectName: string) => Promise<string | null>) {
    const project = this.ctx.requireActive(projectId)
    if (folderId) requireFolder(this.ctx.project(projectId).db, folderId)
    const path = await pick(project.name)
    if (path) this.ctx.requireActive(projectId)
    return path
  }

  async importFolder(projectId: string, folderId: string | undefined, pick: () => Promise<string | null>) {
    const path = await this.pickImportFolder(projectId, folderId, () => pick())
    if (!path) return null
    const jobId = this.jobs.startImport((progress) =>
      importDirectory(this.ctx, projectId, folderId ?? null, path, progress)
    )
    return { jobId }
  }

  previewImport(projectId: string, selection: ImportSelection): Promise<ImportPreview> {
    return previewImport(this.ctx, projectId, toPublicSelection(selection))
  }

  startImport(projectId: string, selection: ImportSelection, actor: Actor = 'user'): { jobId: string } {
    const internal = toPublicSelection(selection)
    const jobId = this.jobs.startImport((progress) =>
      runImport(this.ctx, projectId, internal, actor, progress)
    )
    return { jobId }
  }

  importReport(jobId: string): ImportReport {
    return this.jobs.report(jobId)
  }

  /** MCP already owns the job, cancellation and progress reporting. */
  runMcpImport(
    projectId: string,
    selection: ImportSelectionInternal,
    progress: (percent: number, stage: string) => void,
    signal: AbortSignal
  ): Promise<ImportReport> {
    return runImport(this.ctx, projectId, selection, 'mcp', progress, signal)
  }

  async runMcpFolderImport(
    projectId: string,
    folderId: string | undefined,
    pick: (projectName: string) => Promise<string | null>,
    progress: (percent: number, stage: string) => void,
    signal: AbortSignal
  ): Promise<ImportReport | null> {
    const path = await this.pickImportFolder(projectId, folderId, pick)
    signal.throwIfAborted()
    if (!path) return null
    return importDirectory(this.ctx, projectId, folderId ?? null, path, progress, 'mcp', signal)
  }

  /* ------------------------------------------------------------- papers */

  bibtex(request: BibTeXRequest) {
    return exportBibTeX(this.ctx, request)
  }

  listPapers(query: PaperListQuery): PaperPage {
    return projectPapers(this.ctx, query)
  }

  listGlobalPapers(query: {
    q?: string
    importedAfter?: string
    limit?: number
    cursor?: string | null
  }): { items: PaperView[]; nextCursor: string | null } {
    return listGlobalPapers(this.ctx, query)
  }

  getPaper(paperId: string, projectId?: string): PaperView {
    return getPaper(this.ctx, paperId, projectId)
  }

  linkPaper(projectId: string, paperId: string, actor: Actor = 'user'): PaperView {
    return linkPaper(this.ctx, projectId, paperId, actor)
  }

  unlinkPaper(projectId: string, paperId: string): { unlinked: boolean; detachedNoteIds: string[] } {
    this.generation.cancelPaper(projectId,paperId)
    return unlinkPaper(this.ctx, projectId, paperId)
  }

  isPaperLinked(projectId: string, paperId: string): boolean {
    const row = this.ctx.workspace
      .project(projectId)
      .db.prepare(`SELECT 1 AS one FROM project_papers WHERE project_id = ? AND paper_id = ?`)
      .get(projectId, paperId) as { one: number } | undefined
    return row !== undefined
  }

  paperProjects(paperId: string): Array<{ projectId: string; name: string; status: string }> {
    return listPaperProjects(this.ctx, paperId)
  }

  reconcilePaper(paperId: string, projectId?: string) {
    return reconcilePaper(this.ctx, paperId, projectId)
  }

  /* --------------------------------------------------------- Paper Note */

  getPaperNote(projectId: string, paperId: string): PaperNoteView | null {
    return getPaperNote(this.ctx, projectId, paperId)
  }

  createPaperNote(projectId: string, paperId: string, actor: Actor = 'user'): PaperNoteView {
    return createPaperNote(this.ctx, projectId, paperId, actor)
  }

  savePaperNoteFields(
    projectId: string,
    paperId: string,
    patch: PaperNotePatch,
    expectedUpdatedAt: string | undefined,
    actor: Actor = 'user'
  ): PaperNoteView {
    const row = findPaperNoteRow(this.ctx, projectId, paperId)
    if (row === null) {
      throw appError(AppErrorCode.NotFound, '该论文还没有 Paper Note', {
        details: { paper_id: paperId }
      })
    }
    return updatePaperNote(this.ctx, projectId, row.id, patch, expectedUpdatedAt, actor)
  }

  savePaperNoteBody(
    projectId: string,
    paperId: string,
    markdown: string,
    baseHash: string,
    actor: Actor = 'user'
  ): { fileHash: string; savedAt: string; note: PaperNoteView | null } {
    const row = findPaperNoteRow(this.ctx, projectId, paperId)
    if (row === null) {
      throw appError(AppErrorCode.NotFound, '该论文还没有 Paper Note', {
        details: { paper_id: paperId }
      })
    }
    return savePaperNoteBody(this.ctx, projectId, row.id, markdown, baseHash, actor)
  }

  /** Locates the project holding a Paper Note; MCP tools carry only note_id. */
  projectForNote(noteId: string): string {
    for (const projectId of this.ctx.listProjectIds()) {
      try {
        if (findPaperNoteRowById(this.ctx, projectId, noteId) !== null) return projectId
      } catch {
        continue
      }
    }
    throw appError(AppErrorCode.NotFound, `Paper Note ${noteId} 不存在`, {
      details: { note_id: noteId }
    })
  }

  paperNoteByNoteId(noteId: string): { projectId: string; view: PaperNoteView } {
    const projectId = this.projectForNote(noteId)
    const row = findPaperNoteRowById(this.ctx, projectId, noteId)
    if (row === null) {
      throw appError(AppErrorCode.NotFound, `Paper Note ${noteId} 不存在`, {
        details: { note_id: noteId }
      })
    }
    const view = this.getPaperNote(projectId, row.paper_id ?? '')
    if (view === null) {
      throw appError(AppErrorCode.NotFound, `Paper Note ${noteId} 不存在`, {
        details: { note_id: noteId }
      })
    }
    return { projectId, view }
  }

  updatePaperNoteByNoteId(
    noteId: string,
    patch: PaperNotePatch,
    expectedUpdatedAt: string | undefined,
    actor: Actor = 'mcp'
  ): { projectId: string; view: PaperNoteView } {
    const projectId = this.projectForNote(noteId)
    const view = updatePaperNote(this.ctx, projectId, noteId, patch, expectedUpdatedAt, actor)
    return { projectId, view }
  }

  savePaperNoteBodyByNoteId(
    noteId: string,
    markdown: string,
    baseHash: string,
    actor: Actor = 'mcp'
  ): { projectId: string; fileHash: string; savedAt: string; view: PaperNoteView | null } {
    const projectId = this.projectForNote(noteId)
    const result = savePaperNoteBody(this.ctx, projectId, noteId, markdown, baseHash, actor)
    return { projectId, view: result.note, fileHash: result.fileHash, savedAt: result.savedAt }
  }

  /* ----------------------------------------------------------- overview */

  getOverview(projectId: string): LiteratureOverview | null {
    return getOverview(this.ctx, projectId)
  }

  saveOverview(
    projectId: string,
    markdown: string,
    baseHash: string | undefined,
    actor: Actor = 'user'
  ): { fileHash: string; savedAt: string; overview: LiteratureOverview } {
    return saveOverview(this.ctx, projectId, markdown, baseHash, actor)
  }

  comparison(projectId: string, paperIds?: string[]): OverviewComparisonRow[] {
    return comparison(this.ctx, projectId, paperIds)
  }

  resolveReferences(projectId: string, markdown: string): ReferenceResolution[] {
    return resolveReferences(this.ctx, projectId, markdown)
  }

  /* --------------------------------------------------------------- sync */

  syncCheck(scope: { projectId?: string; paperIds?: string[] }): Promise<SyncReport> {
    return syncCheck(this.ctx, scope)
  }

  syncApply(projectId: string, decisions: SyncDecision[], actor: Actor = 'user'): Promise<SyncApplyResult> {
    return syncApply(this.ctx, projectId, decisions, actor)
  }

  /** MCP confirmation executor: re-checks the hash stored in the confirmation. */
  applyConfirmedOverwrite(
    projectId: string,
    paperId: string,
    expectedNewHash: string
  ): Promise<SyncApplyResult> {
    return syncApply(
      this.ctx,
      projectId,
      [{ paperId, action: 'overwrite' }],
      'user',
      { [paperId]: expectedNewHash }
    )
  }

  startRefreshMetadata(scope: { projectId?: string; paperIds?: string[] }): { jobId: string } {
    const jobId = this.jobs.startRun('refresh_metadata', () =>
      refreshMetadata(this.ctx, scope)
    )
    return { jobId }
  }

  refreshMetadata(scope: { projectId?: string; paperIds?: string[] }): Promise<MetadataRefreshReport> {
    return refreshMetadata(this.ctx, scope)
  }

  /* --------------------------------------------------------- annotations */

  createAnnotation(
    projectId: string,
    paperId: string,
    input: CreateAnnotationInput,
    actor: Actor = 'user'
  ): PaperAnnotation {
    return createAnnotation(this.ctx, projectId, paperId, input)
  }

  listAnnotations(projectId: string, paperId: string): PaperAnnotation[] {
    return listAnnotations(this.ctx, projectId, paperId)
  }

  updateAnnotation(projectId: string, annotationId: string, patch: AnnotationPatch): PaperAnnotation {
    return updateAnnotation(this.ctx, projectId, annotationId, patch)
  }

  deleteAnnotation(projectId: string, annotationId: string): { deleted: boolean } {
    return deleteAnnotation(this.ctx, projectId, annotationId)
  }

  /* ------------------------------------------------------------ helpers */

  projectInfo(projectId: string): ProjectInfo {
    return this.ctx.projectInfo(projectId)
  }

  paperRow(paperId: string) {
    return getPaperRow(this.ctx, paperId)
  }
}
