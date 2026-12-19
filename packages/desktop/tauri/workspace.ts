import type { WorkspaceStatus } from '@researchos/shared'
import type { Query, QueryClient } from '@tanstack/react-query'

import { queryKeys } from '../src/renderer/lib/query'

/** Project and entity ids can coincide in two copies of one workspace. */
export function synchronizeWorkspace(client: QueryClient, status: WorkspaceStatus): void {
  const key = queryKeys.workspace.status()
  // Don't allow a pending startup read to undo the completed transition.
  void client.cancelQueries({ queryKey: key, exact: true })
  client.setQueryData(key, status)

  // Discard even fresh project data. Drafts already include the workspace
  // root and may be the only surviving copy after a storage quota error.
  const predicate = ({ queryKey }: Query): boolean =>
    queryKey[0] !== 'noteDraft' && !(queryKey[0] === key[0] && queryKey[1] === key[1])
  if (status.open) void client.resetQueries({ predicate })
  else client.removeQueries({ predicate })
}
