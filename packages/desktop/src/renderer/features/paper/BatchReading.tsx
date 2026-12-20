import { useEffect, useRef, useState } from 'react'
import { useNavigate } from 'react-router-dom'
import { routeHref } from '../../routes'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import type { MinerUMode, ReadingCheck, ReadingFile, ReadingProgress } from '@researchos/shared'
import { iconFor } from '../../app/icons'
import { Banner, Button, Modal, Skeleton } from '../../design/components'
import { useT } from '../../i18n'
import { ipc } from '../../lib/ipc'
import { Credentials, fileInfo, jobError, MinerUModes, useConfiguration } from './MinerUControls'
import { canResume, planPdf, preferredMode, running, splitList } from './mineru'
import styles from './attachments.module.css'

type Target = { paperId: string; revisionId?: string; title: string }
type Row = ReadingCheck & { title: string; error?: string; submitted?: boolean }
type Props = { projectId: string; targets: Target[]; disabled: boolean; initiallyEmpty?: boolean }

export function BatchReading({ projectId, targets, disabled, initiallyEmpty }: Props) {
  const t = useT()
  const [selection, setSelection] = useState<Target[]>()
  return <>
    <Button size="sm" variant="primary" icon={iconFor('fileText')} disabled={disabled || !targets.length} onClick={() => setSelection(targets)}>
      {t('pages.pdf.miner_batch')}
    </Button>
    {selection && <BatchDialog key={projectId} projectId={projectId} targets={selection} initiallyEmpty={initiallyEmpty}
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
      error: item.error,
      documentId: item.job?.documentId ?? row.documentId,
      translationId: done || (item.job?.documentId && item.job.documentId !== row.documentId) ? item.job?.translationId : row.translationId }
  })
}

