import { useEffect, useState } from 'react'
import { useNavigate } from 'react-router-dom'
import { routeHref } from '../../routes'
import { useQueryClient } from '@tanstack/react-query'
import type { MinerUMode, ReadingCheck, ReadingFile, ReadingProgress } from '@researchos/shared'
import { Banner, Button, Modal } from '../../design/components'
import { useT } from '../../i18n'
import { ipc } from '../../lib/ipc'
import { Credentials, fileInfo, jobError, MinerUModes, useConfiguration } from './MinerUControls'
import { planPdf, preferredMode, running, splitList } from './mineru'
import styles from './attachments.module.css'

type Target = { paperId: string; revisionId?: string; title: string }
type Row = ReadingCheck & { title: string; error?: string; submitted?: boolean }
type Props = { projectId: string; targets: Target[]; disabled: boolean }

export function BatchReading({ projectId, targets, disabled }: Props) {
  const t = useT()
  const [selection, setSelection] = useState<Target[]>()
  return <>
    <Button size="sm" disabled={disabled || !targets.length} onClick={() => setSelection(targets)}>
      {t('pages.pdf.miner_batch')}
    </Button>
    {selection && <BatchDialog key={projectId} projectId={projectId} targets={selection}
      onClose={() => setSelection(undefined)} />}
  </>
}

function mergeJobs(rows: Row[], updates: ReadingProgress[], submitted: boolean) {
  const changes = new Map(updates.map(item => [item.revisionId,item]))
  return rows.map(row => {
    const item = row.revisionId ? changes.get(row.revisionId) : undefined
    if (!item || item.paperId !== row.paperId) return row
    const done = item.job?.state === 'done' || item.job?.state === 'partial'
    return { ...row, ...item, submitted: submitted || row.submitted,
      documentId: done ? item.job?.documentId : row.documentId,
      translationId: done ? item.job?.translationId : row.translationId }
  })
}

