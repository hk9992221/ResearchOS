import type { Note, Paper, PaperFileState, PaperSourceState } from '../entities'
import type { IsoDateTime, JsonObject, Locator, Page, Rect } from '../types/common'

/* --------------------------------------------------------------- Zotero */

export interface ZoteroStatus {
  available: boolean
  mode: 'local_api' | 'sqlite' | 'unavailable'
  /** Effective data directory, even when invalid (the UI explains why). */
  dataDir: string | null
  localApiUrl: string
  profileDir: string | null
  databasePath: string | null
  storageDir: string | null
  lastError: string | null
  diagnostics: string[]
}

export interface ZoteroLibrary {
  id: string
  name: string
  type: 'user' | 'group'
  itemCount: number | null
}

export interface ZoteroCollection {
  libraryId: string
  key: string
  name: string
  parentKey: string | null
  itemCount: number
}

export interface ZoteroAttachment {
  key: string
  title: string
  contentType: string | null
  filename: string | null
  resolvable: boolean
}

export interface ZoteroCreator {
  firstName: string
  lastName: string
  name?: string
  creatorType: string
}

export interface ZoteroItem {
  libraryId: string
  key: string
  itemType: string
  title: string
  creators: string[]
  year: string | null
  doi: string | null
  collections: string[]
  attachments: ZoteroAttachment[]
  metadata: JsonObject
}

export interface ZoteroItemPage {
  items: ZoteroItem[]
  total: number
  nextCursor: string | null
}

/* --------------------------------------------------------------- import */

export type ImportSelection = { folderId?: string } & (
  | { kind: 'items'; libraryId: string; itemKeys: string[] }
  | { kind: 'collection'; libraryId: string; collectionKey: string; includeSubcollections?: boolean }
)

export interface ImportPreviewEntry {
  libraryId: string
  key: string
  title: string
  creators: string[]
  year: number | null
  alreadyImported: boolean
  pdfFound: boolean
  attachmentKey: string | null
  warnings: string[]
}

export interface ImportPreview {
  folderCount?: number
  entries: ImportPreviewEntry[]
  importable: number
  alreadyPresent: number
  missingPdf: number
  errors: Array<{ key: string; message: string }>
}

export type ImportOutcomeStatus = 'imported' | 'reused' | 'skipped' | 'needs_attachment' | 'failed'

export interface ImportOutcome {
  libraryId: string
  key: string
  paperId: string | null
  status: ImportOutcomeStatus
  warnings: string[]
  error: string | null
}

export interface ImportReport {
  rootFolderId?: string
  folderCount?: number
  state: 'queued' | 'running' | 'succeeded' | 'failed' | 'cancelled'
  progress: number
  outcomes: ImportOutcome[]
  imported: number
  reused: number
  skipped: number
  failed: number
  warnings: string[]
  error: string | null
}

/* ------------------------------------------------------------- papers */

export interface PaperAttachment {
  id: string
  paperId: string
  name: string
  kind: 'pdf' | 'file' | 'document' | 'translation'
  revisionId: string
  parentRevision: string | null
  hash: string
  size: number
  path: string
  createdAt: string
  primary: boolean
  original: boolean
  current: boolean
  removed: boolean
  missing: boolean
}

export interface PaperFolder {
  id: string
  parentId: string | null
  name: string
  /** Distinct papers in this folder and its descendants. */
  count: number
}

export interface FilePapersRequest {
  projectId: string
  paperIds: string[]
  folderId: string
  action: 'add' | 'move' | 'remove'
}

export type ReadingStatus = 'unread' | 'reading' | 'read' | 'studied'
export interface PaperTag { name: string; color: string }
export interface OrganizePatch {
  readingStatus?: ReadingStatus
  addTags?: PaperTag[]
  removeTags?: string[]
}
export interface LibraryOrganization {
  tags: PaperTag[]
  smartFolders: Array<{ id: string; name: string; filters: PaperFilters }>
}
export interface DuplicateGroup {
  reason: 'doi' | 'title' | 'hash'
  papers: ProjectPaper[]
}
export type BibliographyFormat = 'bibtex' | 'ris' | 'endnote'
export interface Citation {
  title: string
  authors: string[]
  year?: number
  publishedDate?: string
  doi?: string
  venue?: string
  url?: string
  citationKey?: string
  itemType?: string
  volume?: string
  issue?: string
  pages?: string
  abstract?: string
  references?: string[]
}
export type SubscriptionKind = 'keyword' | 'author' | 'journal'
export type DiscoveryKind = SubscriptionKind | 'title' | 'doi' | 'references' | 'cites'
export interface LibrarySubscription {
  id: string
  kind: SubscriptionKind
  value: string
  updatedAt: string | null
  entries: Citation[]
  error?: string
}
export type SubscriptionDisposition = 'pending' | 'later' | 'ignored'

