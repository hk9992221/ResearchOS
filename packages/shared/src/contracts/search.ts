import type { EntityId, IsoDateTime, JobRef, JobState, Locator, Rect } from '../types/common'

/**
 * Search IPC and MCP contract. Requests are scope + query; `kinds`
 * filters indexed entity types, `sources` narrows to extraction sources.
 * Results carry an executable jump target and page-precise locator so a
 * `ros://#page=N` navigation needs no extra read.
 */

export type SearchScopeKind = 'project' | 'global'

export type SearchEntityKind = 'paper' | 'note' | 'db_record' | 'idea' | 'experiment'

export type SearchSourceKind =
  | 'paper_metadata'
  | 'paper_fulltext'
  | 'paper_note'
  | 'scratchpad'
  | 'db_record'
  | 'idea'
  | 'experiment_outline'
  | 'experiment_results'

export type SearchStrategy = 'keyword' | 'hybrid' | 'decision' | 'rerank' | 'rerank_decision'

export type SearchRerankPolicy = 'auto' | 'off' | 'force'

export type SearchDegradeCode =
  | 'vector_unavailable'
  | 'embedding_failed'
  | 'embedding_billing'
  | 'embedding_auth'
  | 'embedding_rate'
  | 'embedding_config'
  | 'embedding_network'
  | 'rerank_unavailable'
  | 'rerank_timeout'
  | 'project_timeout'
  | 'index_stale'

export interface SearchFilterRequest {
  sources?: SearchSourceKind[]
  entityTypes?: SearchEntityKind[]
  yearMin?: number
  yearMax?: number
  authors?: string[]
  paperIds?: EntityId[]
  /** UTC millisecond timestamp; only documents updated at or after it match. */
  updatedAfter?: IsoDateTime
}

export interface SearchQueryRequest {
  scope: SearchScopeKind
  /** Required when scope is `project`; forbidden when `global`. */
  projectId?: EntityId
  query: string
  kinds?: SearchEntityKind[]
  filters?: SearchFilterRequest
  limit?: number
  offset?: number
  strategy?: SearchStrategy
  rerank?: SearchRerankPolicy | boolean
  includeDeleted?: boolean
  embeddingProfileId?: string
}

export interface SearchSnippetView {
  text: string
  highlights: Array<{ start: number; end: number }>
  locator: Locator
  rects?: Rect[]
}

export interface SearchScoreView {
  keywordRank: number
  vectorRank: number
  fusion: number
  rerank: number | null
}

export interface SearchJumpView {
  kind: 'paper' | 'note' | 'db_record' | 'idea' | 'experiment' | string
  projectId: EntityId
  entityId: EntityId
  paperId: EntityId | ''
  pdfPath: string
  source: SearchSourceKind | ''
  locator: Locator
}

export interface SearchHitView {
  docId: string
  source: SearchSourceKind
  entityType: SearchEntityKind
  entityId: EntityId
  projectId: EntityId
  projectName: string
  archived: boolean
  deleted: boolean
  title: string
  snippet: string
  snippets: SearchSnippetView[]
  locator: Locator
  score: SearchScoreView
  updatedAt: IsoDateTime
  target: SearchJumpView
}

export interface SearchQueryResult {
  hits: SearchHitView[]
  total: number
  hasMore: boolean
  partial: boolean
  degraded: SearchDegradeCode[]
  tookMs: number
  timings: Record<string, number>
  indexEpoch: string
}

export interface SearchIndexJobView {
  jobId: string
  scope: SearchScopeKind
  projectId: EntityId | null
  state: JobState
  total: number
  processed: number
  failed: number
  lastError: string | null
  cancelRequested: boolean
}

export interface SearchIndexStatusView {
  scope: SearchScopeKind
  projectId: EntityId | null
  vectorAvailable: boolean
  fts5Available: boolean
  docs: number
  chunks: number
  dirty: number
  failed: number
  indexing: boolean
  progress: number
  lastIndexedAt: IsoDateTime | null
  lastError: string | null
  stale: boolean
  schemaVersion: string
  parserVersion: string
  embeddingModel: string
  activeJobs: SearchIndexJobView[]
  /** Rerank availability for this index (timeout surfaces per query). */
  rerankStatus: 'available' | 'unavailable' | 'timeout'
}

export interface SearchIndexStatusRequest {
  scope?: SearchScopeKind
  projectId?: EntityId
}

export interface SearchReindexRequest {
  scope: SearchScopeKind
  projectId?: EntityId
  reparsePdf?: boolean
  rebuildVector?: boolean
}

export interface SearchCommands {
  'search.policy.get': { req: void; res: { strategy: SearchStrategy } }
  'search.policy.set': { req: { strategy: SearchStrategy }; res: { strategy: SearchStrategy } }
  'search.preferences.get': { req: { root: string }; res: SearchPreferences }
  'search.preferences.update': { req: { root: string; change: SearchPreferencesAction }; res: SearchPreferences }
  'search.query': { req: SearchQueryRequest; res: SearchQueryResult }
  'search.index.status': { req: SearchIndexStatusRequest; res: SearchIndexStatusView }
  'search.index.reindex': { req: SearchReindexRequest; res: JobRef }
  'search.index.cancel': { req: { jobId: string }; res: IsoDateTime }
}

export const searchConditionKinds: SearchEntityKind[] = ['paper', 'note', 'db_record', 'idea', 'experiment']

/** Preserve unrecognized operators and quoted fragments as literal text. */
export function searchConditions(input: string, now = Date.now()): { query: string; filters: SearchFilterRequest; tokens: string[] } {
  const filters: SearchFilterRequest = {}
  const tokens: string[] = []
  const words: string[] = []
  const parts = input.match(/"[^"]*"|'[^']*'|“[^”]*”|‘[^’]*’|「[^」]*」|[^\s"“”‘’「」']+/gu) ?? []
  for (const part of parts) {
    const match = /^([^:]+):([^:]+)$/.exec(part)
    const prefix = match?.[1]
    const value = match?.[2]
    if (prefix === 'type' && searchConditionKinds.includes(value as SearchEntityKind)) {
      filters.entityTypes = [...(filters.entityTypes ?? []), value as SearchEntityKind]
    } else if (prefix === 'year' && /^\d{4}$/.test(value ?? '') && Number(value) >= 1000 && Number(value) <= 2999) {
      filters.yearMin = filters.yearMax = Number(value)
    } else if (prefix === 'updated' && /^\d{1,4}d$/.test(value ?? '')) {
      filters.updatedAfter = new Date(now - Number(value?.slice(0, -1)) * 86400000).toISOString()
    } else {
      words.push(part)
      continue
    }
    tokens.push(part)
  }
  return { query: words.join(' '), filters, tokens }
}

export interface SavedSearchQuery {
  query: string
  scope: SearchScopeKind
  projectId?: string | null
  filters?: SearchFilterRequest
}
export interface SavedSearchEntry extends SavedSearchQuery { id: string }
export interface SearchPreferences { saved: SavedSearchEntry[]; history: SavedSearchEntry[]; rememberHistory: boolean }
export type SearchPreferencesAction =
  | { action: 'save' | 'remember'; entry: SavedSearchQuery }
  | { action: 'clear_saved' | 'clear_history' }
  | { action: 'history_enabled'; enabled: boolean }
  | { action: 'migrate'; preferences: SearchPreferences }
