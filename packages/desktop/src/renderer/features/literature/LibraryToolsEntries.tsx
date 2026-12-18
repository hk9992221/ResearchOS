import { useRef, useState } from 'react'
import { useIsMutating, useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import type {
  BibliographyFormat, Citation, DiscoveryKind, LibrarySubscription, SubscriptionKind
} from '@researchos/shared'

import { iconFor } from '../../app/icons'
import { Banner, Button, EmptyState, SelectField, Skeleton, TextInput } from '../../design/components'
import { useI18n, useT } from '../../i18n'
import { literatureApi } from './api'
import { SubscriptionResults, subscriptionResultKey } from './SubscriptionResults'
import type { ToolProps } from './LibraryTools'
import { paperDoi, paperOptions, type Drafts } from './LibraryToolsMetadata'
import styles from './libraryTools.module.css'

const PAGE_SIZE = 50
const IMPORT_LIMIT = 2000
const watchKinds: SubscriptionKind[] = ['keyword', 'author', 'journal']
const searchKinds: DiscoveryKind[] = ['keyword', 'title', 'doi', 'author', 'journal', 'references', 'cites']

function Results({ projectId, folderId, writeKey, onChanged, entries, local = false }: ToolProps & {
  entries: Citation[]
  local?: boolean
}) {
  const t = useT()
  const [page, setPage] = useState(0)
  const [selected, setSelected] = useState(() => new Set(local ? entries.keys() : []))
  const start = page * PAGE_SIZE
  const busy = useIsMutating({ mutationKey: writeKey }) > 0
  const save = useMutation({
    networkMode: 'always', mutationKey: writeKey,
    mutationFn: () => literatureApi.importEntries(projectId, entries.filter((_, i) => selected.has(i)), folderId),
    onSuccess: () => {
      setSelected(new Set())
      onChanged()
    }
  })
  if (!entries.length) return <EmptyState compact title={t(local ? 'libraryTools.emptyFile' : 'libraryTools.noResults')} />

  return (
    <>
      <div className={styles.bar}>
        <label className={styles.inline}>
          <input type="checkbox" disabled={busy} checked={selected.size === entries.length}
            ref={(input) => { if (input) input.indeterminate = selected.size > 0 && selected.size < entries.length }}
            onChange={(event) => setSelected(new Set(event.target.checked ? entries.keys() : []))} />
          {t('libraryTools.all', { count: entries.length })}
        </label>
        {entries.length > PAGE_SIZE && (
          <div className={styles.inline}>
            <Button size="sm" disabled={!page} onClick={() => setPage(page - 1)}>{t('pages.literature.btn_prev')}</Button>
            <span className={styles.hint}>{page + 1} / {Math.ceil(entries.length / PAGE_SIZE)}</span>
            <Button size="sm" disabled={start + PAGE_SIZE >= entries.length} onClick={() => setPage(page + 1)}>
              {t('pages.literature.btn_next')}
            </Button>
          </div>
        )}
        <Button className={styles.trailing} variant="primary" disabled={busy || !selected.size || selected.size > IMPORT_LIMIT}
          loading={save.isPending} onClick={() => save.mutate()}>
          {t(save.isPending ? 'libraryTools.working' : 'pages.literature.btn_import_selected', { count: selected.size })}
        </Button>
      </div>
      {selected.size > IMPORT_LIMIT && <Banner tone="warning">{t('libraryTools.limit')}</Banner>}
      {save.error && <Banner tone="danger">{save.error.message}</Banner>}
      {save.data && <Banner tone="success">{t('libraryTools.imported', {
        imported: save.data.imported, reused: save.data.reused
      })}</Banner>}
      <div className={styles.list} key={page}>
        {entries.slice(start, start + PAGE_SIZE).map((entry, index) => {
          const id = start + index
          return (
            <label className={styles.row} key={id}>
              <input type="checkbox" disabled={busy} aria-label={entry.title} checked={selected.has(id)}
                onChange={(event) => {
                  const next = new Set(selected)
                  if (event.target.checked) next.add(id)
                  else next.delete(id)
                  setSelected(next)
                }} />
              <span className={styles.grow}>
                <span className={styles.title}>{entry.title}</span>
                <span className={styles.hint}>
                  {[entry.authors.join(', '), entry.year, entry.venue, entry.doi].filter(Boolean).join(' · ')}
                </span>
              </span>
            </label>
          )
        })}
      </div>
    </>
  )
}

type Format = BibliographyFormat | 'auto'

function inferFormat(file: File, text: string): BibliographyFormat {
  if (/\.ris$/iu.test(file.name) || /^\s*TY\s*-/imu.test(text)) return 'ris'
  if (/\.xml$/iu.test(file.name) || /^\s*</u.test(text)) return 'endnote'
  return 'bibtex'
}

function readFile(file: File, message: string): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader()
    reader.onload = () => resolve(String(reader.result))
    reader.onerror = () => reject(reader.error ?? new Error(message))
    reader.readAsText(file)
  })
}

