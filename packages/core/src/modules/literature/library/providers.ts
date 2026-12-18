import { setTimeout as delay } from 'node:timers/promises'

import type { Citation, DiscoveryKind } from '@researchos/shared'

import { appError, AppErrorCode, isAppError } from '../../../errors'
import { yearOf } from '../types'
import { decodeEntities, extractDoi, itemType, normalizeCitation } from './bibliography'

interface WorkQuery {
  kind: DiscoveryKind
  value: string
  since?: string
  limit?: number
}

const MAX_BYTES = 4 * 1024 * 1024
const CROSSREF = 'https://api.crossref.org/works'
const SCHOLAR = 'https://api.semanticscholar.org/graph/v1/paper/DOI:'
const queryKeys = { title: 'query.title', author: 'query.author', journal: 'query.container-title', keyword: 'query' }

function publicationDate(value?: string): string | undefined {
  if (!value) return
  const date = value.slice(0, 10)
  if (/^\d{4}-\d{2}-\d{2}(?:T[\d:.+Z-]+)?$/u.test(value) && Number.isFinite(Date.parse(value)) &&
      new Date(date).toISOString().startsWith(date)) return date
  throw appError(AppErrorCode.InvalidArgument, '出版日期格式应为 YYYY-MM-DD')
}

function endpoint(kind: DiscoveryKind, value: string, limit: number, since?: string): URL {
  if (!value || value.length > 2048) throw appError(AppErrorCode.InvalidArgument, '请输入有效的文献检索内容')
  if (kind === 'doi' || kind === 'cites' || kind === 'references') {
    const doi = extractDoi(value)
    if (!doi) throw appError(AppErrorCode.InvalidArgument, '请输入有效的 DOI')
    const id = encodeURIComponent(doi)
    if (kind === 'doi') return new URL(CROSSREF + '/' + id)
    const url = new URL(SCHOLAR + id + (kind === 'cites' ? '/citations' : '/references'))
    url.searchParams.set('limit', String(limit))
    url.searchParams.set('fields', 'title,authors,year,publicationDate,publicationTypes,venue,journal,externalIds,url,abstract')
    if (since && kind === 'cites') url.searchParams.set('publicationDateOrYear', since + ':')
    return url
  }
  if (!Object.hasOwn(queryKeys, kind)) throw appError(AppErrorCode.InvalidArgument, '不支持的文献检索类型')
  const url = new URL(CROSSREF)
  const filters: string[] = []
  if (kind === 'journal' && /^\d{4}-\d{3}[\dX]$/iu.test(value)) {
    filters.push('issn:' + value.toUpperCase())
  } else if (kind === 'journal' && since && !value.includes(',')) {
    // Commas separate filters. Keep journal names containing commas in a single query parameter.
    filters.push('container-title:' + value)
  } else {
    url.searchParams.set(queryKeys[kind], value)
  }
  url.searchParams.set('rows', String(limit))
  url.searchParams.set('select', 'DOI,title,author,type,published,issued,container-title,URL,abstract,volume,issue,page')
  if (since) {
    filters.push('from-pub-date:' + since)
    if (kind !== 'title') {
      url.searchParams.set('sort', 'published')
      url.searchParams.set('order', 'desc')
    }
  }
  if (filters.length) url.searchParams.set('filter', filters.join(','))
  return url
}

type Fields = Record<string, unknown>
function fields(value: unknown): Fields {
  return value && typeof value === 'object' && !Array.isArray(value) ? value as Fields : {}
}
function list(value: unknown): unknown[] {
  return Array.isArray(value) ? value : []
}
function text(value: unknown): string {
  const part = Array.isArray(value) ? value[0] : value
  return typeof part === 'string' || typeof part === 'number' ? String(part).trim() : ''
}
function plain(value: unknown): string {
  // Crossref titles and abstracts may contain inline JATS formatting.
  return decodeEntities(text(value).replace(/<\/(?:jats:)?(?:p|title|sec)>/giu, ' ')
    .replace(/<\/?[a-z][^<>]*>/giu, '')).replace(/\s+/gu, ' ').trim()
}
function crossref(work: Fields): Citation {
  const references = new Set<string>()
  for (const ref of list(work.reference)) {
    const doi = extractDoi(text(fields(ref).DOI))
    if (doi) references.add(doi)
    if (references.size >= 500) break
  }
  const authors = list(work.author).map(fields).map((author) =>
    text(author.name) || [text(author.family), text(author.given)].filter(Boolean).join(', '))
  const dateParts = [work.published, work.issued, work['published-print'], work['published-online']]
    .map(date => list(list(fields(date)['date-parts'])[0])).find(parts => parts.length > 0) ?? []
  const year = yearOf(text(dateParts[0])) || undefined
  const publishedDate = year ? [String(year), ...dateParts.slice(1, 3).map(part => String(part).padStart(2, '0'))].join('-') : undefined
  return normalizeCitation({
    title: plain(work.title), authors, year, publishedDate, venue: plain(work['container-title']) || undefined,
    itemType: itemType(text(work.type)), doi: text(work.DOI), url: text(work.URL),
    abstract: plain(work.abstract) || undefined, volume: text(work.volume) || undefined,
    issue: text(work.issue) || undefined, pages: text(work.page) || undefined,
    references: references.size ? [...references] : undefined
  })
}

