import { useEffect, useRef, useState, type KeyboardEvent as ReactKeyboardEvent } from 'react'
import { useQuery } from '@tanstack/react-query'
import { useNavigate } from 'react-router-dom'

import { EmptyState, ErrorState, Skeleton } from '../design/components'
import { useT } from '../i18n'
import { ipc } from '../lib/ipc'
import { queryKeys } from '../lib/query'
import { routeHref } from '../routes'
import { useShellStore } from '../state/shell'
import { iconFor } from './icons'
import styles from './ProjectSwitcher.module.css'

export interface ProjectSwitcherProps {
  /** Project listing needs an open workspace; the query stays idle until then. */
  readonly enabled?: boolean
}

/**
 * ProjectSwitcher loads `project.list` through the query cache and makes the
 * open project switchable. Loading, failure and empty are real states: the
 * control never invents a project name and never hides a failed listing.
 *
 * Switching projects is navigation, not an Activity: the shell only records
 * which project the window is looking at.
 */
export function ProjectSwitcher({ enabled = true }: ProjectSwitcherProps): JSX.Element {
  const t = useT()
  const navigate = useNavigate()
  const [open, setOpen] = useState(false)
  const rootRef = useRef<HTMLDivElement>(null)
  const triggerRef = useRef<HTMLButtonElement>(null)
  const optionRefs = useRef<Array<HTMLButtonElement | null>>([])

  const currentProjectId = useShellStore((state) => state.currentProjectId)
  const setCurrentProjectId = useShellStore((state) => state.setCurrentProjectId)

  const projectsQuery = useQuery({
    queryKey: queryKeys.projects.list({ includeArchived: false }),
    queryFn: () => ipc.invoke('project.list', { includeArchived: false }),
    enabled
  })

  const projects = projectsQuery.data ?? []
  const current = projects.find((project) => project.id === currentProjectId)
  const FolderIcon = iconFor('projects')
  const ChevronIcon = iconFor('chevronDown')
  const CheckIcon = iconFor('check')

  const close = (returnFocus: boolean): void => {
    setOpen(false)
    if (returnFocus) triggerRef.current?.focus()
  }

  useEffect(() => {
    if (!open) return
    const onPointerDown = (event: MouseEvent): void => {
      if (rootRef.current === null) return
      if (!rootRef.current.contains(event.target as Node)) setOpen(false)
    }
    const onKeyDown = (event: KeyboardEvent): void => {
      if (event.key === 'Escape') {
        event.stopPropagation()
        close(true)
      }
    }
    document.addEventListener('mousedown', onPointerDown)
    document.addEventListener('keydown', onKeyDown)
    const selected = optionRefs.current.find((option) => option?.dataset.selected === 'true')
    ;(selected ?? optionRefs.current[0] ?? null)?.focus()
    return () => {
      document.removeEventListener('mousedown', onPointerDown)
      document.removeEventListener('keydown', onKeyDown)
    }
  }, [open])

  const choose = (projectId: string): void => {
    setCurrentProjectId(projectId)
    close(false)
    navigate(routeHref('overview', { projectId }) ?? '/projects')
  }

  const onPanelKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>): void => {
    const options = optionRefs.current.filter((option): option is HTMLButtonElement => option !== null)
    if (options.length === 0) return
    const currentIndex = options.findIndex((option) => option === document.activeElement)
    if (event.key === 'ArrowDown') {
      event.preventDefault()
      options[(currentIndex + 1) % options.length]?.focus()
    } else if (event.key === 'ArrowUp') {
      event.preventDefault()
      options[(currentIndex - 1 + options.length) % options.length]?.focus()
    } else if (event.key === 'Tab') {
      close(true)
    }
  }

  return (
    <div className={styles.root} ref={rootRef}>
      <button
        ref={triggerRef}
        type="button"
        className={styles.trigger}
        aria-haspopup="listbox"
        aria-expanded={open}
        onClick={() => setOpen((value) => !value)}
        onKeyDown={(event) => {
          if (event.key === 'ArrowDown') {
            event.preventDefault()
            setOpen(true)
          }
        }}
      >
        <FolderIcon aria-hidden="true" className={styles.icon} strokeWidth={2} />
        <span className={styles.name}>{current?.name ?? t('shell.page.projects')}</span>
        <ChevronIcon aria-hidden="true" className={styles.chevron} strokeWidth={2} />
      </button>

      {open && (
        <div className={styles.panel} onKeyDown={onPanelKeyDown}>
          {projectsQuery.isPending && <Skeleton rows={3} />}
          {projectsQuery.isError && (
            <ErrorState
              title={t('shell.projects.toast_list_fail')}
              message={projectsQuery.error.message}
              retryLabel={t('shell.overview.error_retry')}
              onRetry={() => {
                void projectsQuery.refetch()
              }}
            />
          )}
          {projectsQuery.isSuccess && projects.length === 0 && (
            <EmptyState
              compact
              title={t('shell.projects.empty_title')}
              description={t('shell.projects.empty_reason_list')}
            />
          )}
          {projects.length > 0 && (
            <ul className={styles.list} role="listbox" aria-label={t('shell.page.projects')}>
              {projects.map((project, index) => (
                <li key={project.id}>
                  <button
                    ref={(element) => {
                      optionRefs.current[index] = element
                    }}
                    type="button"
                    role="option"
                    tabIndex={-1}
                    aria-selected={project.id === currentProjectId}
                    data-selected={project.id === currentProjectId ? 'true' : 'false'}
                    className={[
                      styles.option,
                      project.id === currentProjectId ? styles.selected : ''
                    ].join(' ')}
                    onClick={() => choose(project.id)}
                  >
                    <span className={styles.optionName}>{project.name}</span>
                    {project.id === currentProjectId && (
                      <CheckIcon aria-hidden="true" className={styles.optionCheck} strokeWidth={2.5} />
                    )}
                  </button>
                </li>
              ))}
            </ul>
          )}
        </div>
      )}
    </div>
  )
}
