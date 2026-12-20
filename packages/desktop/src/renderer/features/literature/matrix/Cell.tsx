import { useState } from 'react'
import { ipc } from '../../../lib/ipc'
import { useQuery } from '@tanstack/react-query'
import { Check, FileText, Pencil } from 'lucide-react'
import type { MatrixCell, MatrixColumn, MatrixEntry, MatrixRow } from '@researchos/shared'

import { Badge, Banner, Button, Modal, SelectField, TextInput } from '../../../design/components'
import { useT } from '../../../i18n'
import { paperApi } from '../../paper/api'
import { literatureApi } from '../api'
import styles from './matrix.module.css'

interface Props {
  projectId: string
  row: MatrixRow
  column: MatrixColumn
  readOnly: boolean
  onOpen: (page?: number) => void
  onSaved: () => void
  onClose: () => void
}

function initial(cell?: MatrixCell): MatrixEntry {
  if (!cell) return { value: '', source: 'manual', quote: '', page: null, locator: '', confirmed: true, missing: false }
  const { value, source, quote, page, locator, confirmed, missing, annotationId, anchorId, revisionId } = cell
  return { value, source, quote, page, locator, confirmed, missing, annotationId, anchorId, revisionId }
}

const withPage = (source: string) => source === 'pdf' || source === 'annotation'

