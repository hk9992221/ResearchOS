import type { SearchDegradeCode } from '@researchos/shared'

/** Catalog keys for the degradations the search service reports. */
export const DEGRADE_KEYS: Record<SearchDegradeCode, string> = {
  vector_unavailable: 'shell.search.degraded_vector',
  embedding_billing: 'shell.search.degraded_embedding_billing',
  embedding_auth: 'shell.search.degraded_embedding_auth',
  embedding_rate: 'shell.search.degraded_embedding_rate',
  embedding_config: 'shell.search.degraded_embedding_config',
  embedding_network: 'shell.search.degraded_embedding_network',
  embedding_failed: 'shell.search.degraded_embedding',
  rerank_unavailable: 'shell.search.degraded_rerank',
  rerank_timeout: 'shell.search.degraded_rerank_timeout',
  project_timeout: 'shell.search.degraded_project_timeout',
  index_stale: 'shell.search.degraded_index_stale'
}