export interface SubscriptionResult {
  id: string
  weak: boolean
  entry: Citation
  sources: Array<{ id: string; kind: SubscriptionKind; value: string; firstSeen: string; lastSeen: string }>
  firstSeen: string
  lastSeen: string
  batch: number
  read: boolean
  disposition: SubscriptionDisposition
  imported: boolean
  isNew: boolean
}

export interface LibraryWatch { id: string; name: string; error?: string }

export interface PaperFilters {
  tag?: string
  author?: string
  year?: number
  readingStatus?: ReadingStatus
  /** Omit for all papers, null for unfiled, or pass a subtree root. */
  folderId?: string | null
  q?: string
  fileState?: PaperFileState
  sourceState?: PaperSourceState
  /** Only project queries: filter by the presence of a live Paper Note. */
  hasNote?: boolean
}

export interface PaperListQuery extends PaperFilters {
  projectId: string
  limit?: number
  offset?: number
}

export type BibTeXRequest =
  | { projectId: string; paperIds: string[] }
  | { projectId: string; filters: PaperFilters }

export interface BibTeXExport {
  content: string
  count: number
  incomplete: number
  citeKeys: Record<string, string>
  incompleteIds: string[]
}

export interface ProjectPaper extends Paper {
  pinned?: boolean
  tags?: PaperTag[]
  readingStatus?: ReadingStatus
  versions?: string[]
  folderIds?: string[]
  linkedAt: IsoDateTime
  noteId: string | null
  broken: boolean
}

export interface PaperPage extends Page<ProjectPaper> {}

export interface PaperView extends Paper {
  title: string
  authors: string
  year: number | null
  doi: string | null
  noteId: string | null
  linkedAt: IsoDateTime | null
  broken: boolean
}

/* --------------------------------------------------------- paper note */

export interface PaperNoteFields {
  summary: string
  problem: string
  method: string
  contribution: string
  limitations: string
  understanding: string
}

export const EMPTY_PAPER_NOTE_FIELDS: PaperNoteFields = {
  summary: '',
  problem: '',
  method: '',
  contribution: '',
  limitations: '',
  understanding: ''
}

export interface PaperNoteView {
  note: Note
  fields: PaperNoteFields
  bodyMd: string
  bodyHash: string | null
}

export interface PaperNoteRef {
  projectId: string
  noteId: string
  title: string
  updatedAt: IsoDateTime
  deleted: boolean
}

/* ----------------------------------------------------------- overview */

export interface LiteratureOverview {
  note: Note
  markdown: string
  bodyHash: string | null
  referencedNoteIds: string[]
}

export interface OverviewComparisonRow {
  paperId: string
  title: string
  year: number | null
  venue: string
  authors: string
  sourceState: PaperSourceState
  noteId: string | null
  fields: PaperNoteFields
}

export interface ReferenceResolution {
  raw: string
  entityType: string
  entityId: string
  title: string
  exists: boolean
}

/* --------------------------------------------------------------- sync */

export interface SyncItem {
  paperId: string
  title: string
  zoteroKey: string
  localHash: string | null
  sourceHash: string | null
  localSize: number | null
  sourceSize: number | null
  changed: boolean
  missing: boolean
  error: string | null
  warnings: string[]
}

export interface SyncReport {
  checked: number
  items: SyncItem[]
  source: 'local_api' | 'sqlite'
  checkedAt: IsoDateTime
}

export interface SyncDecision {
  paperId: string
  action: 'overwrite' | 'skip'
}

export interface SyncApplyResult {
  applied: number
  skipped: number
  conflicted: string[]
  failures: Array<{ paperId: string; error: string }>
}

export interface MetadataRefreshResult {
  jobId: string
}

/* ----------------------------------------------------------- annotations */

export interface PaperAnnotation {
  comment?: string
  id: string
  paperId: string
  projectId: string
  noteId: string | null
  evidenceId: string | null
  pageNo: number
  rects: Rect[]
  quote: string
  color: string | null
  locator: Locator | null
  createdAt: IsoDateTime
  updatedAt: IsoDateTime
}

export interface AnnotationInput {
  comment?: string
  pageNo: number
  rects: Rect[]
  quote: string
  color?: string | null
  noteId?: string | null
  evidenceId?: string | null
  locator?: Locator | null
}

