import { useState } from 'react'
import { ArrowDown, ArrowUp, Plus, Sparkles, Trash2 } from 'lucide-react'
import type { LiteratureCommands, LiteratureMatrix } from '@researchos/shared'

import { Banner, Button, IconButton, Modal, TextInput } from '../../../design/components'
import { useI18n } from '../../../i18n'
import { literatureApi } from '../api'
import styles from './matrix.module.css'

type Column = LiteratureCommands['literature.matrix.configure']['req']['columns'][number]
const key = (name: string) => name.trim().normalize('NFC').toLowerCase()
const maxPapers = 50

export function Columns({ projectId, data, rows, suggest, onClose, onSaved }: {
  projectId: string
  data: LiteratureMatrix
  rows: LiteratureMatrix['rows']
  suggest: boolean
  onClose: () => void
  onSaved: () => void
}) {
  const { t, language } = useI18n()
  const [initial] = useState(() => ({ columns: data.columns, base: data.base, rows }))
  const [items, setItems] = useState<Column[]>(() =>
    initial.columns.length ? initial.columns : [{ name: '', instruction: '' }])
  const [picking, setPicking] = useState(suggest)
  const [focusIndex, setFocusIndex] = useState(0)
  const [selected, setSelected] = useState(() =>
    new Set(rows.length <= maxPapers ? rows.map(row => row.paperId) : []))
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(false)
  const [confirm, setConfirm] = useState(false)
  const removed = initial.columns.filter(c => !items.some(item => item.id === c.id))
  const duplicate = new Set(items.map(c => key(c.name))).size < items.length
  const invalid = items.some(c => !key(c.name)) || duplicate || items.length > 40 ||
    (!items.length && !initial.columns.length)
  const change = (next: Column[]) => {
    setError('')
    setConfirm(false)
    setItems(next)
  }
  const pick = (value: boolean) => {
    setError('')
    setConfirm(false)
    setPicking(value)
  }
  const recommend = async () => {
    if (busy || !selected.size) return
    setBusy(true)
    setError('')
    try {
      const result = await literatureApi.suggestMatrix({
        projectId, paperIds: [...selected], language: language === 'zh' ? 'zh' : 'en'
      })
      if (result.base !== initial.base) return setError(t('matrix.suggestStale'))
      const keep = items.filter(c => c.id || c.name.trim() || c.instruction.trim())
      const existing = new Set(keep.map(c => key(c.name)))
      const added = result.suggestions.filter(c => !existing.has(key(c.name))).slice(0, 40 - keep.length)
      if (!added.length) return setError(t('matrix.suggestNone'))
      setFocusIndex(keep.length)
      change([...keep, ...added])
      setPicking(false)
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e))
    } finally {
      setBusy(false)
    }
  }
  const update = (index: number, patch: Partial<Column>) =>
    change(items.map((c, i) => index === i ? { ...c, ...patch } : c))
  const move = (index: number, delta: number) => {
    const next = items.slice()
    const [item] = next.splice(index, 1)
    next.splice(index + delta, 0, item!)
    change(next)
  }
  const save = async () => {
    if (busy || invalid) return
    if (removed.length && !confirm) return setConfirm(true)
    setBusy(true)
    try {
      await literatureApi.configureMatrix({ projectId, base: initial.base, columns: items })
      onSaved()
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e))
      setBusy(false)
    }
  }

  if (picking) {
    return (
      <Modal key="papers" open title={t('matrix.suggestTitle')} onClose={onClose} width={600}
        footer={<>
          <Button variant="ghost" onClick={onClose}>{t('common.cancel')}</Button>
          <Button disabled={busy} onClick={() => pick(false)}>
            {t(initial.columns.length ? 'matrix.editBack' : 'matrix.custom')}
          </Button>
          <Button icon={Sparkles} variant="primary" loading={busy} disabled={!selected.size}
            onClick={() => void recommend()}>{t('matrix.suggestStart', { count: selected.size })}</Button>
        </>}>
        <fieldset disabled={busy} className={styles.stack}>
          <div className={styles.line}>
            <span>{t('matrix.selected', { count: selected.size })}</span>
            <div className={styles.spacer} />
            {initial.rows.length > maxPapers ? <span>{t('matrix.suggestLimit')}</span> :
              <Button size="sm" variant="ghost" onClick={() => setSelected(new Set(
                selected.size ? [] : initial.rows.map(row => row.paperId)
              ))}>{t(selected.size ? 'matrix.clearSelection' : 'matrix.selectAll')}</Button>}
          </div>
          <div className={styles.paperList}>
            {initial.rows.map(row => (
              <label key={row.paperId}>
                <input type="checkbox" checked={selected.has(row.paperId)}
                  disabled={selected.size >= maxPapers && !selected.has(row.paperId)}
                  onChange={event => {
                    const next = new Set(selected)
                    if (event.target.checked) next.add(row.paperId)
                    else next.delete(row.paperId)
                    setSelected(next)
                  }} />
                {row.title || t('pages.paper.untitled')}
              </label>
            ))}
          </div>
          <div className={styles.notice}>{t('matrix.suggestNotice')}</div>
          {error && <Banner tone="danger">{error}</Banner>}
        </fieldset>
      </Modal>
    )
  }

  return (
    <Modal key="columns" open title={t('matrix.columns')} onClose={() => !busy && onClose()} width={760}
      footer={<>
        <Button onClick={onClose} disabled={busy}>{t('common.cancel')}</Button>
        <Button variant={confirm ? 'danger' : 'primary'} disabled={busy || invalid} onClick={() => void save()}>
          {t(confirm ? 'matrix.removeConfirm' : 'common.save')}
        </Button>
      </>}>
      <fieldset disabled={busy} className={styles.stack}>
        {items.map((item, i) => (
          <div className={styles.fieldRow} key={item.id ?? i}>
            <TextInput label={t('matrix.name') + ' ' + (i + 1)} hideLabel placeholder={t('matrix.name')}
              data-autofocus={i === focusIndex || undefined} maxLength={80}
              value={item.name} onChange={name => update(i, { name })} />
            <textarea className={styles.instruction} aria-label={t('matrix.guide') + ' ' + (i + 1)}
              placeholder={t('matrix.guide')} rows={2} maxLength={500} value={item.instruction}
              onChange={event => update(i, { instruction: event.target.value })} />
            <div className={styles.line}>
              <IconButton icon={ArrowUp} label={t('matrix.up') + ' ' + (i + 1)}
                disabled={!i} size="sm" onClick={() => move(i, -1)} />
              <IconButton icon={ArrowDown} label={t('matrix.down') + ' ' + (i + 1)}
                disabled={i === items.length - 1} size="sm" onClick={() => move(i, 1)} />
              <IconButton icon={Trash2} label={t('matrix.remove') + ' ' + (i + 1)}
                size="sm" onClick={() => change(items.filter((_, j) => i !== j))} />
            </div>
          </div>
        ))}
        <div className={styles.line}>
          <Button size="sm" icon={Plus} disabled={items.length >= 40}
            onClick={() => change([...items, { name: '', instruction: '' }])}>{t('matrix.add')}</Button>
          <Button size="sm" icon={Sparkles} disabled={!initial.rows.length || initial.columns.length >= 40 || items.length >= 40}
            onClick={() => pick(true)}>{t('matrix.suggest')}</Button>
        </div>
        {duplicate && <Banner tone="warning">{t('matrix.duplicate')}</Banner>}
        {!!removed.length && <Banner tone="warning">
          {t('matrix.removeWarning', { names: removed.map(c => c.name).join(', ') })}
        </Banner>}
        {error && <Banner tone="danger">{error}</Banner>}
      </fieldset>
    </Modal>
  )
}
