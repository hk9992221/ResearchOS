import type { ModelInfo } from '@researchos/shared'

export type ModelText = Pick<ModelInfo, 'modelId' | 'displayName'>
export type MatchRange = [start: number, end: number]
export interface ModelMatch {
  index: number
  id: MatchRange[]
  name: MatchRange[]
}
export interface ModelSearchRequest {
  models: readonly ModelText[]
  query: string
  regex: boolean
}
export type ModelSearchResult = { matches: ModelMatch[] } | { error: 'invalid' | 'timeout' | 'failed' }

function ranges(text: string, pattern: RegExp): MatchRange[] | null {
  let found = false
  const hits: MatchRange[] = []
  // matchAll advances past empty matches, including astral Unicode characters.
  for (const match of text.matchAll(pattern)) {
    found = true
    if (!match[0]) continue
    const end = match.index + match[0].length
    const previous = hits.at(-1)
    if (previous?.[1] === match.index) previous[1] = end
    else hits.push([match.index, end])
  }
  return found ? hits : null
}

export function searchModels({ models, query, regex }: ModelSearchRequest): ModelSearchResult {
  let pattern: RegExp
  try {
    pattern = new RegExp(regex ? query : query.replace(/[.*+?^$(){}|[\]\\]/g, '\\$&'), 'giu')
  } catch {
    return { error: 'invalid' }
  }
  const matches: ModelMatch[] = []
  for (const [index, model] of models.entries()) {
    const id = ranges(model.modelId, pattern)
    const name = ranges(model.displayName, pattern)
    if (id || name) matches.push({ index, id: id ?? [], name: name ?? [] })
  }
  return { matches }
}
