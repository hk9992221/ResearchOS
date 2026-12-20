import type { MinerUMode, ReadingCheck, ReadingJob } from '@researchos/shared'

export function running(job?: ReadingJob | null) {
  return !!job && ['queued', 'parsing', 'translating'].includes(job.state)
}

export function preferredMode(choice: MinerUMode | undefined, configured: boolean): MinerUMode {
  return choice ?? (configured ? 'precision' : 'lite')
}

export function planPdf(row: ReadingCheck, mode: MinerUMode, reparse: boolean, translate: boolean) {
  if (running(row.job)) return 'active'
  if (!reparse && row.documentId) {
    const partial = row.job?.state === 'partial' && row.job.documentId === row.documentId &&
      row.job.translationId === row.translationId
    return translate && (!row.translationId || partial) ? 'reuse' : 'exists'
  }
  if (row[mode] && row.revisionId) return 'upload'
  return row.issue ?? (mode === 'lite' ? row.liteIssue : undefined) ?? 'missing'
}

export function splitList<T>(items: readonly T[], limit: number) {
  const groups: T[][] = []
  for (let i = 0; i < items.length; i += limit) groups.push(items.slice(i, i + limit))
  return groups
}
