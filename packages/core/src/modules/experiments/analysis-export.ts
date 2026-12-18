import type { RunSeries, StatisticsReport, StatisticsRequest } from '@researchos/shared'
import { invalidInput } from './errors'

export type ChartMode = 'errorBars' | 'scatter' | 'heat'
type ChartPoint = { x: number; y: number; error: number; title: string; fill?: number }
const escape = (value: unknown): string => String(value ?? '').replaceAll('&','&amp;').replaceAll('<','&lt;').replaceAll('>','&gt;').replaceAll('"','&quot;').replaceAll("'",'&apos;')
const fmt = (value: number) => String(Number(value.toPrecision(6)))

export function analysisCsv(lines: unknown[][]): string {
  return lines.map(row => row.map(value => {
    const raw = String(value ?? '')
    const text = typeof value === 'string' && /^[=+@\-\t\r]/.test(raw) ? "'" + raw : raw
    return '"' + text.replaceAll('"','""') + '"'
  }).join(',')).join('\r\n')
}

function plot(title: string, xLabel: string, rows: ChartPoint[], curves: RunSeries['points'] = [],
    categories?: {xs: string[]; ys: string[]}, groupTicks?: string[]): string {
  let xmin = Infinity, xmax = -Infinity, ymin = Infinity, ymax = -Infinity
  const include = (x: number, y: number) => {
    xmin=Math.min(xmin,x); xmax=Math.max(xmax,x); ymin=Math.min(ymin,y); ymax=Math.max(ymax,y)
  }
  rows.forEach(row=>{include(row.x,row.y-row.error);include(row.x,row.y+row.error)})
  curves.forEach(([x,y])=>include(x,y))
  if (!Number.isFinite(xmin)) throw invalidInput('No chart points')
  if (xmin===xmax || categories) {xmin-=0.5; xmax+=0.5}
  if (ymin===ymax || categories) {ymin-=0.5; ymax+=0.5}
  const xPos=(x:number)=>90+620*(x-xmin)/(xmax-xmin)
  const yPos=(y:number)=>294-240*(y-ymin)/(ymax-ymin)
  const text=(x:number,y:number,value:unknown,anchor='middle')=>'<text x="'+x+'" y="'+y+'" text-anchor="'+anchor+'">'+escape(value)+'</text>'
  const xTicks=categories ? categories.xs.map((label,i)=>({value:i,label})) :
    groupTicks ? groupTicks.map((label,i)=>({value:i+1,label})).filter((_,i)=>i % Math.ceil(groupTicks.length / 12) === 0) :
    Array.from({length:5},(_,i)=>({value:xmin+i*(xmax-xmin)/4,label:fmt(xmin+i*(xmax-xmin)/4)}))
  const yTicks=categories ? categories.ys.map((label,i)=>({value:i,label})) : Array.from({length:5},(_,i)=>({value:ymin+i*(ymax-ymin)/4,label:fmt(ymin+i*(ymax-ymin)/4)}))
  const grid=yTicks.map(tick=>text(80,yPos(tick.value)+4,tick.label,'end')+'<path d="M90 '+yPos(tick.value)+' H710" stroke="#dce5ef"/>').join('')
  const labels=xTicks.map(tick=>text(xPos(tick.value),315,tick.label)).join('')
  const marks=rows.map(row=>{
    const x=xPos(row.x),y=yPos(row.y)
    if (categories) {
      const w=620/categories.xs.length,h=240/categories.ys.length
      return '<g><title>'+escape(row.title)+'</title><rect x="'+(x-w/2+1)+'" y="'+(y-h/2+1)+'" width="'+Math.max(1,w-2)+'" height="'+Math.max(1,h-2)+'" fill="#3489ce" fill-opacity="'+row.fill+'"/>'+text(x,y+4,row.title)+'</g>'
    }
    return '<g><title>'+escape(row.title)+'</title>'+(row.error ? '<path d="M'+x+' '+yPos(row.y+row.error)+'V'+yPos(row.y-row.error)+'" stroke="#1565b2" stroke-width="2"/>' : '')+'<circle cx="'+x+'" cy="'+y+'" r="5" fill="#1565b2"/></g>'
  }).join('')
  const sample=reduceSeries(curves)
  const trace=sample.map(([x,y,segment],i)=>(i===0||segment!==sample[i-1]?.[2]?'M':'L')+xPos(x).toFixed(2)+' '+yPos(y).toFixed(2)).join(' ')
  return '<svg xmlns="http://www.w3.org/2000/svg" width="760" height="365" viewBox="0 0 760 365" font-family="sans-serif" font-size="12" role="img" aria-label="'+escape(title)+'"><rect width="760" height="365" fill="white"/>'+text(24,26,title,'start')+grid+labels+text(400,342,xLabel)+marks+(trace?'<path stroke="#1565b2" stroke-width="2" fill="none" d="'+trace+'"/>':'')+'</svg>'
}

// Keep bucket extrema in their original order without connecting separate segments.
function reduceSeries(data: RunSeries['points']): RunSeries['points'] {
  if (data.length <= 1280) return data
  const result: RunSeries['points'] = []
  const step=Math.ceil(data.length/640)
  for (let i=0;i<data.length;) {
    const first=i
    let min=i,max=i
    while(i<data.length && i<first+step && data[i]![2]===data[first]![2]) {
      if(data[i]![1]<data[min]![1]) min=i
      if(data[i]![1]>data[max]![1]) max=i
      i++
    }
    for(const index of [...new Set([first,min,max,i-1])].sort((a,b)=>a-b)) result.push(data[index]!)
  }
  return result
}

