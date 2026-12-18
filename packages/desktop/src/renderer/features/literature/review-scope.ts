import type { MatrixCell, MatrixColumn, PaperFilters, ReviewScope } from '@researchos/shared'

export type ReviewRange = 'selected' | 'filtered' | 'all' | 'current'

export function reviewScope(range: ReviewRange, selected: readonly string[], filters: PaperFilters, current: readonly string[] | null): ReviewScope {
  if (range === 'selected' || range === 'current') return { paperIds: [...new Set(range === 'selected' ? selected : current ?? [])] }
  return range === 'filtered' ? { filters } : {}
}

export function matrixMaterial(paperId: string, title: string, column: MatrixColumn, cell: MatrixCell) {
  const params = new URLSearchParams()
  if (cell.page !== null) params.set('page', String(cell.page))
  if (cell.annotationId) params.set('annotation', cell.annotationId)
  if (cell.page !== null && cell.quote) params.set('q', cell.quote)
  const href = 'ros://paper/' + paperId + (params.size ? '#' + params.toString() : '')
  const marker = encodeURIComponent(JSON.stringify({
    paperId, columnId: column.id, revision: cell.revision, source: cell.source,
    annotationId: cell.annotationId, page: cell.page, quote: cell.quote, locator: cell.locator
  }))
  return {
    markdown: '- **' + column.name.replace(/[*\\[\]]/gu, '\\$&') + '**: ' + cell.value +
      ' [' + title.replace(/[\\[\]]/gu, '\\$&') + '](' + href + ')',
    provenance: '<!-- literature-matrix:' + marker + ' -->'
  }
}

export function canInsert(cell?: MatrixCell): cell is MatrixCell {
  return !!cell?.confirmed && !cell.missing && !!cell.value.trim()
}
