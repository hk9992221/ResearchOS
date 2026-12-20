import { Banner } from '../../design/components'
import { useEffect, useRef, useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import type { Observation } from '@researchos/shared'
import { Button, SelectField } from '../../design/components'
import { useT } from '../../i18n'
import { ipc } from '../../lib/ipc'
import { experimentsApi } from './api'
import type { Curve } from './AnalysisCharts'
import styles from './experiments.module.css'

export function SeriesPicker({ projectId, runs, curves, change }: {
  projectId: string; runs: Observation[]; curves: Curve[]; change: (curves: Curve[]) => void
}) {
  const t = useT()
  const [runId,setRun] = useState('')
  const [file,setFile] = useState('')
  const [x,setX] = useState('')
  const [y,setY] = useState('')
  const [busy,setBusy] = useState(false)
  const [error,setError] = useState('')
  const token = useRef(0)
  const job = useRef('')
  const cancel = () => {
    token.current++
    if (job.current) void ipc.invoke('experiments.series.cancel', { jobId:job.current }).catch(() => {})
    job.current = ''
  }
  useEffect(() => cancel, [])
  const plan = useQuery({
    queryKey: ['experiments', projectId, 'series-files', runId], enabled: !!runId,
    queryFn: () => experimentsApi.scanPreview(projectId, { kind: 'run', id: runId }), retry: false
  })
  const files = (plan.data?.entries ?? []).filter(f => f.kind === 'data' && f.contentEligible && f.sha256)
  const header = useQuery({
    queryKey: ['experiments',projectId,'series-columns',runId,file,files.find(f => f.path === file)?.sha256],
    enabled: Boolean(file && runId && files.some(f => f.path === file)), retry: false,
    queryFn: () => ipc.invoke('experiments.series', { projectId, runId, file })
  })
  const options = (values: string[]) => [{ label: '—', value: '' }, ...values.map(value => ({ label: value, value }))]
  const reset = () => { cancel(); setBusy(false); setError(''); setX(''); setY('') }
  const add = async () => {
    const current = ++token.current
    job.current = crypto.randomUUID()
    setBusy(true); setError('')
    try {
      const series = await ipc.invoke('experiments.series',{jobId:job.current, projectId, runId, file, x, y, sha256: header.data?.sha256})
      if (token.current !== current) return
      if (!series.points.length) {setError(t('analysis.noPoints')); return}
      const label = runs.find(r => r.id === runId)?.title ?? runId
      change([...curves, { ...series, runId, label, file, x, y }])
    } catch (e) {
      if (token.current === current) setError(String(e))
    } finally { if (token.current === current) { job.current = ''; setBusy(false) } }
  }
  const sameAxes = !curves.length || (curves[0]?.x === x && curves[0]?.y === y)
  return <>
    <div className={styles.filters}>
      <SelectField label="Run" value={runId} options={[{ label: '—', value: '' }, ...runs.map(r => ({label:r.title,value:r.id}))]}
        onChange={v => {reset();setRun(v);setFile('')}}/>
      <SelectField label="CSV / TSV" value={file} options={options(files.map(f => f.path))}
        onChange={v => {reset();setFile(v)}}/>
      <SelectField label="X" value={x} options={options(header.data?.columns ?? [])} onChange={setX} disabled={busy}/>
      <SelectField label="Y" value={y} options={options(header.data?.columns ?? [])} onChange={setY} disabled={busy}/>
      <Button size="sm" disabled={!x || !y || x===y || !header.data || busy || !sameAxes ||
        curves.some(c => c.runId===runId && c.file===file)} onClick={() => void add()}>{t('analysis.addCurve')}</Button>
      {busy && <Button size="sm" variant="secondary" onClick={reset}>{t('analysis.cancel')}</Button>}
    </div>
    {!sameAxes && x && y && <p>{t('analysis.sameAxes')}</p>}
    {(error || header.error || plan.error) && <Banner tone="danger">{error || String(header.error ?? plan.error)}
      <Button size="sm" onClick={() => {reset(); setFile('');void plan.refetch()}}>{t('analysis.refresh')}</Button></Banner>}
    {plan.data && !files.length && <p>{t('analysis.noCsv')}</p>}
    {curves.map((c,i) => <div key={i} className={styles.filters}>
      <span>{c.label} · {c.file} · {c.x} / {c.y} · {t('analysis.gaps')} {c.gaps} · {c.sha256.slice(0,10)}</span>
      <Button size="sm" variant="secondary" disabled={busy} onClick={() => change(curves.filter(item => item!==c))}>{t('analysis.remove')}</Button>
    </div>)}
  </>
}
