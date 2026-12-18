import { useEffect, useLayoutEffect, useRef, useState } from 'react'

import { iconFor } from '../../../app/icons'
import { IconButton } from '../../../design/components'
import { useT } from '../../../i18n'
import {
  adjacentHit, pageOrder, sameHit, scanDocument,
  type DocumentTextCache, type FindHit, type PageResult
} from './document-find'
import styles from '../paper.module.css'

export interface PageSearch {
  query: string
  offset?: number
  scope?: 'page' | 'document'
}

type MarkGroup = { hit: FindHit; parts: HTMLElement[] }

// Convert page offsets to DOM text-node offsets. Wrapping the matched
// portions preserves native selection and the geometry of the PDF.js runs.
export function markHits(layer: HTMLElement, hits: readonly FindHit[]): MarkGroup[] {
  const groups = hits.map((hit): MarkGroup => ({ hit, parts: [] }))
  const walker = document.createTreeWalker(layer, NodeFilter.SHOW_TEXT)
  const nodes: Text[] = []
  for (let node = walker.nextNode(); node; node = walker.nextNode()) nodes.push(node as Text)
  let base = 0
  let index = 0
  for (const node of nodes) {
    const characters = Array.from(node.data)
    const end = base + characters.length
    let from = 0
    const fragment = document.createDocumentFragment()
    for (let group = groups[index]; group && group.hit.start < end; group = groups[index]) {
      const start = Math.max(group.hit.start - base, 0)
      if (start > from) fragment.append(characters.slice(from, start).join(''))
      from = Math.min(group.hit.end, end) - base
      const mark = document.createElement('mark')
      mark.textContent = characters.slice(start, from).join('')
      group.parts.push(mark)
      fragment.append(mark)
      if (group.hit.end > end) break
      index++
    }
    if (from > 0) {
      fragment.append(characters.slice(from).join(''))
      node.replaceWith(fragment)
    }
    if (index === groups.length) break
    base = end
  }
  return groups
}

export function clearMarks(layer: HTMLElement, groups: readonly MarkGroup[]): void {
  for (const { parts } of groups) {
    for (const part of parts) part.replaceWith(part.textContent ?? '')
  }
  layer.normalize()
}

const emptyHits: readonly FindHit[] = []
const emptyResults: ReadonlyMap<number, PageResult> = new Map()

