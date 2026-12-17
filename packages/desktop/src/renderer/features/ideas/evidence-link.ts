import { routeHref } from '../../routes'
import { ideasApi } from './api'

export function evidenceHref(projectId: string, ideaId: string, evidenceId: string): string | undefined {
  const path = routeHref('idea', { projectId, entityId: ideaId })
  return path && path + '?' + new URLSearchParams({ view: 'evidence', evidence: evidenceId })
}

export async function resolveEvidenceHref(projectId: string, evidenceId: string): Promise<string | undefined> {
  const evidence = await ideasApi.evidence.get(projectId, evidenceId)
  return evidenceHref(projectId, evidence.ideaId, evidenceId)
}
