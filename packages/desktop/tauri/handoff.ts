/** Native startup supplies only validated entries for the restored workspace. */
interface Entry {
  readonly key: string
  readonly value: string
  readonly digest: string
}

interface Report {
  imported: number
  identical: number
  conflicts: number
  failed: number
}

function sameValue(entry: Entry, current: string): boolean {
  if (current === entry.value) return true
  if (!entry.key.startsWith('researchos.draft.v1:')) return false
  try {
    const a = JSON.parse(current)
    const b = JSON.parse(entry.value)
    return a.markdown === b.markdown && a.hash === b.hash
  } catch {
    return false
  }
}

/**
 * Preserve both versions on local conflicts. A receipt outlives a consumed
 * draft so reopening an old export cannot replay it over a later disk edit.
 * The source document is read-only throughout the handoff.
 */
export function applyHandoff(entries: readonly Entry[], storage: Storage): Report {
  const report: Report = { imported: 0, identical: 0, conflicts: 0, failed: 0 }
  for (const entry of entries) {
    const receipt = 'researchos.handoff.seen.v1:' + entry.digest
    try {
      if (storage.getItem(receipt) !== null) {
        report.identical++
        continue
      }
      const current = storage.getItem(entry.key)
      if (current !== null && sameValue(entry, current)) {
        storage.setItem(receipt, '1')
        report.identical++
        continue
      }
      const conflict = current !== null
      const key = conflict ? 'researchos.handoff.conflict.v1:' + entry.digest : entry.key
      const value = conflict ? JSON.stringify({ key: entry.key, value: entry.value }) : entry.value
      const previous = storage.getItem(key)
      if (previous !== null && previous !== value) throw new Error('Handoff conflict')
      if (previous === null) storage.setItem(key, value)
      try {
        storage.setItem(receipt, '1')
      } catch (error) {
        // Undo only this insertion. A subsequent restart may retry safely.
        if (previous === null && storage.getItem(key) === value) storage.removeItem(key)
        throw error
      }
      if (conflict) report.conflicts++
      else report.imported++
    } catch {
      report.failed++
    }
  }
  return report
}

export function importWorkspaceDrafts(): void {
  const scope = window as Window & {
    __RESEARCHOS_DRAFT_IMPORT__?: Entry[]
    __RESEARCHOS_DRAFT_REPORT__?: Report
  }
  const entries = scope.__RESEARCHOS_DRAFT_IMPORT__
  if (!entries) return
  delete scope.__RESEARCHOS_DRAFT_IMPORT__
  try {
    scope.__RESEARCHOS_DRAFT_REPORT__ = applyHandoff(entries, window.localStorage)
  } catch {
    scope.__RESEARCHOS_DRAFT_REPORT__ = { imported: 0, identical: 0, conflicts: 0, failed: entries.length }
  }
  const { conflicts, failed } = scope.__RESEARCHOS_DRAFT_REPORT__
  if (conflicts || failed) console.warn('Draft handoff needs review', { conflicts, failed })
}