export function FileImport(props: ToolProps) {
  const t = useT()
  const input = useRef<HTMLInputElement>(null)
  const [format, setFormat] = useState<Format>('auto')
  const [file, setFile] = useState<File>()
  const parse = useMutation({
    networkMode: 'always',
    mutationFn: async ({ file, format }: { file: File; format: Format }) => {
      if (file.size > 8 * 1024 * 1024) throw new Error(t('libraryTools.tooLarge'))
      const text = await readFile(file, t('libraryTools.readError'))
      if (!text.trim()) return []
      return literatureApi.parseBib(text, format === 'auto' ? inferFormat(file, text) : format)
    }
  })
  const busy = useIsMutating({ mutationKey: props.writeKey }) > 0 || parse.isPending

  return (
    <>
      <div className={styles.bar}>
        <SelectField label={t('libraryTools.format')} value={format} disabled={busy}
          options={[
            { value: 'auto', label: t('libraryTools.automatic') }, { value: 'bibtex', label: 'BibTeX' },
            { value: 'ris', label: 'RIS' }, { value: 'endnote', label: 'EndNote XML' }
          ]}
          onChange={(value) => {
            const next = value as Format
            setFormat(next)
            if (file) parse.mutate({ file, format: next })
          }} />
        <input ref={input} type="file" hidden aria-label={t('libraryTools.file')} disabled={busy}
          accept=".bib,.bibtex,.ris,.xml,.txt" onChange={(event) => {
            const chosen = event.target.files?.[0]
            event.target.value = ''
            if (!chosen) return
            setFile(chosen)
            parse.mutate({ file: chosen, format })
          }} />
        <Button variant="primary" icon={iconFor('fileText')} disabled={busy} loading={parse.isPending}
          onClick={() => input.current?.click()}>
          {t(parse.isPending ? 'libraryTools.working' : 'libraryTools.pick')}
        </Button>
        {file && <span className={styles.fileName}>{file.name}</span>}
      </div>
      <p className={styles.hint}>{t('libraryTools.fileHint')}</p>
      {parse.error && <Banner tone="danger">{parse.error.message}</Banner>}
      {parse.data && <Results {...props} key={parse.submittedAt} entries={parse.data} local />}
    </>
  )
}

function kindLabel(kind: DiscoveryKind) {
  return 'libraryTools.' + (kind === 'title' ? 'paperTitle' : kind)
}

export function Discover({ drafts, ...props }: ToolProps & { drafts: Drafts }) {
  const t = useT()
  const [kind, setKind] = useState<DiscoveryKind>('keyword')
  const doiFor = (paper: ToolProps['selected'][number]) => drafts[paper.id]?.saved?.doi ?? paperDoi(paper)
  const [paperId, setPaperId] = useState(props.selected.find(doiFor)?.id ?? props.selected[0]?.id)
  const paper = props.selected.find(({ id }) => id === paperId)
  const [terms, setTerms] = useState('')
  const [doi, setDoi] = useState(paper ? doiFor(paper) : '')
  const byCitation = kind === 'references' || kind === 'cites'
  const byDoi = kind === 'doi' || byCitation
  const query = (byDoi ? doi : terms).trim()
  const search = useMutation({
    networkMode: 'always',
    mutationFn: () => literatureApi.discover(kind, query)
  })
  const busy = useIsMutating({ mutationKey: props.writeKey }) > 0 || search.isPending

  return (
    <>
      <form className={styles.bar} onSubmit={(event) => {
        event.preventDefault()
        if (!busy && query) search.mutate()
      }}>
        <SelectField label={t('libraryTools.searchBy')} value={kind} disabled={busy}
          options={searchKinds.map((id) => ({ value: id, label: t(kindLabel(id)) }))}
          onChange={(value) => { setKind(value as DiscoveryKind); search.reset() }} />
        {byDoi && paper && (
          <div className={styles.grow}>
            <SelectField label={t('libraryTools.paper')} value={paper.id} disabled={busy}
              options={paperOptions(props.selected, drafts)}
              onChange={(value) => {
                setPaperId(value)
                const selected = props.selected.find((row) => row.id === value)
                setDoi(selected ? doiFor(selected) : '')
                search.reset()
              }} />
          </div>
        )}
        <div className={styles.grow}>
          <TextInput label={t(byDoi ? 'libraryTools.doi' : 'libraryTools.query')} maxLength={1024}
            value={byDoi ? doi : terms} disabled={busy} onChange={(value) => {
              if (byDoi) setDoi(value)
              else setTerms(value)
              search.reset()
            }} />
        </div>
        <Button type="submit" variant="primary" icon={iconFor('search')} disabled={busy || !query}
          loading={search.isPending}>{t(search.isPending ? 'libraryTools.working' : 'libraryTools.search')}</Button>
      </form>
      <p className={styles.hint}>{t(byCitation ? 'libraryTools.scholar' : 'libraryTools.crossref')}</p>
      {search.error && <Banner tone="danger">{search.error.message}</Banner>}
      {search.data && <Results {...props} key={search.submittedAt} entries={search.data} />}
    </>
  )
}

