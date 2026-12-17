import { useNavigate } from 'react-router-dom'

import type { DashboardProjectCard, DashboardResume, DashboardSnapshot } from '@researchos/shared'

import { iconFor } from '../../app/icons'
import { Card } from '../../design/components'
import { useT } from '../../i18n'
import { recentWork, useWorkspaceRoot } from '../../lib/work-resume'
import { routeHref } from '../../routes'
import { useShellStore } from '../../state/shell'
import { isOverdue } from '../kanban/board-model'
import { activityIcon, relativeTime } from './format'
import styles from './home.module.css'

interface Shortcut {
  kind: 'pdf' | 'note' | 'idea' | 'run' | 'task'
  projectId: string
  entityId: string
  title: string
  detail: string
  query?: string
  overdue?: boolean
}

function collect<T>(cards: DashboardProjectCard[], select: (work: DashboardResume) => T[]) {
  return cards.flatMap(({ project, resume }) =>
    resume ? select(resume).map((row) => ({ ...row, projectId: project.id })) : []
  )
}

function newest(a: { updatedAt: string }, b: { updatedAt: string }): number {
  return b.updatedAt.localeCompare(a.updatedAt)
}

export function WorkCards({ snapshot }: { snapshot: DashboardSnapshot }): JSX.Element | null {
  const t = useT()
  const navigate = useNavigate()
  const setProject = useShellStore((state) => state.setCurrentProjectId)
  const workspaceRoot = useWorkspaceRoot()
  const root = snapshot.workspace?.root ?? workspaceRoot
  const cards = snapshot.projects.filter((card) => !card.archived && !card.degraded)
  const active = new Map(cards.map((card) => [card.project.id, card]))
  const history = root ? recentWork(root).filter((item) => active.has(item.projectId)) : []
  const paper = history.find((item) => item.kind === 'pdf' && item.page !== undefined)
  const notes = collect(cards, (work) => work.notes)
  // A live note list wins over cached titles and excludes deleted notes.
  for (const item of history) {
    if (item.kind === 'note' && !active.get(item.projectId)?.resume) {
      notes.push({ projectId: item.projectId, id: item.entityId, title: item.title, updatedAt: item.at })
    }
  }
  const recent: Shortcut[] = []
  if (paper?.page !== undefined) {
    recent.push({
      ...paper,
      detail: t('shell.home.pdf_page', { page: paper.page }),
      query: `?page=${paper.page}`
    })
  }
  for (const note of notes.sort(newest).slice(0, 2)) {
    const time = relativeTime(note.updatedAt)
    recent.push({
      kind: 'note', projectId: note.projectId, entityId: note.id, title: note.title,
      detail: t('shell.home.edited', { time: t(time.key, time.vars) })
    })
  }

  const review: Shortcut[] = []
  for (const idea of collect(cards, (work) => work.ideas).sort(newest).slice(0, 2)) {
    review.push({
      kind: 'idea', projectId: idea.projectId, entityId: idea.id, title: idea.title,
      detail: t('shell.home.validate')
    })
  }
  for (const run of collect(cards, (work) => work.runs).sort(newest).slice(0, 2)) {
    review.push({
      kind: 'run', projectId: run.projectId, entityId: run.id,
      title: [run.experimentTitle, run.title].filter(Boolean).join(' · '),
      detail: t('shell.home.analyze'),
      query: `?experiment=${encodeURIComponent(run.experimentId)}`
    })
  }

  const tasks = collect(cards, (work) => work.tasks)
    .map((task) => ({ ...task, overdue: isOverdue(task.deadline) }))
    .sort((a, b) => a.deadline.localeCompare(b.deadline))
  const overdue = tasks.filter((task) => task.overdue).slice(-1)
  const upcoming = tasks.filter((task) => !task.overdue).slice(0, 2)
  const deadlines: Shortcut[] = [...overdue, ...upcoming].map((task) => ({
    kind: 'task', projectId: task.projectId, entityId: task.id, title: task.title,
    overdue: task.overdue,
    detail: t(task.overdue ? 'shell.home.overdue' : 'shell.overview.task_deadline', {
      date: task.deadline
    })
  }))

  const groups = [
    { title: t('shell.home.resume'), items: recent },
    { title: t('shell.home.review'), items: review },
    { title: t('shell.home.deadlines'), items: deadlines }
  ].filter((group) => group.items.length > 0)
  if (groups.length === 0) return null

  const open = (item: Shortcut): void => {
    const href = routeHref(item.kind, item)
    if (href === undefined) return
    setProject(item.projectId)
    navigate(href + (item.query ?? ''))
  }

  return (
    <div className={styles.work}>
      {groups.map(({ title, items }) => (
        <Card key={title} title={title}>
          <ul className={styles.feed}>
            {items.map((item) => {
              const Icon = iconFor(activityIcon(item.kind === 'pdf' ? 'paper' : item.kind))
              const label = item.title || t('shell.overview.untitled')
              return (
                <li key={`${item.kind}:${item.projectId}:${item.entityId}`}>
                  <button type="button" className={styles.feedRow} title={label} onClick={() => open(item)}>
                    <Icon aria-hidden="true" className={styles.feedIcon} />
                    <span className={styles.workText}>
                      <span className={styles.feedSummary}>{label}</span>
                      <span className={styles.workMeta}>
                        <span>{active.get(item.projectId)?.project.name}</span>
                        <span data-overdue={item.overdue}>{item.detail}</span>
                      </span>
                    </span>
                  </button>
                </li>
              )
            })}
          </ul>
        </Card>
      ))}
    </div>
  )
}