export function PdfFind({ layer, search, onChange, cache, pageNo, onJump, onClose }: {
  layer: { element: HTMLElement } | null
  search: PageSearch
  onChange: (search: PageSearch | null) => void
  cache: DocumentTextCache | null
  pageNo: number
  onJump: (page: number) => void
  onClose: () => void
}): JSX.Element {
  const t = useT()
  const [session, setSession] = useState<{ search: PageSearch; cache: DocumentTextCache } | null>(null)
  const [pageResults, setPageResults] = useState<ReadonlyMap<number, PageResult>>(emptyResults)
  const [selected, setSelected] = useState<FindHit | null>(null)
  const [groups, setGroups] = useState<MarkGroup[]>([])
  const [expanded, setExpanded] = useState(false)
  const [retry, setRetry] = useState(0)
  const [pending, setPending] = useState<number | null>(null)
  const pageRef = useRef(pageNo)
  pageRef.current = pageNo
  const startRef = useRef(pageNo)
  const priorityRef = useRef({ page: pageNo, direction: 1 })
  const retryRef = useRef<readonly number[]>([])
  const initialResolved = useRef(false)
  const current = session?.search === search && session.cache === cache
  const results = current ? pageResults : emptyResults
  const active = current ? selected : null
  const total = search.scope === 'page' ? 1 : cache?.document.numPages ?? 0
  const hits = [...results.values()].sort((a, b) => a.page - b.page).flatMap((result) => result.hits)
  const failed = [...results.values()].filter((result) => result.status === 'failed').map((result) => result.page)
  const empty = [...results.values()].filter((result) => result.status === 'empty').length
  const done = total > 0 && results.size === total
  const ambiguous = search.scope === 'page' && hits.length > 1 && !active
  const pageHits = results.get(pageNo)?.hits ?? emptyHits
  const hasQuery = search.query.trim() !== ''

  useLayoutEffect(() => {
    setSession(cache ? { search, cache } : null)
    setPageResults(emptyResults)
    setSelected(null)
    setPending(null)
    startRef.current = pageRef.current
    priorityRef.current = { page: pageRef.current, direction: 1 }
    initialResolved.current = false
    retryRef.current = []
  }, [cache, search])

  useEffect(() => {
    if (!cache || !search.query.trim()) return
    const controller = new AbortController()
    void scanDocument({
      cache, query: search.query, firstPage: startRef.current,
      signal: controller.signal,
      onlyPage: search.scope === 'page',
      retryPages: retryRef.current.length ? retryRef.current : undefined,
      priority: () => pageOrder(cache.document.numPages, priorityRef.current.page, priorityRef.current.direction),
      onPage: (result) => setPageResults((previous) => new Map(previous).set(result.page, result))
    })
    return () => controller.abort()
  }, [cache, search, retry])

  const pick = (hit: FindHit): void => {
    initialResolved.current = true
    setSelected(hit)
    setPending(null)
    onJump(hit.page)
  }

  useEffect(() => {
    if (!current || !results.has(startRef.current) || initialResolved.current || pending !== null) return
    if (search.scope === 'page') {
      const candidates = results.get(startRef.current)?.hits ?? []
      const verified = search.offset === undefined ? undefined : candidates.find((hit) => hit.start === search.offset)
      const hit = verified ?? (candidates.length === 1 ? candidates[0] : undefined)
      if (hit) pick(hit)
      else if (results.get(startRef.current)?.status !== 'failed') {
        initialResolved.current = true
        if (candidates.length > 1) setExpanded(true)
      }
      return
    }
    const next = adjacentHit(results, total, { page: startRef.current, start: -1 }, 1)
    if (next) pick(next)
  }, [current, results, search, total, pending])

  useEffect(() => {
    if (!current || pending === null) return
    const origin = active ?? { page: priorityRef.current.page, start: pending > 0 ? -1 : Infinity }
    const next = search.scope === 'page'
      ? (hits.length ? hits[(hits.findIndex((hit) => sameHit(hit, active)) + pending + hits.length) % hits.length] : undefined)
      : adjacentHit(results, total, origin, pending)
    if (next) pick(next)
    else if (done) setPending(null)
  }, [current, results, pending, active, done, total, search.scope])

  useLayoutEffect(() => {
    if (!layer || pageHits.length === 0) {
      setGroups([])
      return
    }
    const marked = markHits(layer.element, pageHits)
    setGroups(marked)
    return () => clearMarks(layer.element, marked)
  }, [layer, pageHits])

  useLayoutEffect(() => {
    const parts = groups.find(({ hit }) => sameHit(hit, active))?.parts
    if (!parts) return
    parts.forEach((part) => part.setAttribute('aria-current', 'true'))
    parts[0]?.scrollIntoView?.({ block: 'center', inline: 'center' })
    return () => parts.forEach((part) => part.removeAttribute('aria-current'))
  }, [groups, active])

  const move = (direction: number): void => {
    priorityRef.current = { page: active?.page ?? pageNo, direction }
    setPending(direction)
  }

  const retryFailed = (): void => {
    retryRef.current = failed
    setPageResults((previous) => {
      const next = new Map(previous)
      failed.forEach((page) => next.delete(page))
      return next
    })
    setRetry((previous) => previous + 1)
  }

  const selectedIndex = hits.findIndex((hit) => sameHit(hit, active))
  const canMove = hasQuery && (!done || hits.length > 1 || (hits.length > 0 && !active))
  return (
    <>
      <div className={styles.toolbar} role="search" onKeyDown={(event) => {
        if (event.key !== 'Escape') return
        event.preventDefault()
        onClose()
      }}>
        <input
          className={styles.pdfSearch}
          type="search"
          autoFocus={!search.query}
          aria-label={t('pages.pdf.find')}
          placeholder={t('pages.pdf.find')}
          value={search.query}
          onChange={(event) => onChange({ query: event.target.value })}
          onKeyDown={(event) => {
            if (event.key === 'Enter' && canMove) {
              event.preventDefault()
              move(event.shiftKey ? -1 : 1)
            }
          }}
        />
        <span className={styles.pageTotal} aria-live="polite">{selectedIndex + 1} / {hits.length}</span>
        <IconButton icon={iconFor('chevronUp')} label={t('pages.pdf.prev_match')} size="sm"
          disabled={!canMove} onClick={() => move(-1)} />
        <IconButton icon={iconFor('chevronDown')} label={t('pages.pdf.next_match')} size="sm"
          disabled={!canMove} onClick={() => move(1)} />
        <button type="button" className={styles.findButton} aria-expanded={expanded}
          disabled={!hasQuery} onClick={() => setExpanded((value) => !value)}>
          {t('pages.pdf.find_results')}
        </button>
        <IconButton icon={iconFor('close')} label={t('pages.pdf.close_find')} size="sm" onClick={onClose} />
        {hasQuery && !done && <span className={styles.pageTotal} role="status">
          {t('pages.pdf.find_progress', { scanned: results.size, total })}
        </span>}
        {hasQuery && empty > 0 && <span className={styles.pageTotal} role="status">
          {t(done && empty === total ? 'pages.pdf.find_no_text' : 'pages.pdf.find_empty_pages', { count: empty })}
        </span>}
        {hasQuery && failed.length > 0 && <>
          <span className={styles.pageTotal} role="status">{t('pages.pdf.find_failed', { count: failed.length })}</span>
          {done && <button type="button" className={styles.findButton} onClick={retryFailed}>{t('pages.literature.btn_retry')}</button>}
        </>}
        {hasQuery && done && search.scope === 'page' && hits.length === 0 && failed.length === 0 &&
          <span className={styles.pageTotal} role="status">{t('pages.pdf.location_expired')}</span>}
        {ambiguous && <span className={styles.pageTotal} role="status">{t('pages.pdf.location_candidates')}</span>}
      </div>
      {expanded && hasQuery && (
        <div className={styles.findResults} aria-label={t('pages.pdf.find_results')} onKeyDown={(event) => {
          if (event.key === 'Escape') onClose()
        }}>
          {hits.map((hit) => <button key={hit.page + ':' + hit.start} type="button"
            aria-current={sameHit(hit, active) ? 'true' : undefined}
            onClick={() => pick(hit)}>
            <span>{t('pages.pdf.highlight_page', { page: hit.page })}</span>
            <span>{hit.context}</span>
          </button>)}
        </div>
      )}
    </>
  )
}