export function Cell({ projectId, row, column, readOnly, onOpen, onSaved, onClose }: Props) {
  const t = useT()
  const [cell] = useState(() => row.cells.find(c => c.columnId === column.id))
  const [draft, setDraft] = useState(() => initial(cell))
  const [editing, setEditing] = useState(!cell && !readOnly)
  const [clearing, setClearing] = useState(false)
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(false)
  const [highlight, setHighlight] = useState(cell?.anchorId ?? cell?.annotationId ?? '')
  const { paperId } = row
  const marks = useQuery({
    queryKey: ['literature', projectId, 'annotations', paperId],
    queryFn: () => paperApi.annotations(projectId, paperId),
    enabled: (editing && !readOnly) || !!draft.annotationId
  })

  const anchors = useQuery({
    queryKey:['literature',projectId,'anchors',paperId],
    queryFn:()=>ipc.invoke('literature.reading.anchors',{projectId,paperId}),
    enabled:editing && !readOnly,retry:false
  })
  const change = (patch: Partial<MatrixEntry>) => {
    setClearing(false)
    setError('')
    setDraft(old => ({ ...old, ...patch }))
  }
  const save = async (entry: MatrixEntry | null) => {
    if (busy || readOnly) return
    if (entry?.missing) entry = { ...entry, value: '' }
    setBusy(true)
    try {
      await literatureApi.saveCell({ projectId, paperId, columnId: column.id, base: cell?.revision ?? null, entry })
      onSaved()
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e))
      setBusy(false)
    }
  }
  const invalid = (!draft.missing && !draft.value.trim() && draft.confirmed) ||
    (withPage(draft.source) && !draft.anchorId && (!draft.page || draft.page < 1 || !Number.isInteger(draft.page) || draft.page > 100000))
  const paperTitle = row.title || t('pages.paper.untitled')
  const status = cell?.origin === 'ai' ? (draft.confirmed ? 'aiConfirmed' : 'review') :
    draft.confirmed ? 'confirmed' : 'pending'
  const edit = editing && !readOnly

  return (
    <Modal open title={column.name} width={590} onClose={() => !busy && onClose()}
      footer={<div className={styles.footer}>
        {edit && cell && (
          <Button variant={clearing ? 'danger' : 'ghost'} disabled={busy}
            onClick={() => clearing ? void save(null) : setClearing(true)}>
            {t(clearing ? 'matrix.clearConfirm' : 'matrix.clear')}
          </Button>
        )}
        <div className={styles.spacer} />
        <Button disabled={busy} onClick={onClose}>{t(edit ? 'common.cancel' : 'common.close')}</Button>
        {!readOnly && (edit ? (
          <Button variant="primary" disabled={busy || invalid || clearing} onClick={() => void save(draft)}>
            {t('common.save')}
          </Button>
        ) : <>
          <Button icon={Pencil} disabled={busy} onClick={() => {
            change({ confirmed: true })
            setEditing(true)
          }}>{t('matrix.correct')}</Button>
          {!draft.confirmed && (draft.missing || !!draft.value) && (
            <Button icon={Check} variant="primary" disabled={busy}
              onClick={() => void save({ ...draft, confirmed: true })}>{t('matrix.confirm')}</Button>
          )}
        </>)}
      </div>}>
      <div className={styles.stack}>
        <div className={styles.paperTitle}>{paperTitle}</div>
        {edit ? (
          <fieldset disabled={busy} className={styles.stack}>
            <TextInput label={t('matrix.result')} value={draft.missing ? '' : draft.value} disabled={draft.missing}
              maxLength={2000} onChange={value => change({ value })} />
            <div className={styles.line}>
              <label><input type="checkbox" checked={draft.missing} onChange={e =>
                change({ missing: e.target.checked })} />
                {t('matrix.missing')}</label>
              <label><input type="checkbox" checked={draft.confirmed}
                onChange={e => change({ confirmed: e.target.checked })} />{t('matrix.confirmed')}</label>
            </div>
            {(!!marks.data?.length || !!anchors.data?.length) && (
              <SelectField label={t('matrix.mark')} value={highlight} options={[
                { label: t('matrix.choose'), value: '' },
                ...(anchors.data ?? []).map(m=>({value:m.id,label:t(m.locator.language === 'source' ? 'pages.pdf.original' : 'pages.pdf.chinese')+' · '+m.quote.slice(0,70)})),
                ...(marks.data ?? []).map(m => ({ label: t('matrix.pageLabel', { page: m.pageNo }) + ' · ' + m.quote.slice(0, 70), value: m.id }))
              ]} onChange={id => {
                setHighlight(id)
                const anchor = anchors.data?.find(m=>m.id === id)
                if (anchor) change({source:'annotation',page:null,quote:anchor.quote.slice(0,4000),locator:'',annotationId:undefined,anchorId:anchor.id})
                const mark = marks.data?.find(m => m.id === id)
                if (mark) change({ source: 'annotation', page: mark.pageNo, quote: mark.quote.slice(0, 4000), locator: '', anchorId:undefined, annotationId: mark.id })
              }} />
            )}
            <div className={styles.sourceRow}>
              <SelectField label={t('matrix.source')} value={draft.source}
                options={['manual', 'pdf', 'annotation', 'abstract', 'note'].map(value =>
                  ({ label: t('matrix.source.' + value), value }))}
                onChange={source => {
                  setHighlight('')
                  change({ source: source as MatrixEntry['source'], page: withPage(source) ? draft.page : null, annotationId: undefined, anchorId:undefined })
                }} />
              {withPage(draft.source) && !draft.anchorId && (
                <TextInput label={t('matrix.page')} type="number" min={1} max={100000} value={String(draft.page ?? '')}
                  onChange={page => { setHighlight(''); change({ page: page ? Number(page) : null, annotationId: undefined, anchorId:undefined }) }} />
              )}
              <TextInput label={t('matrix.locator')} placeholder={t('matrix.locatorHint')} value={draft.locator}
                maxLength={200} onChange={locator => change({ locator })} />
            </div>
            <label className={styles.quoteLabel}>{t('matrix.quote')}
              <textarea rows={4} value={draft.quote} maxLength={4000} onChange={e => change({ quote: e.target.value })} />
            </label>
          </fieldset>
        ) : (
          <>
            <div className={styles.line}>
              <strong className={styles.result}>{draft.missing ? t('matrix.missing') : draft.value}</strong>
              <Badge tone={draft.confirmed ? 'success' : 'warning'}>{t('matrix.' + status)}</Badge>
            </div>
            <div className={styles.line}>
              {(draft.source !== 'manual' || cell?.origin !== 'ai') && <span>{t('matrix.source.' + draft.source)}</span>}
              {draft.page !== null && <span>{t('matrix.pageLabel', { page: draft.page })}</span>}
              {draft.locator && <span>{draft.locator}</span>}
            </div>
            {draft.annotationId && marks.isSuccess && !marks.data.some(mark => mark.id === draft.annotationId) &&
              <Banner tone="warning">{t('review.annotation_expired')}</Banner>}
            {draft.quote ? <blockquote className={styles.quote}>{draft.quote}</blockquote> :
              !draft.missing && cell?.origin === 'ai' && <span>{t('matrix.noSource')}</span>}
            <div className={styles.line}>
              {draft.anchorId ? <Button size="sm" onClick={()=>onOpen(0)}>{t('pages.pdf.open_edition')}</Button> :
                (row.hasPdf || !!draft.revisionId) && <Button size="sm" icon={FileText} onClick={() => onOpen(draft.page ?? 0)}>
                {t('matrix.pdf')}
              </Button>}
              <Button size="sm" onClick={() => onOpen()}>{t(draft.source === 'note' ? 'matrix.noteLink' : 'matrix.paperLink')}</Button>
            </div>
          </>
        )}
        {error && <Banner tone="danger">{error}</Banner>}
      </div>
    </Modal>
  )
}