function BatchDialog({ projectId, targets, onClose, initiallyEmpty, initialJob }: Omit<Props, 'disabled'> &
  { onClose: () => void; initialJob?: Task['job'] }) {
  const t = useT()
  const client = useQueryClient()
  const navigate = useNavigate()
  const config = useConfiguration()
  const [rows, setRows] = useState<Row[]>([])
  const [choice, setChoice] = useState<MinerUMode | undefined>(initialJob?.mode)
  const [translate, setTranslate] = useState(!!initialJob?.model || initialJob?.state === 'partial')
  const [glossary,setGlossary] = useState(initialJob?.glossary ?? '')
  const [reparse, setReparse] = useState(false)
  const [showSkipped, setShowSkipped] = useState(false)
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
          if (initiallyEmpty && round === 0) setExcluded(previous => new Set([
            ...previous,...next.flatMap(row=>row.revisionId ? [row.revisionId] : [])
          ]))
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
  },[targets,projectId,round,initiallyEmpty])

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
  const skipped = entries.filter(({action,row}) => action === 'exists' && !row.submitted)
  const visible = showSkipped || initialJob ? entries : entries.filter(({action,row}) => action !== 'exists' || row.submitted)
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
          projectId,items,mode,confirmed:true,translate,reparse,...(translate ? {model} : {}),
          ...(translate && glossary.trim() ? {glossary:glossary.trim()} : {})
        })
        setRows(previous => mergeJobs(previous,updates,true))
        setSubmitted(true)
        void client.invalidateQueries({queryKey:['literature',projectId,'reading-jobs']})
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e))
    } finally { setBusy(false) }
  }

  function open(row: Row) {
    if (!row.documentId || busy) return
    const href = editionPath(projectId,row.paperId,row.documentId,row.translationId)
    if (!href) return
    onClose()
    navigate(href)
  }

  async function cancel(file: ReadingFile) {
    try {
      const job = await ipc.invoke('literature.reading.cancel',{projectId,...file})
      setRows(previous => mergeJobs(previous,[{...file,job}],false))
      void client.invalidateQueries({queryKey:['literature',projectId,'reading-jobs']})
    } catch (e) { setError(e instanceof Error ? e.message : String(e)) }
  }

  function retryFailed() {
    setExcluded(new Set(rows.flatMap(row =>
      row.revisionId && !(row.submitted && (row.error || row.job?.state === 'failed' || row.job?.state === 'partial'))
        ? [row.revisionId] : [])))
    refresh()
  }

  function refresh() {
    setRows([])
    setChecking(true)
    setReparse(false)
    setShowSkipped(false)
    setSubmitted(false)
    setError('')
    setRound(value => value+1)
  }

  return <Modal open title={t('pages.pdf.miner_batch')} width={680} onClose={() => { if (!busy) onClose() }}
    footer={<>
      <Button variant="ghost" disabled={busy} onClick={onClose}>{t('pages.pdf.miner_close')}</Button>
      {submitted && failed > 0 && <Button variant="primary" disabled={busy || active > 0}
        onClick={retryFailed}>{t('pages.pdf.retry_failed')}</Button>}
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
            <input type="checkbox" checked={!reparse} disabled={busy}
              onChange={e => setReparse(!e.target.checked)} /> {t('pages.pdf.skip_transcribed')}
          </label>}
        </div>
      </>}
      {!submitted && !checking && entries.length > 0 && <div className={styles.line}>
        <strong>{t('pages.pdf.miner_chosen',{count:chosen.length,total:entries.filter(item => item.selectable).length})}</strong>
        <Button variant="ghost" size="sm" disabled={busy || !entries.some(e=>e.selectable)}
          onClick={()=>setExcluded(new Set())}>
          {t('pages.pdf.miner_choose_all')}
        </Button>
        <Button variant="ghost" size="sm" disabled={busy || !chosen.length}
          onClick={()=>setExcluded(new Set(rows.flatMap(row=>row.revisionId ? [row.revisionId] : [])))}>
          {t('pages.literature.btn_clear_selection')}
        </Button>
      </div>}
      {checking && <div role="status">{t('pages.pdf.miner_checking')} {rows.length} / {targets.length}</div>}
      {submitted && <div role="status" className={styles.line}>
        <strong>{t('pages.pdf.miner_remaining',{count:active})}</strong>
        <span>{t('pages.pdf.miner_completed',{count:done})}</span>
        {failed > 0 && <span>{t('pages.pdf.miner_attention',{count:failed})}</span>}
      </div>}
      {submitted && active > 0 && <span className={styles.size}>{t('pages.pdf.miner_background')}</span>}
      {!initialJob && skipped.length > 0 && <div className={styles.line}>
        <Button size="sm" variant="ghost" aria-expanded={showSkipped} onClick={() => setShowSkipped(!showSkipped)}>
          {t(showSkipped ? 'pages.pdf.hide_skipped' : 'pages.pdf.show_skipped', { count: skipped.length })}
        </Button>
      </div>}
      {visible.length > 0 && <div className={styles.fileList}>
        {visible.map(({row,action,selectable,selected}) => {
          const id = row.revisionId
          const job = row.job
          const showJob = running(job) || row.submitted
          const info = fileInfo(t,row)
          const chunks = job?.totalChunks && (showJob || (translate && !reparse && canResume(job,row.documentId)))
            ? t('pages.pdf.chunks',{done:job.translatedChunks ?? 0,total:job.totalChunks}) : ''
          const failure = row.error || (showJob && job?.state === 'failed' ? jobError(t,job.error) : '')
          return <div key={id || row.paperId} className={styles.batchRow}>
            {!submitted && <input type="checkbox" aria-label={row.title} checked={selected}
              disabled={busy || checking || !selectable} onChange={() => {
                const next = new Set(excluded)
                if (selected) next.add(id!)
                else next.delete(id!)
                setExcluded(next)
              }} />}
            <div className={styles.fileTitle}>
              <strong title={row.title}>{row.title}</strong>
              <span className={styles.size}>{[row.name !== row.title && row.name,info,chunks].filter(Boolean).join(' · ')}</span>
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
        {translate && initialJob?.glossary && <label className={styles.line}>
          {t('pages.pdf.glossary')}
          <textarea maxLength={8000} rows={3} disabled={busy} value={glossary} onChange={e=>setGlossary(e.target.value)}/>
        </label>}
        {translate && (model ? <span>{t('pages.pdf.send_ai',{model})}</span> :
          <Banner tone="warning">{t('pages.pdf.model_required')}</Banner>)}
      </>}
      {(error || config.error) && <Banner tone="danger">{error || config.error?.message}</Banner>}
    </div>
  </Modal>
}

type Task = import('@researchos/shared').ReadingTask

function editionPath(projectId: string, paperId: string, documentId: string, translationId?: string) {
  const href = routeHref('pdf',{projectId,entityId:paperId})
  const query = new URLSearchParams({document:documentId})
  if (translationId) {
    query.set('translation',translationId)
    query.set('mode','parallel')
  }
  return href && href + '?' + query.toString()
}

export function ReadingJobs({projectId,disabled}: Pick<Props,'projectId'|'disabled'>) {
  const t = useT()
  const client = useQueryClient()
  const navigate = useNavigate()
  const [open,setOpen] = useState(false)
  const [retry,setRetry] = useState<Task>()
  const [canceling,setCanceling] = useState('')
  const [error,setError] = useState('')
  const key = ['literature',projectId,'reading-jobs']
  const tasks = useQuery({
    queryKey:key, queryFn:()=>ipc.invoke('literature.reading.jobs',{projectId}),
    retry:false, staleTime:0,
    refetchInterval:q=>q.state.data?.some(item=>running(item.job)) ? 2000 : false
  })
  const items = tasks.data ?? []
  const active = items.filter(item=>running(item.job)).length
  const previous = useRef<Task[]>([])
  useEffect(()=>{
    if (!tasks.data) return
    const pending = new Set(tasks.data.filter(row=>running(row.job)).map(row=>row.job.id))
    for (const old of previous.current) {
      if (running(old.job) && !pending.has(old.job.id)) {
        void client.invalidateQueries({queryKey:['literature',projectId,'attachments',old.paperId]})
        void client.invalidateQueries({queryKey:['literature',projectId,'generation',old.paperId]})
      }
    }
    previous.current = tasks.data
  },[tasks.data,projectId,client])

  async function cancel(task: Task) {
    setCanceling(task.job.id)
    setError('')
    try {
      await ipc.invoke('literature.reading.cancel',{projectId,paperId:task.paperId,revisionId:task.revisionId})
      await tasks.refetch()
    } catch(e) {setError(e instanceof Error ? e.message : String(e))}
    finally {setCanceling('')}
  }

  return <>
    <Button size="sm" variant="ghost" icon={iconFor('clock')} onClick={()=>{
      setError('')
      setOpen(true)
      void tasks.refetch()
    }}>
      {t('pages.pdf.miner_jobs')}{active ? ' · ' + active : ''}
    </Button>
    {open && !retry && <Modal open title={t('pages.pdf.miner_jobs')} width={680}
      onClose={()=>setOpen(false)}
      footer={<Button onClick={()=>setOpen(false)}>{t('pages.pdf.miner_close')}</Button>}>
      <div className={styles.list}>
        {tasks.isPending ? <Skeleton rows={3}/> :
          !items.length && !tasks.error ? <p>{t('pages.pdf.miner_none')}</p> : null}
        {(tasks.error || error) && <Banner tone="danger">{error || tasks.error?.message}</Banner>}
        {items.length > 0 && <div className={styles.fileList}>
          {items.map(task=>{
            const {job,name,paperId}=task
            const to = job.documentId && editionPath(projectId,paperId,job.documentId,job.translationId)
            const pending=running(job)
            const failed=job.state==='failed' || job.state==='partial'
            return <div key={job.id} className={styles.batchRow}>
              <div className={styles.fileTitle}>
                <strong title={task.title || name}>{task.title || name}</strong>
                <span className={styles.size}>{[task.title && name,t('pages.pdf.miner_' + (job.mode ?? 'precision'))].filter(Boolean).join(' · ')}</span>
                {!!job.totalChunks && <span className={styles.size}>
                  {t('pages.pdf.chunks',{done:job.translatedChunks ?? 0,total:job.totalChunks})}
                </span>}
                {pending && <progress className={styles.progress} max={100} value={job.percent}/>}
              </div>
              <span className={styles.outcome} data-issue={failed}>
                {job.state==='failed' ? jobError(t,job.error) : t('pages.pdf.miner_' + job.state)}
                {pending && ' ' + job.percent + '%'}
              </span>
              {pending && <Button size="sm" variant="ghost" disabled={disabled || !!canceling}
                onClick={()=>void cancel(task)}>{t('pages.pdf.stop_task')}</Button>}
              {!pending && to && <Button size="sm" onClick={()=>navigate(to)}>{t('pages.pdf.open_edition')}</Button>}
              {(failed || job.state==='cancelled') && !disabled && <Button size="sm"
                onClick={()=>setRetry(task)}>{t(canResume(job,job.documentId) ? 'pages.pdf.resume_translation' : 'pages.literature.btn_retry')}</Button>}
            </div>
          })}
        </div>}
      </div>
    </Modal>}
    {retry && <RetryJob task={retry} projectId={projectId} close={()=>setRetry(undefined)}/>}
  </>
}

function RetryJob({task,projectId,close}:{task:Task;projectId:string;close:()=>void}) {
  const [targets] = useState([{paperId:task.paperId,revisionId:task.revisionId,title:task.title || task.name}])
  return <BatchDialog projectId={projectId} targets={targets} initialJob={task.job} onClose={close}/>
}
