import { findPage, isTextRun, pageText, type FindHit, type PageText } from '@researchos/shared'
export { findPage, pageText, type FindHit, type PageText, type TextRun } from '@researchos/shared'

export interface FindDocument {
  readonly numPages: number
  getPage(page: number): Promise<{ getTextContent(): Promise<{ items: readonly unknown[] }> }>
}

export interface PageResult {
  readonly page: number
  readonly hits: readonly FindHit[]
  readonly status: 'readable' | 'empty' | 'failed'
}

// Owned by one open document/version. Never share content across workspaces.
// The bounded LRU retains text only, and overlapping searches share in-flight reads.
export class DocumentTextCache {
  private readonly pages = new Map<number, PageText>()
  private readonly inflight = new Map<number, Promise<PageText>>()

  constructor(readonly document: FindDocument, readonly version: string, private readonly capacity = 64) {}

  async get(page: number, signal: AbortSignal): Promise<PageText> {
    while (true) {
      signal.throwIfAborted()
      const cached = this.pages.get(page)
      if (cached) {
        this.pages.delete(page)
        this.pages.set(page, cached)
        return cached
      }
      const pending = this.inflight.get(page)
      if (pending) return pending
      if (this.inflight.size < 2) break
      await Promise.race(Array.from(this.inflight.values(), (promise) => promise.catch(() => undefined)))
    }
    const pending = this.document.getPage(page).then((loaded) => loaded.getTextContent()).then((content) => {
      const text = pageText(content.items.filter(isTextRun))
      this.pages.set(page, text)
      if (this.pages.size > this.capacity) this.pages.delete(this.pages.keys().next().value!)
      return text
    }).finally(() => this.inflight.delete(page))
    this.inflight.set(page, pending)
    return pending
  }
}

export function pageOrder(total: number, page: number, direction = 1): number[] {
  const ordered = [page]
  for (let next = page + direction; next >= 1 && next <= total; next += direction) ordered.push(next)
  for (let next = page - direction; next >= 1 && next <= total; next -= direction) ordered.push(next)
  return ordered
}

export async function scanDocument({
  cache, query, firstPage, signal, onPage, priority, onlyPage = false, retryPages
}: {
  cache: DocumentTextCache
  query: string
  firstPage: number
  signal: AbortSignal
  onPage: (result: PageResult) => void
  priority: () => readonly number[]
  onlyPage?: boolean
  retryPages?: readonly number[]
}): Promise<void> {
  const remaining = new Set(retryPages ?? (onlyPage ? [firstPage] : pageOrder(cache.document.numPages, firstPage)))
  const scan = async (page: number): Promise<void> => {
    remaining.delete(page)
    try {
      const data = await cache.get(page, signal)
      if (signal.aborted) return
      onPage({ page, status: data.normalized.trim() ? 'readable' : 'empty', hits: findPage(data, query, page) })
    } catch {
      if (!signal.aborted) onPage({ page, status: 'failed', hits: [] })
    }
  }
  if (remaining.has(firstPage) && !signal.aborted) await scan(firstPage)
  const worker = async (): Promise<void> => {
    while (remaining.size > 0 && !signal.aborted) {
      const page = priority().find((candidate) => remaining.has(candidate)) ?? remaining.values().next().value!
      await scan(page)
    }
  }
  await Promise.all([worker(), worker()])
}

export function sameHit(left: FindHit | null, right: FindHit | null): boolean {
  return left !== null && right !== null && left.page === right.page &&
    left.start === right.start && left.end === right.end
}

// Advance only through already scanned pages. An unknown page before the
// candidate may contain a nearer hit. Wrapping is reserved for a finished scan.
export function adjacentHit(results: ReadonlyMap<number, PageResult>, total: number,
  origin: { page: number; start: number }, direction: number): FindHit | null {
  for (let page = origin.page; page >= 1 && page <= total; page += direction) {
    const result = results.get(page)
    if (!result) return null
    const hits = direction > 0 ? result.hits : [...result.hits].reverse()
    const hit = hits.find((candidate) => page !== origin.page ||
      (direction > 0 ? candidate.start > origin.start : candidate.start < origin.start))
    if (hit) return hit
  }
  if (results.size !== total) return null
  for (let page = direction > 0 ? 1 : total; page >= 1 && page <= total; page += direction) {
    const hits = results.get(page)?.hits
    const hit = direction > 0 ? hits?.[0] : hits?.at(-1)
    if (hit) return hit
  }
  return null
}