/* ------------------------------------------------------------- commands */

export interface MatrixColumn {
  id: string
  name: string
  instruction: string
}

export interface MatrixEntry {
  value: string
  missing: boolean
  confirmed: boolean
  source: 'pdf' | 'annotation' | 'abstract' | 'note' | 'manual'
  page: number | null
  quote: string
  locator: string
  annotationId?: string
  anchorId?: string
  revisionId?: string
}

export interface MatrixCell extends MatrixEntry {
  columnId: string
  revision: string
  origin: 'user' | 'ai'
}

export interface MatrixRow {
  paperId: string
  title: string
  authors: string
  year: number | null
  hasPdf: boolean
  revisionId?: string
  cells: MatrixCell[]
}

export interface LiteratureMatrix {
  base: string
  columns: MatrixColumn[]
  rows: MatrixRow[]
}

export type ReviewScope = { paperIds: string[]; filters?: never } | { filters: PaperFilters; paperIds?: never } | { paperIds?: never; filters?: never }

export interface ReviewComparisonPage {
  rows: Array<OverviewComparisonRow & { cells: MatrixCell[]; noteStatus: 'ready' | 'missing' | 'error' }>
  columns: MatrixColumn[]
  total: number
  missingIds: string[]
  offset: number
  limit: number
}

