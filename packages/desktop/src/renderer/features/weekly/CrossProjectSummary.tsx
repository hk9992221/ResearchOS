import { useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { useNavigate } from 'react-router-dom'
import type { Project, WeeklyReportView } from '@researchos/shared'
import { Button, Modal } from '../../design/components'
import { ipc } from '../../lib/ipc'
import { useT } from '../../i18n'
import { routeHref } from '../../routes'
import { weeklyApi } from './weekly-api'

interface SummaryRow { project:Project; reports:WeeklyReportView[]; error?:string }
async function listProjects(): Promise<Project[]> {
  const result:Project[] = []
  for(let offset=0;;offset+=100) {
    const page = await ipc.invoke('project.list',{includeArchived:true,limit:100,offset})
    result.push(...page)
    if(page.length < 100) return result
  }
}
async function readReports(project:Project, from:string, to:string): Promise<SummaryRow> {
  try {
    const reports:WeeklyReportView[] = []
    const seen = new Set<string>()
    for(let page = 1;;page++) {
      const result = await weeklyApi.reports({projectId:project.id,status:['confirmed'],to,page,pageSize:100,order:'period_start'})
      for(const item of result.items) {
        if(item.periodEnd < from || seen.has(item.reportId)) continue
        seen.add(item.reportId)
        const report = await weeklyApi.report(project.id,item.reportId)
        if(report.status === 'confirmed' && !report.deletedAt) reports.push(report)
      }
      if(page*result.pageSize >= result.total || !result.items.length) break
    }
    return {project,reports}
  } catch(error) { return {project,reports:[],error:String(error)} }
}

export function CrossProjectSummary({open,onClose}:{open:boolean;onClose:()=>void}):JSX.Element {
  const t=useT()
  const navigate=useNavigate()
  const projects=useQuery({queryKey:['weekly','summary-projects'],queryFn:listProjects,enabled:open})
  const [selected,setSelected]=useState<string[]>([])
  const [from,setFrom]=useState('')
  const [to,setTo]=useState('')
  const [kind,setKind]=useState('month')
  const [rows,setRows]=useState<SummaryRow[]>([])
  const [busy,setBusy]=useState(false)
  const title=t(kind === 'month' ? 'pages.weekly_review.summary_month' : kind === 'quarter' ? 'pages.weekly_review.summary_quarter' : 'pages.weekly_review.summary_meeting')
  const message=(row:SummaryRow):string => row.error ? t('pages.weekly_review.summary_unavailable') : t('pages.weekly_review.summary_missing')
  const markdown=():string=> ['# '+title,...rows.flatMap(row => ['## '+row.project.name,...(row.reports.length ? row.reports.map(report => '### '+report.title+' ('+report.periodStart+' – '+report.periodEnd+')\n\n'+report.contentMd) : [message(row)])])].join('\n\n')
  function download(html:boolean):void {
    const escape=(s:string)=>s.replaceAll('&','&amp;').replaceAll('<','&lt;').replaceAll('>','&gt;')
    const text=html ? '<!doctype html><html><meta charset="utf-8"><title>'+escape(title)+'</title><body><pre style="white-space:pre-wrap">'+escape(markdown())+'</pre></body></html>' : markdown()
    const url=URL.createObjectURL(new Blob([text],{type:html?'text/html;charset=utf-8':'text/markdown;charset=utf-8'}))
    const anchor=document.createElement('a')
    anchor.href=url;anchor.download=kind+(html?'.html':'.md');anchor.click()
    URL.revokeObjectURL(url)
  }
  async function preview():Promise<void> {
    setBusy(true)
    try {setRows(await Promise.all((projects.data??[]).filter(p=>selected.includes(p.id)).map(p=>readReports(p,from,to))))}
    finally{setBusy(false)}
  }
  return <Modal open={open} title={t('pages.weekly_review.summary_title')} onClose={onClose} footer={<>
    <Button disabled={busy || !rows.length} onClick={()=>download(false)}>{t('pages.weekly_review.summary_markdown')}</Button>
    <Button disabled={busy || !rows.length} onClick={()=>download(true)}>{t('pages.weekly_review.summary_html')}</Button></>}>
    <select value={kind} onChange={event=>{setKind(event.target.value);setRows([])}}>
      <option value="month">{t('pages.weekly_review.summary_month')}</option>
      <option value="quarter">{t('pages.weekly_review.summary_quarter')}</option>
      <option value="meeting">{t('pages.weekly_review.summary_meeting')}</option>
    </select>
    <input aria-label="Start" type="date" value={from} onChange={event=>{setFrom(event.target.value);setRows([])}}/>
    <input aria-label="End" type="date" value={to} onChange={event=>{setTo(event.target.value);setRows([])}}/>
    {projects.data?.map(p=><label key={p.id} style={{display:'block'}}><input type="checkbox" checked={selected.includes(p.id)} onChange={event=>{setSelected(ids=>event.target.checked?[...ids,p.id]:ids.filter(id=>id!==p.id));setRows([])}}/>{p.name}</label>)}
    <Button disabled={busy || !selected.length || !from || !to || from>to} onClick={()=>void preview()}>{t('pages.weekly_review.summary_preview')}</Button>
    {rows.map(row=><section key={row.project.id}><h3>{row.project.name}</h3>{row.reports.length ? row.reports.map(report=><article key={report.reportId}>
      <Button onClick={()=>{const href=routeHref('weekly_report',{projectId:row.project.id,entityId:report.reportId});if(href){onClose();navigate(href)}}}>{report.title} · {report.periodStart} – {report.periodEnd}</Button>
      <pre style={{whiteSpace:'pre-wrap'}}>{report.contentMd}</pre></article>) : <p>{message(row)}</p>}</section>)}
  </Modal>
}
