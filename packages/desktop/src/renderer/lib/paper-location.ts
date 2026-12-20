import type { PaperAnnotation } from '@researchos/shared'
import { routeHref } from '../routes'

export interface PaperLocation {
  readonly page: number | null
  readonly document?: string
  readonly translation?: string
  readonly block?: string
  readonly revision?: string
  readonly anchor?: string
  readonly annotation?: string
  readonly query?: string
  readonly offset?: number
}

export function readPaperLocation(params: URLSearchParams): PaperLocation {
  const page = Number(params.get('page'))
  const rawOffset = params.get('offset')
  const offset = Number(rawOffset)
  const annotation = params.get('annotation')?.trim()
  const query = params.get('q')?.trim()
  return {
    page: Number.isSafeInteger(page) && page > 0 ? page : null,
    ...(params.get('document') ? { document: params.get('document')! } : {}),
    ...(params.get('translation') ? { translation: params.get('translation')! } : {}),
    ...(params.get('block') ? { block: params.get('block')! } : {}),
    ...(params.get('revision') ? { revision: params.get('revision')! } : {}),
    ...(params.get('anchor') ? { anchor: params.get('anchor')! } : {}),
    ...(annotation ? { annotation } : {}),
    ...(query ? { query } : {}),
    ...(rawOffset !== null && rawOffset.trim() !== '' && Number.isSafeInteger(offset) && offset >= 0 ? { offset } : {})
  }
}

export function hasPaperLocation(location: PaperLocation): boolean {
  return !!location.document || !!location.translation || !!location.anchor || !!location.revision || location.page !== null || !!location.annotation || !!location.query || location.offset !== undefined
}

export function paperLocationParams(location: PaperLocation): URLSearchParams {
  const params = new URLSearchParams()
  if (location.page !== null) params.set('page', String(location.page))
  if (location.document) params.set('document', location.document)
  if (location.translation) params.set('translation', location.translation)
  if (location.block) params.set('block', location.block)
  if (location.anchor) params.set('anchor', location.anchor)
  if (location.revision) params.set('revision', location.revision)
  if (location.annotation) params.set('annotation', location.annotation)
  if (location.query) params.set('q', location.query)
  if (location.offset !== undefined) params.set('offset', String(location.offset))
  return params
}

export function consumePaperLocation(params: URLSearchParams): URLSearchParams {
  const next = new URLSearchParams(params)
  for (const key of ['page', 'annotation', 'q', 'offset']) next.delete(key)
  return next
}

export function parsePaperLocation(href: string): { id: string; location: PaperLocation } | null {
  const match = /^ros:\/\/paper\/([^#?\s]+)(?:\?([^#]*))?(?:#(.*))?$/iu.exec(href.trim())
  if (!match?.[1]) return null
  try {
    const id = decodeURIComponent(match[1])
    const params = new URLSearchParams(match[2])
    for (const [key, value] of new URLSearchParams(match[3])) params.set(key, value)
    return { id, location: readPaperLocation(params) }
  } catch {
    return null
  }
}

export function paperLocationHref(projectId: string, paperId: string, location: PaperLocation): string | undefined {
  const href = routeHref(hasPaperLocation(location) ? 'pdf' : 'paper', { projectId, entityId: paperId })
  const params = paperLocationParams(location).toString()
  return href && params ? href + '?' + params : href
}

export function resolvePaperLocation(
  location: PaperLocation, paperId: string, projectId: string,
  annotations: readonly PaperAnnotation[], pageCount: number, currentPage: number
): { page: number; annotation?: string; query?: string; offset?: number; expired: boolean } {
  const annotation = annotations.find((item) => item.id === location.annotation &&
    item.paperId === paperId && item.projectId === projectId && item.pageNo >= 1 && item.pageNo <= pageCount)
  if (annotation) return { page: annotation.pageNo, annotation: annotation.id, expired: false }
  const requested = location.page ?? currentPage
  const page = Math.max(1, Math.min(pageCount, requested))
  return {
    page,
    ...(location.query && page === requested ? { query: location.query, offset: location.offset } : {}),
    expired: page !== requested || (!location.query && (!!location.annotation || location.offset !== undefined))
  }
}
