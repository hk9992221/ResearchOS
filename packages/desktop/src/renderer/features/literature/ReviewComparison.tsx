import { useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { useNavigate } from 'react-router-dom'
import type { MatrixCell, MatrixColumn, PaperFilters, PaperNoteFields } from '@researchos/shared'
import { Badge, Banner, Button, Card, EmptyState, ErrorState, Modal, SelectField, Skeleton } from '../../design/components'
import { useT } from '../../i18n'
import { routeHref } from '../../routes'
import { literatureApi } from './api'
import { canInsert, matrixMaterial, reviewScope, type ReviewRange } from './review-scope'
import styles from './literature.module.css'

const fieldKeys = ['summary', 'problem', 'method', 'contribution', 'limitations', 'understanding'] as const satisfies readonly (keyof PaperNoteFields)[]
const size = 40

interface Props {
  projectId: string
  archived: boolean
  selected: readonly string[]
  filters: PaperFilters
  current: readonly string[] | null
  onInsert: (markdown: string) => void
}

export function ReviewComparison({ projectId, archived, selected, filters, current, onInsert }: Props) {
  const t = useT()
  const navigate = useNavigate()
  const [range, setRange] = useState<ReviewRange>(current ? 'current' : selected.length ? 'selected' :
    Object.keys(filters).length ? 'filtered' : 'all')
  const [page, setPage] = useState(0)
  const [matrix, setMatrix] = useState(false)
  const [preview, setPreview] = useState<{ markdown: string; provenance: string } | null>(null)
  const scope = reviewScope(range, selected, filters, current)
  const query = useQuery({
    queryKey: ['literature', projectId, 'comparison', scope, page],
    queryFn: () => literatureApi.comparison({ projectId, ...scope, limit: size, offset: page * size })
  })
  const data = query.data
  const correct = (paperId: string, columnId: string) => {
    const href = routeHref('literature', { projectId })
    if (!href) return
    navigate(href + '?view=matrix', { state: { matrix: {
      projectId, filters: scope.filters ?? {}, selectedIds: scope.paperIds ?? [],
      all: range === 'all', search: '', field: '', pending: false, sort: null, page: 0,
      focus: { paperId, columnId }
    } } })
  }
  const status = (cell?: MatrixCell) => !cell ? 'matrix.blank' :
    cell.missing ? 'matrix.missing' : cell.confirmed ? 'matrix.confirmed' : 'matrix.pending'
  const previewCell = (paperId: string, title: string, column: MatrixColumn, cell: MatrixCell) =>
    setPreview(matrixMaterial(paperId, title, column, cell))
  return (
    <Card title={t('pages.literature.overview_comparison')} actions={<div className={styles.footerRow}>
      <SelectField label={t('matrix.scope')} value={range} options={[
        { value: 'all', label: t('matrix.all') },
        { value: 'filtered', label: t('matrix.filtered') },
        ...(selected.length ? [{ value: 'selected', label: t('matrix.selected', { count: selected.length }) }] : []),
        ...(current ? [{ value: 'current', label: t('review.current_count', { count: current.length }) }] : [])
      ]} onChange={value => { setRange(value as ReviewRange); setPage(0) }} />
      <Button size="sm" aria-pressed={matrix} onClick={() => setMatrix(value => !value)}>{t('review.matrix_columns')}</Button>
    </div>}>
      {query.isPending ? <Skeleton rows={4} /> : query.isError ? (
        <ErrorState title={t('pages.literature.overview_comparison_fail')}
          message={query.error.message} onRetry={() => void query.refetch()} retryLabel={t('pages.literature.btn_retry')} />
      ) : !data ? null : <>
        {data.missingIds.length > 0 && <Banner tone="warning">{t('review.unlinked', { count: data.missingIds.length })}</Banner>}
        {!data.rows.length ? <EmptyState compact title={t('pages.literature.filter_empty_title')} /> :
          <div className={styles.comparisonWrap}>
            <table className={styles.comparison} aria-label={t('pages.literature.overview_comparison')}>
              <thead><tr>
                <th>{t('pages.literature.col_title')}</th>
                <th>{t('pages.literature.col_year')}</th>
                {fieldKeys.map(field => <th key={field}>{t('pages.paper.field_' + field)}</th>)}
                {matrix && data.columns.map(column => <th key={column.id}>{column.name}</th>)}
              </tr></thead>
              <tbody>{data.rows.map(row => <tr key={row.paperId}>
                <td>
                  <button type="button" className={styles.paperLink} onClick={() => {
                    const href = routeHref('paper', { projectId, entityId: row.paperId })
                    if (href) navigate(href)
                  }}>{row.title || t('pages.paper.untitled')}</button>
                  {row.noteStatus === 'missing' && <Badge tone="neutral">{t('pages.literature.overview_no_note')}</Badge>}
                  {row.noteStatus === 'error' && <div>
                    <Badge tone="warning">{t('review.note_error')}</Badge>
                    <Button size="sm" onClick={() => void query.refetch()}>{t('pages.literature.btn_retry')}</Button>
                  </div>}
                </td>
                <td>{row.year}</td>
                {fieldKeys.map(field => <td key={field}><span className={styles.cellText}>{row.fields[field]}</span></td>)}
                {matrix && data.columns.map(column => {
                  const cell = row.cells.find(entry => entry.columnId === column.id)
                  return <td key={column.id}>
                    <button type="button" className={styles.paperLink} onClick={() => correct(row.paperId, column.id)}>
                      {cell?.value || t(status(cell))}
                    </button>
                    {!!cell?.value && <Badge tone={cell.confirmed ? 'success' : 'warning'}>{t(status(cell))}</Badge>}
                    {!archived && canInsert(cell) && <Button size="sm" onClick={() => previewCell(row.paperId, row.title, column, cell)}>
                      {t('review.insert')}
                    </Button>}
                  </td>
                })}
              </tr>)}</tbody>
            </table>
          </div>}
        <div className={styles.footerRow}>
          <span>{t('pages.literature.pager', { from: data.rows.length ? data.offset + 1 : 0, to: data.offset + data.rows.length, total: data.total })}</span>
          <Button size="sm" disabled={page === 0} onClick={() => setPage(value => value - 1)}>{t('pages.literature.btn_prev')}</Button>
          <Button size="sm" disabled={(page + 1) * size >= data.total} onClick={() => setPage(value => value + 1)}>{t('pages.literature.btn_next')}</Button>
        </div>
      </>}
      {preview && <Modal open title={t('review.insert_preview')} onClose={() => setPreview(null)} footer={<>
        <Button onClick={() => setPreview(null)}>{t('common.cancel')}</Button>
        <Button variant="primary" disabled={!preview.markdown.trim()} onClick={() => {
          onInsert(preview.markdown + '\n' + preview.provenance)
          setPreview(null)
        }}>{t('review.insert')}</Button>
      </>}>
        <textarea className={styles.editor} aria-label={t('review.insert_preview')} value={preview.markdown}
          onChange={event => setPreview({ ...preview, markdown: event.target.value })} />
      </Modal>}
    </Card>
  )
}