export function Subscriptions(props: ToolProps) {
  const { t, language } = useI18n()
  const { projectId, writeKey } = props
  const [kind, setKind] = useState<SubscriptionKind>('keyword')
  const [terms, setTerms] = useState('')
  const [current, setCurrent] = useState('')
  const client = useQueryClient()
  const queryKey = ['literature', projectId, 'subscriptions']
  const list = useQuery({ networkMode: 'always', queryKey, queryFn: () => literatureApi.subscriptions(projectId), staleTime: 0 })
  const feed = list.data?.find(({ id }) => id === current) ?? list.data?.[0]
  const busy = useIsMutating({ mutationKey: writeKey }) > 0
  const action = useMutation({
    networkMode: 'always', mutationKey: writeKey,
    mutationFn: async (method: 'subscribe' | 'refresh' | 'unsubscribe') => {
      if (method === 'subscribe') {
        const { id } = await literatureApi.subscribe(projectId, kind, terms.trim())
        setCurrent(id)
        setTerms('')
        await list.refetch()
      } else if (feed && method === 'refresh') {
        const fresh = await literatureApi.refreshFeed(projectId, feed.id)
        client.setQueryData<LibrarySubscription[]>(queryKey, (rows) =>
          rows?.map((row) => row.id === fresh.id ? fresh : row))
      } else if (feed) {
        await literatureApi.unsubscribe(projectId, feed.id)
        setCurrent('')
        await list.refetch()
      }
      await client.invalidateQueries({ queryKey: subscriptionResultKey(projectId) })
    }
  })

  return (
    <>
      <form className={styles.bar} onSubmit={(event) => {
        event.preventDefault()
        if (!busy && terms.trim()) action.mutate('subscribe')
      }}>
        <SelectField label={t('libraryTools.subscribeBy')} value={kind} disabled={busy}
          options={watchKinds.map((id) => ({ value: id, label: t(kindLabel(id)) }))}
          onChange={(value) => setKind(value as SubscriptionKind)} />
        <div className={styles.grow}>
          <TextInput label={t('libraryTools.query')} maxLength={300} value={terms} disabled={busy} onChange={setTerms} />
        </div>
        <Button type="submit" icon={iconFor('plus')} variant="primary" disabled={busy || !terms.trim()}
          loading={action.isPending && action.variables === 'subscribe'}>
          {t('libraryTools.subscribe')}
        </Button>
      </form>
      <p className={styles.hint}>{t('libraryTools.daily')}</p>
      {action.isPending && <div role="status">{t('libraryTools.working')}</div>}
      {action.error && <Banner tone="danger">{action.error.message}</Banner>}
      {list.isPending ? <Skeleton rows={3} /> : list.isError ? (
        <Banner tone="danger" action={<Button size="sm" onClick={() => void list.refetch()}>
          {t('pages.literature.btn_retry')}</Button>}>{list.error.message}</Banner>
      ) : !feed ? <EmptyState compact title={t('libraryTools.noFeeds')} /> : (
        <>
          <div className={styles.bar}>
            <div className={styles.grow}>
              <SelectField label={t('libraryTools.feed')} value={feed.id} disabled={busy}
                options={list.data.map(({ id, kind, value }) => ({
                  value: id, label: t(kindLabel(kind)) + ' · ' + value
                }))}
                onChange={(value) => { setCurrent(value); action.reset() }} />
            </div>
            <Button icon={iconFor('refresh')} disabled={busy} loading={action.isPending && action.variables === 'refresh'}
              onClick={() => action.mutate('refresh')}>
              {t('libraryTools.refresh')}
            </Button>
            <Button variant="ghost" disabled={busy} loading={action.isPending && action.variables === 'unsubscribe'}
              onClick={() => action.mutate('unsubscribe')}>
              {t('libraryTools.unsubscribe')}
            </Button>
          </div>
          <p className={styles.hint}>{feed.updatedAt
            ? t('libraryTools.updated', { time: new Date(feed.updatedAt).toLocaleString(language) })
            : t('libraryTools.notChecked')}</p>
          {feed.error && <Banner tone="danger">{feed.error}</Banner>}

        </>
      )}
      <SubscriptionResults {...props} />
    </>
  )
}
