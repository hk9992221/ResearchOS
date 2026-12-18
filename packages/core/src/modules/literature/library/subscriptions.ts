import { createHash } from 'node:crypto'
import type { Citation, SubscriptionDisposition, SubscriptionResult, SubscriptionKind } from '@researchos/shared'
import { extractDoi } from './bibliography'

export interface FeedIdentity {
  projectId: string
  id: string
  kind: SubscriptionKind
  value: string
}

export type StoredSubscriptionResult = Omit<SubscriptionResult, 'imported' | 'isNew'> & { projectId: string }

const normalized = (value: string) => value.normalize('NFKC').trim().replace(/\s+/gu, ' ').toLowerCase()

export function subscriptionIdentity(entry: Citation): { id: string; weak: boolean } {
  const doi = extractDoi(entry.doi ?? '') || extractDoi(entry.url ?? '')
  if (doi) return { id: 'doi:' + doi, weak: false }
  let source = ''
  try {
    const url = new URL(entry.url ?? '')
    if (/^(?:www\.)?semanticscholar\.org$/iu.test(url.hostname) && /^\/paper\/(?:[^/]+\/)?[0-9a-f]{40}$/iu.test(url.pathname)) {
      source = 's2:' + url.pathname.split('/').at(-1)
    } else if (/^(?:www\.)?arxiv\.org$/iu.test(url.hostname) && /^\/(?:abs|pdf)\//u.test(url.pathname)) {
      source = 'arxiv:' + url.pathname.replace(/^\/(?:abs|pdf)\//u, '').replace(/(?:v\d+)?(?:\.pdf)?$/u, '')
    }
  } catch { /* no stable source identifier */ }
  if (source) return { id: source.toLowerCase(), weak: false }
  const candidate = [entry.title, String(entry.year ?? ''), entry.authors[0] ?? ''].map(normalized)
  // Weak candidates with conflicting bibliographic details remain distinct.
  const details = [entry.authors.map(normalized), normalized(entry.venue ?? ''), normalized(entry.url ?? '')]
  return { id: 'candidate:' + createHash('sha256').update(JSON.stringify([candidate, details])).digest('hex'), weak: true }
}

export function mergeSubscriptionEntries(
  previous: readonly StoredSubscriptionResult[], feed: FeedIdentity, entries: readonly Citation[], time: string
): StoredSubscriptionResult[] {
  const records = new Map(previous.map(record => [record.projectId + '\0' + record.id, record]))
  const batch = 1 + previous.reduce((maximum, item) => item.projectId === feed.projectId ? Math.max(maximum, item.batch) : maximum, 0)
  for (const entry of entries) {
    const { id, weak } = subscriptionIdentity(entry)
    const key = feed.projectId + '\0' + id
    const old = records.get(key)
    const sources = [...(old?.sources ?? [])]
    const index = sources.findIndex(source => source.id === feed.id)
    const origin = { id: feed.id, kind: feed.kind, value: feed.value,
      firstSeen: index >= 0 ? sources[index]!.firstSeen : time, lastSeen: time }
    if (index >= 0) sources[index] = origin
    else sources.push(origin)
    records.set(key, {
      projectId: feed.projectId, id, weak, entry: { ...old?.entry, ...entry }, sources,
      firstSeen: old?.firstSeen ?? time, lastSeen: time, batch: old?.batch ?? batch,
      read: old?.read ?? false, disposition: old?.disposition ?? 'pending'
    })
  }
  return [...records.values()]
}

export function changeSubscriptionResult(
  records: readonly StoredSubscriptionResult[], projectId: string, id: string,
  patch: { read?: boolean; disposition?: SubscriptionDisposition }
): StoredSubscriptionResult[] {
  return records.map(record => record.projectId === projectId && record.id === id ? { ...record, ...patch } : record)
}
