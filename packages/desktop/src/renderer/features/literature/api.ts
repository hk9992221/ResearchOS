/**
 * Literature IPC adapter. Every channel the feature uses is named here so the
 * components never carry channel strings and the request shapes stay the
 * shared contract's.
 */

import type {
  AnnotationInput,
  BibliographyFormat,
  Citation,
  DiscoveryKind,
  OrganizePatch,
  PaperFilters,
  SubscriptionKind,
  BibTeXRequest,
  FilePapersRequest,
  PaperFolder,
  McpJob,
  ImportPreview,
  ImportReport,
  ImportSelection,
  LiteratureCommands,
  LiteratureOverview,
  PaperAnnotation,
  PaperListQuery,
  PaperNoteFields,
  PaperNoteView,
  PaperPage,
  PaperView,
  SyncApplyResult,
  SyncDecision,
  SyncReport,
  ZoteroCollection,
  ZoteroItemPage,
  ZoteroLibrary,
  ZoteroStatus
} from '@researchos/shared'

import { ipc } from '../../lib/ipc'

export interface ZoteroItemsRequest {
  readonly libraryId: string
  readonly collectionKey?: string
  readonly query?: string
  readonly limit?: number
  readonly offset?: number
}

export const literatureApi = {
  comparison: (input: LiteratureCommands['literature.overview.comparison']['req']) =>
    ipc.invoke('literature.overview.comparison', input),
  matrix: (input: LiteratureCommands['literature.matrix.get']['req']) =>
    ipc.invoke('literature.matrix.get', input),
  suggestMatrix: (input: LiteratureCommands['literature.matrix.suggest']['req']) =>
    ipc.invoke('literature.matrix.suggest', input),
  configureMatrix: (input: LiteratureCommands['literature.matrix.configure']['req']) =>
    ipc.invoke('literature.matrix.configure', input),
  saveCell: (input: LiteratureCommands['literature.matrix.save']['req']) =>
    ipc.invoke('literature.matrix.save', input),
  extractMatrix: (input: LiteratureCommands['literature.matrix.extract']['req']) =>
    ipc.invoke('literature.matrix.extract', input),
  organization: (projectId: string) =>
    ipc.invoke('literature.library.organization', { projectId }),
  organize: (projectId: string, paperIds: string[], patch: OrganizePatch) =>
    ipc.invoke('literature.library.organize', { projectId, paperIds, patch }),
  saveSmart: (projectId: string, name: string, filters: PaperFilters) =>
    ipc.invoke('literature.library.saveSmart', { projectId, name, filters }),
  deleteSmart: (projectId: string, id: string) =>
    ipc.invoke('literature.library.deleteSmart', { projectId, id }),
  merge: (projectId: string, primaryId: string, otherIds: string[]) =>
    ipc.invoke('literature.library.merge', { projectId, primaryId, otherIds }),
  unmerge: (projectId: string, paperId: string) =>
    ipc.invoke('literature.library.unmerge', { projectId, paperId }),
  duplicates: (projectId: string) =>
    ipc.invoke('literature.library.duplicates', { projectId }),
  parseBib: (text: string, format: BibliographyFormat) =>
    ipc.invoke('literature.library.parseBib', { text, format }),
  importEntries: (projectId: string, entries: Citation[], folderId?: string) =>
    ipc.invoke('literature.library.importEntries', { projectId, entries, folderId }),
  metadata: (projectId: string, paperId: string) =>
    ipc.invoke('literature.library.metadata', { projectId, paperId }),
  updateEntry: (projectId: string, paperId: string, entry: Citation) =>
    ipc.invoke('literature.library.updateEntry', { projectId, paperId, entry }),
  discover: (kind: DiscoveryKind, value: string) =>
    ipc.invoke('literature.library.discover', { kind, value }),
  subscriptionResults: (projectId: string) => ipc.invoke('literature.library.subscriptionResults', { projectId }),
  subscriptionState: (input: LiteratureCommands['literature.library.subscriptionState']['req']) => ipc.invoke('literature.library.subscriptionState', input),
  subscriptionSeen: (projectId: string, batch: number) => ipc.invoke('literature.library.subscriptionSeen', { projectId, batch }),
  subscriptions: (projectId: string) =>
    ipc.invoke('literature.library.subscriptions', { projectId }),
  subscribe: (projectId: string, kind: SubscriptionKind, value: string) =>
    ipc.invoke('literature.library.subscribe', { projectId, kind, value }),
  unsubscribe: (projectId: string, id: string) =>
    ipc.invoke('literature.library.unsubscribe', { projectId, id }),
  refreshFeed: (projectId: string, id: string) =>
    ipc.invoke('literature.library.refreshFeed', { projectId, id }),
  watches: (projectId: string) =>
    ipc.invoke('literature.library.watches', { projectId }),
  watch: (projectId: string) =>
    ipc.invoke('literature.library.watch', { projectId }),
  unwatch: (projectId: string, id: string) =>
    ipc.invoke('literature.library.unwatch', { projectId, id }),

  bibtex: (request: BibTeXRequest) => ipc.invoke('literature.papers.bibtex', request),

  saveBibTeX: (title: string, content: string) => ipc.invoke('app.saveTextFile', {
    title, defaultPath: 'references.bib', filters: [{ name: 'BibTeX', extensions: ['bib'] }], content
  }),

  folders: (projectId: string): Promise<PaperFolder[]> =>
    ipc.invoke('literature.folders.list', { projectId }),

  createFolder: (projectId: string, name: string, parentId: string | null) =>
    ipc.invoke('literature.folders.create', { projectId, name, parentId }),

  updateFolder: (projectId: string, id: string, name: string, parentId: string | null) =>
    ipc.invoke('literature.folders.update', { projectId, id, name, parentId }),

  deleteFolder: (projectId: string, id: string) =>
    ipc.invoke('literature.folders.delete', { projectId, id }),

  filePapers: (request: FilePapersRequest) => ipc.invoke('literature.folders.file', request),

  importFolder: (projectId: string, folderId?: string) =>
    ipc.invoke('literature.folders.import', { projectId, ...(folderId ? { folderId } : {}) }),

  zoteroStatus: (refresh = false): Promise<ZoteroStatus> =>
    ipc.invoke('literature.zotero.status', { refresh }),

  zoteroLibraries: (): Promise<ZoteroLibrary[]> => ipc.invoke('literature.zotero.libraries'),

  zoteroCollections: (libraryId: string): Promise<ZoteroCollection[]> =>
    ipc.invoke('literature.zotero.collections', { libraryId }),

  zoteroItems: (request: ZoteroItemsRequest): Promise<ZoteroItemPage> =>
    ipc.invoke('literature.zotero.items', {
      libraryId: request.libraryId,
      ...(request.collectionKey === undefined ? {} : { collectionKey: request.collectionKey }),
      ...(request.query === undefined ? {} : { query: request.query }),
      ...(request.limit === undefined ? {} : { limit: request.limit }),
      ...(request.offset === undefined ? {} : { offset: request.offset })
    }),

  previewImport: (projectId: string, selection: ImportSelection): Promise<ImportPreview> =>
    ipc.invoke('literature.import.preview', { projectId, selection }),

  startImport: (projectId: string, selection: ImportSelection): Promise<{ jobId: string }> =>
    ipc.invoke('literature.import.start', { projectId, selection }),

  importReport: (jobId: string): Promise<ImportReport> =>
    ipc.invoke('literature.import.report', { jobId }),

  pin: (projectId: string, paperId: string, pinned: boolean) =>
    ipc.invoke('literature.papers.pin', { projectId, paperId, pinned }),

  papers: (query: PaperListQuery): Promise<PaperPage> =>
    ipc.invoke('literature.papers.list', query),

  paper: (projectId: string, paperId: string): Promise<PaperView> =>
    ipc.invoke('literature.papers.get', { projectId, paperId }),

  unlink: (projectId: string, paperId: string): Promise<{ unlinked: boolean; detachedNoteIds: string[] }> =>
    ipc.invoke('literature.papers.unlink', { projectId, paperId }),

  paperNote: (projectId: string, paperId: string): Promise<PaperNoteView | null> =>
    ipc.invoke('literature.paperNote.get', { projectId, paperId }),

  createPaperNote: (projectId: string, paperId: string): Promise<PaperNoteView> =>
    ipc.invoke('literature.paperNote.create', { projectId, paperId }),

  savePaperNoteFields: (
    projectId: string,
    paperId: string,
    fields: PaperNoteFields,
    expectedUpdatedAt?: string
  ): Promise<PaperNoteView> =>
    ipc.invoke('literature.paperNote.saveFields', {
      projectId,
      paperId,
      fields,
      ...(expectedUpdatedAt === undefined ? {} : { expectedUpdatedAt })
    }),

  savePaperNoteBody: (
    projectId: string,
    paperId: string,
    markdown: string,
    baseHash: string
  ): Promise<{ fileHash: string; savedAt: string }> =>
    ipc.invoke('literature.paperNote.saveBody', { projectId, paperId, markdown, baseHash }),

  overview: (projectId: string): Promise<LiteratureOverview | null> =>
    ipc.invoke('literature.overview.get', { projectId }),

  saveOverview: (
    projectId: string,
    markdown: string,
    baseHash?: string
  ): Promise<{ fileHash: string; savedAt: string }> =>
    ipc.invoke('literature.overview.save', {
      projectId,
      markdown,
      ...(baseHash === undefined || baseHash === '' ? {} : { baseHash })
    }),

  syncCheck: (projectId: string): Promise<SyncReport> =>
    ipc.invoke('literature.sync.check', { projectId }),

  syncApply: (projectId: string, decisions: SyncDecision[]): Promise<SyncApplyResult> =>
    ipc.invoke('literature.sync.apply', { projectId, decisions }),

  refreshMetadata: (projectId: string): Promise<{ jobId: string }> =>
    ipc.invoke('literature.sync.refreshMetadata', { projectId }),

  annotations: (projectId: string, paperId: string): Promise<PaperAnnotation[]> =>
    ipc.invoke('literature.annotations.list', { projectId, paperId }),

  createAnnotation: (
    projectId: string,
    paperId: string,
    annotation: AnnotationInput
  ): Promise<PaperAnnotation> =>
    ipc.invoke('literature.annotations.create', { projectId, paperId, annotation }),

  updateAnnotation: (
    projectId: string,
    annotationId: string,
    patch: { noteId?: string | null; evidenceId?: string | null }
  ): Promise<PaperAnnotation> =>
    ipc.invoke('literature.annotations.update', { projectId, annotationId, ...patch }),

  deleteAnnotation: (projectId: string, annotationId: string): Promise<{ deleted: boolean }> =>
    ipc.invoke('literature.annotations.delete', { projectId, annotationId }),

  /** Generic job inspection, used by the metadata refresh poll. */
  job: (jobId: string): Promise<McpJob> => ipc.invoke('jobs.get', { jobId })
}
