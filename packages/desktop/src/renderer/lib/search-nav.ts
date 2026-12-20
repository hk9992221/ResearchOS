import type { SearchHitView } from '@researchos/shared'

import { routeHref, type RouteKind } from '../routes'
import { paperLocationParams } from './paper-location'

/**
 * Where a search hit jumps to.
 *
 * The shell navigates with one-shot query parameters that the destination
 * feature reads once on mount: `page` for the PDF viewer, `heading` and
 * `offset` (character offset) for the note editor, `record` for a database
 * record. Keeping them in the URL means a reload or a back/forward step lands
 * on the same place, and no extra IPC read is needed to reproduce the jump.
 */

const ENTITY_ROUTE: Readonly<Record<string, RouteKind>> = {
  note: 'note',
  paper: 'paper',
  idea: 'idea',
  experiment: 'experiment',
  db_record: 'notes'
}

export function searchJumpHref(hit: SearchHitView, queryText = ''): string | undefined {
  const projectId = hit.target.projectId
  const entityId = hit.target.entityId
  if (projectId === '' || entityId === '') return undefined

  const isPdf = hit.target.source === 'paper_fulltext' || hit.source === 'paper_fulltext'
  const routeKind: RouteKind | undefined = isPdf
    ? 'pdf'
    : (ENTITY_ROUTE[hit.target.kind] ?? ENTITY_ROUTE[hit.entityType])
  if (routeKind === undefined) return undefined

  const href = routeHref(routeKind, { projectId, entityId })
  if (href === undefined) return undefined

  const params = new URLSearchParams()
  const locator = hit.target.locator ?? hit.locator
  if (isPdf) {
    if (locator.documentId) {
      params.set('document', locator.documentId)
      if (locator.translationId) params.set('translation', locator.translationId)
      if (locator.blockId) params.set('block', locator.blockId)
      return href + '?' + params.toString()
    }
    const location = paperLocationParams({
      revision: locator.revisionId,
      page: locator.pageNo ?? null, query: queryText || undefined, offset: locator.charStart
    }).toString()
    return location ? href + '?' + location : href
  }
  if (locator.heading !== undefined && locator.heading !== '') {
    params.set('heading', locator.heading)
  }
  if (locator.charStart !== undefined) params.set('offset', String(locator.charStart))
  if (hit.target.kind === 'db_record') {
    if (!locator.databaseId) return undefined
    params.set('database', locator.databaseId)
    params.set('record', entityId)
  }
  void queryText

  const query = params.toString()
  return query === '' ? href : `${href}?${query}`
}