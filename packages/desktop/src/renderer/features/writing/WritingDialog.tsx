import { useMemo, useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import type { WritingRequest, WritingSource, WritingSourceKind } from '@researchos/shared/contracts/writing'
import { Banner, Button, Modal, TextInput } from '../../design/components'
import { useT } from '../../i18n'
import { ipc } from '../../lib/ipc'
import { notesApi } from '../notes/notes-api'

interface Props {
  projectId: string
  noteId?: string
  baseHash?: string
  markdown?: string
  initialSources?: WritingSource[]
  onClose(): void
}
const sourceKinds: WritingSourceKind[] = ['paper','note','evidence','run','experiment','matrix','chart']

export function WritingDialog({ projectId, noteId, baseHash, markdown, initialSources, onClose }: Props): JSX.Element {
  const t = useT()
  const [section,setSection] = useState('')
  const [goal,setGoal] = useState('')
  const [language,setLanguage] = useState('zh-CN')
  const [output,setOutput] = useState<WritingRequest['output']>('markdown')
  const [sources,setSources] = useState<WritingSource[]>(initialSources ?? [])
  const [kind,setKind] = useState<WritingSourceKind>('paper')
  const [id,setId] = useState('')
  const [version,setVersion] = useState('')
  const [excerpt,setExcerpt] = useState('')
  const [other,setOther] = useState('')
  const [page,setPage] = useState('')
  const [error,setError] = useState('')
  const [copied,setCopied] = useState(false)
  const papers = useQuery({ queryKey: ['writing',projectId,'papers'], queryFn: () => ipc.invoke('literature.papers.list',{projectId,limit:100}), enabled:kind==='paper' })
  const notes = useQuery({ queryKey: ['writing',projectId,'notes'], queryFn: () => notesApi.list(projectId,{limit:100}), enabled:kind==='note' })
  const evidence = useQuery({ queryKey: ['writing',projectId,'evidence'], queryFn: () => ipc.invoke('ideas.evidence.list',{projectId,confirmed:true,limit:100}), enabled:kind==='evidence' })
  const headings = useMemo(() => [...(markdown ?? '').matchAll(/^#{1,6}[ \t]+(.+?)\s*$/gm)].map((match)=>match[1] ?? ''),[markdown])
  const selectedPaper = papers.data?.items.find((item)=>item.id===id)
  const selectedNote = notes.data?.items.find((item)=>item.id===id)
  const selectedEvidence = evidence.data?.items.find((item)=>item.id===id)
  const selectedBody = useQuery({queryKey:['writing',projectId,'note',id],queryFn:()=>notesApi.body(projectId,id),enabled:kind==='note'&&!!selectedNote})
  const snapshot = useQuery({queryKey:['writing',projectId,'snapshot',other],queryFn:()=>ipc.invoke('experiments.snapshots.get',{projectId,snapshotId:other}),enabled:(kind==='run'||kind==='experiment')&&!!other})
  const resolvedVersion = kind==='paper' ? selectedPaper?.updatedAt : kind==='note' ? selectedBody.data?.hash : kind==='evidence' ? selectedEvidence?.contentHash ?? selectedEvidence?.updatedAt : kind==='run'||kind==='experiment' ? snapshot.data?.createdAt : version
  const canAdd = /^[0-9a-zA-Z_-]{1,128}$/.test(id) && (kind !== 'paper' || !page || Number.isInteger(Number(page)) && Number(page)>0) && (
    kind==='paper' ? !!selectedPaper :
    kind==='note' ? !!selectedNote && !!excerpt && selectedBody.data?.markdown.includes(excerpt) :
    kind==='evidence' ? !!selectedEvidence :
    kind==='run'||kind==='experiment' ? snapshot.data?.targetId===id && snapshot.data.targetType===kind :
    kind==='matrix' ? !!other && !!excerpt && !!version : !!other && !!version
  )
  const add = ():void => {
    if (!canAdd || sources.some((source)=>source.kind===kind&&source.id===id)) return
    const source: WritingSource={ kind,id,version:resolvedVersion }
    if (kind==='paper'||kind==='note'||kind==='matrix') {if(excerpt) source.excerpt=excerpt}
    if(kind==='paper'&&page) source.pageNo=Number(page)
    if(kind==='evidence') {source.ideaId=selectedEvidence?.ideaId;source.excerpt=selectedEvidence?.content}
    if(kind==='run'||kind==='experiment') source.snapshotId=other
    if(kind==='matrix') source.columnId=other
    if(kind==='chart') source.file=other
    setSources((old)=>[...old,source]); setId(''); setExcerpt(''); setOther(''); setPage(''); setVersion('')
  }
  const request:WritingRequest={version:1,projectId,section,goal,language,output,sources, ...(noteId&&baseHash&&section&&output==='markdown'?{target:{noteId,baseHash,heading:section}}:{})}
  const ready=!!section.trim()&&!!goal.trim()&&!!language.trim()&&sources.length>0&&(!request.target||headings.filter((heading)=>heading===section).length===1)
  const copy=async()=>{try{await navigator.clipboard.writeText(JSON.stringify(request,null,2));setCopied(true);setError('')}catch(cause){setError(String(cause))}}
  return <Modal open title={t('writing.title')} onClose={onClose} width={760} footer={<><Button variant="ghost" onClick={onClose}>{t('writing.close')}</Button><Button disabled={!ready} onClick={()=>void copy()}>{t('writing.copy')}</Button></>}>
    <div style={{display:'grid',gap:12,maxHeight:'65vh',overflowY:'auto'}}>
      {noteId&&output==='markdown'?<label>{t('writing.section')}<select value={section} onChange={(event)=>setSection(event.target.value)}><option value="">{t('writing.select')}</option>{headings.map((heading,index)=><option key={index} value={heading}>{heading}</option>)}</select></label>:<TextInput label={t('writing.section')} value={section} onChange={setSection}/>}
      <TextInput label={t('writing.goal')} value={goal} onChange={setGoal}/>
      <TextInput label={t('writing.language')} value={language} onChange={setLanguage}/>
      <label>{t('writing.format')} <select value={output} onChange={(event)=>setOutput(event.target.value as WritingRequest['output'])}><option value="markdown">Markdown</option><option value="latex">LaTeX</option></select></label>
      <label>{t('writing.source')} <select value={kind} onChange={(event)=>{setKind(event.target.value as WritingSourceKind);setId('');setOther('');setExcerpt('');setVersion('')}}>{sourceKinds.map((value)=><option key={value} value={value}>{t('writing.kind.'+value)}</option>)}</select></label>
      {kind==='paper'&&<label>{t('writing.select')} <select value={id} onChange={(event)=>setId(event.target.value)}><option value=""/>{papers.data?.items.map((item)=><option key={item.id} value={item.id}>{String(item.metadata.title ?? item.id)}</option>)}</select></label>}
      {kind==='note'&&<label>{t('writing.select')} <select value={id} onChange={(event)=>{setId(event.target.value);setExcerpt('')}}><option value=""/>{notes.data?.items.map((item)=><option key={item.id} value={item.id}>{item.title}</option>)}</select></label>}
      {kind==='evidence'&&<label>{t('writing.select')} <select value={id} onChange={(event)=>setId(event.target.value)}><option value=""/>{evidence.data?.items.map((item)=><option key={item.id} value={item.id}>{item.direction} · {item.content.slice(0,100)}</option>)}</select></label>}
      {['run','experiment','matrix','chart'].includes(kind)&&<TextInput label={t('writing.source_id')} value={id} onChange={setId}/>}
      {(kind==='run'||kind==='experiment')&&<TextInput label={t('writing.snapshot')} value={other} onChange={setOther}/>}
      {kind==='matrix'&&<TextInput label={t('writing.column')} value={other} onChange={setOther}/>}
      {kind==='chart'&&<TextInput label={t('writing.file')} value={other} onChange={setOther}/>}
      {(kind==='matrix'||kind==='chart')&&<TextInput label={t('writing.version')} value={version} onChange={setVersion}/>}
      {kind==='paper'&&<TextInput label={t('writing.page')} value={page} onChange={setPage} type="number"/>}
      {kind==='note'&&selectedBody.data&&<details><summary>{t('writing.preview_note')}</summary><pre style={{maxHeight:120,overflow:'auto',whiteSpace:'pre-wrap'}}>{selectedBody.data.markdown}</pre></details>}
      {(kind==='paper'||kind==='note'||kind==='matrix')&&<label>{t('writing.excerpt')}<textarea rows={3} value={excerpt} onChange={(event)=>setExcerpt(event.target.value)}/></label>}
      {selectedEvidence&&<p>{selectedEvidence.direction} · {selectedEvidence.content}</p>}
      {snapshot.data&&<pre style={{whiteSpace:'pre-wrap'}}>{JSON.stringify(snapshot.data.metrics,null,2)}</pre>}
      <Button variant="secondary" disabled={!canAdd} onClick={add}>{t('writing.add')}</Button>
      <ul>{sources.map((source,index)=><li key={source.kind+source.id}>{t('writing.kind.'+source.kind)} · {source.id} {source.excerpt && <span>{source.excerpt.slice(0,100)}</span>} <Button variant="ghost" size="sm" onClick={()=>setSources((old)=>old.filter((_,position)=>index!==position))}>{t('writing.remove')}</Button></li>)}</ul>
      <details open><summary>{t('writing.preview')}</summary><pre style={{whiteSpace:'pre-wrap',maxHeight:200,overflow:'auto'}}>{JSON.stringify(request,null,2)}</pre></details>
      <Banner tone="info">{t('writing.handoff')}</Banner>
      {copied&&<Banner tone="success">{t('writing.copied')}</Banner>}
      {error&&<Banner tone="danger">{error}</Banner>}
    </div>
  </Modal>
}
