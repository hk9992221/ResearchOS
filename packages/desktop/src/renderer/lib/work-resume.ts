import type { ResearchPosition } from '@researchos/shared'
import { useQuery } from '@tanstack/react-query'
import { ipc } from './ipc'
import { queryKeys } from './query'
import { readStorage, writeStorage } from './storage'

export function useWorkspaceStatus() {
  return useQuery({ queryKey: queryKeys.workspace.status(), queryFn: () => ipc.invoke('workspace.status') })
}

export function useWorkspaceRoot(): string | null {
  const { data } = useWorkspaceStatus()
  return data?.open ? data.root : null
}

export interface WorkItem {
  kind: 'pdf' | 'note' | 'run'
  projectId: string
  entityId: string
  title: string
  page?: number
  cursor?: number
  experimentId?: string
  at: string
}

function key(root: string): string {
  return 'researchos.recent-work.v1:' + root
}

function isItem(item: Partial<WorkItem> | null): item is WorkItem {
  return !!item && (item.kind === 'note' || item.kind === 'pdf' || item.kind === 'run') &&
    typeof item.entityId === 'string' && !!item.entityId &&
    typeof item.projectId === 'string' && !!item.projectId &&
    typeof item.title === 'string' && typeof item.at === 'string' && Number.isFinite(Date.parse(item.at)) &&
    (item.page === undefined || (Number.isSafeInteger(item.page) && item.page > 0))
}

export function recentWork(root: string): WorkItem[] {
  try {
    const data: unknown = JSON.parse(readStorage(key(root)) ?? '[]')
    return Array.isArray(data) ? data.filter(isItem).slice(0, 30) : []
  } catch {
    return []
  }
}

export function rememberWork(root: string, item: Omit<WorkItem, 'at'>): void {
  const prior = recentWork(root).find(prev=>prev.kind===item.kind&&prev.projectId===item.projectId&&prev.entityId===item.entityId)
  const next = { ...prior, ...item, at: new Date().toISOString() }
  if (!root || !isItem(next)) return
  const rest = recentWork(root).filter((prev) =>
    prev.kind !== item.kind || prev.projectId !== item.projectId || prev.entityId !== item.entityId
  )
  writeStorage(key(root), JSON.stringify([next, ...rest.slice(0, 29)]))
  // A background save must not steal the active position from another document.
  if (item.kind === 'pdf') rememberPosition(root, item.projectId, { kind: 'pdf', entityId: item.entityId, page: item.page })
}

function positionKey(root: string, projectId: string): string {
  return 'researchos.positions.v1:' + JSON.stringify([root, projectId])
}

function validPosition(item: Partial<ResearchPosition> | null): item is ResearchPosition {
  return !!item && Object.keys(item).every((key) => ['kind', 'entityId', 'at', 'page', 'cursor', 'view'].includes(key)) &&
    ['note', 'pdf', 'experiment', 'run', 'idea', 'task'].includes(item.kind ?? '') &&
    typeof item.entityId === 'string' && !!item.entityId && item.entityId.length <= 64 &&
    typeof item.at === 'string' && Number.isFinite(Date.parse(item.at)) && new Date(item.at).toISOString() === item.at &&
    (item.page === undefined || (Number.isSafeInteger(item.page) && item.page > 0)) &&
    (item.cursor === undefined || (Number.isSafeInteger(item.cursor) && item.cursor >= 0)) &&
    (item.view === undefined || (typeof item.view === 'string' && /^[a-z_]{1,32}$/.test(item.view)))
}

export function researchPositions(root: string, projectId: string): ResearchPosition[] {
  try {
    const raw = readStorage(positionKey(root, projectId))
    if (raw !== null) {
      const data: unknown = JSON.parse(raw)
      return Array.isArray(data) ? data.filter(validPosition).slice(0, 12) : []
    }
    // Seed the first visit from the existing dashboard history.
    return recentWork(root).filter((item) => item.projectId === projectId)
      .map(({ kind, entityId, at, page }) => ({ kind, entityId, at, page })).filter(validPosition).slice(0, 12)
  } catch {
    return []
  }
}

export function rememberPosition(root: string, projectId: string, point: Omit<ResearchPosition, 'at'>): void {
  const next = { ...point, at: new Date().toISOString() }
  if (!root || !projectId || !validPosition(next)) return
  const previous = researchPositions(root, projectId)
  const same = (item: ResearchPosition) => item.kind === point.kind && item.entityId === point.entityId
  if (point.kind === 'note') next.cursor ??= previous.find(same)?.cursor
  // A busy day of note editing must not evict the last PDF or experiment.
  const counts = new Map<string, number>()
  const items = [next, ...previous.filter((item) => !same(item))].filter(({ kind }) => {
    const count = (counts.get(kind) ?? 0) + 1
    counts.set(kind, count)
    return count <= 2
  })
  writeStorage(positionKey(root, projectId), JSON.stringify(items))
}
