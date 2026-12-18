import { useState } from 'react'
import { ArrowDown, ArrowUp, Plus, Trash2 } from 'lucide-react'
import type { LiteratureCommands, LiteratureMatrix } from '@researchos/shared'

import { Banner, Button, IconButton, Modal, TextInput } from '../../../design/components'
import { useT, type Translations } from '../../../i18n'
import { literatureApi } from '../api'
import styles from './matrix.module.css'

type Column = LiteratureCommands['literature.matrix.configure']['req']['columns'][number]
const templates = ['dynamics', 'control', 'ml'] as const
export type Template = typeof templates[number]
const key = (name: string) => name.trim().normalize('NFC').toLowerCase()

function preset(t: Translations, name: Template) {
  const hints = name === 'dynamics' ? ['', 'contact', 'flexible', 'validation', '', 'transfer'] : []
  return t('matrix.fields.' + name).split('|').map((label, i) => ({
    name: label, instruction: hints[i] ? t('matrix.hint.' + hints[i]) : ''
  }))
}

export function Templates({ onChoose }: { onChoose: (name: Template) => void }) {
  const t = useT()
  return templates.map(name => (
    <Button key={name} size="sm" onClick={() => onChoose(name)}>{t('matrix.' + name)}</Button>
  ))
}

export function Columns({ projectId, data, template, onClose, onSaved }: {
  projectId: string
  data: LiteratureMatrix
  template?: Template
  onClose: () => void
  onSaved: () => void
}) {
  const t = useT()
  const [initial] = useState(() => ({ columns: data.columns, base: data.base }))
  const [items, setItems] = useState<Column[]>(() => template ? preset(t, template) :
    initial.columns.length ? initial.columns : [{ name: '', instruction: '' }])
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
  const addPreset = (name: Template) => {
    const keep = items.filter(c => c.id || c.name || c.instruction)
    const existing = new Set(keep.map(c => key(c.name)))
    const next = keep.concat(preset(t, name).filter(c => !existing.has(key(c.name))))
    if (next.length > 40) return setError(t('matrix.limit'))
    change(next)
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

  return (
    <Modal open title={t('matrix.columns')} onClose={() => !busy && onClose()} width={760}
      footer={<>
        <Button onClick={onClose} disabled={busy}>{t('common.cancel')}</Button>
        <Button variant={confirm ? 'danger' : 'primary'} disabled={busy || invalid} onClick={() => void save()}>
          {t(confirm ? 'matrix.removeConfirm' : 'common.save')}
        </Button>
      </>}>
      <fieldset disabled={busy} className={styles.stack}>
        <div className={styles.line}><Templates onChoose={addPreset} /></div>
        {items.map((item, i) => (
          <div className={styles.fieldRow} key={item.id ?? i}>
            <TextInput label={t('matrix.name') + ' ' + (i + 1)} hideLabel placeholder={t('matrix.name')}
              maxLength={80} value={item.name} onChange={name => update(i, { name })} />
            <TextInput label={t('matrix.guide') + ' ' + (i + 1)} hideLabel placeholder={t('matrix.guide')}
              maxLength={500} value={item.instruction} onChange={instruction => update(i, { instruction })} />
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
        <div>
          <Button size="sm" icon={Plus} disabled={items.length >= 40}
            onClick={() => change([...items, { name: '', instruction: '' }])}>{t('matrix.add')}</Button>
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
