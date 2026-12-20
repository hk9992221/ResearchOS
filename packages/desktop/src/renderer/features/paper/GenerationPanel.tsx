import { useEffect, useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import type { PaperScope, ReadingJob } from '@researchos/shared'
import { Badge, Banner, Button, Card, Modal } from '../../design/components'
import { ipc } from '../../lib/ipc'
import { useT } from '../../i18n'
import type { Edition } from './useEdition'
import styles from './attachments.module.css'

const configKey = ['literature', 'mineru', 'configuration']
function useConfiguration(enabled = true) {
  return useQuery({queryKey:configKey, enabled, retry:false,
    queryFn: () => ipc.invoke('literature.reading.configure', {}), staleTime:0})
}

function Credentials() {
  const t = useT()
  const client = useQueryClient()
  const config = useConfiguration()
  const [token, setToken] = useState('')
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(false)
  async function save(value: string | null) {
    setBusy(true)
    setError('')
    try {
      const updated = await ipc.invoke('literature.reading.configure', {token:value})
      client.setQueryData(configKey,updated)
      setToken('')
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause))
    } finally { setBusy(false) }
  }
  return <div className={styles.list}>
    <label className={styles.line}>
      {t('pages.pdf.token')}
      {config.data?.configured && <Badge tone="neutral">{t('pages.pdf.configured')}</Badge>}
      <input type="password" autoComplete="new-password" maxLength={8192} value={token}
        onChange={e => setToken(e.target.value)} />
    </label>
    <div className={styles.tools}>
      <Button size="sm" disabled={busy || !token.trim()} onClick={() => void save(token.trim())}>{t('pages.pdf.save_token')}</Button>
      {config.data?.configured && <Button size="sm" variant="ghost" disabled={busy}
        onClick={() => void save(null)}>{t('pages.pdf.delete_token')}</Button>}
    </div>
    {(error || config.error) && <Banner tone="danger">{error || config.error?.message}</Banner>}
  </div>
}

export function MinerUSettings() {
  return <Card title="MinerU"><Credentials /></Card>
}

function running(job?: ReadingJob | null) {
  return job && ['queued','parsing','translating'].includes(job.state)
}

export function GenerationPanel({projectId,paperId,edition}: PaperScope & {edition:Edition}) {
  const t = useT()
  const client = useQueryClient()
  const [open, setOpen] = useState(false)
  const [busy, setBusy] = useState(false)
  const [translate, setTranslate] = useState(false)
  const [glossary, setGlossary] = useState('')
  const [reparse, setReparse] = useState(false)
  const [error, setError] = useState('')
  const config = useConfiguration(open)
  const revisionId = edition.revision!
  const key = ['literature', projectId, 'generation', paperId, revisionId]
  const scope = {projectId,paperId,revisionId}
  const status = useQuery({
    queryKey:key, queryFn: () => ipc.invoke('literature.reading.status',scope), retry:false, staleTime:0,
    refetchInterval: q => running(q.state.data) ? 1200 : false
  })
  const job = status.data
  const active = running(job)
  const doc = edition.doc?.removed || edition.doc?.missing ? undefined : edition.doc
  const upload = !doc || reparse
  const ai = translate || !upload
  const model = config.data?.model
  const result = job?.translationId || job?.documentId
  useEffect(() => {
    if (result && !edition.files.some(f => f.revisionId === result))
      void client.invalidateQueries({queryKey:['literature',projectId,'attachments',paperId]})
  }, [client,projectId,paperId,result,edition.files])
  const label = t(!doc ? 'pages.pdf.generate' : job?.state === 'partial' ? 'pages.pdf.retry_ranges' :
    edition.translation ? 'pages.pdf.retranslate' : 'pages.pdf.translate')
  async function run(cancel: boolean) {
    setError('')
    setBusy(true)
    try {
      await client.cancelQueries({queryKey:key})
      const next = cancel ? await ipc.invoke('literature.reading.cancel',scope)
        : await ipc.invoke('literature.reading.start',{...scope,confirmed:true,translate:ai,reparse,
          ...(!upload ? {documentId:doc!.revisionId,
            refreshTranslation:!!edition.translation && job?.state !== 'partial'} : {}),
          ...(ai ? {model,glossary:glossary.trim()} : {})})
      client.setQueryData(key,next)
      setReparse(false)
    } catch (e) { setError(e instanceof Error ? e.message : String(e)) }
    finally { setBusy(false) }
  }
  function view() {
    if (!job?.documentId) return
    edition.target(job.translationId ? 'parallel' : 'original',
      {document:job.documentId, translation:job.translationId})
    setOpen(false)
  }
  const stage = job?.state === 'translating' ? t('pages.pdf.translating') : t('pages.pdf.parsing')
  return <>
    <Button variant="secondary" onClick={() => {
      setOpen(true)
      setReparse(false)
      setError('')
      setGlossary(edition.reading.data?.translation?.glossary ?? job?.glossary ?? '')
      setTranslate(!!doc)
    }}>{active ? stage + ' ' + job!.percent + '%' : label}</Button>
    <Modal open={open} title={t('pages.pdf.generate')} onClose={() => setOpen(false)}
      footer={<>
        {active ? <Button disabled={busy} onClick={() => void run(true)}>{t('pages.pdf.stop_task')}</Button> :
          <>
            {job?.documentId && edition.files.some(f=>f.revisionId===result && !f.removed && !f.missing) &&
              <Button variant="secondary" onClick={view}>{t('pages.pdf.open_edition')}</Button>}
            <Button variant="primary" disabled={busy || !config.data || (upload && (!config.data.configured || edition.pdf?.missing)) ||
              (ai && !model)} onClick={() => void run(false)}>{t('pages.pdf.confirm_generation')}</Button>
          </>}
      </>}>
      <div className={styles.list}>
        {active ? <>
          {stage} {job!.percent}%
          <progress max={100} value={job!.percent} />
        </> : <>
          {job?.state === 'partial' && <Banner tone="warning">{t('pages.pdf.incomplete',{count:job.failed ?? 0})}</Banner>}
          {job?.state === 'done' && <Badge tone="neutral">{t('pages.pdf.ready')}</Badge>}
          {job?.state === 'failed' && <Banner tone="danger">{job.error}</Banner>}
          {(doc || job?.state === 'failed') && <label><input type="checkbox" checked={reparse} onChange={e=>setReparse(e.target.checked)} /> {t('pages.pdf.reparse')}</label>}
          {upload && <>
            <span>{t('pages.pdf.upload',{name:edition.pdf!.name})}</span>
            {config.data && !config.data.configured && <Credentials />}
            <label><input type="checkbox" checked={translate} onChange={e=>setTranslate(e.target.checked)} /> {t('pages.pdf.translate')}</label>
          </>}
          {ai && <>
            {model ? <span>{t('pages.pdf.send_ai',{model})}</span> :
              config.data && <Banner tone="warning">{t('pages.pdf.model_required')}</Banner>}
            <label className={styles.line}>{t('pages.pdf.glossary')}
              <textarea maxLength={8000} rows={3} value={glossary} onChange={e=>setGlossary(e.target.value)} />
            </label>
          </>}
        </>}
        {(error || config.error || status.error) && <Banner tone="danger">{error || config.error?.message || status.error?.message}</Banner>}
      </div>
    </Modal>
  </>
}
