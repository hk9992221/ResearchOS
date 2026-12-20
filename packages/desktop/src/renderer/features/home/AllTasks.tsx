import { Banner } from '../../design/components'
import { useEffect, useRef } from 'react'
import { useInfiniteQuery } from '@tanstack/react-query'
import { useNavigate, useSearchParams } from 'react-router-dom'
import { ChevronRight } from 'lucide-react'
import type { DashboardSnapshot, DashboardTaskGroup } from '@researchos/shared'
import { Badge, Button, Modal, SelectField, Skeleton } from '../../design/components'
import { ipc } from '../../lib/ipc'
import { useT } from '../../i18n'
import { routeHref } from '../../routes'
import { useShellStore } from '../../state/shell'
import styles from './home.module.css'

const groups = ['all','overdue','today','upcoming','future','undated'] as const

export function AllTasks({ snapshot }: { snapshot: DashboardSnapshot }): JSX.Element {
  const t = useT()
  const navigate = useNavigate()
  const setProject = useShellStore(state => state.setCurrentProjectId)
  const [params, setParams] = useSearchParams()
  const root = snapshot.workspace?.root ?? ''
  const focusKey = 'researchos.home.taskFocus:' + root
  const listRef = useRef<HTMLUListElement>(null)
  const expanded = params.get('tasks') === '1'
  const selected = snapshot.projects.find(card => card.project.id === params.get('taskProject'))
  const project = selected?.project.id ?? ''
  const group: DashboardTaskGroup = groups.find(value => value === params.get('taskGroup')) ?? 'all'
  const blocked = params.get('taskBlocked') === '1'
  const update = (key: string, value: string): void => {
    const next = new URLSearchParams(params)
    if (value) next.set(key, value)
    else next.delete(key)
    setParams(next, { replace: true })
  }

  const listing = useInfiniteQuery({
    queryKey: ['projects', 'dashboardTasks', root, project, group, blocked, !!selected?.archived],
    enabled: expanded,
    queryFn: ({ pageParam }) => ipc.invoke('project.dashboardTasks', {
      projectIds: project ? [project] : undefined,
      includeArchived: selected?.archived,
      group, blocked: blocked || undefined, cursor: pageParam ?? undefined, limit: 50
    }),
    initialPageParam: null as string | null,
    getNextPageParam: page => page.nextCursor ?? undefined,
    refetchOnWindowFocus: true,
    staleTime: 0,
    refetchInterval: 60000
  })
  useEffect(() => {
    if (!expanded) return
    const focus = window.sessionStorage.getItem(focusKey)
    if (!focus) return
    const button = Array.from(listRef.current?.querySelectorAll<HTMLButtonElement>('button[data-task]') ?? [])
      .find(node => node.dataset.task === focus)
    if (button) {
      button.scrollIntoView?.({ block: 'nearest' })
      button.focus({ preventScroll: true })
      window.sessionStorage.removeItem(focusKey)
    }
  }, [focusKey, expanded, listing.data])

  const page = listing.data?.pages[0]
  const counts = page?.counts
  const close = () => update('tasks', '')
  const title = t('shell.home.tasks_all')
  return (
    <>
      <Button size="sm" variant="ghost" className={styles.allTasks} aria-haspopup="dialog"
        aria-label={title} onClick={() => update('tasks', '1')}>
        {title}<ChevronRight aria-hidden="true" size={14} />
      </Button>
      <Modal open={expanded} title={title} onClose={close} width={740}
        footer={<Button onClick={close}>{t('common.close')}</Button>}>
        <div className={styles.taskFilters}>
          <SelectField label={t('shell.home.tasks_project')} value={project}
            options={[{ value:'', label:t('shell.home.tasks_active') }, ...snapshot.projects.map(card => ({
              value:card.project.id, label:card.project.name
            }))]} onChange={value => update('taskProject', value)} />
          <SelectField label={t('shell.home.tasks_date')} value={group}
            options={groups.map(value => ({ value, label:t('shell.home.tasks_' + value) }))}
            onChange={value => update('taskGroup', value)} />
          <label className={styles.blockedFilter}>
            <input type="checkbox" checked={blocked} onChange={event => update('taskBlocked', event.target.checked ? '1' : '')} />
            {t('shell.home.tasks_blocked')}
          </label>
        </div>
        {counts && (
          <div className={styles.taskTotals}>
            <strong>{t('home.resultCount', { count:page.total })}</strong>
            <span>{t('shell.home.tasks_overdue')} {counts.overdue}</span>
            <span>{t('shell.home.tasks_upcoming')} {counts.upcoming}</span>
            <span>{t('shell.home.tasks_blocked')} {counts.blocked}</span>
          </div>
        )}
        {listing.isPending && <Skeleton rows={3} />}
        {listing.isError && (
          <Banner tone="danger">
            {t('shell.home.tasks_partial')}
            <Button variant="ghost" size="sm" onClick={() => void listing.refetch()}>{t('shell.overview.error_retry')}</Button>
          </Banner>
        )}
        {!!page?.unavailableProjects.length && <Banner tone="warning">{t('shell.home.tasks_partial')} · {page.unavailableProjects.map(p => p.name).join('、')}</Banner>}
        {page?.total === 0 && !listing.isError && <p className={styles.muted}>{t('home.noTasks')}</p>}
        <ul className={styles.feed} ref={listRef}>
          {listing.data?.pages.flatMap(result => result.items).map(task => {
            const key = task.projectId + ':' + task.id
            return (
              <li key={key}>
                <button type="button" data-task={key} className={styles.feedRow} onClick={() => {
                  const href = routeHref('task', { projectId:task.projectId, entityId:task.id })
                  if (!href) return
                  window.sessionStorage.setItem(focusKey, key)
                  setProject(task.projectId)
                  navigate(href)
                }}>
                  <span className={styles.feedSummary} title={task.title}>{task.title}</span>
                  {task.blocked && <Badge tone="warning">{t('shell.home.tasks_blocked')}</Badge>}
                  <span className={styles.feedProject} title={task.projectName}>{task.projectName}</span>
                  <span className={styles.feedTime}>{task.deadline ?? t('shell.home.tasks_undated')}</span>
                </button>
              </li>
            )
          })}
        </ul>
        {listing.hasNextPage && <Button disabled={listing.isFetchingNextPage}
          onClick={() => void listing.fetchNextPage()}>{t('shell.home.feed_more')}</Button>}
      </Modal>
    </>
  )
}
