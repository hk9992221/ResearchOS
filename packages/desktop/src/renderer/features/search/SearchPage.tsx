import { Banner } from '../../design/components'
import { useEffect, useMemo, useRef, useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { useLocation, useNavigate } from 'react-router-dom'
import type { SearchEntityKind, SearchFilterRequest, SearchHitView, SearchQueryRequest, SearchSourceKind, SearchPreferencesAction, SearchPreferences } from '@researchos/shared'
import { useT } from '../../i18n'
import { ipc } from '../../lib/ipc'
import { queryKeys } from '../../lib/query'
import { searchJumpHref } from '../../lib/search-nav'
import { DEGRADE_KEYS } from './degraded'
import { SearchResultRow } from './SearchResultRow'
import { kinds, searchConditions } from './conditions'
import styles from './SearchPage.module.css'

const sources: SearchSourceKind[] = ['paper_metadata', 'paper_fulltext', 'paper_note', 'scratchpad', 'db_record', 'idea', 'experiment_outline', 'experiment_results']
interface SearchState {
  query: string
  scope: 'global' | 'project'
  projectId?: string | null
  filters?: SearchFilterRequest
}
interface SavedSearch extends SearchState { id: string }
type Session = { state: SearchState; offset: number; selected: string; scroll: number }
const sessions = new Map<string, Session>()
const empty: SearchState = { query: '', scope: 'global' }
const limit = 20
const readSaved = (key: string): SavedSearch[] => {
  try { return JSON.parse(localStorage.getItem(key) ?? '[]') as SavedSearch[] } catch { return [] }
}

export default function SearchPage(): JSX.Element {
  const t = useT()
  const location = useLocation()
  const navigate = useNavigate()
  const workspace = useQuery({ queryKey: queryKeys.workspace.status(), queryFn: () => ipc.invoke('workspace.status') })
  const root = workspace.data?.root ?? ''
  const sessionKey = root + ':' + location.key
  const remembered = sessions.get(sessionKey)
  const initial = (location.state as SearchState | null) ?? empty
  const [state, setState] = useState<SearchState>(remembered?.state ?? initial)
  const [offset, setOffset] = useState(remembered?.offset ?? 0)
  const [selected, setSelected] = useState(remembered?.selected ?? '')
  const [expanded, setExpanded] = useState('')
  const [epoch, setEpoch] = useState('')
  const [changed, setChanged] = useState(false)
  const [invalid, setInvalid] = useState(false)
  const [saved, setSaved] = useState<SavedSearch[]>([])
  const [history, setHistory] = useState<SavedSearch[]>([])
  const [rememberHistory, setRememberHistory] = useState(false)
  const [prefsError, setPrefsError] = useState('')
  const currentRoot = useRef(root)
  currentRoot.current = root
  const list = useRef<HTMLDivElement>(null)
  const storage = root ? 'researchos.search.' + root : ''
  useEffect(() => {
    const session = sessions.get(sessionKey)
    setState(session?.state ?? initial)
    setOffset(session?.offset ?? 0)
    setSelected(session?.selected ?? '')
    setEpoch('')
    setChanged(false)
    setExpanded('')
    setInvalid(false)
    if (list.current) list.current.scrollTop = session?.scroll ?? 0
  }, [sessionKey])
  const applyPreferences = (value: SearchPreferences) => {
    setSaved(value.saved)
    setHistory(value.history)
    setRememberHistory(value.rememberHistory)
  }
  useEffect(() => {
    if (!root) return
    let active = true
    applyPreferences({ saved: [], history: [], rememberHistory: false })
    const migrate = async () => {
      const local = {
        saved: readSaved(storage + '.saved').slice(0,500),
        history: readSaved(storage + '.history').slice(0,20),
        rememberHistory: localStorage.getItem(storage + '.enabled') === 'true'
      }
      if (local.saved.length || local.history.length || local.rememberHistory) {
        await ipc.invoke('search.preferences.update', { root, change: { action:'migrate', preferences:local } })
        for (const suffix of ['.saved','.history','.enabled']) localStorage.removeItem(storage+suffix)
      }
      const prefs = await ipc.invoke('search.preferences.get', {root})
      if (active && root === currentRoot.current) applyPreferences(prefs)
    }
    void migrate().catch(error => { if (active && root === currentRoot.current) setPrefsError(String(error)) })
    return () => { active = false }
  }, [root, storage])
  const changePreferences = (change: SearchPreferencesAction) => {
    if (!root) return
    setPrefsError('')
    void ipc.invoke('search.preferences.update', {root, change}).then(value => {
      if (currentRoot.current === root) applyPreferences(value)
    }).catch(error => { if (currentRoot.current === root) setPrefsError(String(error)) })
  }

  const parsed = useMemo(() => searchConditions(state.query), [state.query])
  const filters = { ...parsed.filters, ...state.filters }
  const request: SearchQueryRequest = {
    query: parsed.query, scope: state.scope, projectId: state.scope === 'project' ? state.projectId ?? undefined : undefined,
    filters, offset, limit
  }
  const results = useQuery({
    queryKey: [...queryKeys.search.query(request), root],
    queryFn: () => ipc.invoke('search.query', request),
    enabled: !!root && !!parsed.query && (state.scope === 'global' || !!state.projectId),
    refetchOnWindowFocus: true
  })
  useEffect(() => {
    if (!results.data) return
    if (epoch && epoch !== results.data.indexEpoch) {
      setChanged(true)
      if (offset !== 0) { setOffset(0); setSelected(''); return }
    }
    setEpoch(results.data.indexEpoch)
  }, [results.data, epoch, offset])
  const addHistory = (): void => {
    if (!rememberHistory || !parsed.query) return
    changePreferences({action:'remember',entry:state})
  }
  const update = (patch: Partial<SearchState>): void => {
    setState((current) => ({ ...current, ...patch }))
    setOffset(0); setEpoch(''); setSelected(''); setExpanded(''); setChanged(false); setInvalid(false)
  }
  const filter = (patch: SearchFilterRequest): void => update({ filters: { ...state.filters, ...patch } })
  const jump = (hit: SearchHitView): void => {
    const href = searchJumpHref(hit)
    if (!href || hit.deleted) { setInvalid(true); return }
    sessions.set(sessionKey, { state, offset, selected: hit.docId, scroll: list.current?.scrollTop ?? 0 })
    addHistory()
    navigate(href, { state: { searchQuery: parsed.query } })
  }
  const clearFilter = (key: keyof SearchFilterRequest): void => {
    const next = { ...state.filters }
    delete next[key]
    update({ filters: next })
  }
  const hits = results.data?.hits ?? []
  const grouped = useMemo(() => {
    const map = new Map<string, SearchHitView[]>()
    for (const hit of hits) {
      const group = (hit.projectName || t('shell.search.scope_global')) + ' · ' + t('search.kind.' + hit.entityType)
      map.set(group, [...(map.get(group) ?? []), hit])
    }
    return [...map]
  }, [hits, t])
  return <section className={styles.page}>
    <h1>{t('search.all_results')}</h1>
    <form className={styles.controls} onSubmit={(event) => { event.preventDefault(); addHistory(); void results.refetch() }}>
      <input aria-label={t('shell.search.label')} autoFocus value={state.query} onChange={(event) => update({ query: event.target.value })} placeholder={t('shell.search.placeholder')} />
      <select aria-label={t('search.scope')} value={state.scope} onChange={(event) => update({ scope: event.target.value as SearchState['scope'] })}>
        {state.projectId && <option value="project">{t('shell.search.scope_project')}</option>}
        <option value="global">{t('shell.search.scope_global')}</option>
      </select>
      <button type="submit" disabled={!parsed.query}>{t('shell.search.label')}</button>
      <button type="button" disabled={!parsed.query} onClick={() => changePreferences({action:'save',entry:state})}>{t('search.save')}</button>
    </form>
    <div className={styles.controls}>
      <select aria-label={t('search.kind')} value={filters.entityTypes?.[0] ?? ''} onChange={(event) => filter({ entityTypes: event.target.value ? [event.target.value as SearchEntityKind] : undefined })}>
        <option value="">{t('search.kind')}</option>{kinds.map((kind) => <option value={kind} key={kind}>{t('search.kind.' + kind)}</option>)}
      </select>
      <select aria-label={t('search.source')} value={filters.sources?.[0] ?? ''} onChange={(event) => filter({ sources: event.target.value ? [event.target.value as SearchSourceKind] : undefined })}>
        <option value="">{t('search.source')}</option>{sources.map((source) => <option key={source} value={source}>{t('search.source.' + source)}</option>)}
      </select>
      <input aria-label={t('search.year')} type="number" min="1000" max="2999" placeholder={t('search.year')} value={filters.yearMin ?? ''} onChange={(event) => filter({ yearMin: event.target.value ? Number(event.target.value) : undefined, yearMax: event.target.value ? Number(event.target.value) : undefined })}/>
      <input aria-label={t('search.author')} placeholder={t('search.author')} value={filters.authors?.[0] ?? ''} onChange={(event) => filter({ authors: event.target.value ? [event.target.value] : undefined })}/>
      <input aria-label={t('search.updated')} type="date" value={filters.updatedAfter?.slice(0, 10) ?? ''} onChange={(event) => filter({ updatedAfter: event.target.value ? new Date(event.target.value).toISOString() : undefined })}/>
    </div>
    <div className={styles.controls}>
      {parsed.tokens.map((token, index) => <button type="button" key={index} onClick={() => update({ query: state.query.replace(token, '').trim() })}>{token} ×</button>)}
      {Object.entries(state.filters ?? {}).filter(([, value]) => value !== undefined).map(([key, value]) =>
        <button type="button" key={key} onClick={() => clearFilter(key as keyof SearchFilterRequest)}>{String(value)} ×</button>)}
    </div>
    <details><summary>{t('search.saved_history')}</summary>
      <div className={styles.controls}>
        <label><input type="checkbox" checked={rememberHistory} onChange={(event) => changePreferences({action:'history_enabled',enabled:event.target.checked})} />{t('search.history')}</label>
        <button onClick={() => changePreferences({action:'clear_history'})}>{t('search.clear_history')}</button>
        <button onClick={() => changePreferences({action:'clear_saved'})}>{t('search.clear_saved')}</button>
      </div>
      {prefsError && <Banner tone="danger">{prefsError}</Banner>}
      {[...saved, ...history].map((entry) => <button key={entry.id} onClick={() => update({ query:entry.query, scope:entry.scope, projectId:entry.projectId, filters:entry.filters })}>{entry.query}</button>)}
    </details>
    {changed && <p role="status">{t('search.index_changed')} <button onClick={() => { setChanged(false); setOffset(0); void results.refetch() }}>{t('search.refresh')}</button></p>}
    {invalid && <Banner tone="warning">{t('search.invalid_target')} <button onClick={() => void results.refetch()}>{t('search.refresh')}</button></Banner>}
    {results.data && <div className={styles.controls} role="status">{t('search.candidates', { count: results.data.total })}{results.data.partial && <span>{t('search.partial')}</span>}{results.data.degraded.map((code) => <span key={code}>{t(DEGRADE_KEYS[code])}</span>)}</div>}
    {results.isError && <Banner tone="danger">{results.error.message}</Banner>}
    {results.isFetching && <p role="status">{t('search.loading')}</p>}
    {results.data && !hits.length && <p>{t('shell.search.no_results')}</p>}
    <div className={styles.results} ref={list}>
      {grouped.map(([group, values]) => <div key={group}><h2>{group}</h2><div className={styles.list} role="listbox" aria-label={group}>
        {values.map((hit) => <div key={hit.projectId + hit.docId} className={styles.hit}>
          <SearchResultRow as="div" hit={hit} id={'search-hit-' + hit.docId} selected={selected === hit.docId} onSelect={() => setSelected(hit.docId)} onRun={() => jump(hit)} />
          <button type="button" onClick={() => setExpanded(expanded === hit.docId ? '' : hit.docId)} aria-expanded={expanded === hit.docId}>{t('search.context')}</button>
          {expanded === hit.docId && <div className={styles.context}>{hit.snippets.map((snippet, index) => <button type="button" key={index} onClick={() => jump({ ...hit, locator: snippet.locator, target: { ...hit.target, locator: { ...hit.target.locator, ...snippet.locator } } })}>{snippet.text}</button>)}</div>}
        </div>)}
      </div></div>)}
    </div>
    <div className={styles.controls}>
      <button disabled={offset === 0} onClick={() => { setOffset(Math.max(0, offset - limit)); setSelected('') }}>{t('search.previous')}</button>
      <button disabled={!results.data?.hasMore} onClick={() => { setOffset(offset + limit); setSelected('') }}>{t('search.next')}</button>
    </div>
  </section>
}