export type ReadingMode = 'pdf' | 'original' | 'zh' | 'parallel'
export type MinerUMode = 'lite' | 'precision'
export interface ReadingFile {
  paperId: string
  revisionId: string
}
export interface ReadingCheck {
  paperId: string
  revisionId?: string
  name?: string
  size?: number
  pages?: number
  lite: boolean
  precision: boolean
  issue?: 'missing' | 'invalid' | 'changed' | 'encrypted' | 'size' | 'pages'
  liteIssue?: 'size' | 'pages'
  documentId?: string
  translationId?: string
  job?: ReadingJob | null
}
export interface ReadingProgress extends ReadingFile {
  job?: ReadingJob | null
  error?: string
}
export interface ReadingBatch {
  projectId: string
  items: Array<ReadingFile & { documentId?: string }>
  mode: MinerUMode
  confirmed: true
  translate: boolean
  reparse?: boolean
  glossary?: string
  model?: string
}
export interface ReadingRequest extends PaperScope {
  mode?: MinerUMode
  revisionId: string
  documentId?: string
  translate: boolean
  confirmed: boolean
  reparse?: boolean
  refreshTranslation?: boolean
  glossary?: string
  model?: string
}
export interface ReadingJob {
  translatedChunks?: number
  totalChunks?: number
  mode?: MinerUMode
  id: string
  state: 'queued' | 'parsing' | 'translating' | 'partial' | 'done' | 'cancelled' | 'failed'
  percent: number
  documentId?: string
  translationId?: string
  error?: string
  model?: string
  failed?: number
  glossary?: string
}
export interface ReadingBlock {
  id: string
  kind: 'heading' | 'text' | 'figure' | 'table' | 'formula' | 'reference'
  text: string
  level?: number
  image?: string
  regions: { pageNo: number; rect?: Rect; rotation?: number }[]
}
export interface ReadingDocument {
  version: 1
  sourceRevision: string
  parser: string
  blocks: ReadingBlock[]
}
export interface ReadingTranslation {
  version: 1
  documentId: string
  model: string
  language: 'zh-CN'
  glossary?: string
  entries: { blockId: string; sourceHash: string; text: string; status: 'done' | 'failed' }[]
}
export interface ReadingLocation {
  documentId: string
  translationId?: string
  blockId: string
  endBlockId?: string
  language: 'source' | 'zh-CN'
  charStart: number
  charEnd: number
  pageNo?: number
}
export interface ReadingTask extends ReadingFile {
  title?: string
  name: string
  job: ReadingJob
}
export interface ReadingAnchor {
  color?: string | null
  comment?: string
  hidden?: boolean
  id: string
  locator: ReadingLocation
  quote: string
  createdAt: string
}
export interface ReadingView { document: ReadingDocument; translation?: ReadingTranslation }
export interface PaperScope { projectId: string; paperId: string }
export interface LiteratureCommands {
  'literature.overview.comparison': {
    req: ReviewScope & { projectId: string; offset: number; limit: number }
    res: ReviewComparisonPage
  }
  'literature.attachments.list': { req: PaperScope & { history?: boolean }; res: PaperAttachment[] }
  'literature.attachments.add': { req: PaperScope & { replace?: string }; res: PaperAttachment | null }
  'literature.attachments.update': {
    req: PaperScope & { id: string; action: 'primary' | 'remove' | 'rename'; name?: string }
    res: { updated: boolean }
  }
  'literature.attachments.export': { req: PaperScope & { revisionId: string }; res: { exported: boolean } }
  'literature.reading.load': { req: PaperScope & { documentId: string; translationId?: string }; res: ReadingView }
  'literature.reading.anchors': { req: PaperScope; res: ReadingAnchor[] }
  'literature.reading.mark': { req: PaperScope & { locator: ReadingLocation; quote: string; color?: string; comment?: string }; res: ReadingAnchor }
  'literature.reading.decorate': { req: PaperScope & { id: string; color?: string; comment?: string; hidden?: boolean }; res: { updated: boolean } }
  'literature.reading.jobs': { req: { projectId: string }; res: ReadingTask[] }
  'literature.reading.configure': { req: { token?: string | null }; res: { configured: boolean; model: string; issuedOn?: string; expiresOn?: string } }
  'literature.reading.check': { req: { projectId: string; items: Array<{ paperId: string; revisionId?: string }> }; res: ReadingCheck[] }
  'literature.reading.batch': { req: ReadingBatch; res: ReadingProgress[] }
  'literature.reading.progress': { req: { projectId: string; items: ReadingFile[] }; res: ReadingProgress[] }
  'literature.reading.start': { req: ReadingRequest; res: ReadingJob }
  'literature.reading.status': { req: PaperScope & { revisionId:string }; res: ReadingJob | null }
  'literature.reading.cancel': { req: PaperScope & { revisionId:string }; res: ReadingJob | null }
  'literature.matrix.get': {
    req: { projectId: string; paperIds?: string[]; filters?: PaperFilters }
    res: LiteratureMatrix
  }
  'literature.matrix.suggest': {
    req: { projectId: string; paperIds: string[]; language?: 'zh' | 'en' }
    res: { base: string; columns: MatrixColumn[]; suggestions: Pick<MatrixColumn, 'name' | 'instruction'>[] }
  }
  'literature.matrix.configure': {
    req: { projectId: string; base: string; columns: { id?: string; name: string; instruction: string }[] }
    res: { base: string; columns: MatrixColumn[] }
  }
  'literature.matrix.save': {
    req: { projectId: string; paperId: string; columnId: string; base: string | null; entry: MatrixEntry | null }
    res: MatrixCell | null
  }
  'literature.matrix.extract': {
    req: { projectId: string; paperId: string; columnIds: string[]; base: string; includeNotes: boolean }
    res: { cells: MatrixCell[]; outcome: 'saved' | 'protected' | 'no_text' }
  }
  'literature.library.organization': { req: { projectId: string }; res: LibraryOrganization }
  'literature.library.organize': { req: { projectId: string; paperIds: string[]; patch: OrganizePatch }; res: { count: number } }
  'literature.library.saveSmart': { req: { projectId: string; name: string; filters: PaperFilters }; res: { id: string } }
  'literature.library.deleteSmart': { req: { projectId: string; id: string }; res: { deleted: boolean } }
  'literature.library.merge': { req: { projectId: string; primaryId: string; otherIds: string[] }; res: { count: number } }
  'literature.library.unmerge': { req: { projectId: string; paperId: string }; res: { count: number } }
  'literature.library.duplicates': { req: { projectId: string }; res: DuplicateGroup[] }
  'literature.library.parseBib': { req: { text: string; format: BibliographyFormat }; res: Citation[] }
  'literature.library.importEntries': { req: { projectId: string; entries: Citation[]; folderId?: string }; res: { imported: number; reused: number } }
  'literature.library.metadata': { req: { projectId: string; paperId: string }; res: Citation[] }
  'literature.library.updateEntry': { req: { projectId: string; paperId: string; entry: Citation }; res: { updated: boolean } }
  'literature.library.discover': { req: { kind: DiscoveryKind; value: string }; res: Citation[] }
  'literature.library.subscriptions': { req: { projectId: string }; res: LibrarySubscription[] }
  'literature.library.subscriptionResults': { req: { projectId: string }; res: SubscriptionResult[] }
  'literature.library.subscriptionState': { req: { projectId: string; resultId: string; read?: boolean; disposition?: SubscriptionDisposition }; res: { updated: boolean } }
  'literature.library.subscriptionSeen': { req: { projectId: string; batch: number }; res: { seen: number } }
  'literature.library.subscribe': { req: { projectId: string; kind: SubscriptionKind; value: string }; res: { id: string } }
  'literature.library.unsubscribe': { req: { projectId: string; id: string }; res: { deleted: boolean } }
  'literature.library.refreshFeed': { req: { projectId: string; id: string }; res: LibrarySubscription }
  'literature.library.watches': { req: { projectId: string }; res: LibraryWatch[] }
  'literature.library.watch': { req: { projectId: string }; res: LibraryWatch | null }
  'literature.library.unwatch': { req: { projectId: string; id: string }; res: { deleted: boolean } }

