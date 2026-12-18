import { useEffect, useRef, useState } from 'react'
import { Sparkles } from 'lucide-react'
import type { MatrixColumn, MatrixRow } from '@researchos/shared'

import { Banner, Button, Modal, ProgressBar, SelectField } from '../../../design/components'
import { useT } from '../../../i18n'
import { literatureApi } from '../api'
import styles from './matrix.module.css'

interface Props {
  projectId: string
  base: string
  columns: MatrixColumn[]
  rows: MatrixRow[]
  onRefresh: () => void
  onClose: () => void
}

export function Extract(props: Props) {
  const t = useT()
  // Freeze the user's selection for this batch, even if an import changes the active query.
  const [{ projectId, columns, rows, base }] = useState(props)
  const [paperId, setPaperId] = useState('')
  const [fields, setFields] = useState(columns.map(c => c.id))
  const [includeNotes, setIncludeNotes] = useState(false)
  const [phase, setPhase] = useState<'ready' | 'running' | 'stopping' | 'done'>('ready')
  const [done, setDone] = useState(0)
  const [count, setCount] = useState(0)
  const [issues, setIssues] = useState<string[]>([])
  const stop = useRef(false)
  useEffect(() => () => { stop.current = true }, [])
  const working = phase === 'running' || phase === 'stopping'
  const targets = rows.filter(row => !paperId || row.paperId === paperId).flatMap(row => {
    const columnIds = fields.filter(id => {
      const prior = row.cells.find(cell => cell.columnId === id)
      return !prior || (prior.origin === 'ai' && !prior.confirmed)
    })
    return columnIds.length ? [{ ...row, columnIds }] : []
  })

  const start = async () => {
    if (phase !== 'ready' || !targets.length) return
    stop.current = false
    setPhase('running')
    for (const row of targets) {
      if (stop.current) break
      const prefix = (row.title || t('pages.paper.untitled')) + ' · '
      try {
        const result = await literatureApi.extractMatrix({
          projectId, base, paperId: row.paperId, columnIds: row.columnIds, includeNotes
        })
        setCount(n => n + result.cells.length)
        if (result.outcome === 'no_text') setIssues(list => [...list, prefix + t('matrix.noText')])
      } catch (e) {
        setIssues(list => [...list, prefix + (e instanceof Error ? e.message : t('matrix.failed'))])
        // Do not repeatedly call a failed provider for the rest of the library.
        break
      } finally {
        setDone(n => n + 1)
      }
    }
    setPhase('done')
    props.onRefresh()
  }
  const progress = t('matrix.progress', { done, total: targets.length })

  return (
    <Modal open width={560} title={t('matrix.extractTitle')} onClose={() => !working && props.onClose()}
      footer={working ? (
        <Button disabled={phase === 'stopping'} onClick={() => { stop.current = true; setPhase('stopping') }}>
          {t(phase === 'stopping' ? 'matrix.stopping' : 'matrix.stop')}
        </Button>
      ) : <>
        <Button onClick={props.onClose}>{t(phase === 'done' ? 'common.close' : 'common.cancel')}</Button>
        {phase === 'ready' && (
          <Button icon={Sparkles} variant="primary" disabled={!targets.length} onClick={() => void start()}>
            {t('matrix.start')}
          </Button>
        )}
      </>}>
      <div className={styles.stack}>
        {phase === 'ready' ? (
          <>
            <SelectField label={t('matrix.papers')} value={paperId} onChange={setPaperId} options={[
              { label: t('matrix.visible', { count: rows.length }), value: '' },
              ...rows.map(row => ({ label: row.title || t('pages.paper.untitled'), value: row.paperId }))
            ]} />
            <div className={styles.checks}>
              {columns.map(({ name, id }) => (
                <label key={id}>
                  <input type="checkbox" checked={fields.includes(id)} onChange={e =>
                    setFields(e.target.checked ? [...fields, id] : fields.filter(value => value !== id))} />
                  {name}
                </label>
              ))}
            </div>
            <label><input type="checkbox" checked={includeNotes} onChange={e => setIncludeNotes(e.target.checked)} />
              {t('matrix.include')}</label>
            <Banner tone="info">{t('matrix.share')}</Banner>
            {!targets.length && <Banner tone="warning">{t('matrix.protected')}</Banner>}
          </>
        ) : (
          <>
            <div role="status">{progress}</div>
            <ProgressBar value={done * 100 / targets.length} label={progress} />
            {working && <div>{targets[done]?.title}</div>}
            {phase === 'done' && <strong>{t('matrix.summary', { count })}</strong>}
            {!!issues.length && <Banner tone="warning">
              {issues.map((issue, i) => <div key={i}>{issue}</div>)}
            </Banner>}
          </>
        )}
      </div>
    </Modal>
  )
}
