import { pushToast } from '../../state/toasts'
import { useEffect, useRef, useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { Link, useNavigate } from 'react-router-dom'
import type { Observation, StatisticsRequest } from '@researchos/shared'
import { Button, Card, SelectField, Skeleton } from '../../design/components'
import { useT } from '../../i18n'
import { ipc } from '../../lib/ipc'
import { readStorage, writeStorage } from '../../lib/storage'
import { useWorkspaceRoot } from '../../lib/work-resume'
import { routeHref } from '../../routes'
import { experimentsApi } from './api'
import { AnalysisCharts, type ChartMode, type Curve } from './AnalysisCharts'
import { SeriesPicker } from './SeriesPicker'
import { runHref } from './model'
import styles from './experiments.module.css'
import sheet from './Statistics.module.css'

function csv(lines: unknown[][]): string {
  return lines.map(row => row.map(v => {
    const raw = String(v ?? '')
    const text = typeof v === 'string' && /^[=+@\-\t\r]/.test(raw) ? "'" + raw : raw
    return '"' + text.replaceAll('"','""') + '"'
  }).join(',')).join('\r\n')
}

type FrozenCurve = Pick<Curve, 'label' | 'runId' | 'file' | 'x' | 'y' | 'sha256'>
type View = { frozen?: FrozenCurve[]; range?: [string,string]; request: StatisticsRequest; baseline: string; mode: ChartMode; x: string; y: string }

function initial(key: string, projectId: string, experimentId: string): View {
  try {
    const cached = JSON.parse(readStorage(key) ?? 'null') as View | null
    if (cached?.request?.projectId === projectId && cached.request.experimentIds[0] === experimentId &&
        cached.request.versions && ['scatter','heat','errorBars','curve'].includes(cached.mode)) return cached
  } catch { /* Ignore stale preferences. */ }
  return { request: { projectId, experimentIds: [experimentId], versions: {} }, mode: 'errorBars', baseline: '', x: '', y: '' }
}

export function StatisticsTab({ projectId, experimentId }: {projectId: string; experimentId: string}) {
  const root = useWorkspaceRoot()
  const name = 'researchos.statistics.1.' + JSON.stringify([root, projectId, experimentId])
  return root ? <StatisticsView key={name} storageKey={name} projectId={projectId} experimentId={experimentId}/> : <Skeleton rows={2}/>
}

function StatisticsView({ storageKey, projectId, experimentId }: {storageKey: string; projectId: string; experimentId: string}) {
  const t = useT()
  const navigate = useNavigate()
  const [view, setView] = useState(() => initial(storageKey, projectId, experimentId))
  const { request, mode, x, y } = view
  const [curves, setCurves] = useState<Curve[]>([])
  const [idea,setIdea] = useState('')
  const [reviewNote,setReviewNote] = useState(request.repeatNote ?? '')
  const plot = useRef<HTMLDivElement>(null)
  const [reloading, setReloading] = useState(Boolean(view.frozen?.length))
  useEffect(() => {
    if (!view.frozen?.length || !reloading) return
    let skip = false
    const active = new Set<string>()
    const reload = async () => {
      const loaded: Curve[] = []
      for (const ref of view.frozen ?? []) {
        const jobId = crypto.randomUUID()
        active.add(jobId)
        try {
          const { runId, file, x, y, sha256 } = ref
          if (!sha256) throw Error('Missing hash')
          const data = await ipc.invoke('experiments.series', { jobId, projectId, runId, file, x, y, sha256 })
          if (skip) return
          loaded.push({ ...ref, ...data })
        } finally { active.delete(jobId) }
      }
      if (!skip) setCurves(loaded)
    }
    void reload().catch(() => { if (!skip) pushToast({ tone: 'warning', title: t('analysis.changed') }) })
      .finally(() => { if (!skip) setReloading(false) })
    return () => {
      skip = true
      active.forEach(jobId => { void ipc.invoke('experiments.series.cancel', { jobId }).catch(() => {}) })
    }
  }, [reloading, view.frozen, projectId, t])
  const update = (patch: Partial<StatisticsRequest>) => {
    setView(old => ({ ...old, request: { ...old.request, ...patch } }))
  }
  const experiments = useQuery({queryKey:['experiments',projectId,'stats-options'],queryFn:()=>experimentsApi.list(projectId,{ limit: 500 })})
  const resources = useQuery({queryKey:['ideas',projectId,'list',{stats:true}],queryFn:()=>ipc.invoke('ideas.list',{projectId,limit:100})})
  const query = useQuery({
    queryKey:['experiments',projectId,'statistics',request],
    queryFn:()=>ipc.invoke('experiments.statistics',request),retry:false
  })
  const reset = () => {
    writeStorage(storageKey,'')
    setView(initial(storageKey, projectId, experimentId)); setReloading(false); setReviewNote(''); setCurves([])
  }
  if (query.isError) return <div role="alert">{String(query.error)} <Button onClick={reset}>{t('analysis.reset')}</Button></div>
  if (!query.data) return <Skeleton rows={4}/>
  const { runs, groups, excluded } = query.data
  const measures = new Map(runs.flatMap(r => r.metrics.map(item => [item.key, item] as const)))
  const measure = request.measure ?? measures.keys().next().value ?? ''
  const selected = new Set(request.selected ?? runs.map(r => r.id))
  const baseline = groups.find(g => g.id === view.baseline) ?? groups[0]
  const params = [...new Set(groups.flatMap(g => Object.keys(g.params)))]
  const options = (values: string[]) => values.map(value => ({ label: value, value }))
  const label = (key: string) => {
    const m = measures.get(key)?.metric
    if (!m) return '—'
    const conditions = JSON.parse(key)[3] as Record<string,string>
    return [m.key, m.unit, ...Object.entries({...conditions, ...m.context}).filter(([,v])=>v !== '').map(([k,v])=>k+'='+String(v))].filter(Boolean).join(' · ')
  }
  const pin = () => {
    const versions = Object.fromEntries(runs.flatMap(r => r.snapshotId ? [[r.id,r.snapshotId]] : []))
    const frozen = curves.map(({ label, file, runId, sha256, x, y }) => ({ label, file, runId, sha256, x, y }))
    const saved = { ...view, frozen, baseline: baseline?.id ?? '', request: { ...request, measure, versions, runVersions:Object.fromEntries(runs.map(r => [r.id,r.version])), selected: [...selected] } }
    writeStorage(storageKey, JSON.stringify(saved))
    setView(saved)
    const ok = readStorage(storageKey) === JSON.stringify(saved)
    pushToast({ tone: ok ? 'success' : 'error', title: t(ok ? 'analysis.saved' : 'analysis.failed') })
  }
  const exportText = async (ext: string, content: string) => {
    try {
      const result = await ipc.invoke('app.saveTextFile',{defaultPath:'analysis.'+ext,filters:[{name:ext,extensions:[ext]}],content})
      if (!result.canceled) pushToast({ tone: 'success', title: t('analysis.exported') })
    } catch (err) { pushToast({ tone: 'error', title: String(err) }) }
  }
  const contribution = (run: Observation, index: number) => {
    const m = run.metrics[index]?.metric
    const url = routeHref('idea',{projectId,entityId:idea})
    if (!idea || !url || !m || m.value === null || !run.snapshotId) return
    const params = new URLSearchParams({evidenceRun:run.id,evidenceSnapshot:run.snapshotId,evidenceVersion:run.version,
      evidenceMetric:m.key,evidenceValue:String(m.value),evidenceIndex:String(index),
      ...(m.context ? {evidenceContext:JSON.stringify(m.context)}:{}), ...(m.unit ? {evidenceUnit:m.unit}:{})})
    navigate(url+'?'+params.toString())
  }
  const diff = (value:number) => baseline ? value-baseline.mean : null
  const pct = (value:number) => baseline?.mean ? (value-baseline.mean)/Math.abs(baseline.mean)*100 : null
  const digits = (n:number | null) => n===null ? '—' : String(Number(n.toPrecision(6)))
  const manifest = () => JSON.stringify({
    format:1, measure, mode, x:currentX, y:currentY, range:view.range, filters:request, seriesParser:1, baseline:baseline?.id, reviewed:request.reviewed, repeatNote: request.repeatNote,
    definition:'sample SD, n-1', significantDigits:6, groups, excluded,
    runs:runs.map(r=>({id:r.id, experimentId:r.experimentId, version:r.version, snapshotId:r.snapshotId, git:r.git,
      status:r.status, params:r.params,
      missing:['seed','dataset_version','environment'].filter(field => !r.params[field] && !(field==='seed' && (r.params.random_seed || r.params.random_state))),
      sources:r.metrics.flatMap((item,index) => item.key===measure ? [{index, value:item.metric.value,source:item.metric.source}]:[])})),
    curves:curves.map(({points, ...rest})=>({...rest,count:points.length}))
  },null,2)
  const series = mode==='curve'
  const currentX = params.includes(x) ? x : params[0] ?? ''
  const currentY = params.includes(y) ? y : params[1] ?? ''
  const [start,end] = view.range ?? ['','']
  const lower = start.trim() ? Number(start) : -Infinity
  const upper = end.trim() ? Number(end) : Infinity
  const visible = series && (start || end)
    ? curves.map(curve => ({...curve, points:curve.points.filter(([n]) => n >= lower && n <= upper)})) : curves
  const focus = (n:number) => document.getElementById('stat-group-'+n)?.focus()
  return <Card title={t('analysis.title')} actions={<div className={sheet.line}>
    <Button variant="secondary" size="sm" onClick={pin} disabled={reloading || (series && curves.length===0)}>{t('analysis.pin')}</Button>
    <Button variant="secondary" size="sm" onClick={reset}>{t('analysis.reset')}</Button>
  </div>}>
    <div className={sheet.container}>
      <details>
        <summary>{t('analysis.scope')} · {runs.length} Run · {excluded.length} {t('analysis.excluded')}</summary>
        <div className={sheet.line}>
          {(experiments.data ?? []).map(e => <label key={e.id} className={styles.checkRow}>
            <input type="checkbox" checked={request.experimentIds.includes(e.id)} disabled={e.id===experimentId}
              onChange={event=>{setReloading(false);setCurves([]);update({runVersions:undefined,experimentIds: event.target.checked ? [...request.experimentIds,e.id] :
                request.experimentIds.filter(id=>id!==e.id), selected:undefined, reviewed:false, repeatNote:undefined})}}/>{e.title}
          </label>)}
        </div>
        <div className={styles.matrixWrap}><table className={styles.matrixTable}>
          <thead><tr><th>Run</th><th>{t('analysis.version')}</th><th>{t('analysis.source')}</th><th>{t('analysis.excluded')}</th></tr></thead>
          <tbody>{runs.map(r=>{
            const why=excluded.find(item=>item.runId===r.id)?.reason
            const matches=r.metrics.flatMap((m,i)=>m.key===measure?[{value:String(i),label:[m.metric.value,m.metric.source.path,m.metric.source.line ?? m.metric.source.pointer].join(' · ')}]:[])
            return <tr key={r.id}><td><label className={styles.checkRow}><input type="checkbox" checked={selected.has(r.id)} onChange={event=>{
              if(event.target.checked) selected.add(r.id); else { selected.delete(r.id); setCurves(curves.filter(c=>c.runId!==r.id)) }
              update({selected:[...selected],reviewed:false,repeatNote:undefined})
            }}/><Link to={runHref(projectId,r.experimentId,r.id) ?? ''}>{r.title}</Link></label></td>
            <td><select aria-label={t('analysis.version')+' '+r.title} value={r.snapshotId ?? ''} onChange={e=>update({
              runVersions:{...request.runVersions,[r.id]:r.version},versions:{...request.versions,[r.id]:e.target.value},metricIndices:{},reviewed:false,repeatNote:undefined
            })}>{r.versions.map(v=><option key={v.id} value={v.id}>{v.at} · {t('analysis.'+v.status)}</option>)}</select></td>
            <td>{matches.length>1?<select aria-label={t('analysis.source')+' '+r.title} value={request.metricIndices?.[r.id] ?? ''}
              onChange={e=>update({metricIndices:{...request.metricIndices,[r.id]:Number(e.target.value)}})}>
              <option disabled value="">—</option>{matches.map(m=><option key={m.value} value={m.value}>{m.label}</option>)}</select>:matches[0]?.label}</td>
            <td>{why ? t('analysis.'+why) : '✓'}</td></tr>
          })}</tbody></table></div>
      </details>
      <div className={sheet.line}>
        <SelectField label={t('analysis.chart')} value={mode} options={['errorBars','scatter','heat','curve'].map(value=>({label:t('analysis.'+value),value}))}
          onChange={value=>setView({...view,mode:value as ChartMode})}/>
        {!series && <SelectField label={t('analysis.metric')} value={measure} options={[...measures.keys()].map(key=>({label:label(key),value:key}))}
          onChange={value=>update({measure:value,reviewed:false,metricIndices:{},repeatNote:undefined})}/>}
        {(mode==='scatter'||mode==='heat') && <SelectField label="X" value={currentX} options={options(params)} onChange={value=>setView({...view,x:value})}/>}
        {mode==='heat' && <SelectField label="Y" value={currentY} options={options(params)} onChange={value=>setView({...view,y:value})}/>}
        {!series && groups.length>1 && <SelectField label={t('analysis.baseline')} value={baseline?.id ?? ''} options={groups.map((g,i)=>({label:String(i+1),value:g.id}))}
          onChange={value=>setView({...view,baseline:value})}/>}
      </div>
      {series ? reloading ? <Skeleton rows={2}/> : <>
        <SeriesPicker projectId={projectId} runs={runs.filter(run=>selected.has(run.id))} curves={curves} change={setCurves}/>
        {curves.length>0 && <div className={sheet.line}>
          <label>{t('analysis.start')} <input type="number" value={start} onChange={e=>setView({...view,range:[e.target.value,end]})}/></label>
          <label>{t('analysis.end')} <input type="number" value={end} onChange={e=>setView({...view,range:[start,e.target.value]})}/></label>
          <Button size="sm" variant="secondary" onClick={()=>setView({...view,range:undefined})}>{t('analysis.full')}</Button>
        </div>}
      </> : <div className={sheet.line}>
        {measures.get(measure)?.known===false && <label className={styles.checkRow}><input type="checkbox" checked={!!request.reviewed}
          onChange={e=>update({reviewed:e.target.checked})}/>{t('analysis.review')}</label>}
        {(excluded.some(e=>e.reason==='noSeed') || request.repeatNote) && <>
          <input aria-label={t('analysis.reason')} placeholder={t('analysis.reason')} maxLength={500} value={reviewNote} onChange={e=>setReviewNote(e.target.value)}/>
          <Button size="sm" variant="secondary" onClick={()=>update({repeatNote:reviewNote.trim()})}>{t('analysis.apply')}</Button>
        </>}
      </div>}
      <div ref={plot} className={sheet.plot}><AnalysisCharts groups={groups} mode={mode} label={label(measure)} xKey={currentX} yKey={currentY} curves={visible} focus={focus}/></div>
      <div className={sheet.line}>
        <Button size="sm" variant="secondary" onClick={()=>{const svg=plot.current?.querySelector('svg');if(svg)void exportText('svg',new XMLSerializer().serializeToString(svg))}}>SVG</Button>
        <Button size="sm" variant="secondary" onClick={()=>window.print()}>PDF</Button>
        <Button size="sm" variant="secondary" onClick={()=>void exportText('json',manifest())}>{t('analysis.manifest')}</Button>
        <Button size="sm" variant="secondary" onClick={()=>void exportText('csv',csv(series ?
          [['run','file','x','y','segment'], ...curves.flatMap(c=>c.points.map(p=>[c.runId,c.file,...p]))] :
          [['group','n','mean','sample_sd','min','max','delta','pct','params'], ...groups.map((g,i)=>[i+1,g.n,g.mean,g.sd,g.min,g.max,diff(g.mean),pct(g.mean),g.id])]))}>CSV</Button>
        {!series && <Button size="sm" variant="secondary" onClick={()=>void exportText('csv',csv([['group','run','snapshot','metric','value'],...groups.flatMap((g,i)=>g.observations.map(o=>[i+1,o.runId,runs.find(r=>r.id===o.runId)?.snapshotId,measure,o.value]))]))}>{t('analysis.raw')}</Button>}
      </div>
      {!series && groups.length>0 && <>
        <div className={styles.matrixWrap}><table className={styles.matrixTable}>
          <thead><tr>{[t('analysis.group'),t('analysis.changes'),'n','Mean ± SD','Min / Max','Δ','Δ %'].map(v=><th key={v}>{v}</th>)}</tr></thead>
          <tbody>{groups.map((g,i)=>{
            const differences=params.filter(k=>baseline?.params[k]!==g.params[k])
            return <tr key={g.id} id={'stat-group-'+i} tabIndex={-1}><td>{i+1}</td>
              <td>{g===baseline?t('analysis.baseline'):differences.map(k=>k+'='+ (g.params[k]??'—')).join(', ')} {differences.length>1 && t('analysis.mixed')}</td>
              <td>{g.n}</td><td>{digits(g.mean)} ± {digits(g.sd)}</td><td>{digits(g.min)} / {digits(g.max)}</td><td>{digits(diff(g.mean))}</td><td>{digits(pct(g.mean))}</td></tr>
          })}</tbody></table></div>
        <details><summary>{t('analysis.trace')}</summary>
          <SelectField label={t('analysis.idea')} value={idea} onChange={setIdea}
            options={[{value:'',label:'—'},...(resources.data?.items ?? []).map(i=>({value:i.id,label:i.title}))]}/>
          {groups.map((g,i)=><section key={g.id}><p>{i+1} · {g.id}</p>{g.observations.map(o=>{
            const r=runs.find(run=>run.id===o.runId)!
            const source=r.metrics[o.index]!.metric.source
            return <div className={sheet.line} key={r.id}>
              <Link to={runHref(projectId,r.experimentId,r.id) ?? ''}>{r.title}</Link>
              <span>{digits(o.value)} · {source.path} {source.line ?? source.pointer} · {r.snapshotId?.slice(-8)}</span>
              <span>{r.git?.commit?.slice(0,8) || t('analysis.noCommit')}{r.git?.dirty?' *':''}</span>
              {idea && <Button size="sm" onClick={()=>contribution(r,o.index)}>{t('analysis.evidence')}</Button>}
            </div>
          })}</section>)}
        </details>
      </>}
    </div>
  </Card>
}