  'literature.folders.list': { req: { projectId: string }; res: PaperFolder[] }
  'literature.folders.create': { req: { projectId: string; name: string; parentId: string | null }; res: PaperFolder }
  'literature.folders.update': {
    req: { projectId: string; id: string; name?: string; parentId?: string | null }
    res: PaperFolder
  }
  'literature.folders.delete': { req: { projectId: string; id: string }; res: { deleted: boolean } }
  'literature.folders.file': { req: FilePapersRequest; res: { count: number } }
  'literature.folders.import': { req: { projectId: string; folderId?: string }; res: { jobId: string } | null }

  'literature.zotero.status': { req: { refresh?: boolean }; res: ZoteroStatus }
  'literature.zotero.libraries': { req: void; res: ZoteroLibrary[] }
  'literature.zotero.collections': { req: { libraryId: string }; res: ZoteroCollection[] }
  'literature.zotero.items': {
    req: {
      libraryId: string
      collectionKey?: string
      query?: string
      limit?: number
      offset?: number
    }
    res: ZoteroItemPage
  }

  'literature.import.preview': {
    req: { projectId: string; selection: ImportSelection }
    res: ImportPreview
  }
  'literature.import.start': {
    req: { projectId: string; selection: ImportSelection }
    res: { jobId: string }
  }
  'literature.import.report': { req: { jobId: string }; res: ImportReport }

  'literature.papers.bibtex': { req: BibTeXRequest; res: BibTeXExport }
  'literature.papers.list': { req: PaperListQuery; res: PaperPage }
  'literature.papers.get': { req: { projectId: string; paperId: string }; res: PaperView }
  'literature.papers.link': { req: { projectId: string; paperId: string }; res: PaperView }
  'literature.papers.pin': {
    req: { projectId: string; paperId: string; pinned: boolean }
    res: { pinned: boolean }
  }
  'literature.papers.unlink': {
    req: { projectId: string; paperId: string }
    res: { unlinked: boolean; detachedNoteIds: string[] }
  }

  'literature.paperNote.get': {
    req: { projectId: string; paperId: string }
    res: PaperNoteView | null
  }
  'literature.paperNote.create': { req: { projectId: string; paperId: string }; res: PaperNoteView }
  'literature.paperNote.saveFields': {
    req: {
      projectId: string
      paperId: string
      fields: PaperNoteFields
      title?: string
      expectedUpdatedAt?: IsoDateTime
    }
    res: PaperNoteView
  }
  'literature.paperNote.saveBody': {
    req: { projectId: string; paperId: string; markdown: string; baseHash: string }
    res: { fileHash: string; savedAt: IsoDateTime }
  }

  'literature.overview.get': { req: { projectId: string }; res: LiteratureOverview | null }
  'literature.overview.save': {
    req: { projectId: string; markdown: string; baseHash?: string }
    res: { fileHash: string; savedAt: IsoDateTime }
  }

  'literature.sync.check': {
    req: { projectId?: string; paperIds?: string[] }
    res: SyncReport
  }
  'literature.sync.apply': {
    req: { projectId: string; decisions: SyncDecision[] }
    res: SyncApplyResult
  }
  'literature.sync.refreshMetadata': {
    req: { projectId?: string; paperIds?: string[] }
    res: MetadataRefreshResult
  }

  'literature.annotations.create': {
    req: { projectId: string; paperId: string; annotation: AnnotationInput }
    res: PaperAnnotation
  }
  'literature.annotations.list': {
    req: { projectId: string; paperId: string }
    res: PaperAnnotation[]
  }
  'literature.annotations.update': {
    req: {
      projectId: string
      annotationId: string
      comment?: string
      quote?: string
      color?: string | null
      noteId?: string | null
      evidenceId?: string | null
    }
    res: PaperAnnotation
  }
  'literature.annotations.delete': {
    req: { projectId: string; annotationId: string }
    res: { deleted: boolean }
  }
}