function scholar(work: Fields): Citation {
  const journal = fields(work.journal)
  return normalizeCitation({
    title: text(work.title), authors: list(work.authors).map((author) => text(fields(author).name)),
    itemType: itemType(text(work.publicationTypes)), year: yearOf(text(work.year) || text(work.publicationDate)) || undefined,
    venue: text(journal.name) || text(work.venue) || undefined, doi: text(fields(work.externalIds).DOI),
    url: text(work.url), abstract: text(work.abstract) || undefined, volume: text(journal.volume) || undefined,
    pages: text(journal.pages) || undefined
  })
}

async function fetchJson(url: URL, signal: AbortSignal): Promise<Fields | null> {
  const response = await fetch(url, {
    redirect: 'error', signal, headers: { accept: 'application/json', 'user-agent': 'ResearchOS/1.0' }
  })
  const tooLarge = () => appError(AppErrorCode.LimitExceeded, '文献服务返回的数据过大，请缩小查询范围')
  if (!response.ok || Number(response.headers.get('content-length')) > MAX_BYTES) {
    await response.body?.cancel()
    if (response.status === 404) return null
    if (response.status === 429) throw appError(AppErrorCode.RateLimited, '文献检索过于频繁，请稍后重试')
    if (!response.ok) throw appError(AppErrorCode.ExternalUnavailable, '文献服务请求失败（' + response.status + '）')
    throw tooLarge()
  }
  if (!response.body) throw appError(AppErrorCode.ExternalUnavailable, '文献服务返回了空响应')
  const chunks: Uint8Array[] = []
  let size = 0
  const reader = response.body.getReader()
  for (;;) {
    const { value, done } = await reader.read()
    if (done) break
    size += value.byteLength
    if (size > MAX_BYTES) {
      await reader.cancel()
      throw tooLarge()
    }
    chunks.push(value)
  }
  return fields(JSON.parse(Buffer.concat(chunks, size).toString('utf8')))
}

// Public endpoints share a concurrency limit. Serialize reads per provider, including the response body.
const crossrefQueue = { pending: Promise.resolve(), next: 0 }
const scholarQueue = { pending: Promise.resolve(), next: 0 }

async function request(url: URL, kind: DiscoveryKind, caller?: AbortSignal): Promise<Fields | null> {
  const timeout = AbortSignal.timeout(15_000)
  const signal = caller ? AbortSignal.any([caller, timeout]) : timeout
  const queue = kind === 'cites' || kind === 'references' ? scholarQueue : crossrefQueue
  const task = queue.pending.then(async () => {
    signal.throwIfAborted()
    const wait = queue.next - Date.now()
    if (wait > 0) await delay(wait, undefined, { signal })
    queue.next = Date.now() + (kind === 'doi' ? 200 : 1000)
    return fetchJson(url, signal)
  })
  queue.pending = task.then(() => undefined, () => undefined)
  try {
    return await task
  } catch (error) {
    caller?.throwIfAborted()
    if (isAppError(error)) throw error
    throw appError(AppErrorCode.ExternalUnavailable,
      timeout.aborted ? '文献检索超时，请稍后重试' : '文献服务不可用或响应格式错误', { cause: error })
  }
}

export async function searchWorks(query: WorkQuery, signal?: AbortSignal): Promise<Citation[]> {
  signal?.throwIfAborted()
  const { kind } = query
  const limit = Number.isFinite(query.limit) ? Math.min(50, Math.max(1, Math.trunc(query.limit!))) : 20
  const since = publicationDate(query.since)
  const url = endpoint(kind, query.value.trim(), limit, since)
  const data = await request(url, kind, signal)
  if (!data) return []
  const graph = kind === 'cites' || kind === 'references'
  if (graph && data.data === null && (data.citingPaperInfo || data.citedPaperInfo)) {
    throw appError(AppErrorCode.ExternalUnavailable,
      kind === 'references' ? '数据源未公开这篇文献的参考文献列表' : '数据源未公开这篇文献的被引列表')
  }
  const message = fields(data.message)
  const rows = graph ? data.data : kind === 'doi' && Object.keys(message).length ? [message] : message.items
  if (!Array.isArray(rows) || data.status === 'failed') {
    throw appError(AppErrorCode.ExternalUnavailable, '文献服务响应格式错误')
  }
  const unique = new Map<string, Citation>()
  for (const row of rows) {
    const work = graph ? fields(fields(row)[kind === 'cites' ? 'citingPaper' : 'citedPaper']) : fields(row)
    const entry = graph ? scholar(work) : crossref(work)
    if (!entry.title) continue
    if (kind === 'references' && since) {
      const date = text(work.publicationDate) || (entry.year ? entry.year + '-01-01' : '')
      if (date < since) continue
    }
    const key = entry.doi ?? entry.title.toLowerCase() + '/' + (entry.year ?? '')
    if (!unique.has(key)) unique.set(key, entry)
    if (unique.size >= limit) break
  }
  return [...unique.values()]
}
