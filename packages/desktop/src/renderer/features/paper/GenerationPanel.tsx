import { useEffect, useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import type { PaperScope, MinerUMode } from '@researchos/shared'
import { Badge, Banner, Button, Card, Modal } from '../../design/components'
import { ipc } from '../../lib/ipc'
import { useT } from '../../i18n'
import { canResume, preferredMode, running, planPdf } from './mineru'
import { Credentials, fileInfo, jobError, MinerUModes, useConfiguration } from './MinerUControls'
import type { Edition } from './useEdition'
import styles from './attachments.module.css'

export function MinerUSettings() {
  return <Card title="MinerU"><Credentials /></Card>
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
  const [choice, setChoice] = useState<MinerUMode>()
  const config = useConfiguration(open)
  const mode = preferredMode(choice, !!config.data?.configured)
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
  const resume = canResume(job,doc?.revisionId)
  const upload = !doc || reparse
  const check = useQuery({
    queryKey:['literature',projectId,'mineru-check',paperId,revisionId],
    enabled:open && upload && !active && !!revisionId,
    queryFn: async () => (await ipc.invoke('literature.reading.check',{projectId,items:[{paperId,revisionId}]}))[0]!,
    retry:false, staleTime:0, refetchOnWindowFocus:false
  })
  const checked = check.data
  const issue = checked && planPdf(checked,mode,true,false)
  const needsToken = upload && mode === 'precision' && !config.data?.configured
  const ai = translate || !upload
  const model = config.data?.model
  const result = job?.translationId || job?.documentId
  useEffect(() => {
    if (result && !edition.files.some(f => f.revisionId === result))
      void client.invalidateQueries({queryKey:['literature',projectId,'attachments',paperId]})
  }, [client,projectId,paperId,result,edition.files])
  const label = t(!doc ? 'pages.pdf.generate' : resume ? 'pages.pdf.resume_translation' :
    edition.translation ? 'pages.pdf.retranslate' : 'pages.pdf.translate')
  async function run(cancel: boolean) {
    setError('')
    setBusy(true)
    try {
      await client.cancelQueries({queryKey:key})
      const next = cancel ? await ipc.invoke('literature.reading.cancel',scope)
        : await ipc.invoke('literature.reading.start',{...scope,confirmed:true,translate:ai,reparse,mode,
          ...(!upload ? {documentId:doc!.revisionId,
            refreshTranslation:!!edition.translation && !resume} : {}),
          ...(ai ? {model,glossary:glossary.trim()} : {})})
      client.setQueryData(key,next)
      void client.invalidateQueries({queryKey:['literature',projectId,'reading-jobs']})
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
  const stage = job?.state === 'queued' ? t('pages.pdf.miner_queued') : job?.state === 'translating' ? t('pages.pdf.translating') : t('pages.pdf.parsing')
  return <>
    <Button variant="secondary" onClick={() => {
      setChoice(job?.state === 'failed' ? job.mode : undefined)
      setOpen(true)
      setReparse(false)
      setError('')
      setGlossary(resume ? job?.glossary ?? '' : edition.reading.data?.translation?.glossary ?? '')
      setTranslate(!!doc)
    }}>{active ? stage + ' ' + job!.percent + '%' : label}</Button>
    <Modal open={open} title={t('pages.pdf.generate')} onClose={() => setOpen(false)}
      footer={<>
        {active ? <Button disabled={busy} onClick={() => void run(true)}>{t('pages.pdf.stop_task')}</Button> :
          <>
            {job?.documentId && edition.files.some(f=>f.revisionId===result && !f.removed && !f.missing) &&
              <Button variant="secondary" onClick={view}>{t('pages.pdf.open_edition')}</Button>}
            <Button variant="primary" disabled={busy || !config.data || (upload && (needsToken || check.isFetching || !!check.error || issue !== 'upload')) ||
              (ai && !model)} onClick={() => void run(false)}>{t('pages.pdf.confirm_generation')}</Button>
          </>}
      </>}>
      <div className={styles.list}>
        {!!job?.totalChunks && (active || resume) && !reparse && <span className={styles.size}>
          {t('pages.pdf.chunks',{done:job.translatedChunks ?? 0,total:job.totalChunks})}
        </span>}
        {active ? <>
          {job?.mode && t('pages.pdf.miner_' + job.mode)} · {stage} {job!.percent}%
          <progress max={100} value={job!.percent} />
        </> : <>
          {job?.state === 'partial' && <Banner tone="warning">{t('pages.pdf.incomplete',{count:job.failed ?? 0})}</Banner>}
          {job?.state === 'done' && <Badge tone="neutral">{t('pages.pdf.ready')}</Badge>}
          {job?.state === 'failed' && <Banner tone="danger">{jobError(t,job.error)}</Banner>}
          {(doc || job?.state === 'failed') && <label><input type="checkbox" checked={reparse} onChange={e=>setReparse(e.target.checked)} /> {t('pages.pdf.reparse')}</label>}
          {upload && <>
            <MinerUModes mode={mode} onChange={setChoice} />
            <div className={styles.list}>
              <span className={styles.name}>{t('pages.pdf.upload',{name:edition.pdf!.name})}</span>
              {check.isFetching ? t('pages.pdf.miner_checking') : checked && <span className={styles.size}>{fileInfo(t,checked)}</span>}
              {check.error && <Banner tone="danger">{check.error.message}</Banner>}
              {issue && issue !== 'upload' && !check.isFetching && (
                <Banner tone="warning">{t('pages.pdf.miner_' + issue)}
                  {mode === 'lite' && checked?.precision && <Button size="sm" onClick={() => setChoice('precision')}>
                    {t('pages.pdf.miner_switch')}
                  </Button>}
                </Banner>
              )}
            </div>
            {needsToken && config.data && <Credentials />}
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
