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
  kind: 'pdf' | 'note'
  projectId: string
  entityId: string
  title: string
  page?: number
  at: string
}

function key(root: string): string {
  return 'researchos.recent-work.v1:' + root
}

function isItem(item: Partial<WorkItem> | null): item is WorkItem {
  return !!item && (item.kind === 'note' || item.kind === 'pdf') &&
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
  const next = { ...item, at: new Date().toISOString() }
  if (!root || !isItem(next)) return
  const rest = recentWork(root).filter((prev) =>
    prev.kind !== item.kind || prev.projectId !== item.projectId || prev.entityId !== item.entityId
  )
  writeStorage(key(root), JSON.stringify([next, ...rest.slice(0, 29)]))
}
