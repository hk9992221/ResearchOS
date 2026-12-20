import { useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from 'react-router-dom'
import { ArrowDown, ArrowUp, Check, Columns3, FileText, Sparkles, TableProperties } from 'lucide-react'
import type { MatrixCell, MatrixRow, PaperFilters } from '@researchos/shared'

import { Button, EmptyState, ErrorState, IconButton, Skeleton, TextInput } from '../../../design/components'
import { useT } from '../../../i18n'
import { routeHref } from '../../../routes'
import { literatureApi } from '../api'
import { Cell } from './Cell'
import { Columns } from './Columns'
import { Extract } from './Extract'
import { useMatrixNavigation, type MatrixView } from './navigation'
import styles from './matrix.module.css'

interface Props {
  projectId: string
  selectedIds: string[]
  filters: PaperFilters
  readOnly: boolean
  onOverview?: (paperIds: string[]) => void
}

type Dialog = { kind: 'columns'; suggest: boolean } | { kind: 'extract' } |
  { kind: 'cell'; paperId: string; columnId: string }

const pageSize = 50

export default function Matrix(props: Props) {
  const { projectId, readOnly } = props
  const t = useT()
  const navigate = useNavigate()
  const client = useQueryClient()
  const { view } = useMatrixNavigation(projectId)
  const filters = view?.filters ?? props.filters
  const selectedIds = view?.selectedIds ?? props.selectedIds
  const [all, setAll] = useState(view?.all ?? false)
  const [search, setSearch] = useState(view?.search ?? '')
  const [pending, setPending] = useState(view?.pending ?? false)
  const [field, setField] = useState(view?.field ?? '')
  const [sort, setSort] = useState<MatrixView['sort']>(view?.sort ?? null)
  const [page, setPage] = useState(view?.page ?? 0)
  const [dialog, setDialog] = useState<Dialog | null>(view?.focus ? { kind: 'cell', ...view.focus } : null)
  const scoped = !!selectedIds.length || !!Object.keys(filters).length
  const input = all ? { projectId } : selectedIds.length ? { projectId, paperIds: selectedIds } : { projectId, filters }
  const prefix = ['literature', projectId, 'matrix']
  const query = useQuery({
    queryKey: [...prefix, input],
    queryFn: () => literatureApi.matrix(input),
    staleTime: 0
  })
  const close = () => setDialog(null)
  const refresh = () => { void client.invalidateQueries({ queryKey: prefix }) }
  const saved = () => {
    close()
    refresh()
  }
  if (!query.data) {
    if (query.isError) return <ErrorState title={t('pages.literature.load_fail')} message={query.error.message}
      onRetry={() => void query.refetch()} retryLabel={t('pages.literature.btn_retry')} />
    return <Skeleton rows={6} />
  }
  const { columns, rows, base } = query.data
  const title = (row: MatrixRow) => row.title || t('pages.paper.untitled')
  const display = (cell?: MatrixCell) => !cell ? '' :
    cell.missing ? t('matrix.missing') : cell.value || t('matrix.pending')
  const activeField = columns.some(c => c.id === field) ? field : ''
  const needle = search.trim().toLowerCase()
  const filtered = rows.filter(row => {
    const cells = activeField ? row.cells.filter(c => c.columnId === activeField) : row.cells
    if (pending && !cells.some(c => !c.confirmed)) return false
    if (!needle) return true
    if (!activeField && [row.title, row.authors, row.year].join(' ').toLowerCase().includes(needle)) return true
    return cells.some(cell => display(cell).toLowerCase().includes(needle))
  })
  if (sort) {
    const value = (row: MatrixRow) => sort.id === 'paper' ? title(row) :
      display(row.cells.find(c => c.columnId === sort.id))
    filtered.sort((a, b) => {
      const x = value(a)
      const y = value(b)
      if (!x || !y) return Number(!x) - Number(!y)
      return (sort.desc ? -1 : 1) * x.localeCompare(y, undefined, { numeric: true })
    })
  }
  const current = Math.min(page, Math.max(0, Math.ceil(filtered.length / pageSize) - 1))
  const visible = filtered.slice(current * pageSize, (current + 1) * pageSize)
  const confirmed = filtered.reduce((sum, row) => sum + row.cells.filter(cell => cell.confirmed).length, 0)
  const open = (row: MatrixRow, pdfPage?: number, columnId?: string) => {
    const href = routeHref(pdfPage === undefined ? 'paper' : 'pdf', { projectId, entityId: row.paperId })
    if (!href) return
    const matrix: MatrixView = {
      projectId, filters, selectedIds, all, search, pending, field, sort, page: current,
      focus: columnId ? { paperId: row.paperId, columnId } : undefined
    }
    const target = new URLSearchParams()
    const cell = row.cells.find(c => c.columnId === columnId)
    if (pdfPage !== undefined && cell?.anchorId) target.set('anchor',cell.anchorId)
    else if (pdfPage) {
      target.set('page', String(pdfPage))
      if (cell?.revisionId) target.set('revision',cell.revisionId)
      if (cell?.annotationId) target.set('annotation', cell.annotationId)
      if (cell?.quote && (cell.source === 'pdf' || cell.source === 'annotation')) {
        target.set('q', cell.quote.slice(0, 4000))
      }
    }
    navigate(href + (target.size ? '?' + target.toString() : ''), { state: { matrix } })
  }
  const heading = (id: string, name: string, instruction?: string) => {
    const sorted = sort?.id === id
    const SortIcon = sort?.desc ? ArrowDown : ArrowUp
    return (
      <th scope="col" key={id} aria-sort={sorted ? (sort.desc ? 'descending' : 'ascending') : 'none'}>
        <button type="button" title={instruction || name} onClick={() => {
          setSort(sorted && sort.desc ? null : { id, desc: sorted })
          setPage(0)
        }}>
          {name}{sorted && <SortIcon size={14} aria-hidden />}
        </button>
      </th>
    )
  }
  const activeRow = dialog?.kind === 'cell' ? rows.find(r => r.paperId === dialog.paperId) : undefined
  const activeColumn = dialog?.kind === 'cell' ? columns.find(c => c.id === dialog.columnId) : undefined
  const choose = (suggest = false) => setDialog({ kind: 'columns', suggest })

  return (
    <div className={styles.stack}>
      <div className={styles.toolbar}>
        {scoped && (
          <select className={styles.select} aria-label={t('matrix.scope')} value={all ? 'all' : 'scope'}
            onChange={e => { setAll(e.target.value === 'all'); setPage(0) }}>
            <option value="scope">{selectedIds.length
              ? t('matrix.selected', { count: selectedIds.length }) : t('matrix.filtered')}</option>
            <option value="all">{t('matrix.all')}</option>
          </select>
        )}
        {!!columns.length && <>
          <select aria-label={t('matrix.group')} className={styles.select} value={activeField}
            onChange={e => { setField(e.target.value); setPage(0) }}>
            <option value="">{t('matrix.allFields')}</option>
            {columns.map(c => <option key={c.id} value={c.id}>{c.name}</option>)}
          </select>
          <div className={styles.search}>
            <TextInput type="search" hideLabel label={t('matrix.search')} placeholder={t('matrix.search')}
              value={search} onChange={text => { setSearch(text); setPage(0) }} />
          </div>
          <label>
            <input type="checkbox" checked={pending} onChange={e => { setPending(e.target.checked); setPage(0) }} />
            {t('matrix.onlyPending')}
          </label>
        </>}
        <div className={styles.spacer} />
        {props.onOverview && <Button size="sm" disabled={!filtered.length} onClick={() => props.onOverview?.(filtered.map(row => row.paperId))}>
          {t('review.current_results')}
        </Button>}
        {!!columns.length && !readOnly && <>
          <Button icon={Columns3} size="sm" onClick={() => choose()}>{t('matrix.columns')}</Button>
          <Button icon={Sparkles} size="sm" variant="primary" disabled={!filtered.length}
            onClick={() => setDialog({ kind: 'extract' })}>{t('matrix.extract')}</Button>
        </>}
      </div>

      {!columns.length ? (
        <EmptyState title={t(readOnly ? 'matrix.noColumns' : 'matrix.empty')} icon={TableProperties}
          action={readOnly ? undefined : (
            <div className={styles.line}>
              <Button size="sm" variant="primary" icon={Sparkles} disabled={!filtered.length}
                onClick={() => choose(true)}>{t('matrix.suggest')}</Button>
              <Button size="sm" onClick={() => choose()}>{t('matrix.custom')}</Button>
            </div>
          )} />
      ) : !filtered.length ? (
        <EmptyState compact title={t(!rows.length && (all || !scoped)
          ? 'pages.literature.project_empty_title' : 'pages.literature.filter_empty_title')} />
      ) : (
        <>
          <div className={styles.scroller}>
            <table className={styles.grid} aria-label={t('matrix.title')}>
              <thead><tr>
                {heading('paper', t('matrix.paper'))}
                {columns.map(c => heading(c.id, c.name, c.instruction))}
              </tr></thead>
              <tbody>
                {visible.map(row => (
                  <tr key={row.paperId}>
                    <th scope="row">
                      <div className={styles.paper}>
                        <div>
                          <button type="button" title={title(row)} onClick={() => open(row)}>{title(row)}</button>
                          <small>{[row.year, row.authors].filter(Boolean).join(' · ')}</small>
                        </div>
                        {row.hasPdf && <IconButton icon={FileText} size="sm" label={t('matrix.pdf') + ' · ' + title(row)}
                          onClick={() => open(row, 0)} />}
                      </div>
                    </th>
                    {columns.map(column => {
                      const cell = row.cells.find(c => c.columnId === column.id)
                      const text = display(cell)
                      const status = !cell ? t('matrix.blank') : t(cell.confirmed ? 'matrix.confirmed' : 'matrix.pending')
                      const label = [title(row), column.name, text, text !== status && status].filter(Boolean).join(' · ')
                      return (
                        <td key={column.id}>
                          <button type="button" className={styles.cell} aria-label={label} title={label}
                            disabled={!cell && readOnly}
                            onClick={() => setDialog({ kind: 'cell', paperId: row.paperId, columnId: column.id })}>
                            <span className={cell?.value ? styles.value : styles.muted}>{text || '—'}</span>
                            {cell?.confirmed ? <Check className={styles.check} size={14} aria-hidden /> :
                              cell && <span className={styles.dot} aria-hidden />}
                          </button>
                        </td>
                      )
                    })}
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
          <div className={styles.footer}>
            <span>{t('pages.literature.pager', {
              from: current * pageSize + 1, to: current * pageSize + visible.length, total: filtered.length
            })}</span>
            <span>{t('matrix.checked', { done: confirmed, total: columns.length * filtered.length })}</span>
            <div className={styles.spacer} />
            {filtered.length > pageSize && <>
              <Button size="sm" disabled={current === 0} onClick={() => setPage(current - 1)}>{t('pages.literature.btn_prev')}</Button>
              <Button size="sm" disabled={(current + 1) * pageSize >= filtered.length}
                onClick={() => setPage(current + 1)}>{t('pages.literature.btn_next')}</Button>
            </>}
          </div>
        </>
      )}
      {!readOnly && dialog?.kind === 'columns' && <Columns projectId={projectId} data={query.data}
        rows={filtered} suggest={dialog.suggest} onClose={close} onSaved={saved} />}
      {!readOnly && dialog?.kind === 'extract' && <Extract projectId={projectId} base={base} columns={columns}
        rows={filtered} onRefresh={refresh} onClose={close} />}
      {activeRow && activeColumn && <Cell projectId={projectId} row={activeRow} column={activeColumn}
        readOnly={readOnly} onOpen={target => open(activeRow, target, activeColumn.id)}
        onClose={close} onSaved={saved} />}
    </div>
  )
}
