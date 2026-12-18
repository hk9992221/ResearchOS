import { useLocation, useNavigate } from 'react-router-dom'
import type { PaperFilters } from '@researchos/shared'
import { routeHref } from '../../../routes'

export interface MatrixView {
  projectId: string
  filters: PaperFilters
  selectedIds: string[]
  all: boolean
  search: string
  field: string
  pending: boolean
  sort: { id: string; desc: boolean } | null
  page: number
  focus?: { paperId: string; columnId: string }
}

export function useMatrixNavigation(projectId: string | null) {
  const navigate = useNavigate()
  const { state } = useLocation()
  const view: MatrixView | undefined = state?.matrix?.projectId === projectId ? state.matrix : undefined
  const back = view && projectId ? () => {
    const href = routeHref('literature', { projectId })
    if (href) navigate(href + '?view=matrix', { state, replace: true })
  } : undefined
  return { view, back, state }
}
