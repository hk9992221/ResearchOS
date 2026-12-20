import { useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from 'react-router-dom'
import type { PaperAttachment, PaperScope } from '@researchos/shared'
import { Badge, Banner, Button, Skeleton } from '../../design/components'
import { iconFor } from '../../app/icons'
import { useT } from '../../i18n'
import { ipc } from '../../lib/ipc'
import { queryKeys } from '../../lib/query'
import { routeHref } from '../../routes'
import { BatchReading } from './BatchReading'
import styles from './attachments.module.css'


export function useAttachments(projectId: string, paperId: string, enabled = true) {
  return useQuery({
    queryKey: ['literature', projectId, 'attachments', paperId],
    queryFn: () => ipc.invoke('literature.attachments.list', { projectId, paperId, history: true }),
    enabled: !!projectId && !!paperId && enabled,
    retry: false
  })
}

function sizeLabel(size: number) {
  if (size < 1024) return size + ' B'
  if (size < 1048576) return Math.ceil(size / 1024) + ' KB'
  return (size / 1048576).toFixed(1) + ' MB'
}

export function Attachments({ projectId, paperId, archived }: PaperScope & { archived: boolean }) {
  const t = useT()
  const query = useAttachments(projectId, paperId)
  const navigate = useNavigate()
  const client = useQueryClient()
  const scope = { projectId, paperId }
  const [editing, edit] = useState('')
  const [name, setName] = useState('')
  const [confirm, ask] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const [history, setHistory] = useState(false)
  const files = query.data ?? []
  const byRevision = new Map(files.map(file => [file.revisionId, file]))
  const multiplePdfs = files.filter(file => file.kind === 'pdf' && file.current && !file.removed).length > 1
  const act = async (operation: () => Promise<unknown>) => {
    setBusy(true)
    setError('')
    try {
      await operation()
      edit('')
      ask('')
      await client.invalidateQueries({ queryKey: queryKeys.literature.all(projectId) })
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    } finally { setBusy(false) }
  }
  const add = (replace?: string) => act(() => ipc.invoke('literature.attachments.add', { ...scope, replace }))
  const update = (id: string, action: 'primary' | 'remove' | 'rename') => act(() =>
    ipc.invoke('literature.attachments.update', { ...scope, id, action, ...(action === 'rename' ? { name } : {}) }))
  const open = (item: PaperAttachment) => {
    const href = routeHref('pdf', { projectId, entityId: paperId })
    if (!href) return
    const query = new URLSearchParams()
    if (item.kind === 'pdf') query.set('revision', item.revisionId)
    else if (item.kind === 'document') query.set('document', item.revisionId)
    else query.set('translation', item.revisionId)
    navigate(href + '?' + query.toString())
  }
  const message = error || query.error?.message
  return <div className={styles.list}>
    <div className={styles.tools}>
      {!archived && <Button icon={iconFor('plus')} size="sm" disabled={busy} onClick={() => void add()}>
        {t('pages.paper.attachment_add')}
      </Button>}
      {!archived && multiplePdfs && <BatchReading key={paperId} projectId={projectId} disabled={busy}
        targets={files.filter(file => file.kind === 'pdf' && file.current && !file.removed)
          .map(file => ({paperId, revisionId:file.revisionId, title:file.name}))} />}
      {files.some(item => item.removed || !item.current) &&
        <Button size="sm" variant="ghost" aria-pressed={history} onClick={() => setHistory(!history)}>
          {t(history ? 'pages.paper.files_current' : 'pages.paper.files_history')}
        </Button>}
    </div>
    {message && <Banner tone="warning">{message}</Banner>}
    {query.isPending && <Skeleton rows={1} />}
    {files.filter(item => history || (item.current && !item.removed)).sort((a,b) => Number(b.primary) - Number(a.primary)).map(item => {
      const { id, revisionId, kind, removed, current, missing } = item
      const writable = !archived && current && !removed && !busy
      const parent = item.parentRevision ? byRevision.get(item.parentRevision) : undefined
      const source = parent?.parentRevision ? byRevision.get(parent.parentRevision) : parent
      const earlier = [parent, source].some(file => file && (file.removed || !file.current))
      return <div key={revisionId} className={styles.entry}>
        <div className={styles.line}>
          {editing === revisionId ? <form onSubmit={e => { e.preventDefault(); void update(id, 'rename') }}>
            <input value={name} autoFocus maxLength={240} aria-label={t('pages.paper.file_rename')}
              onChange={e => setName(e.target.value)} />
            <Button size="sm" type="submit" disabled={!writable || !name.trim()}>{t('pages.paper.file_save')}</Button>
            <Button size="sm" variant="ghost" onClick={() => edit('')}>{t('pages.pdf.btn_cancel')}</Button>
          </form> : kind === 'file' || missing ? <span className={styles.name}>{item.name}</span> :
            <button className={styles.open} onClick={() => open(item)}>{item.name}</button>}
          {source && (earlier || multiplePdfs) && <span className={styles.size} title={source.name}>
            {earlier ? <Badge tone="neutral">{t('pages.paper.earlier_source')}</Badge> : source.name}
          </span>}
          {item.primary && <Badge>{t('pages.paper.main_pdf')}</Badge>}
          {missing && <Badge>{t('pages.paper.file_missing')}</Badge>}
          <span className={styles.size}>{sizeLabel(item.size)}</span>
        </div>
        {history && <span className={styles.size}>{new Date(item.createdAt).toLocaleString()}
          {removed ? ' · ' + t('pages.paper.file_removed') : !current ? ' · ' + t('pages.paper.files_history') : ''}</span>}
        {confirm === revisionId ?
          <div className={styles.tools}>
            <span>{t('pages.paper.remove_keep')}</span>
            <Button variant="danger" size="sm" disabled={!writable} onClick={() => void update(id, 'remove')}>{t('pages.paper.file_remove')}</Button>
            <Button size="sm" onClick={() => ask('')}>{t('pages.pdf.btn_cancel')}</Button>
          </div> :
          <div className={styles.tools}>
            <Button variant="ghost" size="sm" disabled={busy || missing}
              onClick={() => void act(() => ipc.invoke('literature.attachments.export', { ...scope, revisionId }))}>
              {t('pages.paper.file_export')}
            </Button>
            {writable && <>
              {kind === 'pdf' && !item.primary && !missing && <Button variant="ghost" size="sm"
                onClick={() => void update(id, 'primary')}>{t('pages.paper.file_primary')}</Button>}
              {(kind === 'pdf' || kind === 'file') && <Button size="sm" variant="ghost"
                onClick={() => void add(id)}>{t('pages.paper.file_replace')}</Button>}
              <Button size="sm" variant="ghost" onClick={() => { edit(revisionId); setName(item.name) }}>{t('pages.paper.file_rename')}</Button>
              <Button size="sm" variant="ghost" onClick={() => ask(revisionId)}>{t('pages.paper.file_remove')}</Button>
            </>}
          </div>}
      </div>
    })}
  </div>
}