function BatchDialog({ projectId, targets, onClose }: Omit<Props, 'disabled'> & { onClose: () => void }) {
  const t = useT()
  const client = useQueryClient()
  const navigate = useNavigate()
  const config = useConfiguration()
  const [rows, setRows] = useState<Row[]>([])
  const [choice, setChoice] = useState<MinerUMode>()
  const [translate, setTranslate] = useState(false)
  const [reparse, setReparse] = useState(false)
  const [excluded, setExcluded] = useState(new Set<string>())
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(false)
  const [submitted, setSubmitted] = useState(false)
  const [checking, setChecking] = useState(true)
  const [round, setRound] = useState(0)
  const mode = preferredMode(choice, !!config.data?.configured)
  const model = config.data?.model

  useEffect(() => {
    let closed = false
    async function preview() {
      try {
        for (const files of splitList(targets,10)) {
          const items = files.map(({paperId,revisionId}) => revisionId ? {paperId,revisionId} : {paperId})
          const checks = await ipc.invoke('literature.reading.check',{projectId,items})
          if (closed) return
          const next = checks.map((check,i) => ({...check,title:files[i]!.title}))
          setRows(previous => [...previous,...next])
        }
      } catch (e) {
        if (!closed) setError(e instanceof Error ? e.message : String(e))
      } finally {
        if (!closed) setChecking(false)
      }
    }
    void preview()
    return () => { closed = true }
  },[targets,projectId,round])

  useEffect(() => {
    const pending = rows.flatMap(row => running(row.job) && row.revisionId
      ? [{paperId:row.paperId,revisionId:row.revisionId}] : [])
    if (!pending.length || checking || busy) return
    let closed = false
    let timer = window.setTimeout(poll,1200)
    async function poll() {
      try {
        const updates: ReadingProgress[] = []
        for (const items of splitList(pending,200)) {
          updates.push(...await ipc.invoke('literature.reading.progress',{projectId,items}))
          if (closed) return
        }
        for (const item of updates) {
          if (!running(item.job)) {
            void client.invalidateQueries({queryKey:['literature',projectId,'attachments',item.paperId]})
          }
        }
        setRows(previous => mergeJobs(previous,updates,false))
        setError('')
      } catch (e) {
        if (closed) return
        setError(e instanceof Error ? e.message : String(e))
        timer = window.setTimeout(poll,3500)
      }
    }
    return () => { closed = true; window.clearTimeout(timer) }
  },[rows,checking,busy,projectId,client])

  const entries = rows.map(row => {
    const action = planPdf(row,mode,reparse,translate)
    const selectable = action === 'reuse' || action === 'upload'
    return { row, action, selectable, selected: selectable && !excluded.has(row.revisionId!) }
  })
  const chosen = entries.filter(item => item.selected)
  const upload = chosen.filter(item => item.action === 'upload').length
  const needsToken = upload > 0 && mode === 'precision' && !config.data?.configured
  const active = rows.filter(row => running(row.job)).length
  const done = rows.filter(row => row.submitted && row.job?.state === 'done').length
  const failed = rows.filter(row => row.submitted && (row.error || row.job?.state === 'failed' || row.job?.state === 'partial')).length
  const blocked = busy || checking || !config.data || !chosen.length || needsToken ||
    (translate && !model) || rows.length !== targets.length

  async function start() {
    if (blocked) return
    setBusy(true)
    setError('')
    try {
      const pending = chosen.map(({row,action}) => ({
        paperId:row.paperId,revisionId:row.revisionId!,
        ...(action === 'reuse' ? {documentId:row.documentId!} : {})
      }))
      for (const items of splitList(pending,200)) {
        const updates = await ipc.invoke('literature.reading.batch',{
          projectId,items,mode,confirmed:true,translate,reparse,...(translate ? {model} : {})
        })
        setRows(previous => mergeJobs(previous,updates,true))
        setSubmitted(true)
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e))
    } finally { setBusy(false) }
  }

  function open(row: Row) {
    const href = routeHref('pdf',{projectId,entityId:row.paperId})
    if (!href || !row.documentId || busy) return
    const query = new URLSearchParams({document:row.documentId})
    if (row.translationId) {
      query.set('translation',row.translationId)
      query.set('mode','parallel')
    }
    onClose()
    navigate(href + '?' + query.toString())
  }

  async function cancel(file: ReadingFile) {
    try {
      const job = await ipc.invoke('literature.reading.cancel',{projectId,...file})
      setRows(previous => mergeJobs(previous,[{...file,job}],false))
    } catch (e) { setError(e instanceof Error ? e.message : String(e)) }
  }

  function refresh() {
    setRows([])
    setChecking(true)
    setReparse(false)
    setSubmitted(false)
    setError('')
    setRound(value => value+1)
  }

  return <Modal open title={t('pages.pdf.miner_batch')} width={680} onClose={() => { if (!busy) onClose() }}
    footer={<>
      <Button variant="ghost" disabled={busy} onClick={onClose}>{t('pages.pdf.miner_close')}</Button>
      {submitted || (!checking && rows.length !== targets.length)
        ? <Button disabled={busy || active > 0} onClick={refresh}>{t('pages.pdf.miner_again')}</Button>
        : <Button variant="primary" disabled={blocked} onClick={() => void start()}>
          {t('pages.pdf.miner_submit',{count:chosen.length})}
        </Button>}
    </>}>
    <div className={styles.list}>
      {!submitted && <>
        <MinerUModes mode={mode} onChange={setChoice} />
        <div className={styles.line}>
          <label><input type="checkbox" checked={translate} disabled={busy}
            onChange={e => setTranslate(e.target.checked)} /> {t('pages.pdf.translate')}</label>
          {rows.some(row => row.documentId) && <label>
            <input type="checkbox" checked={reparse} disabled={busy}
              onChange={e => setReparse(e.target.checked)} /> {t('pages.pdf.reparse')}
          </label>}
        </div>
      </>}
      {checking && <div role="status">{t('pages.pdf.miner_checking')} {rows.length} / {targets.length}</div>}
      {submitted && <div role="status" className={styles.line}>
        <strong>{t('pages.pdf.miner_remaining',{count:active})}</strong>
        <span>{t('pages.pdf.miner_completed',{count:done})}</span>
        {failed > 0 && <span>{t('pages.pdf.miner_attention',{count:failed})}</span>}
      </div>}
      {rows.length > 0 && <div className={styles.fileList}>
        {entries.map(({row,action,selectable,selected}) => {
          const id = row.revisionId
          const job = row.job
          const showJob = running(job) || row.submitted
          const info = fileInfo(t,row)
          const failure = row.error || (showJob && job?.state === 'failed' ? jobError(t,job.error) : '')
          return <div key={id || row.paperId} className={styles.batchRow}>
            {!submitted && <input type="checkbox" aria-label={row.title} checked={selected}
              disabled={busy || !selectable} onChange={() => {
                const next = new Set(excluded)
                if (selected) next.add(id!)
                else next.delete(id!)
                setExcluded(next)
              }} />}
            <div className={styles.fileTitle}>
              <strong title={row.title}>{row.title}</strong>
              <span className={styles.size}>{[row.name !== row.title && row.name,info].filter(Boolean).join(' · ')}</span>
            </div>
            <span className={styles.outcome} data-issue={!!failure || (!showJob && !selectable && action !== 'exists')}>
              {failure || (showJob && job
                ? t('pages.pdf.miner_' + job.state) + (running(job) ? ' ' + job.percent + '%' : '')
                : t('pages.pdf.miner_' + (selectable && (!selected || submitted) ? 'skip' : action)))}
            </span>
            {row.documentId && !running(job) && <Button size="sm" variant="ghost" disabled={busy}
              onClick={() => open(row)}>{t('pages.pdf.open_edition')}</Button>}
            {running(job) && id && <Button size="sm" variant="ghost" onClick={() => void cancel({paperId:row.paperId,revisionId:id})}>
              {t('pages.pdf.stop_task')}
            </Button>}
          </div>
        })}
      </div>}
      {!submitted && !checking && <>
        {upload > 0 && <span>{t('pages.pdf.miner_notice',{count:upload})}</span>}
        {needsToken && <Credentials />}
        {translate && (model ? <span>{t('pages.pdf.send_ai',{model})}</span> :
          <Banner tone="warning">{t('pages.pdf.model_required')}</Banner>)}
      </>}
      {(error || config.error) && <Banner tone="danger">{error || config.error?.message}</Banner>}
    </div>
  </Modal>
}
