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

type ReadingPoint = ResearchPosition['reading']
export function readingParams(point: ReadingPoint, page?:number) {
  const params = new URLSearchParams()
  if (page) params.set('page',String(page))
  for (const [key,value] of Object.entries(point ?? {})) if (value) params.set(key,value)
  return params
}
function validReading(point:ReadingPoint) {
  return point === undefined || (point !== null && typeof point === 'object' && !Array.isArray(point) &&
    Object.entries(point).every(([key,value]) => value === undefined ||
      (['revision','document','translation','block','mode'].includes(key) && typeof value === 'string' &&
       value.length > 0 && value.length <= 128 && (key !== 'mode' || ['original','zh','parallel'].includes(value)))))
}
export interface WorkItem {
  reading?: ReadingPoint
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
    validReading(item.reading) && (item.page === undefined || (Number.isSafeInteger(item.page) && item.page > 0))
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
  const next = { ...(item.kind === 'pdf' ? {} : prior), ...item, at: new Date().toISOString() }
  if (!root || !isItem(next)) return
  const rest = recentWork(root).filter((prev) =>
    prev.kind !== item.kind || prev.projectId !== item.projectId || prev.entityId !== item.entityId
  )
  writeStorage(key(root), JSON.stringify([next, ...rest.slice(0, 29)]))
  // A background save must not steal the active position from another document.
  if (item.kind === 'pdf') rememberPosition(root, item.projectId, { kind: 'pdf', entityId: item.entityId, page: item.page, reading:item.reading })
}

function positionKey(root: string, projectId: string): string {
  return 'researchos.positions.v1:' + JSON.stringify([root, projectId])
}

function validPosition(item: Partial<ResearchPosition> | null): item is ResearchPosition {
  return !!item && Object.keys(item).every((key) => ['kind', 'entityId', 'at', 'page', 'cursor', 'view', 'reading'].includes(key)) &&
    ['note', 'pdf', 'experiment', 'run', 'idea', 'task'].includes(item.kind ?? '') &&
    typeof item.entityId === 'string' && !!item.entityId && item.entityId.length <= 64 &&
    typeof item.at === 'string' && Number.isFinite(Date.parse(item.at)) && new Date(item.at).toISOString() === item.at &&
    validReading(item.reading) && (item.page === undefined || (Number.isSafeInteger(item.page) && item.page > 0)) &&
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
      .map(({ kind, entityId, at, page, reading }) => ({ kind, entityId, at, page, reading })).filter(validPosition).slice(0, 12)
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