export function statisticsManifest(report: StatisticsReport, request: StatisticsRequest, baselineId?: string) {
  const measure=request.measure ?? report.runs.flatMap(run=>run.metrics)[0]?.key
  const baseline=baselineId===undefined ? report.groups[0] : report.groups.find(group=>group.id===baselineId)
  if (baselineId!==undefined && !baseline) throw invalidInput('Invalid group baseline')
  return {
    format:1, measure, baseline:baseline?.id, filters:request, definition:'sample SD, n-1',
    groups:report.groups, excluded:report.excluded,
    runs:report.runs.map(run=>({id:run.id,experimentId:run.experimentId,version:run.version,snapshotId:run.snapshotId,git:run.git,status:run.status,params:run.params,
      missing:['seed','dataset_version','environment'].filter(field=>!run.params[field] && !(field==='seed' && (run.params.random_seed || run.params.random_state))),
      sources:run.metrics.flatMap((item,index)=>item.key===measure?[{index,value:item.metric.value,source:item.metric.source}]:[])
    }))
  }
}

export function exportStatistics(report: StatisticsReport, request: StatisticsRequest, options:{
  format:'csv'|'raw_csv'|'svg'|'json'; mode?: ChartMode; x?:string; y?:string; baselineId?:string
}) {
  const {format,mode='errorBars',x,y}=options
  const manifest={...statisticsManifest(report,request,options.baselineId),mode,x,y}
  const {groups}=report
  const baseline=groups.find(group=>group.id===manifest.baseline)
  let content:string
  if (format==='json') content=JSON.stringify(manifest,null,2)
  else if (format==='csv') content=analysisCsv([['group','n','mean','sample_sd','min','max','delta','pct','params'],
    ...groups.map((g,i)=>[i+1,g.n,g.mean,g.sd,g.min,g.max,baseline?g.mean-baseline.mean:null,baseline?.mean?(g.mean-baseline.mean)/Math.abs(baseline.mean)*100:null,g.id])])
  else if (format==='raw_csv') content=analysisCsv([['group','run','snapshot','metric','value'],...groups.flatMap((g,i)=>g.observations.map(o=>[i+1,o.runId,report.runs.find(r=>r.id===o.runId)?.snapshotId,manifest.measure,o.value]))])
  else {
    if (mode!=='errorBars' && !x) throw invalidInput('x is required for scatter or heat chart')
    const xs=[...new Set(groups.map(g=>g.params[x??'']??'—'))], ys=[...new Set(groups.map(g=>g.params[y??'']??'—'))]
    const heat=mode==='heat'
    if (heat && (!y || x===y)) throw invalidInput('Distinct x and y parameters required')
    const min=Math.min(...groups.map(g=>g.mean)),max=Math.max(...groups.map(g=>g.mean))
    const rows=groups.flatMap((g,i)=>{
      const value=heat ? xs.indexOf(g.params[x??'']??'—') : mode==='scatter' ? Number(g.params[x??''] || NaN) : i+1
      return Number.isFinite(value)?[{x:value,y:heat?ys.indexOf(g.params[y??'']??'—'):g.mean,error:mode==='errorBars'?g.sd??0:0,title:fmt(g.mean),fill:0.15+0.55*(g.mean-min)/(max-min||1)}]:[]
    })
    if (heat && new Set(rows.map(r=>r.x+':'+r.y)).size!==rows.length) throw invalidInput('Heat chart cells have duplicate groups')
    const item = report.runs.flatMap(run=>run.metrics).find(m=>m.key===manifest.measure)?.metric
    const conditions = { ...Object.fromEntries(['dataset','dataset_version','split','protocol','task']
      .map(key=>[key,groups[0]?.params[key]])), ...item?.context }
    const summary = Object.entries(conditions).filter(([,value])=>value !== '' && value != null)
      .map(([key,value])=>key+'='+String(value)).join(' · ')
    const name = [item?.label || item?.key || 'Metric', item?.unit].filter(Boolean).join(' · ')
    const heading = name + (mode==='errorBars' ? ' ± 1 SD' : '') + (summary ? '   ·   '+summary : '')
    const varying = Object.keys(groups[0]?.params ?? {}).filter(key=>groups.some(g=>g.params[key]!==groups[0]?.params[key]))
    const parameter = varying.length===1 ? varying[0] : undefined
    const ticks = mode==='errorBars' ? groups.map((g,i)=>parameter ? g.params[parameter] ?? '—' : String(i+1)) : undefined
    const axis = mode==='errorBars' ? parameter ?? 'Group' : x!
    content=plot(heading.length>90 ? heading.slice(0,89)+'…' : heading,axis,rows,[],heat?{xs,ys}:undefined,ticks)
  }
  return {format,content,manifest}
}

export function exportSeries(series:RunSeries, request:{projectId:string;runId:string;file:string;x:string;y:string},format:'csv'|'svg'|'json') {
  const manifest={...request,sha256:series.sha256,columns:series.columns,gaps:series.gaps,count:series.points.length,seriesParser:1}
  const content=format==='csv'
    ? analysisCsv([['run','file','x','y','segment'],...series.points.map(point=>[request.runId,request.file,...point])])
    : format==='json' ? JSON.stringify({manifest,points:series.points},null,2)
      : plot(request.y,request.x,[],series.points)
  return {format,content,manifest}
}
