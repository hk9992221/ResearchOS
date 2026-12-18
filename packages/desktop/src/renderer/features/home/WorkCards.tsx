import { useQuery } from '@tanstack/react-query'
import { AppError, AppErrorCode } from '@researchos/shared'
import { ipc } from '../../lib/ipc'
import { AllTasks } from './AllTasks'
import { useNavigate } from 'react-router-dom'

import type { DashboardProjectCard, DashboardResume, DashboardSnapshot } from '@researchos/shared'

import { iconFor } from '../../app/icons'
import { Card } from '../../design/components'
import { useT } from '../../i18n'
import { readingParams, recentWork, useWorkspaceRoot } from '../../lib/work-resume'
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
  const storedHistory = root ? recentWork(root).filter((item) => active.has(item.projectId)) : []
  const checkedHistory = useQuery({
    queryKey: ['projects', 'recentWork', root, storedHistory],
    enabled: storedHistory.length > 0,
    queryFn: async () => {
      const results = await Promise.all(storedHistory.map(async item => {
        const projectId = item.projectId
        try {
          if (item.kind === 'pdf') {
            const paper = await ipc.invoke('literature.papers.get', { projectId, paperId: item.entityId })
            if (!paper.linkedAt) return null
            const r = item.reading
            const version = r?.mode === 'original' ? r.document : r?.translation || r?.document || r?.revision
            if (version && !('__TAURI_INTERNALS__' in window)) {
              const files = await ipc.invoke('literature.attachments.list',{projectId,paperId:item.entityId,history:true})
              return files.some(f=>f.revisionId===version && !f.missing) ? item : null
            }
            return !paper.broken && !r?.document && (!version || paper.revisionId===version) ? item : null
          }
          if (item.kind === 'run') {
            const run = await ipc.invoke('experiments.runs.get', { projectId, runId: item.entityId })
            return run.deletedAt ? null : { ...item, title: run.title || item.title, experimentId: run.experimentId }
          }
          const note = await ipc.invoke('notes.get', { projectId, noteId: item.entityId })
          return note.deletedAt ? null : { ...item, title: note.title || item.title }
        } catch (error) {
          if (error instanceof AppError && (
            error.code === AppErrorCode.NotFound || error.code === AppErrorCode.EntityDeleted ||
            error.code === AppErrorCode.Forbidden || error.code === AppErrorCode.NoteFileMissing
          )) return null
          return item
        }
      }))
      return results.filter(item => item !== null)
    }
  })
  const history = checkedHistory.data ?? storedHistory
  const paper = history.find(item => item.kind === 'pdf' && (item.page !== undefined || item.reading?.document))
  const latestRun = history.find(item => item.kind === 'run')
  const notes = collect(cards, work => work.notes).map(note => ({ ...note, viewed: false }))
  for (const item of history) {
    if (item.kind !== 'note') continue
    const note = notes.find(n => n.id === item.entityId && n.projectId === item.projectId)
    if (!note) {
      notes.push({ projectId:item.projectId, id:item.entityId, title:item.title, updatedAt:item.at, viewed:true })
    } else if (item.at > note.updatedAt) {
      note.updatedAt = item.at
      note.viewed = true
    }
  }
  const recent: Shortcut[] = []
  if (paper && (paper.page !== undefined || paper.reading?.document)) {
    recent.push({
      ...paper,
      detail: paper.reading?.mode ? t(paper.reading.mode === 'zh' ? 'pages.pdf.chinese' :
        paper.reading.mode === 'parallel' ? 'pages.pdf.parallel' : 'pages.pdf.original') :
        t('shell.home.pdf_page', { page: paper.page! }),
      query: '?' + readingParams(paper.reading,paper.page).toString()
    })
  }
  if (latestRun) {
    recent.push({
      ...latestRun, detail: t('home.lastViewed'),
      query: latestRun.experimentId ? '?experiment=' + encodeURIComponent(latestRun.experimentId) : undefined
    })
  }
  for (const note of notes.sort(newest).slice(0, 2)) {
    const time = relativeTime(note.updatedAt)
    const saved=history.find(item=>item.kind==='note'&&item.projectId===note.projectId&&item.entityId===note.id)
    recent.push({
      kind: 'note', projectId: note.projectId, entityId: note.id, title: note.title,
      query: saved?.cursor !== undefined ? '?cursor='+saved.cursor : undefined,
      detail: note.viewed ? t('home.lastViewed') : t('shell.home.edited', { time: t(time.key, time.vars) })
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

  if (snapshot.projects.every(card => card.archived)) return null
  const groups = [
    { title:t('shell.home.resume'), items:recent, empty:t('home.nothingRecent') },
    { title:t('shell.home.review'), items:review, empty:t('home.nothingPending') },
    { title:t('shell.home.deadlines'), items:deadlines, empty:t('home.nothingDue'),
      actions:<AllTasks snapshot={snapshot} /> }
  ]

  const open = (item: Shortcut): void => {
    const href = routeHref(item.kind, item)
    if (href === undefined) return
    setProject(item.projectId)
    navigate(href + (item.query ?? ''))
  }

  return (
    <div className={styles.work}>
      {groups.map(({ title, items, empty, actions }) => (
        <Card key={title} title={title} actions={actions}>
          {items.length === 0 && <p className={styles.muted}>{empty}</p>}
          <ul className={styles.feed}>
            {items.map((item) => {
              const Icon = iconFor(activityIcon(item.kind === 'pdf' ? 'paper' : item.kind))
              const label = item.title || t('shell.overview.untitled')
              return (
                <li key={`${item.kind}:${item.projectId}:${item.entityId}`}>
                  <button type="button" className={styles.feedRow} title={label} onClick={() => open(item)}>
                    <Icon aria-hidden="true" className={styles.feedIcon} strokeWidth={2} />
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
